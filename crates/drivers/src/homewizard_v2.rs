//! HomeWizard devices over the local API v2 (HTTPS with the device's own certificate).
//!
//! A token comes from `POST /api/user` with `{"name": "local/<name>"}`: the device answers
//! 403 until its button is pressed, then 200 with `{"token": ..}` (for 30 s). Requests carry
//! `Authorization: Bearer <token>` and `X-Api-Version: 2`. `GET /api` answers
//! `product_type` (`HWE-P1`, `HWE-KWH1`, `HWE-KWH3`, `HWE-BAT`, `HWE-SKT`),
//! `GET /api/measurement` `power_w` (usage positive, negative when exporting), per-phase
//! values, `energy_import_kwh`, `energy_export_kwh` and, on the Plug-In Battery,
//! `state_of_charge_pct`. P1 and kWh meters control connected Plug-In Batteries through
//! `/api/batteries` (`mode`: `zero`, `standby`, `to_full`, `predictive`; `permissions`;
//! `power_w` of the batteries, consumption positive). The Energy Socket switches with
//! `PUT /api/system {"power_on": ..}`.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Client, Http, Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HomeWizardV2Config {
    pub host: String,
    /// Token of the local API; created when empty (press the device's button).
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Meter,
    Battery,
    Socket,
}

pub fn kind(product: &str) -> Kind {
    match product {
        "HWE-BAT" => Kind::Battery,
        "HWE-SKT" => Kind::Socket,
        _ => Kind::Meter,
    }
}

/// Channel updates of the device's own asset from a measurement.
pub fn measurement(asset: &str, m: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let f = |k: &str| m.get(k).and_then(Json::as_f64);
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new(asset, c, v, now));
    if let Some(w) = f("power_w") {
        push(Channel::Power, Value::Power(Power::watts(w)));
    }
    if let Some(e) = f("energy_import_kwh") {
        push(Channel::EnergyIn, Value::Energy(Energy::wh(e * 1000.0)));
    }
    if let Some(e) = f("energy_export_kwh") {
        push(Channel::EnergyOut, Value::Energy(Energy::wh(e * 1000.0)));
    }
    if let Some(s) = f("state_of_charge_pct") {
        push(Channel::Soc, Value::Soc(Soc::percent(s)));
    }
    for (i, p) in [Phase::L1, Phase::L2, Phase::L3].into_iter().enumerate() {
        let n = i + 1;
        if let Some(w) = f(&format!("power_l{n}_w")) {
            push(Channel::PhasePower(p), Value::Power(Power::watts(w)));
        }
        if let Some(v) = f(&format!("voltage_l{n}_v")) {
            push(Channel::PhaseVoltage(p), Value::Number(v));
        }
        if let Some(a) = f(&format!("current_l{n}_a")) {
            push(Channel::PhaseCurrent(p), Value::Current(Current::amps(a)));
        }
    }
    out
}

pub struct HomeWizardV2 {
    cfg: HomeWizardV2Config,
    http: Client,
    token: Option<String>,
    kind: Option<Kind>,
    batteries: bool,
}

impl HomeWizardV2 {
    pub fn new(cfg: HomeWizardV2Config) -> Self {
        let token = cfg
            .token
            .clone()
            .filter(|t| !t.trim().is_empty())
            .map(|t| t.trim().to_owned());
        Self {
            cfg,
            http: Client::insecure_local(),
            token,
            kind: None,
            batteries: false,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("https://{}{path}", self.cfg.host.trim().trim_end_matches('/'))
    }

    async fn send(&self, r: Request) -> Result<Response> {
        let mut r = r.header("X-Api-Version", "2");
        if let Some(t) = &self.token {
            r = r.bearer(t);
        }
        Ok(self.http.send(r).await?)
    }

    async fn get(&self, path: &str) -> Result<Json> {
        let r = self.send(Request::get(self.url(path))).await?;
        if r.status == 401 {
            return Err(Error::Config("HomeWizard: token refused".into()));
        }
        r.check()?;
        Ok(r.json()?)
    }

    /// Creates a token; the device's button must have been pressed.
    async fn create_token(&mut self) -> Result<()> {
        let r = self
            .send(Request::post(self.url("/api/user")).json(&json!({"name": "local/openhems"})))
            .await?;
        if r.status == 403 {
            return Err(Error::Config(
                "press the button on the HomeWizard device; the token is fetched on the next attempt".into(),
            ));
        }
        r.check()?;
        let v: Json = r.json()?;
        let t = v
            .get("token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("HomeWizard: no token".into()))?
            .to_owned();
        self.token = Some(t.clone());
        Err(Error::Config(format!(
            "HomeWizard token created, enter it in the device settings to keep it: {t}"
        )))
    }

    fn asset(&self) -> (&'static str, AssetKind) {
        match self.kind {
            Some(Kind::Battery) => ("battery", AssetKind::Battery),
            Some(Kind::Socket) => ("socket", AssetKind::Load),
            _ => ("meter", AssetKind::Meter),
        }
    }
}

#[async_trait]
impl Driver for HomeWizardV2 {
    fn describe(&self) -> DeviceDescription {
        let (key, kind) = self.asset();
        let mut caps = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::EnergyIn),
            Capability::Reads(Channel::EnergyOut),
        ];
        match self.kind {
            Some(Kind::Battery) => caps.push(Capability::Reads(Channel::Soc)),
            Some(Kind::Socket) => caps.push(Capability::Accepts(Control::Switch)),
            _ => {}
        }
        let mut assets = vec![AssetDescription {
            key: key.into(),
            kind,
            capabilities: caps,
        }];
        if self.batteries {
            assets.push(AssetDescription {
                key: "batteries".into(),
                kind: AssetKind::Battery,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Accepts(Control::Mode),
                ],
            });
        }
        DeviceDescription {
            vendor: "HomeWizard".into(),
            model: "Energy device (API v2)".into(),
            serial: None,
            firmware: None,
            assets,
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if self.token.is_none() {
            self.create_token().await?;
        }
        let info = self.get("/api").await?;
        self.kind = Some(kind(
            info.get("product_type").and_then(Json::as_str).unwrap_or(""),
        ));
        if self.kind == Some(Kind::Meter) {
            self.batteries = self.get("/api/batteries").await.is_ok();
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.kind.is_none() {
            self.connect(cx).await?;
        }
        let now = cx.now();
        let m = self.get("/api/measurement").await?;
        let (key, _) = self.asset();
        let mut out = measurement(key, &m, now);
        if self.batteries
            && let Ok(b) = self.get("/api/batteries").await
        {
            if let Some(w) = b.get("power_w").and_then(Json::as_f64) {
                out.push(ChannelUpdate::new(
                    "batteries",
                    Channel::Power,
                    Value::Power(Power::watts(w)),
                    now,
                ));
            }
            if let Some(mode) = b.get("mode").and_then(Json::as_str) {
                out.push(ChannelUpdate::new(
                    "batteries",
                    Channel::Status,
                    Value::Text(mode.to_owned()),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (path, body) = match (c, self.kind) {
            (Control::Switch, Some(Kind::Socket)) => {
                ("/api/system", json!({"power_on": v.as_bool().unwrap_or(false)}))
            }
            (Control::Mode, _) if self.batteries => {
                let mode = match v {
                    Value::Text(t) => t.clone(),
                    other => other.to_string(),
                };
                let body = match mode.as_str() {
                    "zero" | "self_consumption" => {
                        json!({"mode": "zero", "permissions": ["charge_allowed", "discharge_allowed"]})
                    }
                    "charge_only" => json!({"mode": "zero", "permissions": ["charge_allowed"]}),
                    "discharge_only" => json!({"mode": "zero", "permissions": ["discharge_allowed"]}),
                    "standby" | "hold" => json!({"mode": "standby"}),
                    "to_full" | "charge" => json!({"mode": "to_full"}),
                    "predictive" => json!({"mode": "predictive"}),
                    m => return Err(Error::Unsupported(format!("mode {m}"))),
                };
                ("/api/batteries", body)
            }
            (c, _) => return Err(Error::Unsupported(format!("{c}"))),
        };
        let r = self.send(Request::put(self.url(path)).json(&body)).await?;
        r.check()?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.batteries {
            self.apply(cx, "batteries", Control::Mode, &Value::Text("zero".into()))
                .await
                .map(|_| ())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings() {
        let m = json!({"power_w": -543, "energy_import_kwh": 123.456, "power_l1_w": -543,
            "voltage_l1_v": 231.2, "state_of_charge_pct": 61.0});
        let u = measurement("battery", &m, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-543.0)));
        assert_eq!(u[1].value, Value::Energy(Energy::wh(123_456.0)));
        assert_eq!(u[2].value, Value::Soc(Soc::percent(61.0)));
        assert_eq!(kind("HWE-BAT"), Kind::Battery);
    }
}
