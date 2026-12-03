//! Denkovi smartDEN and DAEnetIP4 relay boards over their JSON API.
//!
//! `GET http://<host>/current_state.json?pw=<password>` answers `CurrentState` with arrays
//! per channel group; relays are in `Output` or `Relay` as `[{Name, Value}]` (Value "0" or
//! "1"). Adding `Relay<n>=<0|1>` (smartDEN) or `Output<n>=<0|1>` (DAEnetIP4) to the same
//! request switches relay n and answers the new state. A `LoginKey` in the answer means the
//! password was refused.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DenkoviConfig {
    pub host: String,
    #[serde(default)]
    pub password: String,
    /// Relay number (from 1).
    #[serde(default = "one")]
    pub outlet: u8,
    /// Rated power of the load on the relay (W), to report its power.
    #[serde(default)]
    pub rated_power: Option<f64>,
}

fn one() -> u8 {
    1
}

/// State of relay n (from 1) in a `CurrentState` answer.
pub fn relay(state: &Json, n: u8) -> Option<bool> {
    let i = usize::from(n.checked_sub(1)?);
    ["Output", "Relay"].iter().find_map(|k| {
        let v = state.get(*k)?.as_array()?.get(i)?.get("Value")?;
        let s = match v {
            Json::String(s) => s.trim().to_owned(),
            other => other.to_string(),
        };
        Some(s == "1")
    })
}

pub struct Denkovi {
    cfg: DenkoviConfig,
    param: &'static str,
    on: bool,
}

impl Denkovi {
    pub fn new(cfg: DenkoviConfig) -> Self {
        Self {
            cfg,
            param: "Relay",
            on: false,
        }
    }

    async fn state(&self, cx: &DriverCx, set: Option<(&str, bool)>) -> Result<Json> {
        let mut q: Vec<(String, String)> = vec![("pw".into(), self.cfg.password.clone())];
        if let Some((p, on)) = set {
            q.push((format!("{p}{}", self.cfg.outlet), u8::from(on).to_string()));
        }
        let pairs: Vec<(&str, &str)> = q.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let host = self.cfg.host.trim().trim_end_matches('/');
        let base = if host.starts_with("http") {
            host.to_owned()
        } else {
            format!("http://{host}")
        };
        let v: Json = cx
            .http
            .send(Request::get(format!("{base}/current_state.json")).query(&pairs))
            .await?
            .json()?;
        let s = v
            .get("CurrentState")
            .cloned()
            .ok_or_else(|| Error::Protocol("Denkovi: no CurrentState; is the JSON API on?".into()))?;
        if s.get("LoginKey").is_some() {
            return Err(Error::Config("Denkovi refused the password".into()));
        }
        Ok(s)
    }
}

#[async_trait]
impl Driver for Denkovi {
    fn describe(&self) -> DeviceDescription {
        let mut caps = vec![
            Capability::Reads(Channel::SwitchState),
            Capability::Accepts(Control::Switch),
        ];
        if self.cfg.rated_power.is_some() {
            caps.push(Capability::Reads(Channel::Power));
        }
        DeviceDescription {
            vendor: "Denkovi".into(),
            model: "smartDEN / DAEnetIP4 relay".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "relay".into(),
                kind: AssetKind::Load,
                capabilities: caps,
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(10)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let s = self.state(cx, None).await?;
        self.on =
            relay(&s, self.cfg.outlet).ok_or_else(|| Error::Config("no such relay on the board".into()))?;
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.state(cx, None).await?;
        let on = relay(&s, self.cfg.outlet).ok_or_else(|| Error::Protocol("relay missing".into()))?;
        self.on = on;
        let now = cx.now();
        let mut out = vec![ChannelUpdate::new(
            "relay",
            Channel::SwitchState,
            Value::Bool(on),
            now,
        )];
        if let Some(w) = self.cfg.rated_power {
            out.push(ChannelUpdate::new(
                "relay",
                Channel::Power,
                Value::Power(Power::watts(if on { w } else { 0.0 })),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let on = v.as_bool().unwrap_or(false);
        for p in [self.param, if self.param == "Relay" { "Output" } else { "Relay" }] {
            let s = self.state(cx, Some((p, on))).await?;
            if relay(&s, self.cfg.outlet) == Some(on) {
                self.param = p;
                self.on = on;
                return Ok(ApplyOutcome::Applied {
                    read_back: Some(Value::Bool(on)),
                });
            }
        }
        Err(Error::Device("the relay did not switch".into()))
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
    fn relays() {
        let s = json!({"Output": [{"Name": "R1", "Value": "1"}, {"Name": "R2", "Value": "0"}]});
        assert_eq!(relay(&s, 1), Some(true));
        assert_eq!(relay(&s, 2), Some(false));
        assert_eq!(relay(&s, 3), None);
        assert_eq!(relay(&json!({"Relay": [{"Value": 1}]}), 1), Some(true));
    }
}
