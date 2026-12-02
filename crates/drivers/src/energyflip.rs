//! EnergyFlip (formerly Huisbaasje) meter readers through the EnergyFlip cloud
//! (`https://api.aurumeurope.com`).
//!
//! `POST /oauth2/v1/token` (form: `grant_type=password`, `client_id=b58efc0b`,
//! `username`, `password`, `scope=role:enduser realm:aurum`) answers `access_token`, sent
//! as bearer token. `GET /user/v3/customers/overview` answers
//! `data.customerSummary.sessionIdentifiers.customerId`;
//! `GET /user/v4/customers/<id>/measurements/actualsSummary` answers
//! `data.actualsSummary.electricity.gridUsage.value`, the present electricity use from the
//! grid in W. Whether feeding in shows as a negative value is not documented.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const API: &str = "https://api.aurumeurope.com";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnergyflipConfig {
    pub username: String,
    pub password: String,
}

pub struct Energyflip {
    cfg: EnergyflipConfig,
    token: Option<String>,
    customer: String,
}

/// Grid power from an actualsSummary answer.
pub fn grid_power(v: &Json) -> Option<f64> {
    v.pointer("/data/actualsSummary/electricity/gridUsage/value")?
        .as_f64()
}

impl Energyflip {
    pub fn new(cfg: EnergyflipConfig) -> Self {
        Self {
            cfg,
            token: None,
            customer: String::new(),
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let r = cx
            .http
            .send(
                Request::post(format!("{API}/oauth2/v1/token"))
                    .header("Accept", "application/json")
                    .form(&[
                        ("grant_type", "password"),
                        ("client_id", "b58efc0b"),
                        ("username", self.cfg.username.trim()),
                        ("password", self.cfg.password.as_str()),
                        ("scope", "role:enduser realm:aurum"),
                    ]),
            )
            .await?;
        if (400..500).contains(&r.status) {
            return Err(Error::Config("EnergyFlip: e-mail or password refused".into()));
        }
        r.check()?;
        let v: Json = r.json()?;
        let t = v["access_token"]
            .as_str()
            .ok_or_else(|| Error::Protocol("EnergyFlip: no token".into()))?
            .to_owned();
        self.token = Some(t.clone());
        Ok(t)
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        for attempt in 0..2 {
            let t = match self.token.clone() {
                Some(t) => t,
                None => self.login(cx).await?,
            };
            let r = cx
                .http
                .send(
                    Request::get(format!("{API}{path}"))
                        .bearer(&t)
                        .header("Accept", "application/json"),
                )
                .await?;
            if r.status == 401 && attempt == 0 {
                self.token = None;
                continue;
            }
            r.check()?;
            return r.json().map_err(Into::into);
        }
        Err(Error::Config("EnergyFlip: sign-in expired".into()))
    }
}

#[async_trait]
impl Driver for Energyflip {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "EnergyFlip".into(),
            model: "Meter reader (EnergyFlip cloud)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "grid".into(),
                kind: AssetKind::Grid,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let o = self.get(cx, "/user/v3/customers/overview").await?;
        self.customer = match o.pointer("/data/customerSummary/sessionIdentifiers/customerId") {
            Some(Json::String(s)) => s.clone(),
            Some(Json::Number(n)) => n.to_string(),
            _ => return Err(Error::Protocol("EnergyFlip: no customer in the answer".into())),
        };
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.customer.is_empty() {
            self.connect(cx).await?;
        }
        let path = format!("/user/v4/customers/{}/measurements/actualsSummary", self.customer);
        let v = self.get(cx, &path).await?;
        Ok(grid_power(&v)
            .map(|w| ChannelUpdate::new("grid", Channel::Power, Value::Power(Power::watts(w)), cx.now()))
            .into_iter()
            .collect())
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(20)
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
    fn reads_grid_usage() {
        let v = serde_json::json!({"data": {"actualsSummary": {"electricity": {"gridUsage": {"value": 412.0, "timestamp": "x"}}}}});
        assert_eq!(grid_power(&v), Some(412.0));
    }
}
