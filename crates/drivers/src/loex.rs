//! Loex radiant systems with the Xsmart controller, through `https://xsmart.loex.it`.
//!
//! `GET /jwt/?id=<device>&plant=<plant>` with basic authentication answers the token;
//! `GET /<device>/input.json` (`Authorization: <token>`) answers the values as `t<number>`:
//! `t10011` outdoor and `t10003` home temperature (0.1 °C), `t10004` humidity (0.1 %).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const HOST: &str = "https://xsmart.loex.it";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoexConfig {
    pub username: String,
    pub password: String,
    pub device_id: String,
    /// Plant name as in the Xsmart app.
    pub plant: String,
}

pub fn tenth(v: &Json, n: u32) -> Option<f64> {
    v.get(format!("t{n}"))?.as_f64().map(|x| x / 10.0)
}

pub struct Loex {
    cfg: LoexConfig,
    token: String,
}

impl Loex {
    pub fn new(cfg: LoexConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
        }
    }

    async fn data(&mut self, cx: &DriverCx) -> Result<Json> {
        for _ in 0..2 {
            if self.token.is_empty() {
                let r = cx
                    .http
                    .send(
                        Request::get(format!("{HOST}/jwt/"))
                            .query(&[
                                ("id", self.cfg.device_id.trim()),
                                ("plant", self.cfg.plant.trim()),
                            ])
                            .basic(self.cfg.username.trim(), &self.cfg.password),
                    )
                    .await?;
                if r.status != 200 {
                    return Err(Error::Config("Loex refused the sign-in".into()));
                }
                self.token = String::from_utf8_lossy(&r.body).trim().to_owned();
            }
            let r = cx
                .http
                .send(
                    Request::get(format!("{HOST}/{}/input.json", self.cfg.device_id.trim()))
                        .header("Authorization", &self.token),
                )
                .await?;
            if r.status == 401 || r.status == 403 {
                self.token.clear();
                continue;
            }
            r.check()?;
            return Ok(r.json()?);
        }
        Err(Error::Config("Loex refused the session".into()))
    }
}

#[async_trait]
impl Driver for Loex {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Loex".into(),
            model: "Xsmart".into(),
            serial: Some(self.cfg.device_id.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "heating".into(),
                kind: AssetKind::Sensor,
                capabilities: vec![
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.data(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = self.data(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        for (n, role) in [(10003, TempRole::Room), (10011, TempRole::Outdoor)] {
            if let Some(t) = tenth(&v, n) {
                out.push(ChannelUpdate::new(
                    "heating",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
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
    use serde_json::json;

    #[test]
    fn values() {
        let v = json!({"t10003": 215, "t10011": -35});
        assert_eq!(tenth(&v, 10003), Some(21.5));
        assert_eq!(tenth(&v, 10011), Some(-3.5));
    }
}
