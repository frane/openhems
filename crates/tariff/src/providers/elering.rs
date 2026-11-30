//! Elering NPS prices (Estonia, Latvia, Lithuania, Finland), free and without key.

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip, intervals_from_starts};
use crate::curve::{PriceCurve, PricePoint};

pub struct Elering {
    country: String,
}

impl Elering {
    pub fn new(country: &str) -> Result<Self, Error> {
        let c = country.to_ascii_lowercase();
        if !["ee", "lv", "lt", "fi"].contains(&c.as_str()) {
            return Err(Error::Config(format!("Elering has no prices for `{country}`")));
        }
        Ok(Self { country: c })
    }

    pub fn request(&self, w: Interval) -> Request {
        let f = |t: Timestamp| t.strftime("%Y-%m-%dT%H:%M:%S.000Z").to_string();
        Request::get("https://dashboard.elering.ee/api/nps/price")
            .query(&[("start", &f(w.start)), ("end", &f(w.end))])
    }
}

#[derive(Deserialize)]
struct Body {
    data: std::collections::BTreeMap<String, Vec<Item>>,
}

#[derive(Deserialize)]
struct Item {
    timestamp: i64,
    price: f64,
}

pub fn parse(body: &[u8], country: &str) -> Result<Vec<PricePoint>, Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    let Some(items) = b.data.get(country) else {
        return Ok(Vec::new());
    };
    let starts: Vec<Timestamp> = items
        .iter()
        .map(|i| Timestamp::from_second(i.timestamp))
        .collect::<Result<_, _>>()
        .map_err(Error::parse)?;
    let ivs = intervals_from_starts(&starts, core::time::Duration::from_secs(900));
    Ok(ivs
        .into_iter()
        .zip(items)
        .map(|(iv, i)| PricePoint::new(iv, Price::per_mwh(i.price)))
        .collect())
}

#[async_trait]
impl PriceProvider for Elering {
    fn id(&self) -> &str {
        "elering"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::Spot
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let r = http.send(self.request(w)).await?;
        r.check()?;
        Ok(clip(parse(&r.body, &self.country)?, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let body = br#"{"success":true,"data":{"ee":[{"timestamp":1796032800,"price":101.3},{"timestamp":1796033700,"price":99.0}],
            "fi":[{"timestamp":1796032800,"price":12.0}]}}"#;
        let p = parse(body, "ee").unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(
            p[0].interval.end.as_second() - p[0].interval.start.as_second(),
            900
        );
        assert_eq!(parse(body, "lv").unwrap().len(), 0);
    }
}
