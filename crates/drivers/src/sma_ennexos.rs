//! SMA devices with ennexOS (Sunny Tripower X, Sunny Tripower Smart Energy / Hybrid X,
//! Data Manager M) through their local web API.
//!
//! `POST /api/v1/token` with `grant_type=password` answers an access token and sets the
//! `JSESSIONID` cookie; later requests carry both. `GET /api/v1/navigation` lists the
//! plant (`componentType` `Plant`), `navigation?parentId=<plant>` its devices.
//! `POST /api/v1/measurements/live` with `[{"componentId": ..}]` answers
//! `[{channelId, componentId, values: [{time, value}]}]`.
//!
//! Channels: `Measurement.Metering.GridMs.TotWIn` / `TotWOut` power drawn from / fed into
//! the grid, `Measurement.Metering.GridMs.TotWIn.Bat` / `TotWOut.Bat` battery charging /
//! discharging power, `Measurement.Bat.ChaStt` state of charge, `Measurement.GridMs.TotW.Pv`
//! PV power, `Measurement.Metering.PCCMs.PlntW` power at the grid connection point
//! (Data Manager).

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Client, Http, Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SmaEnnexosConfig {
    pub host: String,
    pub username: String,
    pub password: String,
}

/// Latest value per channel id; for a channel reported by several components the first.
pub fn values(live: &Json) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    for e in live.as_array().into_iter().flatten() {
        let Some(id) = e.get("channelId").and_then(Json::as_str) else {
            continue;
        };
        let Some(v) = e.pointer("/values/0/value").and_then(Json::as_f64) else {
            continue;
        };
        out.entry(id.to_owned()).or_insert(v);
    }
    out
}

/// Channel updates from the live values.
pub fn updates(v: &BTreeMap<String, f64>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let g = |k: &str| v.get(&format!("Measurement.{k}")).copied();
    let mut out = Vec::new();
    let mut push = |a: &str, c: Channel, val: Value| out.push(ChannelUpdate::new(a, c, val, now));
    let grid = match (g("Metering.GridMs.TotWIn"), g("Metering.GridMs.TotWOut")) {
        (None, None) => g("Metering.PCCMs.PlntW"),
        (i, o) => Some(i.unwrap_or(0.0) - o.unwrap_or(0.0)),
    };
    if let Some(w) = grid {
        push("grid", Channel::Power, Value::Power(Power::watts(w)));
    }
    if let Some(w) = g("GridMs.TotW.Pv") {
        push("pv", Channel::Power, Value::Power(Power::watts(-w)));
    }
    match (g("Metering.GridMs.TotWIn.Bat"), g("Metering.GridMs.TotWOut.Bat")) {
        (None, None) => {}
        (i, o) => push(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(i.unwrap_or(0.0) - o.unwrap_or(0.0))),
        ),
    }
    if let Some(s) = g("Bat.ChaStt").filter(|s| (0.0..=100.0).contains(s)) {
        push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
    }
    out
}

pub struct SmaEnnexos {
    cfg: SmaEnnexosConfig,
    http: Client,
    token: Option<String>,
    session: Option<String>,
    components: Vec<String>,
}

impl SmaEnnexos {
    pub fn new(cfg: SmaEnnexosConfig) -> Self {
        Self {
            cfg,
            http: Client::insecure_local(),
            token: None,
            session: None,
            components: Vec::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        let h = self.cfg.host.trim().trim_end_matches('/');
        let base = if h.starts_with("http") {
            h.to_owned()
        } else {
            format!("https://{h}")
        };
        format!("{base}/api/v1/{path}")
    }

    fn auth(&self, r: Request) -> Request {
        let r = match &self.session {
            Some(s) => r.header("Cookie", format!("JSESSIONID={s}")),
            None => r,
        };
        match &self.token {
            Some(t) => r.bearer(t),
            None => r,
        }
    }

    async fn login(&mut self) -> Result<()> {
        let r = self
            .http
            .send(Request::post(self.url("token")).form(&[
                ("grant_type", "password"),
                ("username", self.cfg.username.as_str()),
                ("password", self.cfg.password.as_str()),
            ]))
            .await?;
        r.check()?;
        self.session = r
            .header("set-cookie")
            .and_then(|c| c.split(';').find_map(|p| p.trim().strip_prefix("JSESSIONID=")))
            .map(str::to_owned);
        let v: Json = r.json()?;
        self.token = v.get("access_token").and_then(Json::as_str).map(str::to_owned);
        if self.token.is_none() {
            return Err(Error::Protocol("SMA ennexOS: no access token".into()));
        }
        Ok(())
    }

    async fn get(&self, path: &str) -> Result<Response> {
        let r = self.http.send(self.auth(Request::get(self.url(path)))).await?;
        r.check()?;
        Ok(r)
    }

    async fn discover(&mut self) -> Result<()> {
        let root: Json = self.get("navigation").await?.json()?;
        let plant = root
            .as_array()
            .and_then(|a| a.first())
            .and_then(|c| c.get("componentId"))
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("SMA ennexOS: no plant".into()))?
            .to_owned();
        let children: Json = self
            .get(&format!("navigation?parentId={}", urlencoding(&plant)))
            .await?
            .json()?;
        let mut ids = vec![plant];
        ids.extend(
            children
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c.get("componentId").and_then(Json::as_str).map(str::to_owned)),
        );
        self.components = ids;
        Ok(())
    }
}

fn urlencoding(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[async_trait]
impl Driver for SmaEnnexos {
    fn describe(&self) -> DeviceDescription {
        let power = || vec![Capability::Reads(Channel::Power)];
        DeviceDescription {
            vendor: "SMA".into(),
            model: "ennexOS".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: power(),
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: power(),
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.login().await?;
        self.discover().await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let body: Vec<Json> = self
            .components
            .iter()
            .map(|c| serde_json::json!({ "componentId": c }))
            .collect();
        let mut r = self
            .http
            .send(self.auth(Request::post(self.url("measurements/live")).json(&body)))
            .await?;
        if r.status == 401 {
            self.login().await?;
            r = self
                .http
                .send(self.auth(Request::post(self.url("measurements/live")).json(&body)))
                .await?;
        }
        r.check()?;
        let live: Json = r.json()?;
        Ok(updates(&values(&live), cx.now()))
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_values() {
        let live = serde_json::json!([
            {"channelId": "Measurement.Metering.GridMs.TotWIn", "componentId": "IGULD:SELF",
             "values": [{"time": "2026-12-01T10:00:00Z", "value": 0}]},
            {"channelId": "Measurement.Metering.GridMs.TotWOut", "componentId": "IGULD:SELF",
             "values": [{"time": "2026-12-01T10:00:00Z", "value": 1200}]},
            {"channelId": "Measurement.GridMs.TotW.Pv", "componentId": "IGULD:SELF",
             "values": [{"time": "2026-12-01T10:00:00Z", "value": 4100}]},
            {"channelId": "Measurement.Metering.GridMs.TotWIn.Bat", "componentId": "IGULD:SELF",
             "values": [{"time": "2026-12-01T10:00:00Z", "value": 2500}]},
            {"channelId": "Measurement.Bat.ChaStt", "componentId": "IGULD:SELF",
             "values": [{"time": "2026-12-01T10:00:00Z", "value": 63}]},
            {"channelId": "Measurement.Bat.ChaSttArr[]", "componentId": "IGULD:SELF",
             "values": [{"time": "2026-12-01T10:00:00Z", "values": [63, 64]}]}
        ]);
        let u = updates(&values(&live), jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-1200.0)));
        assert_eq!(u[1].value, Value::Power(Power::watts(-4100.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(2500.0)));
        assert_eq!(u[3].value, Value::Soc(Soc::percent(63.0)));
        assert_eq!(urlencoding("Plant:1"), "Plant%3A1");
    }
}
