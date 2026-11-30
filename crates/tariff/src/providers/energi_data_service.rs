//! Energi Data Service (Energinet, Denmark): day-ahead prices for DK1 and DK2, free and
//! without key.

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip, intervals_from_starts};
use crate::curve::{PriceCurve, PricePoint};

pub struct EnergiDataService {
    area: String,
}

impl EnergiDataService {
    pub fn new(area: &str) -> Result<Self, Error> {
        let a = area.to_ascii_uppercase();
        if a != "DK1" && a != "DK2" {
            return Err(Error::Config(format!("Energi Data Service has no area `{area}`")));
        }
        Ok(Self { area: a })
    }

    pub fn request(&self, w: Interval) -> Request {
        let f = |t: Timestamp| t.strftime("%Y-%m-%dT%H:%M").to_string();
        Request::get("https://api.energidataservice.dk/dataset/DayAheadPrices").query(&[
            ("start", &f(w.start)),
            ("end", &f(w.end)),
            ("timezone", "UTC"),
            ("filter", &format!(r#"{{"PriceArea":["{}"]}}"#, self.area)),
            ("sort", "TimeUTC asc"),
        ])
    }
}

#[derive(Deserialize)]
struct Body {
    records: Vec<Record>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Record {
    // Quarter-hour dataset; the older hourly one used `HourUTC` / `SpotPriceEUR`.
    #[serde(alias = "HourUTC", rename = "TimeUTC")]
    time_utc: String,
    #[serde(alias = "SpotPriceEUR", rename = "DayAheadPriceEUR")]
    price_eur: Option<f64>,
}

pub fn parse(body: &[u8]) -> Result<Vec<PricePoint>, Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    let mut rows: Vec<(Timestamp, f64)> = Vec::new();
    for r in b.records {
        let Some(p) = r.price_eur else { continue };
        let t: Timestamp = format!("{}Z", r.time_utc.trim_end_matches('Z'))
            .parse()
            .map_err(Error::parse)?;
        rows.push((t, p));
    }
    rows.sort_by_key(|r| r.0);
    let starts: Vec<Timestamp> = rows.iter().map(|r| r.0).collect();
    let ivs = intervals_from_starts(&starts, core::time::Duration::from_secs(900));
    Ok(ivs
        .into_iter()
        .zip(rows)
        .map(|(iv, (_, p))| PricePoint::new(iv, Price::per_mwh(p)))
        .collect())
}

#[async_trait]
impl PriceProvider for EnergiDataService {
    fn id(&self) -> &str {
        "energi_data_service"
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
    fn parses_both_datasets() {
        let body = br#"{"total":2,"records":[
            {"TimeUTC":"2026-11-30T10:15:00","TimeDK":"2026-11-30T11:15:00","PriceArea":"DK1","DayAheadPriceDKK":700.1,"DayAheadPriceEUR":93.8},
            {"TimeUTC":"2026-11-30T10:00:00","TimeDK":"2026-11-30T11:00:00","PriceArea":"DK1","DayAheadPriceDKK":690.0,"DayAheadPriceEUR":92.5}]}"#;
        let p = parse(body).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(
            p[0].interval.start,
            "2026-11-30T10:00:00Z".parse::<Timestamp>().unwrap()
        );
        assert_eq!(p[0].interval.end, p[1].interval.start);
        let old = br#"{"records":[{"HourUTC":"2024-01-01T00:00:00","PriceArea":"DK2","SpotPriceEUR":50.0}]}"#;
        assert_eq!(parse(old).unwrap().len(), 1);
        assert!(EnergiDataService::new("SE3").is_err());
    }
}
