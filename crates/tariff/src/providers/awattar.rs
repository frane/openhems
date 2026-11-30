//! aWATTar market data (Germany, Austria), free and without key.

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

pub struct Awattar {
    base: String,
}

impl Awattar {
    pub fn new(country: &str) -> Result<Self, Error> {
        let base = match country.to_ascii_lowercase().as_str() {
            "de" => "https://api.awattar.de/v1/marketdata",
            "at" => "https://api.awattar.at/v1/marketdata",
            c => return Err(Error::Config(format!("aWATTar has no market data for `{c}`"))),
        };
        Ok(Self { base: base.into() })
    }

    pub fn request(&self, w: Interval) -> Request {
        Request::get(&self.base).query(&[
            ("start", &w.start.as_millisecond().to_string()),
            ("end", &w.end.as_millisecond().to_string()),
        ])
    }
}

#[derive(Deserialize)]
struct Body {
    data: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    start_timestamp: i64,
    end_timestamp: i64,
    marketprice: f64,
    #[serde(default)]
    unit: String,
}

pub fn parse(body: &[u8]) -> Result<Vec<PricePoint>, Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    b.data
        .into_iter()
        .map(|i| {
            if !i.unit.is_empty() && !i.unit.eq_ignore_ascii_case("Eur/MWh") {
                return Err(Error::Parse(format!("unit {}", i.unit)));
            }
            let s = Timestamp::from_millisecond(i.start_timestamp).map_err(Error::parse)?;
            let e = Timestamp::from_millisecond(i.end_timestamp).map_err(Error::parse)?;
            Ok(PricePoint::new(
                Interval::new(s, e),
                Price::per_mwh(i.marketprice),
            ))
        })
        .collect()
}

#[async_trait]
impl PriceProvider for Awattar {
    fn id(&self) -> &str {
        "awattar"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::Spot
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let r = http.send(self.request(w)).await?;
        r.check()?;
        Ok(clip(parse(&r.body)?, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let body = br#"{"object":"list","data":[
            {"start_timestamp":1767225600000,"end_timestamp":1767229200000,"marketprice":85.3,"unit":"Eur/MWh"},
            {"start_timestamp":1767229200000,"end_timestamp":1767232800000,"marketprice":-4.1,"unit":"Eur/MWh"}],
            "url":"/de/v1/marketdata"}"#;
        let p = parse(body).unwrap();
        assert_eq!(p.len(), 2);
        assert!((p[0].price.as_cents_per_kwh() - 8.53).abs() < 1e-9);
        assert!(p[1].price.raw() < 0.0);
        assert_eq!(
            p[0].interval.start,
            "2026-01-01T00:00:00Z".parse::<Timestamp>().unwrap()
        );
    }
}
