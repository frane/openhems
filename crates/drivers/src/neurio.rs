//! Neurio home energy monitors through the Neurio cloud API. The API key and secret come
//! from the Neurio account; the sensor ID is the hexadecimal ID of the sensor (for example
//! `0x0013A20040B65FAD`).
//!
//! `POST https://api.neur.io/v1/oauth2/token` with `grant_type=client_credentials` and HTTP
//! basic authentication (key, secret) answers `access_token`.
//! `GET https://api.neur.io/v1/samples/live/last?sensorId=<id>` with the bearer token answers
//! the last sample; `consumptionPower` is the household's consumption in W.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const API: &str = "https://api.neur.io/v1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NeurioConfig {
    pub api_key: String,
    pub api_secret: String,
    pub sensor_id: String,
}

pub struct Neurio {
    cfg: NeurioConfig,
    token: Option<String>,
}

/// Channel updates from a live sample.
pub fn updates(d: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    d.get("consumptionPower")
        .and_then(Json::as_f64)
        .map(|w| ChannelUpdate::new("house", Channel::Power, Value::Power(Power::watts(w)), now))
        .into_iter()
        .collect()
}

impl Neurio {
    pub fn new(cfg: NeurioConfig) -> Self {
        Self { cfg, token: None }
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(t) = &self.token {
            return Ok(t.clone());
        }
        let r = cx
            .http
            .send(
                Request::post(format!("{API}/oauth2/token"))
                    .basic(&self.cfg.api_key, &self.cfg.api_secret)
                    .form(&[("grant_type", "client_credentials")]),
            )
            .await?;
        if r.status == 400 || r.status == 401 {
            return Err(Error::Config("Neurio: API key or secret refused".into()));
        }
        r.check()?;
        let v: Json = r.json()?;
        let t = v
            .get("access_token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("Neurio: no token".into()))?
            .to_string();
        self.token = Some(t.clone());
        Ok(t)
    }
}

#[async_trait]
impl Driver for Neurio {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Neurio".into(),
            model: "Home energy monitor (Neurio cloud)".into(),
            serial: Some(self.cfg.sensor_id.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "house".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.token(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let t = self.token(cx).await?;
        let r = cx
            .http
            .send(
                Request::get(format!("{API}/samples/live/last"))
                    .query(&[("sensorId", self.cfg.sensor_id.trim())])
                    .bearer(&t),
            )
            .await?;
        if r.status == 401 {
            self.token = None;
        }
        r.check()?;
        Ok(updates(&r.json()?, cx.now()))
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
    fn reads_the_consumption() {
        let u = updates(
            &serde_json::json!({"consumptionPower": 1234}),
            jiff::Timestamp::UNIX_EPOCH,
        );
        assert_eq!(u[0].value, Value::Power(Power::watts(1234.0)));
    }
}
