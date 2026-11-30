//! Tibber: complete end-customer prices via GraphQL (personal access token).

use core::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price, Quality};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip, intervals_from_starts};
use crate::curve::{Components, PriceCurve, PricePoint};

const URL: &str = "https://api.tibber.com/v1-beta/gql";
const QUERY: &str = "{ viewer { homes { id currentSubscription { priceInfo(resolution: QUARTER_HOURLY) { \
    today { total energy tax startsAt } tomorrow { total energy tax startsAt } } } } } }";

pub struct Tibber {
    token: String,
    home: Option<String>,
}

impl Tibber {
    pub fn new(token: &str, home: Option<String>) -> Self {
        Self {
            token: token.into(),
            home,
        }
    }

    pub fn request(&self) -> Request {
        Request::post(URL)
            .bearer(&self.token)
            .json(&serde_json::json!({ "query": QUERY }))
    }
}

#[derive(Deserialize)]
struct Body {
    data: Option<Data>,
    #[serde(default)]
    errors: Vec<GqlError>,
}
#[derive(Deserialize)]
struct GqlError {
    message: String,
}
#[derive(Deserialize)]
struct Data {
    viewer: Viewer,
}
#[derive(Deserialize)]
struct Viewer {
    homes: Vec<Home>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Home {
    id: String,
    current_subscription: Option<Subscription>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Subscription {
    price_info: PriceInfo,
}
#[derive(Deserialize)]
struct PriceInfo {
    #[serde(default)]
    today: Vec<Item>,
    #[serde(default)]
    tomorrow: Vec<Item>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    total: f64,
    energy: Option<f64>,
    tax: Option<f64>,
    starts_at: String,
}

pub fn parse(body: &[u8], home: Option<&str>) -> Result<Vec<PricePoint>, Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    if let Some(e) = b.errors.first() {
        return Err(Error::Parse(e.message.clone()));
    }
    let homes = b.data.ok_or_else(|| Error::Parse("no data".into()))?.viewer.homes;
    let h = homes
        .into_iter()
        .filter(|h| h.current_subscription.is_some())
        .find(|h| home.is_none_or(|id| h.id == id))
        .ok_or_else(|| Error::Parse("no home with an active subscription".into()))?;
    let info = h.current_subscription.expect("filtered").price_info;
    let items: Vec<Item> = info.today.into_iter().chain(info.tomorrow).collect();
    let starts: Vec<Timestamp> = items
        .iter()
        .map(|i| {
            i.starts_at
                .parse::<jiff::ZonedDateTime>()
                .map(|z| z.timestamp())
                .or_else(|_| i.starts_at.parse())
        })
        .collect::<Result<_, _>>()
        .map_err(Error::parse)?;
    let intervals = intervals_from_starts(&starts, Duration::from_secs(900));
    Ok(items
        .into_iter()
        .zip(intervals)
        .map(|(i, iv)| PricePoint {
            interval: iv,
            price: Price::per_kwh(i.total),
            components: Components {
                energy: i.energy.map(Price::per_kwh),
                levies: i.tax.map(Price::per_kwh),
                ..Default::default()
            },
            quality: Quality::Final,
        })
        .collect())
}

#[async_trait]
impl PriceProvider for Tibber {
    fn id(&self) -> &str {
        "tibber"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::AllIn
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let r = http.send(self.request()).await?;
        r.check()?;
        Ok(clip(parse(&r.body, self.home.as_deref())?, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let body = br#"{"data":{"viewer":{"homes":[
            {"id":"h0","currentSubscription":null},
            {"id":"h1","currentSubscription":{"priceInfo":{
              "today":[{"total":0.3012,"energy":0.1012,"tax":0.2,"startsAt":"2026-01-01T00:00:00.000+01:00"},
                       {"total":0.2912,"energy":0.0912,"tax":0.2,"startsAt":"2026-01-01T00:15:00.000+01:00"}],
              "tomorrow":[]}}}]}}}"#;
        let p = parse(body, None).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(
            p[0].interval.start,
            "2025-12-31T23:00:00Z".parse::<Timestamp>().unwrap()
        );
        assert_eq!(p[1].interval.duration(), Duration::from_secs(900));
        assert_eq!(p[0].price, Price::per_kwh(0.3012));
        assert!(parse(br#"{"errors":[{"message":"unauthorized"}]}"#, None).is_err());
    }
}
