//! NuHeat floor heating thermostats through the MyNuHeat cloud.
//!
//! `POST https://www.mynuheat.com/api/authenticate/user` (form `Email`, `Password`,
//! `application=0`) answers `SessionId`. `GET /api/thermostat?serialnumber&sessionid`
//! answers `Temperature`, `SetPointTemp`, `MinTemp`, `MaxTemp` (NuHeat units: °F = (x − 33) /
//! 56 + 33), `Heating` and `Online`; a POST with `SetPointTemp` and `ScheduleMode` 3 (hold)
//! sets the target.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const API: &str = "https://www.mynuheat.com/api";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NuheatConfig {
    pub username: String,
    pub password: String,
    /// Serial number of the thermostat.
    pub serial: String,
}

fn half_up(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// NuHeat units to °C (through whole °F, as the app shows them).
pub fn to_celsius(n: f64) -> f64 {
    let f = half_up((n - 33.0) / 56.0 + 33.0);
    half_up((f - 32.0) / 1.8)
}

/// °C to NuHeat units (through whole °F).
pub fn from_celsius(c: f64) -> i64 {
    let f = half_up(c * 1.8 + 32.0);
    half_up((f - 33.0) * 56.0 + 33.0) as i64
}

pub struct Nuheat {
    cfg: NuheatConfig,
    session: String,
    limits: Option<(f64, f64)>,
}

impl Nuheat {
    pub fn new(cfg: NuheatConfig) -> Self {
        Self {
            cfg,
            session: String::new(),
            limits: None,
        }
    }

    fn headers(r: Request) -> Request {
        r.header("Accept", "application/json")
            .header("Origin", "https://mynuheat.com/api")
            .header("DNT", "1")
    }

    async fn call(&mut self, cx: &DriverCx, post: Option<&[(&str, &str)]>) -> Result<Json> {
        for attempt in 0..2 {
            if self.session.is_empty() || attempt == 1 {
                let r = cx
                    .http
                    .send(Self::headers(
                        Request::post(format!("{API}/authenticate/user")).form(&[
                            ("Email", self.cfg.username.trim()),
                            ("Password", &self.cfg.password),
                            ("application", "0"),
                        ]),
                    ))
                    .await?;
                r.check()?;
                self.session = r
                    .json::<Json>()
                    .ok()
                    .and_then(|v| v.get("SessionId")?.as_str().map(str::to_owned))
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::Config("NuHeat refused the user name or password".into()))?;
            }
            let mut u = url::Url::parse(&format!("{API}/thermostat")).expect("url");
            u.query_pairs_mut()
                .append_pair("serialnumber", self.cfg.serial.trim())
                .append_pair("sessionid", &self.session);
            let req = match post {
                Some(form) => Request::post(u.to_string()).form(form),
                None => Request::get(u.to_string()),
            };
            let r = cx.http.send(Self::headers(req)).await?;
            if r.status == 401 {
                continue;
            }
            r.check()?;
            return Ok(r.json().unwrap_or(Json::Null));
        }
        Err(Error::Config("NuHeat refused the session".into()))
    }
}

#[async_trait]
impl Driver for Nuheat {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "NuHeat".into(),
            model: "Floor heating thermostat".into(),
            serial: Some(self.cfg.serial.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "heating".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = self.call(cx, None).await?;
        let f = |k: &str| v.get(k).and_then(Json::as_f64);
        if let (Some(lo), Some(hi)) = (f("MinTemp"), f("MaxTemp")) {
            self.limits = Some((lo, hi));
        }
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(t) = f("Temperature") {
            out.push(ChannelUpdate::new(
                "heating",
                Channel::Temperature(TempRole::Room),
                Value::Temperature(Temperature::celsius(to_celsius(t))),
                now,
            ));
        }
        if let Some(h) = v.get("Heating").and_then(Json::as_bool) {
            out.push(ChannelUpdate::new(
                "heating",
                Channel::Active,
                Value::Bool(h),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::TemperatureSetpoint(TempRole::Room) {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let t = v
            .as_temperature()
            .map(|t| t.c())
            .or_else(|| v.as_f64())
            .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
        let mut n = from_celsius(t) as f64;
        if let Some((lo, hi)) = self.limits {
            n = n.clamp(lo, hi);
        }
        let n = (n as i64).to_string();
        self.call(cx, Some(&[("SetPointTemp", &n), ("ScheduleMode", "3")]))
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
    fn units() {
        // 21 °C = 70 °F = (70 - 33) * 56 + 33 = 2105.
        assert_eq!(from_celsius(21.0), 2105);
        assert_eq!(to_celsius(2105.0), 21.0);
    }
}
