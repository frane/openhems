//! Nord Pool day-ahead prices (Nordics, Baltics, and other areas Nord Pool publishes), free
//! and without key.

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

const URL: &str = "https://dataportal-api.nordpoolgroup.com/api/DayAheadPrices";

pub struct NordPool {
    area: String,
    currency: String,
}

impl NordPool {
    pub fn new(area: &str, currency: &str) -> Self {
        Self {
            area: area.to_ascii_uppercase(),
            currency: currency.to_ascii_uppercase(),
        }
    }

    /// One request per delivery day (CET).
    pub fn request(&self, day: &str) -> Request {
        Request::get(URL).query(&[
            ("date", day),
            ("market", "DayAhead"),
            ("deliveryArea", &self.area),
            ("currency", &self.currency),
        ])
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Body {
    #[serde(default)]
    multi_area_entries: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    delivery_start: String,
    delivery_end: String,
    entry_per_area: std::collections::BTreeMap<String, Option<f64>>,
}

/// Prices of `area` (per MWh in the requested currency).
pub fn parse(body: &[u8], area: &str) -> Result<Vec<PricePoint>, Error> {
    if body.is_empty() {
        // No content: the day is not published yet.
        return Ok(Vec::new());
    }
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    let mut out = Vec::new();
    for e in b.multi_area_entries {
        let Some(Some(v)) = e.entry_per_area.get(area) else {
            continue;
        };
        let s: Timestamp = e.delivery_start.parse().map_err(Error::parse)?;
        let t: Timestamp = e.delivery_end.parse().map_err(Error::parse)?;
        out.push(PricePoint::new(Interval::new(s, t), Price::per_mwh(*v)));
    }
    Ok(out)
}

#[async_trait]
impl PriceProvider for NordPool {
    fn id(&self) -> &str {
        "nordpool"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::Spot
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let cet = TimeZone::get("Europe/Oslo").map_err(Error::parse)?;
        let mut day = w.start.to_zoned_datetime(cet.clone()).date();
        let last = w.end.to_zoned_datetime(cet).date();
        let mut all = Vec::new();
        while day <= last {
            let r = http.send(self.request(&day.to_string())).await?;
            if r.status == 204 {
                break;
            }
            r.check()?;
            all.extend(parse(&r.body, &self.area)?);
            day = day.tomorrow().map_err(Error::parse)?;
        }
        Ok(clip(all, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let body = br#"{"deliveryDateCET":"2026-12-01","version":1,"market":"DayAhead","deliveryAreas":["SE3","NO1"],
            "multiAreaEntries":[
              {"deliveryStart":"2026-11-30T23:00:00Z","deliveryEnd":"2026-11-30T23:15:00Z","entryPerArea":{"SE3":41.2,"NO1":38.7}},
              {"deliveryStart":"2026-11-30T23:15:00Z","deliveryEnd":"2026-11-30T23:30:00Z","entryPerArea":{"SE3":-1.5,"NO1":38.1}}],
            "currency":"EUR"}"#;
        let p = parse(body, "SE3").unwrap();
        assert_eq!(p.len(), 2);
        assert!((p[0].price.as_cents_per_kwh() - 4.12).abs() < 1e-9);
        assert!(p[1].price.raw() < 0.0);
        assert!(parse(b"", "SE3").unwrap().is_empty());
    }
}
