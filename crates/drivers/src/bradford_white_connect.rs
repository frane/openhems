//! Bradford White heat pump water heaters (AeroTherm) on the BWConnect app, through the
//! Ayla Networks cloud.
//!
//! `POST https://user-field.aylanetworks.com/users/sign_in.json` with `{user: {email,
//! password, application: {app_id, app_secret}}}` answers `access_token`; requests carry
//! `authorization: auth_token <token>`. `GET https://ads-field.aylanetworks.com/apiv1/
//! devices.json` lists `[{device: {dsn, model, ...}}]`, `GET .../dsns/<dsn>/properties.json`
//! answers `[{property: {name, value}}]`: `tank_temp` (°F), `hp_power` and `re_power`
//! (heat pump and resistive elements, kW), `current_heat_mode`. `POST .../dsns/<dsn>/
//! properties/water_setpoint_in/datapoints.json` with `{datapoint: {value}}` (°F) sets the
//! hot water temperature.

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::{Power, Temperature};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const USER: &str = "https://user-field.aylanetworks.com";
const ADS: &str = "https://ads-field.aylanetworks.com/apiv1";
const APP_ID: &str = "BW-Bw-id";
const APP_SECRET: &str = "BW-1rzhJw2BsALGBW2PVLTqaJIn-yE";
const UA: &str = "BWConnect/1.2.6 (iPhone; iOS 17.5.1; Scale/3.00)";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BradfordWhiteConnectConfig {
    pub username: String,
    pub password: String,
    /// Device serial (DSN); the first water heater of the account when empty.
    #[serde(default)]
    pub serial: Option<String>,
}

/// Property values by name.
pub fn properties(v: &Json) -> BTreeMap<String, Json> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let p = p.get("property")?;
            Some((p.get("name")?.as_str()?.to_owned(), p.get("value")?.clone()))
        })
        .collect()
}

fn num(p: &BTreeMap<String, Json>, k: &str) -> Option<f64> {
    let v = p.get(k)?;
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}

fn celsius(f: f64) -> f64 {
    (f - 32.0) / 1.8
}

pub struct BradfordWhiteConnect {
    cfg: BradfordWhiteConnectConfig,
    token: String,
    dsn: Option<String>,
}

impl BradfordWhiteConnect {
    pub fn new(cfg: BradfordWhiteConnectConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
            dsn: None,
        }
    }

    fn req(&self, r: Request) -> Request {
        r.header("accept", "*/*")
            .header("user-agent", UA)
            .header("authorization", format!("auth_token {}", self.token))
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        let body = json!({"user": {"email": self.cfg.username.trim(), "password": self.cfg.password,
            "application": {"app_id": APP_ID, "app_secret": APP_SECRET}}});
        let r = cx
            .http
            .send(
                Request::post(format!("{USER}/users/sign_in.json"))
                    .header("user-agent", UA)
                    .json(&body),
            )
            .await?;
        let v: Json = if r.status == 200 { r.json()? } else { Json::Null };
        self.token = v
            .get("access_token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Config("Bradford White refused the sign-in".into()))?
            .to_owned();
        Ok(())
    }

    async fn send(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<Json> {
        for attempt in 0..2 {
            if self.token.is_empty() || attempt == 1 {
                self.login(cx).await?;
            }
            let r = cx.http.send(self.req(make())).await?;
            if r.status == 401 {
                continue;
            }
            r.check()?;
            return Ok(r.json()?);
        }
        Err(Error::Config("Bradford White refused the session".into()))
    }

    async fn dsn(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(d) = &self.dsn {
            return Ok(d.clone());
        }
        let want = self.cfg.serial.clone().unwrap_or_default();
        let v = self
            .send(cx, || Request::get(format!("{ADS}/devices.json")))
            .await?;
        let d = v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d.pointer("/device/dsn")?.as_str())
            .find(|d| want.trim().is_empty() || *d == want.trim())
            .ok_or_else(|| Error::Config("no water heater in the Bradford White account".into()))?
            .to_owned();
        self.dsn = Some(d.clone());
        Ok(d)
    }
}

#[async_trait]
impl Driver for BradfordWhiteConnect {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Bradford White".into(),
            model: "AeroTherm (BWConnect)".into(),
            serial: self.dsn.clone().or_else(|| self.cfg.serial.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "water_heater".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::HotWater)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.dsn(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let dsn = self.dsn(cx).await?;
        let v = self
            .send(cx, || Request::get(format!("{ADS}/dsns/{dsn}/properties.json")))
            .await?;
        let p = properties(&v);
        let now = cx.now();
        let mut out = Vec::new();
        let hp = num(&p, "hp_power");
        let re = num(&p, "re_power");
        if hp.is_some() || re.is_some() {
            let kw = hp.unwrap_or(0.0) + re.unwrap_or(0.0);
            out.push(ChannelUpdate::new(
                "water_heater",
                Channel::Power,
                Value::Power(Power::watts(kw * 1000.0)),
                now,
            ));
        }
        if let Some(t) = num(&p, "tank_temp") {
            out.push(ChannelUpdate::new(
                "water_heater",
                Channel::Temperature(TempRole::HotWater),
                Value::Temperature(Temperature::celsius(celsius(t))),
                now,
            ));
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
        let f = (t * 1.8 + 32.0).round() as i64;
        let dsn = self.dsn(cx).await?;
        let body = json!({"datapoint": {"value": f}});
        self.send(cx, || {
            Request::post(format!(
                "{ADS}/dsns/{dsn}/properties/water_setpoint_in/datapoints.json"
            ))
            .header("x-ayla-source", "Mobile")
            .json(&body)
        })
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

    #[test]
    fn reads_properties() {
        let v = json!([{"property": {"name": "tank_temp", "value": 120}},
            {"property": {"name": "hp_power", "value": "0.45"}}]);
        let p = properties(&v);
        assert_eq!(num(&p, "hp_power"), Some(0.45));
        assert!((celsius(num(&p, "tank_temp").unwrap()) - 48.888).abs() < 0.01);
    }
}
