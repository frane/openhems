//! Day-ahead prices published by SMARD (Bundesnetzagentur), quarter-hourly, no key.
//!
//! `GET https://www.smard.de/app/chart_data/<filter>/DE-LU/index_quarterhour.json` lists the
//! file timestamps (`timestamps`, ms); `…/<filter>_DE-LU_quarterhour_<timestamp>.json` holds
//! `series` of `[start ms, €/MWh or null]`. Filters: 4169 DE-LU, 4170 AT, 4996 BE, 256 NL,
//! 261 CZ.

use core::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price};
use serde_json::Value;

use super::{Error, PriceKind, PriceProvider, clip, intervals_from_starts};
use crate::curve::{PriceCurve, PricePoint};

const BASE: &str = "https://www.smard.de/app/chart_data";

/// The SMARD filter of a bidding zone or country code.
pub fn filter(zone: &str) -> Option<&'static str> {
    Some(match zone.trim().to_ascii_uppercase().as_str() {
        "DE" | "DE-LU" | "DE_LU" => "4169",
        "AT" => "4170",
        "BE" => "4996",
        "NL" => "256",
        "CZ" => "261",
        _ => return None,
    })
}

pub struct Smard {
    filter: &'static str,
}

impl Smard {
    pub fn new(zone: &str) -> Result<Self, Error> {
        filter(zone)
            .map(|filter| Self { filter })
            .ok_or_else(|| Error::Parse(format!("SMARD has no prices for `{zone}`")))
    }

    fn index(&self) -> String {
        format!("{BASE}/{f}/DE-LU/index_quarterhour.json", f = self.filter)
    }

    fn file(&self, ts: i64) -> String {
        format!(
            "{BASE}/{f}/DE-LU/{f}_DE-LU_quarterhour_{ts}.json",
            f = self.filter
        )
    }
}

/// File timestamps (ms) of an index answer, sorted.
pub fn timestamps(body: &[u8]) -> Result<Vec<i64>, Error> {
    let v: Value = serde_json::from_slice(body).map_err(Error::parse)?;
    let mut t: Vec<i64> = v
        .get("timestamps")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Parse("no timestamps".into()))?
        .iter()
        .filter_map(Value::as_i64)
        .collect();
    t.sort_unstable();
    Ok(t)
}

pub fn parse(body: &[u8]) -> Result<Vec<PricePoint>, Error> {
    let v: Value = serde_json::from_slice(body).map_err(Error::parse)?;
    let rows: Vec<(Timestamp, f64)> = v
        .get("series")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Parse("no series".into()))?
        .iter()
        .filter_map(|p| {
            let t = Timestamp::from_millisecond(p.get(0)?.as_i64()?).ok()?;
            Some((t, p.get(1)?.as_f64()?))
        })
        .collect();
    let starts: Vec<Timestamp> = rows.iter().map(|r| r.0).collect();
    Ok(intervals_from_starts(&starts, Duration::from_secs(900))
        .into_iter()
        .zip(rows)
        .map(|(i, (_, p))| PricePoint::new(i, Price::per_mwh(p)))
        .collect())
}

#[async_trait]
impl PriceProvider for Smard {
    fn id(&self) -> &str {
        "smard"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::Spot
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let r = http.send(Request::get(self.index())).await?;
        r.check()?;
        let ts = timestamps(&r.body)?;
        // The newest file, and the one before when the window starts earlier.
        let mut points = Vec::new();
        for t in ts.iter().rev().take(2) {
            let r = http.send(Request::get(self.file(*t))).await?;
            r.check()?;
            points.extend(parse(&r.body)?);
            if *t <= w.start.as_millisecond() {
                break;
            }
        }
        points.sort_by_key(|p| p.interval.start);
        points.dedup_by_key(|p| p.interval.start);
        Ok(clip(points, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_and_series() {
        assert_eq!(
            timestamps(br#"{"timestamps":[1764543600000,1763938800000]}"#).unwrap(),
            vec![1763938800000, 1764543600000]
        );
        let p = parse(
            br#"{"meta_data":{"version":1,"created":1764590000000},
            "series":[[1764543600000,95.5],[1764544500000,90.1],[1764545400000,null]]}"#,
        )
        .unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].interval.end, p[1].interval.start);
        assert!((p[1].price.as_per_kwh() - 0.0901).abs() < 1e-9);
    }
}
