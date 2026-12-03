//! Vaillant vSMART and Saunier Duval MiGo thermostats through the Netatmo cloud
//! (`https://api.netatmo.com`), with the app's client ID and secret.
//!
//! `POST /oauth2/token` (form `grant_type=password`, `client_id`, `client_secret`, `scope=
//! all_scopes`, `username`, `password`, `user_prefix` ("vaillant" or "sdbg"),
//! `app_version`) answers `access_token`, `refresh_token`, `expires_in`; `grant_type=
//! refresh_token` renews it. Requests are forms with `access_token`.
//! `POST /api/getthermostatsdata` (`device_type=NAVaillant`, `data_amount=app`,
//! `sync_device_id=all`) answers `body.devices[]`: `_id`, `dhw` (hot water set point),
//! `outdoor_temperature.te`, `modules[]` with `measured.temperature` (room),
//! `measured.setpoint_temp` and `boiler_status`. `POST /api/sethotwatertemperature`
//! (`device_id`, `dhw`) sets the hot water temperature.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const API: &str = "https://api.netatmo.com";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VaillantVsmartConfig {
    pub username: String,
    pub password: String,
    #[serde(default = "client")]
    pub client_id: String,
    pub client_secret: String,
    #[serde(default = "prefix")]
    pub user_prefix: String,
    #[serde(default = "version")]
    pub app_version: String,
}

fn client() -> String {
    "na_client_android_vaillant".into()
}
fn prefix() -> String {
    "vaillant".into()
}
fn version() -> String {
    "1.0.4.0".into()
}

/// (device ID, room °C, outdoor °C, hot water set point, burner on) of the first device.
pub fn device(v: &Json) -> Option<(String, Option<f64>, Option<f64>, Option<f64>, Option<bool>)> {
    let d = v.pointer("/body/devices/0")?;
    let id = d.get("_id")?.as_str()?.to_owned();
    let m = d.pointer("/modules/0");
    Some((
        id,
        m.and_then(|m| m.pointer("/measured/temperature"))
            .and_then(Json::as_f64),
        d.pointer("/outdoor_temperature/te").and_then(Json::as_f64),
        d.get("dhw").and_then(Json::as_f64),
        m.and_then(|m| m.get("boiler_status")).and_then(Json::as_bool),
    ))
}

pub struct VaillantVsmart {
    cfg: VaillantVsmartConfig,
    access: String,
    refresh: String,
    until: i64,
    id: Option<String>,
}

impl VaillantVsmart {
    pub fn new(cfg: VaillantVsmartConfig) -> Self {
        Self {
            cfg,
            access: String::new(),
            refresh: String::new(),
            until: 0,
            id: None,
        }
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        let now = cx.now().as_second();
        if !self.access.is_empty() && now < self.until - 60 {
            return Ok(self.access.clone());
        }
        let c = &self.cfg;
        let mut form = vec![
            ("client_id", c.client_id.trim().to_owned()),
            ("client_secret", c.client_secret.trim().to_owned()),
        ];
        if self.refresh.is_empty() {
            form.extend([
                ("grant_type", "password".to_owned()),
                ("scope", "all_scopes".to_owned()),
                ("username", c.username.trim().to_owned()),
                ("password", c.password.clone()),
                ("user_prefix", c.user_prefix.trim().to_owned()),
                ("app_version", c.app_version.trim().to_owned()),
            ]);
        } else {
            form.extend([
                ("grant_type", "refresh_token".to_owned()),
                ("refresh_token", self.refresh.clone()),
            ]);
        }
        let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let r = cx
            .http
            .send(Request::post(format!("{API}/oauth2/token")).form(&pairs))
            .await?;
        if r.status >= 400 {
            if !self.refresh.is_empty() {
                self.refresh.clear();
                return Box::pin(self.token(cx)).await;
            }
            return Err(Error::Config(
                "Netatmo refused the sign-in (client secret, password?)".into(),
            ));
        }
        let v: Json = r.json()?;
        let s = |k: &str| v.get(k).and_then(Json::as_str).unwrap_or_default().to_owned();
        self.access = s("access_token");
        if !s("refresh_token").is_empty() {
            self.refresh = s("refresh_token");
        }
        self.until = now + v.get("expires_in").and_then(Json::as_i64).unwrap_or(10800);
        Ok(self.access.clone())
    }

    async fn post(&mut self, cx: &DriverCx, path: &str, fields: &[(&str, &str)]) -> Result<Json> {
        for attempt in 0..2 {
            let t = self.token(cx).await?;
            let mut f = vec![("access_token", t.as_str())];
            f.extend_from_slice(fields);
            let r = cx
                .http
                .send(Request::post(format!("{API}/{path}")).form(&f))
                .await?;
            if (r.status == 401 || r.status == 403) && attempt == 0 {
                self.access.clear();
                continue;
            }
            r.check()?;
            let v: Json = r.json()?;
            if v.get("status").and_then(Json::as_str) != Some("ok") {
                return Err(Error::Device(format!("Netatmo: {path} failed")));
            }
            return Ok(v);
        }
        Err(Error::Config("Netatmo refused the session".into()))
    }
}

#[async_trait]
impl Driver for VaillantVsmart {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Vaillant".into(),
            model: "vSMART thermostat".into(),
            serial: self.id.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "boiler".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::HotWater)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(300)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.poll(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = self
            .post(
                cx,
                "api/getthermostatsdata",
                &[
                    ("device_type", "NAVaillant"),
                    ("data_amount", "app"),
                    ("sync_device_id", "all"),
                ],
            )
            .await?;
        let (id, room, outdoor, _dhw, on) =
            device(&v).ok_or_else(|| Error::Config("no thermostat in the account".into()))?;
        self.id = Some(id);
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(b) = on {
            out.push(ChannelUpdate::new("boiler", Channel::Active, Value::Bool(b), now));
        }
        for (t, role) in [(room, TempRole::Room), (outdoor, TempRole::Outdoor)] {
            if let Some(t) = t {
                out.push(ChannelUpdate::new(
                    "boiler",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let Control::TemperatureSetpoint(TempRole::HotWater) = c else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        let t = v
            .as_temperature()
            .map(|t| t.c())
            .or_else(|| v.as_f64())
            .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
        let id = self
            .id
            .clone()
            .ok_or_else(|| Error::Config("thermostat not read yet".into()))?;
        let dhw = format!("{}", t.round() as i64);
        self.post(
            cx,
            "api/sethotwatertemperature",
            &[("device_id", &id), ("dhw", &dhw)],
        )
        .await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn answer() {
        let v = json!({"status": "ok", "body": {"devices": [{"_id": "70:ee", "dhw": 55, "outdoor_temperature": {"te": 4.5},
            "modules": [{"measured": {"temperature": 20.5, "setpoint_temp": 21}, "boiler_status": true}]}]}});
        assert_eq!(
            device(&v),
            Some(("70:ee".into(), Some(20.5), Some(4.5), Some(55.0), Some(true)))
        );
    }
}
