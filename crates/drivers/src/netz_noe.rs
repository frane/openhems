//! Netz Niederösterreich smart meters through the Smart Meter portal (15-minute values,
//! available the next day).
//!
//! `POST https://smartmeter.netz-noe.at/orchestration/Authentication/Login` with `{user,
//! pwd}` opens a cookie session (401: wrong credentials, 999: maintenance).
//! `GET …/ConsumptionRecord/Raw?meterId&startDate&endDate` answers `[[{MeasuredValue (kWh),
//! Endtime (end of the 15 minutes, UTC without offset)}]]`.

use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::portal::{self, Interval};
use crate::vehicles::web::Session;

const BASE: &str = "https://smartmeter.netz-noe.at/orchestration";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NetzNoeConfig {
    pub username: String,
    pub password: String,
    /// Metering point (AT002…) as shown in the portal.
    pub meter_point: String,
}

/// The intervals of a `Raw` answer.
pub fn intervals(v: &Json) -> Vec<Interval> {
    let list = match v.as_array() {
        Some(a) if a.first().is_some_and(Json::is_array) => a[0].as_array().cloned().unwrap_or_default(),
        Some(a) => a.clone(),
        None => Vec::new(),
    };
    list.iter()
        .filter_map(|r| {
            let end = portal::parse_time(r.get("Endtime")?.as_str()?, "Z")?;
            Some(Interval {
                start: end.checked_sub(jiff::SignedDuration::from_mins(15)).ok()?,
                minutes: 15,
                kwh: r.get("MeasuredValue")?.as_f64()?,
            })
        })
        .collect()
}

pub struct NetzNoe {
    cfg: NetzNoeConfig,
    last: Option<Timestamp>,
}

impl NetzNoe {
    pub fn new(cfg: NetzNoeConfig) -> Self {
        Self { cfg, last: None }
    }

    async fn read(&mut self, cx: &DriverCx) -> Result<Vec<Interval>> {
        let http: Arc<dyn openhems_http::Http> = cx.http.clone();
        let mut s = Session::new(http);
        let r = s
            .send(
                Request::post(format!("{BASE}/Authentication/Login"))
                    .json(&json!({"user": self.cfg.username.trim(), "pwd": self.cfg.password}))
                    .header("Accept", "application/json, text/plain, */*")
                    .header("Origin", "https://smartmeter.netz-noe.at")
                    .header("Referer", "https://smartmeter.netz-noe.at/"),
            )
            .await?;
        match r.status {
            200 => {}
            401 => return Err(Error::Config("Netz NÖ refused the user name or password".into())),
            999 => return Err(Error::Connect("the Netz NÖ portal is under maintenance".into())),
            s => return Err(Error::Protocol(format!("Netz NÖ login: HTTP {s}"))),
        }
        let now = cx.now();
        let id: String =
            url::form_urlencoded::byte_serialize(self.cfg.meter_point.trim().as_bytes()).collect();
        let r = s
            .send(
                Request::get(format!(
                    "{BASE}/ConsumptionRecord/Raw?meterId={id}&startDate={}&endDate={}",
                    portal::local_day(now, 3),
                    portal::local_day(now, 0)
                ))
                .header("Accept", "application/json, text/plain, */*")
                .header("Referer", "https://smartmeter.netz-noe.at/"),
            )
            .await?;
        r.check()?;
        let _ = s
            .send(Request::get(format!("{BASE}/Authentication/Logout")))
            .await;
        Ok(intervals(&r.json()?))
    }
}

#[async_trait]
impl Driver for NetzNoe {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Netz Niederösterreich".into(),
            model: "Smart meter (portal)".into(),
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
        std::time::Duration::from_secs(3 * 3600)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let iv = self.read(cx).await?;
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

    #[test]
    fn raw() {
        let v = json!([[{"MeasuredValue": 0.123, "PeakDemand": 0.492, "Endtime": "2024-11-12T00:15:00"},
            {"MeasuredValue": null, "Endtime": "2024-11-12T00:30:00"}]]);
        let iv = intervals(&v);
        assert_eq!(iv.len(), 1);
        assert_eq!(
            iv[0].start,
            portal::parse_time("2024-11-12T00:00:00", "Z").unwrap()
        );
    }
}
