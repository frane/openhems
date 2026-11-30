//! Day-ahead prices from the Energy-Charts API (many European bidding zones, no key).

use core::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip, intervals_from_starts};
use crate::curve::{PriceCurve, PricePoint};

pub struct EnergyCharts {
    zone: String,
}

impl EnergyCharts {
    pub fn new(zone: &str) -> Self {
        Self { zone: zone.into() }
    }

    pub fn request(&self, w: Interval) -> Request {
        Request::get("https://api.energy-charts.info/price").query(&[
            ("bzn", &self.zone),
            ("start", &w.start.as_second().to_string()),
            ("end", &w.end.as_second().to_string()),
        ])
    }
}

#[derive(Deserialize)]
struct Body {
    unix_seconds: Vec<i64>,
    price: Vec<Option<f64>>,
    #[serde(default)]
    unit: String,
}

pub fn parse(body: &[u8]) -> Result<Vec<PricePoint>, Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    if b.unix_seconds.len() != b.price.len() {
        return Err(Error::Parse("arrays differ in length".into()));
    }
    let per_kwh = b.unit.to_ascii_lowercase().contains("kwh");
    let starts: Vec<Timestamp> = b
        .unix_seconds
        .iter()
        .map(|s| Timestamp::from_second(*s).map_err(Error::parse))
        .collect::<Result<_, _>>()?;
    let intervals = intervals_from_starts(&starts, Duration::from_secs(900));
    Ok(intervals
        .into_iter()
        .zip(b.price)
        .filter_map(|(i, p)| {
            let p = p?;
            Some(PricePoint::new(
                i,
                if per_kwh {
                    Price::per_kwh(p)
                } else {
                    Price::per_mwh(p)
                },
            ))
        })
        .collect())
}

#[async_trait]
impl PriceProvider for EnergyCharts {
    fn id(&self) -> &str {
        "energy_charts"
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
    fn parses_quarter_hours() {
        let body = br#"{"license_info":"CC BY 4.0","unix_seconds":[1767225600,1767226500,1767227400],
            "price":[90.0,null,70.5],"unit":"EUR / MWh","deprecated":false}"#;
        let p = parse(body).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[1].interval.duration(), Duration::from_secs(900));
        assert!((p[1].price.as_per_kwh() - 0.0705).abs() < 1e-12);
    }
}
