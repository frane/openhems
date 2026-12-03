//! WEG solar inverters through the WEG Solar Portal API.
//!
//! `https://solarportal-api.weg.net/api/v1` with the headers `x-api-key` and `x-api-secret`.
//! `GET plants` lists `items[]` (`_id` or `id`); `GET
//! measurements?plantId=<id>&variables=acActivePower&dateFrom=<UTC>&dateTo=<UTC>&groupBy=600000`
//! answers `data[] {time, value}` with the AC power in kW, newest first; no point in the
//! window means no production. Requests with the same key should be two seconds apart.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const API: &str = "https://solarportal-api.weg.net/api/v1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WegSolarConfig {
    pub api_key: String,
    pub client_secret: String,
    /// Plant ID; the first plant of the key when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

/// The newest AC power (W) of a measurement answer; 0 without points.
pub fn latest_power(v: &Json) -> f64 {
    v.get("data")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let t = p.get("time").and_then(Json::as_str)?;
            let kw = p.get("value").and_then(crate::vehicles::num)?;
            Some((t.to_owned(), kw))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, kw)| kw * 1000.0)
        .unwrap_or(0.0)
}

pub struct WegSolar {
    cfg: WegSolarConfig,
    plant: Option<String>,
}

impl WegSolar {
    pub fn new(cfg: WegSolarConfig) -> Self {
        Self { cfg, plant: None }
    }

    async fn get(&self, cx: &DriverCx, path: &str) -> Result<Json> {
        let r = cx
            .http
            .send(
                Request::get(format!("{API}/{path}"))
                    .header("x-api-key", self.cfg.api_key.trim())
                    .header("x-api-secret", self.cfg.client_secret.trim()),
            )
            .await?;
        if matches!(r.status, 401 | 403) {
            return Err(Error::Config("WEG Solar Portal refused the API key".into()));
        }
        Ok(r.json()?)
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(p) = &self.plant {
            return Ok(p.clone());
        }
        let p = match self
            .cfg
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) => p.to_owned(),
            None => {
                let v = self.get(cx, "plants").await?;
                v.get("items")
                    .and_then(Json::as_array)
                    .and_then(|a| a.first())
                    .and_then(|p| p.get("_id").or_else(|| p.get("id")))
                    .and_then(|id| match id {
                        Json::String(s) => Some(s.clone()),
                        Json::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .ok_or_else(|| Error::Config("no plant for this API key".into()))?
            }
        };
        self.plant = Some(p.clone());
        Ok(p)
    }
}

#[async_trait]
impl Driver for WegSolar {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "WEG".into(),
            model: "Solar Portal (cloud)".into(),
            serial: self.plant.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(300)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.find(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let plant = self.find(cx).await?;
        let now = cx.now();
        let fmt = "%Y-%m-%dT%H:%M:%S.000Z";
        let from = (now - jiff::SignedDuration::from_mins(30))
            .strftime(fmt)
            .to_string();
        let to = now.strftime(fmt).to_string();
        let path = format!(
            "measurements?plantId={plant}&variables=acActivePower&dateFrom={from}&dateTo={to}&groupBy=600000"
        );
        let v = self.get(cx, &path).await?;
        Ok(vec![ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-latest_power(&v).abs())),
            now,
        )])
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
    fn power() {
        let v = json!({"data": [
            {"time": "2026-12-03T10:20:00.000Z", "value": 3.2},
            {"time": "2026-12-03T10:10:00.000Z", "value": 2.9},
            {"time": "2026-12-03T10:30:00.000Z", "value": null}]});
        assert!((latest_power(&v) - 3200.0).abs() < 1e-9);
        assert_eq!(latest_power(&json!({"data": []})), 0.0);
    }
}
