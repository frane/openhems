//! Powervault batteries. Units with the local API answer at `http://<unit>:5000/api/`;
//! others go through the Powervault cloud (`rest-api.powervault.co.uk/v4`, header
//! `x-api-key` with the key from the Powervault account).
//!
//! Local `GET latest-telemetry` is a list of `{measurement, value}`: `gridPower` (W,
//! positive import), `batteryPower` (W, negative while discharging), `aux1Power` (W,
//! negative while the solar inverter generates), `socUsable` (%). The cloud answers
//! `GET /unit/<id>/data` with rows carrying `instant_soc`.
//!
//! The battery state is overridden for 24 hours (`POST state-override` locally,
//! `POST /unit/<id>/stateOverride` in the cloud): `normal`, `only-charge` (no discharge),
//! `force-charge`.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const CLOUD: &str = "https://rest-api.powervault.co.uk/v4";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PowervaultConfig {
    /// Address of a unit with the local API; empty for the cloud.
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub unit_id: String,
}

pub struct Powervault {
    cfg: PowervaultConfig,
}

/// Channel updates from the local telemetry list.
pub fn local_updates(d: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let get = |m: &str| {
        d.as_array()?
            .iter()
            .find(|x| x.get("measurement").and_then(Json::as_str) == Some(m))?
            .get("value")?
            .as_f64()
    };
    let mut out = Vec::new();
    if let Some(w) = get("gridPower") {
        out.push(ChannelUpdate::new(
            "grid",
            Channel::Power,
            Value::Power(Power::watts(w)),
            now,
        ));
    }
    if let Some(w) = get("batteryPower") {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(w)),
            now,
        ));
    }
    if let Some(w) = get("aux1Power") {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts((-w).max(0.0))),
            now,
        ));
    }
    if let Some(s) = get("socUsable") {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Soc,
            Value::Soc(Soc::percent(s)),
            now,
        ));
    }
    out
}

impl Powervault {
    pub fn new(cfg: PowervaultConfig) -> Self {
        Self { cfg }
    }

    fn local(&self) -> bool {
        !self.cfg.host.trim().is_empty()
    }

    fn cloud(&self, r: Request) -> Request {
        r.header("x-api-key", self.cfg.api_key.clone())
            .header("accept", "*/*")
    }

    async fn state(&self, cx: &DriverCx, state: &str) -> Result<()> {
        let now = jiff::Timestamp::now();
        let fmt = |t: jiff::Timestamp| t.strftime("%Y-%m-%d %H:%M:%S").to_string();
        let end = now + jiff::SignedDuration::from_hours(24);
        let r = if self.local() {
            Request::post(format!("http://{}:5000/api/state-override", self.cfg.host.trim()))
                .json(&json!({"start": fmt(now), "end": fmt(end), "state": state}))
        } else {
            self.cloud(
                Request::post(format!("{CLOUD}/unit/{}/stateOverride", self.cfg.unit_id))
                    .json(&json!({"stateOverrides": [{"start": fmt(now), "end": fmt(end), "state": state}]})),
            )
        };
        cx.http.send(r).await?.check()?;
        Ok(())
    }
}

#[async_trait]
impl Driver for Powervault {
    fn describe(&self) -> DeviceDescription {
        let mut assets = vec![AssetDescription {
            key: "battery".into(),
            kind: AssetKind::Battery,
            capabilities: vec![
                Capability::Reads(Channel::Power),
                Capability::Reads(Channel::Soc),
                Capability::Accepts(Control::Mode),
            ],
        }];
        if self.local() {
            assets.push(AssetDescription {
                key: "grid".into(),
                kind: AssetKind::Grid,
                capabilities: vec![Capability::Reads(Channel::Power)],
            });
            assets.push(AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![Capability::Reads(Channel::Power)],
            });
        }
        DeviceDescription {
            vendor: "Powervault".into(),
            model: if self.local() {
                "Battery (local API)"
            } else {
                "Battery (Powervault cloud)"
            }
            .into(),
            serial: None,
            firmware: None,
            assets,
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if !self.local() && (self.cfg.api_key.is_empty() || self.cfg.unit_id.is_empty()) {
            return Err(Error::Config(
                "Powervault: address, or API key and unit ID".into(),
            ));
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.local() {
            let d: Json = cx
                .http
                .send(Request::get(format!(
                    "http://{}:5000/api/latest-telemetry",
                    self.cfg.host.trim()
                )))
                .await?
                .json()?;
            return Ok(local_updates(&d, cx.now()));
        }
        let d: Json = cx
            .http
            .send(self.cloud(Request::get(format!("{CLOUD}/unit/{}/data", self.cfg.unit_id))))
            .await?
            .json()?;
        let mut out = Vec::new();
        if let Some(s) = d.pointer("/data/0/instant_soc").and_then(Json::as_f64) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(s)),
                cx.now(),
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let state = match (c, v) {
            (Control::Mode, Value::Text(t)) => match t.as_str() {
                "normal" => "normal",
                "hold" => "only-charge",
                "charge" => "force-charge",
                m => return Err(Error::Unsupported(format!("mode {m}"))),
            },
            (c, v) => return Err(Error::Unsupported(format!("{c} {v:?}"))),
        };
        self.state(cx, state).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.state(cx, "normal").await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_local_telemetry() {
        let d = json!([
            {"measurement": "gridPower", "value": 320.0},
            {"measurement": "batteryPower", "value": -800.0},
            {"measurement": "aux1Power", "value": -1500.0},
            {"measurement": "socUsable", "value": 64.0}
        ]);
        let u = local_updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[1].value, Value::Power(Power::watts(-800.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(1500.0)));
        assert_eq!(u[3].value, Value::Soc(Soc::percent(64.0)));
    }
}
