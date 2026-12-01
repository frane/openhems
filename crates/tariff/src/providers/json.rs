//! Prices from any JSON API (see [`crate::series`]), and the services built on it.

use async_trait::async_trait;
use openhems_http::Http;
use openhems_units::{Interval, Price};
use serde::{Deserialize, Serialize};

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};
use crate::series::{self, SeriesSpec};

/// Unit of the values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PriceUnit {
    #[default]
    PerKwh,
    PerMwh,
    CentsPerKwh,
}

pub struct JsonPrices {
    pub id: String,
    pub spec: SeriesSpec,
    pub unit: PriceUnit,
    pub kind: PriceKind,
}

impl JsonPrices {
    pub fn points(&self, rows: Vec<(Interval, f64)>) -> Vec<PricePoint> {
        rows.into_iter()
            .map(|(iv, v)| {
                let p = match self.unit {
                    PriceUnit::PerKwh => Price::per_kwh(v),
                    PriceUnit::PerMwh => Price::per_mwh(v),
                    PriceUnit::CentsPerKwh => Price::per_kwh(v / 100.0),
                };
                PricePoint::new(iv, p)
            })
            .collect()
    }

    /// Spanish PVPC (or another indicator) from REE's ESIOS API (token).
    pub fn esios(token: &str, indicator: u32, region: &str) -> Self {
        Self {
            id: "esios".into(),
            spec: SeriesSpec {
                url: format!(
                    "https://api.esios.ree.es/indicators/{indicator}?start_date={{today}}T00:00&end_date={{tomorrow}}T23:59"
                ),
                headers: [
                    ("x-api-key".to_string(), token.to_string()),
                    (
                        "Accept".to_string(),
                        "application/json; application/vnd.esios-api-v1+json".to_string(),
                    ),
                ]
                .into(),
                items: "/indicator/values".into(),
                filter: Some(format!("geo_name={region}")),
                start: "/datetime_utc".into(),
                end: None,
                value: "/value".into(),
                scale: 1.0,
                step_minutes: 60,
                time_is_end: false,
            },
            unit: PriceUnit::PerMwh,
            kind: PriceKind::AllIn,
        }
    }

    /// Swiss dynamic tariffs with the common "integrated" price format (EKZ, Groupe E).
    /// PSE (Poland) RCE: `value[]` items with the end of each quarter hour in UTC
    /// (`dtime_utc`, `YYYY-MM-DD HH:MM:SS`) and the price in PLN/MWh (`rce_pln`).
    pub fn pse_rce() -> Self {
        Self {
            id: "pse_rce".into(),
            spec: SeriesSpec {
                url: "https://api.raporty.pse.pl/api/rce-pln?$filter=business_date%20ge%20%27{yesterday}%27"
                    .into(),
                headers: Default::default(),
                items: "/value".into(),
                filter: None,
                start: "/dtime_utc".into(),
                end: None,
                value: "/rce_pln".into(),
                scale: 1.0,
                step_minutes: 15,
                time_is_end: true,
            },
            unit: PriceUnit::PerMwh,
            kind: PriceKind::Spot,
        }
    }

    pub fn swiss(id: &str, url: String) -> Self {
        Self {
            id: id.into(),
            spec: SeriesSpec {
                url,
                headers: Default::default(),
                items: "/prices".into(),
                filter: None,
                start: "/start_timestamp".into(),
                end: Some("/end_timestamp".into()),
                value: "/integrated/[unit=CHF_kWh]/value".into(),
                scale: 1.0,
                step_minutes: 15,
                time_is_end: false,
            },
            unit: PriceUnit::PerKwh,
            kind: PriceKind::AllIn,
        }
    }
}

#[async_trait]
impl PriceProvider for JsonPrices {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> PriceKind {
        self.kind
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let rows = series::fetch(&self.spec, http, w.start).await?;
        Ok(clip(self.points(rows), w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pse_rce_format() {
        let p = JsonPrices::pse_rce();
        let body = br#"{"value":[
            {"dtime":"2026-11-30 00:15:00","period":"00:00 - 00:15","rce_pln":731.39,"dtime_utc":"2026-11-29 23:15:00","business_date":"2026-11-30"},
            {"dtime":"2026-11-30 00:30:00","period":"00:15 - 00:30","rce_pln":785.43,"dtime_utc":"2026-11-29 23:30:00","business_date":"2026-11-30"}]}"#;
        let pts = p.points(series::parse(&p.spec, body).unwrap());
        assert_eq!(pts.len(), 2);
        // The first quarter hour starts at midnight local time (23:00 UTC).
        assert_eq!(pts[0].interval.start, "2026-11-29T23:00:00Z".parse().unwrap());
        assert!((pts[0].price.as_per_kwh() - 0.73139).abs() < 1e-9);
    }

    #[test]
    fn swiss_format() {
        let p = JsonPrices::swiss("ekz", "https://x".into());
        let body = br#"{"publication_timestamp":"2026-11-30T17:00:00+01:00","prices":[
            {"start_timestamp":"2026-11-30T10:00:00+01:00","end_timestamp":"2026-11-30T10:15:00+01:00",
             "integrated":[{"unit":"CHF_m","value":0.0},{"unit":"CHF_kWh","value":0.2731}]}]}"#;
        let pts = p.points(series::parse(&p.spec, body).unwrap());
        assert_eq!(pts.len(), 1);
        assert!((pts[0].price.as_cents_per_kwh() - 27.31).abs() < 1e-9);
        assert_eq!(
            pts[0].interval.end.as_second() - pts[0].interval.start.as_second(),
            900
        );
    }
}
