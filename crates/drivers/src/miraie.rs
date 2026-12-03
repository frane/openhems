//! Panasonic MirAIe air conditioners (India) through the MirAIe cloud.
//!
//! `POST https://auth.miraie.in/simplifi/v1/userManagement/login` with `{clientId,
//! email | mobile, password, scope: "an_<random>"}` answers `accessToken`. Requests to
//! `https://app.miraie.in/simplifi/v1` carry it as bearer: `GET homeManagement/homes`
//! (`spaces[].devices[]` with `deviceId`, `category` "AC"), `GET deviceManagement/devices/
//! <id>/mobile/status` (`acdc` on/off, `actmp` set point, `rmtmp` room temperature, as
//! text), `POST deviceManagement/control` with `{deviceId, control_params: {cnt: "an",
//! sid: "0", …}}`.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const LOGIN: &str = "https://auth.miraie.in/simplifi/v1/userManagement/login";
const API: &str = "https://app.miraie.in/simplifi/v1";
const CLIENT_ID: &str = "PBcMcfG19njNCL8AOgvRzIC8AjQa";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MiraieConfig {
    /// E-mail address or mobile number.
    pub username: String,
    pub password: String,
    /// Device ID; the first air conditioner of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

fn num(v: &Json, k: &str) -> Option<f64> {
    let x = v.get(k)?;
    x.as_f64().or_else(|| x.as_str()?.trim().parse().ok())
}

pub struct Miraie {
    cfg: MiraieConfig,
    token: String,
    device: Option<String>,
}

impl Miraie {
    pub fn new(cfg: MiraieConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
            device: None,
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        let user = self.cfg.username.trim();
        let mut body = json!({"clientId": CLIENT_ID, "password": self.cfg.password,
            "scope": format!("an_{:032x}", rand::random::<u128>())});
        body[if user.contains('@') { "email" } else { "mobile" }] = json!(user);
        let r = cx.http.send(Request::post(LOGIN).json(&body)).await?;
        let v: Json = r.json().unwrap_or(Json::Null);
        self.token = v
            .get("accessToken")
            .and_then(Json::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::Config("MirAIe refused the sign-in".into()))?
            .to_owned();
        Ok(())
    }

    async fn call(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<Json> {
        for attempt in 0..2 {
            if self.token.is_empty() || attempt == 1 {
                self.login(cx).await?;
            }
            let r = cx.http.send(make().bearer(&self.token)).await?;
            if r.status == 401 {
                continue;
            }
            r.check()?;
            return Ok(r.json().unwrap_or(Json::Null));
        }
        Err(Error::Config("MirAIe refused the session".into()))
    }

    async fn device(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(d) = &self.device {
            return Ok(d.clone());
        }
        let v = self
            .call(cx, || Request::get(format!("{API}/homeManagement/homes")))
            .await?;
        let want = self.cfg.device_id.clone().unwrap_or_default();
        let d = v
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|h| {
                h.get("spaces")
                    .and_then(Json::as_array)
                    .cloned()
                    .unwrap_or_default()
            })
            .flat_map(|s| {
                s.get("devices")
                    .and_then(Json::as_array)
                    .cloned()
                    .unwrap_or_default()
            })
            .filter(|d| {
                d.get("category")
                    .and_then(Json::as_str)
                    .is_some_and(|c| c.eq_ignore_ascii_case("AC") || c.eq_ignore_ascii_case("ODMIRB-AC"))
            })
            .filter_map(|d| d.get("deviceId").and_then(Json::as_str).map(str::to_owned))
            .find(|d| want.trim().is_empty() || d == want.trim())
            .ok_or_else(|| Error::Config("no air conditioner in the MirAIe account".into()))?;
        self.device = Some(d.clone());
        Ok(d)
    }
}

#[async_trait]
impl Driver for Miraie {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Panasonic".into(),
            model: "Air conditioner (MirAIe)".into(),
            serial: self.device.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "aircon".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.device(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self.device(cx).await?;
        let id: String = url::form_urlencoded::byte_serialize(d.as_bytes()).collect();
        let v = self
            .call(cx, || {
                Request::get(format!("{API}/deviceManagement/devices/{id}/mobile/status"))
            })
            .await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(p) = v.get("acdc").and_then(Json::as_str) {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::SwitchState,
                Value::Bool(p == "on"),
                now,
            ));
        }
        if let Some(t) = num(&v, "rmtmp") {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::Temperature(TempRole::Room),
                Value::Temperature(Temperature::celsius(t)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (k, val) = match c {
            Control::Switch => (
                "acdc",
                json!(if v.as_bool().unwrap_or(false) { "on" } else { "off" }),
            ),
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                ("actmp", json!(format!("{:.1}", (t * 2.0).round() / 2.0)))
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        let d = self.device(cx).await?;
        let mut params = json!({"cnt": "an", "sid": "0"});
        params[k] = val;
        let body = json!({"deviceId": d, "control_params": params});
        self.call(cx, || {
            Request::post(format!("{API}/deviceManagement/control")).json(&body)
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
    fn status_values() {
        let v = json!({"acdc": "on", "actmp": "24.0", "rmtmp": "27.5"});
        assert_eq!(num(&v, "rmtmp"), Some(27.5));
        assert_eq!(num(&v, "actmp"), Some(24.0));
    }
}
