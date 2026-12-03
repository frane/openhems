//! Zinvolt home batteries through the Zinvolt cloud API.
//!
//! `POST https://app.zinvolt.com/api/public/v2/login` with `{email, password}` answers a
//! bearer `token`. `GET system/batteries` lists `batteries[]` (`id`, `name`, `serial_number`);
//! `GET system/<id>/basic/current-state` answers `currentPower` with `onlineStatus`, `soc`
//! (%), `ppv` (PV power, W) and `pso` (output of the socket, W), and `globalSettings`.
//! `POST system/<id>/configuration/global-settings` with `{max_output}` (W) or
//! `{max_charge_power}` (W) changes the limits.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Direction, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const API: &str = "https://app.zinvolt.com/api/public/v2";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ZinvoltConfig {
    pub email: String,
    pub password: String,
    /// Battery ID; the first battery of the account when empty.
    #[serde(default)]
    pub battery_id: Option<String>,
}

/// Updates of a `current-state` answer.
pub fn updates(v: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let p = v.get("currentPower").unwrap_or(&Json::Null);
    let f = |k: &str| p.get(k).and_then(Json::as_f64);
    let mut out = Vec::new();
    if let Some(s) = f("soc") {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Soc,
            Value::Soc(Soc::percent(s)),
            now,
        ));
    }
    if let Some(w) = f("ppv") {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        ));
    }
    if let Some(w) = f("pso") {
        out.push(ChannelUpdate::new(
            "output",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        ));
    }
    out
}

pub struct Zinvolt {
    cfg: ZinvoltConfig,
    token: String,
    battery: Option<String>,
}

impl Zinvolt {
    pub fn new(cfg: ZinvoltConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
            battery: None,
        }
    }

    async fn call(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<Json> {
        for attempt in 0..2 {
            if self.token.is_empty() || attempt == 1 {
                let r = cx
                    .http
                    .send(
                        Request::post(format!("{API}/login")).json(&json!({"email": self.cfg.email.trim(),
                        "password": self.cfg.password})),
                    )
                    .await?;
                if r.status == 401 || r.status == 403 || r.status == 400 {
                    return Err(Error::Config(
                        "Zinvolt refused the e-mail address or password".into(),
                    ));
                }
                r.check()?;
                self.token = r
                    .json::<Json>()?
                    .get("token")
                    .and_then(Json::as_str)
                    .ok_or_else(|| Error::Protocol("Zinvolt: no token".into()))?
                    .to_owned();
            }
            let r = cx.http.send(make().bearer(&self.token)).await?;
            if r.status == 401 || r.status == 403 {
                continue;
            }
            r.check()?;
            return Ok(r.json().unwrap_or(Json::Null));
        }
        Err(Error::Config("Zinvolt refused the session".into()))
    }

    async fn battery(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(b) = &self.battery {
            return Ok(b.clone());
        }
        let v = self
            .call(cx, || Request::get(format!("{API}/system/batteries")))
            .await?;
        let want = self.cfg.battery_id.clone().unwrap_or_default();
        let b = v
            .get("batteries")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(|b| {
                b.get("id").and_then(|i| {
                    i.as_str()
                        .map(str::to_owned)
                        .or_else(|| i.as_i64().map(|n| n.to_string()))
                })
            })
            .find(|b| want.trim().is_empty() || b == want.trim())
            .ok_or_else(|| Error::Config("no battery in the Zinvolt account".into()))?;
        self.battery = Some(b.clone());
        Ok(b)
    }
}

#[async_trait]
impl Driver for Zinvolt {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Zinvolt".into(),
            model: "Home battery".into(),
            serial: self.battery.clone(),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Soc),
                        Capability::Accepts(Control::PowerLimit(Direction::In)),
                    ],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "output".into(),
                    kind: AssetKind::Inverter,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Accepts(Control::PowerLimit(Direction::Out)),
                    ],
                },
            ],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.battery(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let b = self.battery(cx).await?;
        let v = self
            .call(cx, || {
                Request::get(format!("{API}/system/{b}/basic/current-state"))
            })
            .await?;
        Ok(updates(&v, cx.now()))
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let w = v
            .as_power()
            .map(|p| p.w())
            .or_else(|| v.as_f64())
            .ok_or_else(|| Error::Unsupported(format!("value {v}")))?
            .max(0.0)
            .round() as i64;
        let body = match c {
            Control::PowerLimit(Direction::Out) => json!({"max_output": w}),
            Control::PowerLimit(Direction::In) => json!({"max_charge_power": w}),
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        let b = self.battery(cx).await?;
        self.call(cx, || {
            Request::post(format!("{API}/system/{b}/configuration/global-settings")).json(&body)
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
    fn state() {
        let v = json!({"sn": "Z1", "name": "B", "onlineStatus": "ONLINE", "smartMode": "DYNAMIC",
            "currentPower": {"onlineStatus": "ONLINE", "soc": 63.0, "ppv": 420, "pso": 300}});
        let u = updates(&v, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u.len(), 3);
        assert_eq!(u[1].value.as_f64(), Some(-420.0));
    }
}
