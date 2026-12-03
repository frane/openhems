//! HEDNO (ΔΕΔΔΗΕ, Greece) metering data through its API with a personal token from the
//! customer portal: hourly values, available after a delay.
//!
//! `POST https://apps.deddie.gr/mdp/rest/getCurves` with headers `token` and `scope: API`
//! and `{analysisType: 2, classType: "active" | "injected" | "produced", confirmedDataFlag:
//! false, fromDate, toDate (ISO, 20:00 UTC), hourAnalysisFlag: false, supplyNumber,
//! taxNumber}` answers `curves[]` with `meterDate` (`DD/MM/YYYY HH:MM`, end of the hour,
//! local time) and `consumption` (kWh). 401: the token has expired.

use std::collections::BTreeMap;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::esb_networks::local_time;
use crate::portal::{self, Interval};

const API: &str = "https://apps.deddie.gr/mdp/rest/getCurves";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HednoConfig {
    /// Personal API token from the HEDNO customer portal.
    pub token: String,
    /// Supply number (αριθμός παροχής).
    pub supply_number: String,
    /// Tax number (ΑΦΜ) of the account holder.
    pub tax_number: String,
}

/// Hour start → kWh of a `getCurves` answer.
pub fn curves(v: &Json) -> BTreeMap<Timestamp, f64> {
    v.get("curves")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let end = local_time(r.get("meterDate")?.as_str()?)?;
            let kwh = r
                .get("consumption")
                .and_then(|c| c.as_f64().or_else(|| c.as_str()?.trim().parse().ok()))?;
            Some((end.checked_sub(jiff::SignedDuration::from_hours(1)).ok()?, kwh))
        })
        .collect()
}

pub struct Hedno {
    cfg: HednoConfig,
    last: Option<Timestamp>,
}

impl Hedno {
    pub fn new(cfg: HednoConfig) -> Self {
        Self { cfg, last: None }
    }

    async fn class(&self, cx: &DriverCx, class: &str) -> Result<BTreeMap<Timestamp, f64>> {
        let now = cx.now();
        let body = json!({
            "analysisType": 2,
            "classType": class,
            "confirmedDataFlag": false,
            "fromDate": format!("{}T20:00:00.000Z", portal::local_day(now, 4)),
            "hourAnalysisFlag": false,
            "supplyNumber": self.cfg.supply_number.trim(),
            "taxNumber": self.cfg.tax_number.trim(),
            "toDate": format!("{}T20:00:00.000Z", portal::local_day(now, 0)),
        });
        let r = cx
            .http
            .send(
                Request::post(API)
                    .json(&body)
                    .header("accept", "application/json;charset=utf-8")
                    .header("token", self.cfg.token.trim())
                    .header("scope", "API"),
            )
            .await?;
        if r.status == 401 {
            return Err(Error::Config(
                "the HEDNO token has expired; renew it in the customer portal".into(),
            ));
        }
        r.check()?;
        let v: Json = r.json()?;
        if let Some(e) = v.get("error") {
            return Err(Error::Protocol(format!("HEDNO: {e}")));
        }
        Ok(curves(&v))
    }
}

#[async_trait]
impl Driver for Hedno {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "HEDNO".into(),
            model: "Smart meter (ΔΕΔΔΗΕ)".into(),
            serial: Some(self.cfg.supply_number.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(8 * 3600)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let mut net = self.class(cx, "active").await?;
        for (t, kwh) in self.class(cx, "injected").await.unwrap_or_default() {
            *net.entry(t).or_insert(0.0) -= kwh;
        }
        let iv: Vec<Interval> = net
            .into_iter()
            .map(|(start, kwh)| Interval {
                start,
                minutes: 60,
                kwh,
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

    #[test]
    fn answer() {
        let v = json!({"curves": [{"meterDate": "01/02/2025 01:00", "consumption": "0.512"},
            {"meterDate": "01/02/2025 02:00", "consumption": 0.25}]});
        let c = curves(&v);
        assert_eq!(c.len(), 2);
        assert_eq!(c.values().copied().collect::<Vec<_>>(), vec![0.512, 0.25]);
    }
}
