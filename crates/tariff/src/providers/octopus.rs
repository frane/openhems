//! Octopus Energy (UK) unit rates, e.g. Agile (public, no key).

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

pub struct Octopus {
    product: String,
    tariff: String,
}

impl Octopus {
    pub fn new(product: &str, tariff: &str) -> Self {
        Self {
            product: product.into(),
            tariff: tariff.into(),
        }
    }

    pub fn request(&self, w: Interval) -> Request {
        Request::get(format!(
            "https://api.octopus.energy/v1/products/{}/electricity-tariffs/{}/standard-unit-rates/",
            self.product, self.tariff
        ))
        .query(&[
            ("period_from", &w.start.to_string()),
            ("period_to", &w.end.to_string()),
            ("page_size", "1500"),
        ])
    }
}

#[derive(Deserialize)]
struct Body {
    results: Vec<Rate>,
    next: Option<String>,
}

#[derive(Deserialize)]
struct Rate {
    value_inc_vat: f64,
    valid_from: String,
    valid_to: Option<String>,
}

/// Parses one page; returns the points and the URL of the next page.
pub fn parse(body: &[u8], w: Interval) -> Result<(Vec<PricePoint>, Option<String>), Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    let points = b
        .results
        .into_iter()
        .map(|r| {
            let s: Timestamp = r.valid_from.parse().map_err(Error::parse)?;
            let e: Timestamp = match r.valid_to {
                Some(t) => t.parse().map_err(Error::parse)?,
                None => w.end.max(s),
            };
            // Pence per kWh.
            Ok(PricePoint::new(
                Interval::new(s, e),
                Price::per_kwh(r.value_inc_vat / 100.0),
            ))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok((points, b.next))
}

#[async_trait]
impl PriceProvider for Octopus {
    fn id(&self) -> &str {
        "octopus"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::AllIn
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let mut req = self.request(w);
        let mut all = Vec::new();
        for _ in 0..20 {
            let r = http.send(req).await?;
            r.check()?;
            let (mut pts, next) = parse(&r.body, w)?;
            all.append(&mut pts);
            match next {
                Some(n) => req = Request::get(n),
                None => break,
            }
        }
        Ok(clip(all, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let w = Interval::new(
            "2026-01-01T00:00:00Z".parse().unwrap(),
            "2026-01-01T01:00:00Z".parse().unwrap(),
        );
        let body = br#"{"count":2,"next":null,"previous":null,"results":[
            {"value_exc_vat":20.0,"value_inc_vat":21.0,"valid_from":"2026-01-01T00:30:00Z","valid_to":"2026-01-01T01:00:00Z","payment_method":null},
            {"value_exc_vat":10.0,"value_inc_vat":10.5,"valid_from":"2026-01-01T00:00:00Z","valid_to":"2026-01-01T00:30:00Z","payment_method":null}]}"#;
        let (p, next) = parse(body, w).unwrap();
        assert!(next.is_none());
        let c = PriceCurve::new(p);
        assert_eq!(
            c.price_at("2026-01-01T00:10:00Z".parse().unwrap()),
            Some(Price::per_kwh(0.105))
        );
    }
}
