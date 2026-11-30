//! smartENERGY (Austria): the supplier's published spot-based prices, free and without key.

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip, intervals_from_starts};
use crate::curve::{PriceCurve, PricePoint};

pub struct SmartEnergy;

#[derive(Deserialize)]
struct Body {
    #[serde(default)]
    unit: String,
    data: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    date: String,
    value: f64,
}

pub fn parse(body: &[u8]) -> Result<Vec<PricePoint>, Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    if !b.unit.is_empty() && !b.unit.eq_ignore_ascii_case("ct/kWh") {
        return Err(Error::Parse(format!("unit {}", b.unit)));
    }
    let starts: Vec<Timestamp> = b
        .data
        .iter()
        .map(|i| i.date.parse::<Timestamp>())
        .collect::<Result<_, _>>()
        .map_err(Error::parse)?;
    let ivs = intervals_from_starts(&starts, core::time::Duration::from_secs(900));
    Ok(ivs
        .into_iter()
        .zip(b.data)
        .map(|(iv, i)| PricePoint::new(iv, Price::per_kwh(i.value / 100.0)))
        .collect())
}

#[async_trait]
impl PriceProvider for SmartEnergy {
    fn id(&self) -> &str {
        "smartenergy"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::Spot
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let r = http
            .send(Request::get("https://apis.smartenergy.at/market/v1/price"))
            .await?;
        r.check()?;
        Ok(clip(parse(&r.body)?, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let body = br#"{"tariff":"SMART","unit":"ct/kWh","interval":15,"data":[
            {"date":"2026-11-30T11:00:00+01:00","value":11.6},{"date":"2026-11-30T11:15:00+01:00","value":10.9}]}"#;
        let p = parse(body).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(
            p[0].interval.start,
            "2026-11-30T10:00:00Z".parse::<Timestamp>().unwrap()
        );
        assert!((p[0].price.as_cents_per_kwh() - 11.6).abs() < 1e-9);
    }
}
