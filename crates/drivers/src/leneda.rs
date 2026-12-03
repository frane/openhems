//! Leneda (Luxembourg's energy data platform) 15-minute metering data through its API,
//! available after a delay.
//!
//! `GET https://api.leneda.eu/api/metering-points/<point>/time-series?startDateTime&
//! endDateTime&obisCode` with headers `X-API-KEY` and `X-ENERGY-ID` answers `items[]` with
//! `startedAt` and `value`: the mean kW over 15 minutes. `1-1:1.29.0` is the measured
//! consumption, `1-1:2.29.0` the measured production fed in.

use std::collections::BTreeMap;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::portal::{self, Interval};

const API: &str = "https://api.leneda.eu/api/metering-points";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LenedaConfig {
    pub api_key: String,
    /// Energy ID of the Leneda account.
    pub energy_id: String,
    /// Metering point (LU…).
    pub meter_point: String,
}

/// Start → mean kW of a `time-series` answer.
pub fn items(v: &Json) -> BTreeMap<Timestamp, f64> {
    v.get("items")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let t = portal::parse_time(i.get("startedAt")?.as_str()?, "Z")?;
            let kw = i
                .get("value")
                .and_then(|x| x.as_f64().or_else(|| x.as_str()?.parse().ok()))?;
            Some((t, kw))
        })
        .collect()
}

pub struct Leneda {
    cfg: LenedaConfig,
    last: Option<Timestamp>,
}

impl Leneda {
    pub fn new(cfg: LenedaConfig) -> Self {
        Self { cfg, last: None }
    }

    async fn series(&self, cx: &DriverCx, obis: &str) -> Result<BTreeMap<Timestamp, f64>> {
        let now = cx.now();
        let from = Timestamp::from_second(now.as_second() - 3 * 86_400).unwrap_or(now);
        let mut u = url::Url::parse(&format!("{API}/{}/time-series", self.cfg.meter_point.trim()))
            .map_err(|e| Error::Config(e.to_string()))?;
        u.query_pairs_mut()
            .append_pair("startDateTime", &from.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
            .append_pair("endDateTime", &now.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
            .append_pair("obisCode", obis);
        let r = cx
            .http
            .send(
                Request::get(u.to_string())
                    .header("X-API-KEY", self.cfg.api_key.trim())
                    .header("X-ENERGY-ID", self.cfg.energy_id.trim()),
            )
            .await?;
        if r.status == 401 || r.status == 403 {
            return Err(Error::Config("Leneda refused the API key or energy ID".into()));
        }
        r.check()?;
        Ok(items(&r.json()?))
    }
}

#[async_trait]
impl Driver for Leneda {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Leneda".into(),
            model: "Smart meter (Leneda)".into(),
            serial: Some(self.cfg.meter_point.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(2 * 3600)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let mut net = self.series(cx, "1-1:1.29.0").await?;
        for (t, kw) in self.series(cx, "1-1:2.29.0").await.unwrap_or_default() {
            *net.entry(t).or_insert(0.0) -= kw;
        }
        let iv: Vec<Interval> = net
            .into_iter()
            .map(|(start, kw)| Interval {
                start,
                minutes: 15,
                kwh: kw * 0.25,
            })
            .collect();
        Ok(portal::power_updates("meter", &iv, &mut self.last))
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
    fn answer() {
        let v = json!({"items": [{"startedAt": "2025-03-01T00:00:00Z", "value": 1.2, "type": "Actual"},
            {"startedAt": "2025-03-01T00:15:00Z", "value": "0.8"}]});
        let m = items(&v);
        assert_eq!(m.values().copied().collect::<Vec<_>>(), vec![1.2, 0.8]);
        let iv = Interval {
            start: *m.keys().next().unwrap(),
            minutes: 15,
            kwh: 1.2 * 0.25,
        };
        let mut last = None;
        let u = portal::power_updates("meter", &[iv], &mut last);
        assert!((u[0].value.as_f64().unwrap() - 1200.0).abs() < 1e-9);
    }
}
