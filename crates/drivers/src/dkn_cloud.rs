//! Daikin units behind the DKN Cloud NA interface (Airzone ES.DKNWSERVER, North America)
//! through `https://dkncloudna.com/api/v1/`.
//!
//! `POST auth/login/dknUsa` (`{email, password}`) answers `{token, refreshToken}`;
//! requests carry `Authorization: Bearer <token>`. `GET installations/dknUsa` answers the
//! installations (a list, or an object of them) with `devices[]`: `mac`, `power` (on),
//! `work_temp` (room), `ext_temp` (outdoor), `units` (1: °F).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const BASE: &str = "https://dkncloudna.com/api/v1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DknCloudConfig {
    pub username: String,
    pub password: String,
    /// MAC of the unit; the first one of the account when empty.
    #[serde(default)]
    pub mac: Option<String>,
}

fn num(v: Option<&Json>) -> Option<f64> {
    let v = v?;
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}

/// The devices of an `installations` answer.
pub fn devices(v: &Json) -> Vec<Json> {
    let items: Vec<&Json> = match v {
        Json::Array(a) => a.iter().collect(),
        Json::Object(m) if m.contains_key("devices") => vec![v],
        Json::Object(m) => m.values().filter(|x| x.is_object()).collect(),
        _ => Vec::new(),
    };
    items
        .into_iter()
        .flat_map(|i| {
            i.get("devices")
                .and_then(Json::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

/// (on, room °C, outdoor °C) of a device.
pub fn state(d: &Json) -> (Option<bool>, Option<f64>, Option<f64>) {
    let f = num(d.get("units")) == Some(1.0);
    let c = |x: f64| if f { (x - 32.0) / 1.8 } else { x };
    let on = d
        .get("power")
        .and_then(|p| p.as_bool().or_else(|| num(Some(p)).map(|n| n != 0.0)));
    (on, num(d.get("work_temp")).map(c), num(d.get("ext_temp")).map(c))
}

pub struct DknCloud {
    cfg: DknCloudConfig,
    token: String,
}

impl DknCloud {
    pub fn new(cfg: DknCloudConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
        }
    }

    async fn installations(&mut self, cx: &DriverCx) -> Result<Json> {
        for _ in 0..2 {
            if self.token.is_empty() {
                let v: Json = cx
                    .http
                    .send(
                        Request::post(format!("{BASE}/auth/login/dknUsa"))
                            .json(&json!({"email": self.cfg.username.trim(), "password": self.cfg.password})),
                    )
                    .await?
                    .json()?;
                self.token = v
                    .get("token")
                    .and_then(Json::as_str)
                    .ok_or_else(|| Error::Config("DKN Cloud refused the sign-in".into()))?
                    .to_owned();
            }
            let r = cx
                .http
                .send(Request::get(format!("{BASE}/installations/dknUsa")).bearer(&self.token))
                .await?;
            if r.status == 401 {
                self.token.clear();
                continue;
            }
            r.check()?;
            return Ok(r.json()?);
        }
        Err(Error::Config("DKN Cloud refused the session".into()))
    }
}

#[async_trait]
impl Driver for DknCloud {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Daikin".into(),
            model: "DKN Cloud NA".into(),
            serial: self.cfg.mac.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.installations(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = self.installations(cx).await?;
        let want = self.cfg.mac.clone().unwrap_or_default().to_ascii_lowercase();
        let all = devices(&v);
        let d = all
            .iter()
            .find(|d| {
                want.is_empty()
                    || d.get("mac")
                        .and_then(Json::as_str)
                        .map(str::to_ascii_lowercase)
                        .as_deref()
                        == Some(want.trim())
            })
            .ok_or_else(|| Error::Config("no such unit in the DKN Cloud account".into()))?;
        let (on, room, out) = state(d);
        let now = cx.now();
        let mut u = Vec::new();
        if let Some(b) = on {
            u.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Active,
                Value::Bool(b),
                now,
            ));
        }
        for (t, role) in [(room, TempRole::Room), (out, TempRole::Outdoor)] {
            if let Some(t) = t {
                u.push(ChannelUpdate::new(
                    "heat_pump",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
        }
        Ok(u)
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
    fn answer() {
        let v = json!({"a": {"_id": "1", "devices": [{"mac": "AA", "power": true, "work_temp": "71.6", "ext_temp": 32, "units": 1}]}});
        let d = devices(&v);
        assert_eq!(d.len(), 1);
        let (on, room, out) = state(&d[0]);
        assert_eq!(on, Some(true));
        assert!((room.unwrap() - 22.0).abs() < 1e-9);
        assert_eq!(out, Some(0.0));
    }
}
