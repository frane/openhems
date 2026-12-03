//! Riello / Beretta / Sylber boilers with the BeSMART thermostat and Wi-Fi box, through
//! `https://api.besmart-home.com/BeSMART_release/v1/api/`.
//!
//! `GET iOS/users/login_new?username=&password=` answers `message.user.id` and
//! `message.wifi_box[].id`. Boiler values: `GET Android/Boilers/<name>/user_id/<user>/
//! wifi_box_id/<box>/token/<app token>` answers `{status: true, message: {value}}` for
//! `flow_temperature`, `dhw_temperature`, `external_temperature`, `flame_status` (1 lit)
//! and `unit` (0 °C, otherwise °F). `PUT Android/Boilers/dhw_target_temp` (form `temp`,
//! `wifi_box_id`, `user_id`, `id`, `token`) sets the hot water temperature.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Method, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const BASE: &str = "https://api.besmart-home.com/BeSMART_release/v1/api";
const TOKEN: &str = "a69157a524fdcf0246a58fc5767683c700c5b7b4";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BesmartConfig {
    pub username: String,
    pub password: String,
}

pub fn message_value(v: &Json) -> Option<f64> {
    if v.get("status").and_then(Json::as_bool) != Some(true) {
        return None;
    }
    let x = v.pointer("/message/value")?;
    x.as_f64().or_else(|| x.as_str()?.trim().parse().ok())
}

pub struct Besmart {
    cfg: BesmartConfig,
    user: Option<(String, String)>,
}

impl Besmart {
    pub fn new(cfg: BesmartConfig) -> Self {
        Self { cfg, user: None }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<(String, String)> {
        if let Some(u) = &self.user {
            return Ok(u.clone());
        }
        let r = cx
            .http
            .send(Request::get(format!("{BASE}/iOS/users/login_new")).query(&[
                ("username", self.cfg.username.trim()),
                ("password", &self.cfg.password),
            ]))
            .await?;
        if r.status == 401 || r.status == 403 {
            return Err(Error::Config("BeSMART refused the sign-in".into()));
        }
        let v: Json = r.json()?;
        let s = |x: &Json| x.to_string().trim_matches('"').to_owned();
        let user = v.pointer("/message/user/id").map(s);
        let bx = v.pointer("/message/wifi_box/0/id").map(s);
        let u = user
            .zip(bx)
            .ok_or_else(|| Error::Config("BeSMART: no Wi-Fi box in the account".into()))?;
        self.user = Some(u.clone());
        Ok(u)
    }

    async fn value(&mut self, cx: &DriverCx, name: &str) -> Result<Option<f64>> {
        let (user, bx) = self.login(cx).await?;
        let r = cx
            .http
            .send(Request::get(format!(
                "{BASE}/Android/Boilers/{name}/user_id/{user}/wifi_box_id/{bx}/token/{TOKEN}"
            )))
            .await?;
        if r.status == 404 {
            return Ok(None);
        }
        if r.status == 401 {
            self.user = None;
        }
        r.check()?;
        Ok(message_value(&r.json()?))
    }
}

#[async_trait]
impl Driver for Besmart {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Riello".into(),
            model: "BeSMART boiler".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "boiler".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Flow)),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::HotWater)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.login(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let fahrenheit = self.value(cx, "unit").await?.is_some_and(|u| u != 0.0);
        let c = |x: f64| if fahrenheit { (x - 32.0) / 1.8 } else { x };
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(f) = self.value(cx, "flame_status").await? {
            out.push(ChannelUpdate::new(
                "boiler",
                Channel::Active,
                Value::Bool(f != 0.0),
                now,
            ));
        }
        for (name, role) in [
            ("flow_temperature", TempRole::Flow),
            ("dhw_temperature", TempRole::HotWater),
            ("external_temperature", TempRole::Outdoor),
        ] {
            if let Some(t) = self.value(cx, name).await? {
                out.push(ChannelUpdate::new(
                    "boiler",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(c(t))),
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
        let (user, bx) = self.login(cx).await?;
        let temp = format!("{}", t.round() as i64);
        let mut req = Request::post(format!("{BASE}/Android/Boilers/dhw_target_temp")).form(&[
            ("temp", temp.as_str()),
            ("wifi_box_id", &bx),
            ("user_id", &user),
            ("id", &user),
            ("token", TOKEN),
        ]);
        req.method = Method::Put;
        let r: Json = cx.http.send(req).await?.json()?;
        if r.get("status").and_then(Json::as_bool) == Some(false) {
            return Err(Error::Device("BeSMART refused the set point".into()));
        }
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
    fn values() {
        assert_eq!(
            message_value(&json!({"status": true, "message": {"key": "dhw_temperature", "value": "48.5"}})),
            Some(48.5)
        );
        assert_eq!(message_value(&json!({"status": false, "error_code": 3})), None);
    }
}
