//! Bitcoin miners running Braiins OS, as a switchable load (pause / resume mining).
//!
//! `POST http://<host>/api/v1/auth/login` with `{username, password}` answers `token`, sent
//! as the bare `Authorization` header. `GET /miner/stats` answers
//! `power_stats.approximated_consumption.watt`; a stopped miner answers HTTP 500, read as
//! 0 W. `PUT /actions/pause` and `PUT /actions/resume` switch mining.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BraiinsOsConfig {
    pub host: String,
    #[serde(default = "root")]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

fn root() -> String {
    "root".into()
}

/// Consumption (W) of a `/miner/stats` answer.
pub fn consumption(v: &Json) -> Option<f64> {
    v.pointer("/power_stats/approximated_consumption/watt")?.as_f64()
}

pub struct BraiinsOs {
    cfg: BraiinsOsConfig,
    token: String,
}

impl BraiinsOs {
    pub fn new(cfg: BraiinsOsConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        let h = self.cfg.host.trim().trim_end_matches('/');
        let h = h
            .strip_prefix("http://")
            .or_else(|| h.strip_prefix("https://"))
            .unwrap_or(h);
        format!("http://{h}/api/v1{path}")
    }

    /// The response of an authenticated call (HTTP status kept for the caller).
    async fn call(&mut self, cx: &DriverCx, put: bool, path: &str) -> Result<openhems_http::Response> {
        for attempt in 0..2 {
            if self.token.is_empty() || attempt == 1 {
                let r = cx
                    .http
                    .send(
                        Request::post(self.url("/auth/login"))
                            .json(&json!({"username": self.cfg.username, "password": self.cfg.password})),
                    )
                    .await?;
                if r.status == 401 || r.status == 403 {
                    return Err(Error::Config(
                        "Braiins OS refused the user name or password".into(),
                    ));
                }
                r.check()?;
                self.token = r
                    .json::<Json>()?
                    .get("token")
                    .and_then(Json::as_str)
                    .ok_or_else(|| Error::Protocol("Braiins OS: no token".into()))?
                    .to_owned();
            }
            let u = self.url(path);
            let req = if put { Request::put(u) } else { Request::get(u) };
            let r = cx
                .http
                .send(req.header("Authorization", self.token.clone()))
                .await?;
            if r.status == 401 {
                continue;
            }
            return Ok(r);
        }
        Err(Error::Config("Braiins OS refused the session".into()))
    }
}

#[async_trait]
impl Driver for BraiinsOs {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Braiins".into(),
            model: "Miner (Braiins OS)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "miner".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(10)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.call(cx, false, "/miner/stats").await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = self.call(cx, false, "/miner/stats").await?;
        let w = if r.status == 500 {
            0.0
        } else {
            r.check()?;
            consumption(&r.json()?).unwrap_or(0.0)
        };
        let now = cx.now();
        Ok(vec![
            ChannelUpdate::new("miner", Channel::Power, Value::Power(Power::watts(w)), now),
            ChannelUpdate::new("miner", Channel::Active, Value::Bool(w > 0.0), now),
        ])
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let path = if v.as_bool().unwrap_or(false) {
            "/actions/resume"
        } else {
            "/actions/pause"
        };
        self.call(cx, true, path).await?.check()?;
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
    fn stats() {
        let v = json!({"miner_stats": {"real_hashrate": {"last_15s": {"gigahash_per_second": 95000.0}}},
            "power_stats": {"approximated_consumption": {"watt": 3250}, "efficiency": {"joule_per_terahash": 34.2}}});
        assert_eq!(consumption(&v), Some(3250.0));
    }
}
