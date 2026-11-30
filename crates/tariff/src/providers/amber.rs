//! Amber Electric (Australia): the supplier's all-in prices per site (API token).

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

pub struct Amber {
    token: String,
    site: String,
}

impl Amber {
    pub fn new(token: &str, site: &str) -> Self {
        Self {
            token: token.into(),
            site: site.into(),
        }
    }

    pub fn request(&self) -> Request {
        Request::get(format!(
            "https://api.amber.com.au/v1/sites/{}/prices/current",
            self.site
        ))
        .query(&[("next", "288"), ("previous", "0"), ("resolution", "30")])
        .bearer(&self.token)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    start_time: String,
    end_time: String,
    per_kwh: f64,
    channel_type: String,
}

/// Grid import prices (the "general" channel), in cents per kWh including GST.
pub fn parse(body: &[u8]) -> Result<Vec<PricePoint>, Error> {
    let items: Vec<Item> = serde_json::from_slice(body).map_err(Error::parse)?;
    items
        .into_iter()
        .filter(|i| i.channel_type == "general")
        .map(|i| {
            let s: Timestamp = i.start_time.parse().map_err(Error::parse)?;
            let e: Timestamp = i.end_time.parse().map_err(Error::parse)?;
            // Amber intervals start one second after the previous end.
            let s = if s.as_second() % 60 == 1 {
                Timestamp::from_second(s.as_second() - 1).map_err(Error::parse)?
            } else {
                s
            };
            Ok(PricePoint::new(
                Interval::new(s, e),
                Price::per_kwh(i.per_kwh / 100.0),
            ))
        })
        .collect()
}

#[async_trait]
impl PriceProvider for Amber {
    fn id(&self) -> &str {
        "amber"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::AllIn
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let r = http.send(self.request()).await?;
        r.check()?;
        Ok(clip(parse(&r.body)?, w))
    }
    fn refresh(&self) -> core::time::Duration {
        core::time::Duration::from_secs(300)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let body = br#"[
          {"type":"CurrentInterval","duration":30,"spotPerKwh":6.1,"perKwh":24.3,"date":"2026-11-30","nemTime":"2026-11-30T21:30:00+10:00",
           "startTime":"2026-11-30T11:00:01Z","endTime":"2026-11-30T11:30:00Z","renewables":45,"channelType":"general","spikeStatus":"none","descriptor":"low"},
          {"type":"CurrentInterval","duration":30,"perKwh":-5.2,"startTime":"2026-11-30T11:00:01Z","endTime":"2026-11-30T11:30:00Z","channelType":"feedIn"}]"#;
        let p = parse(body).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(
            p[0].interval.start,
            "2026-11-30T11:00:00Z".parse::<Timestamp>().unwrap()
        );
        assert!((p[0].price.as_cents_per_kwh() - 24.3).abs() < 1e-9);
    }
}
