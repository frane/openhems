//! Materfrance Isypower installations (micro inverters, batteries) through Isypower Cloud.
//!
//! `POST https://application.izypowercloud.fr/photo_voltaic/api/login` with `{username,
//! password}` and the header `app-platform: izy` answers `code` 200 and `data.token` (a
//! JWT), sent as `x-tts-access-token`. `GET api/powerStations/page?page=1&limit=100` lists
//! `data.records[].stationsId`; `GET api/v3/powerStations/info/<id>` answers the station
//! with `power` (production, W) and `battery_soc` (%). The station's grid and battery power
//! carry no documented direction and are not read.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const API: &str = "https://application.izypowercloud.fr/photo_voltaic";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IsypowerConfig {
    pub username: String,
    pub password: String,
    /// Station ID; the first station of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

/// A field of the station answer, at the top level or inside `data`.
pub fn station_field(v: &Json, k: &str) -> Option<f64> {
    v.get(k)
        .or_else(|| v.get("data").and_then(|d| d.get(k)))
        .and_then(crate::vehicles::num)
}

pub struct Isypower {
    cfg: IsypowerConfig,
    token: Option<String>,
    station: Option<String>,
    battery: bool,
}

impl Isypower {
    pub fn new(cfg: IsypowerConfig) -> Self {
        Self {
            cfg,
            token: None,
            station: None,
            battery: false,
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let r = cx
            .http
            .send(
                Request::post(format!("{API}/api/login"))
                    .header("app-platform", "izy")
                    .json(&json!({"username": self.cfg.username.trim(), "password": self.cfg.password})),
            )
            .await?;
        let v: Json = r.json()?;
        if v.get("code").and_then(Json::as_i64) != Some(200) {
            return Err(Error::Device("Isypower refused the sign-in".into()));
        }
        let t = v
            .pointer("/data/token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("Isypower: no token".into()))?
            .to_owned();
        self.token = Some(t.clone());
        Ok(t)
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        for attempt in 0..2 {
            let t = match self.token.clone() {
                Some(t) => t,
                None => self.login(cx).await?,
            };
            let r = cx
                .http
                .send(
                    Request::get(format!("{API}/{path}"))
                        .header("x-tts-access-token", t)
                        .header("app-platform", "izy"),
                )
                .await?;
            if r.status == 401 && attempt == 0 {
                self.token = None;
                continue;
            }
            return Ok(r.json()?);
        }
        Err(Error::Device("Isypower session refused".into()))
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(s) = &self.station {
            return Ok(s.clone());
        }
        let s = match self
            .cfg
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => s.to_owned(),
            None => self
                .get(cx, "api/powerStations/page?page=1&limit=100")
                .await?
                .pointer("/data/records/0/stationsId")
                .map(|v| v.to_string().trim_matches('"').to_owned())
                .ok_or_else(|| Error::Config("no station in the Isypower account".into()))?,
        };
        self.station = Some(s.clone());
        Ok(s)
    }
}

#[async_trait]
impl Driver for Isypower {
    fn describe(&self) -> DeviceDescription {
        let mut assets = vec![AssetDescription {
            key: "pv".into(),
            kind: AssetKind::Pv,
            capabilities: vec![Capability::Reads(Channel::Power)],
        }];
        if self.battery {
            assets.push(AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Soc)],
            });
        }
        DeviceDescription {
            vendor: "Materfrance".into(),
            model: "Isypower Cloud".into(),
            serial: self.station.clone(),
            firmware: None,
            assets,
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(180)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let s = self.find(cx).await?;
        let v = self.get(cx, &format!("api/v3/powerStations/info/{s}")).await?;
        self.battery = station_field(&v, "battery_soc").is_some();
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.find(cx).await?;
        let v = self.get(cx, &format!("api/v3/powerStations/info/{s}")).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(w) = station_field(&v, "power") {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-w.abs())),
                now,
            ));
        }
        if self.battery
            && let Some(p) = station_field(&v, "battery_soc")
        {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(p)),
                now,
            ));
        }
        Ok(out)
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
    fn fields() {
        assert_eq!(station_field(&json!({"power": 950}), "power"), Some(950.0));
        assert_eq!(
            station_field(&json!({"data": {"battery_soc": "42"}}), "battery_soc"),
            Some(42.0)
        );
    }
}
