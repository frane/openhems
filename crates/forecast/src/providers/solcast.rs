//! Solcast rooftop sites: PV power with 10 % and 90 % estimates (API key).

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Power};
use serde::Deserialize;

use super::PvSource;
use crate::{Error, Forecast, ForecastPoint};

pub struct Solcast {
    pub api_key: String,
    pub sites: Vec<String>,
}

#[derive(Deserialize)]
struct Body {
    forecasts: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    pv_estimate: f64,
    pv_estimate10: Option<f64>,
    pv_estimate90: Option<f64>,
    period_end: String,
    period: String,
}

fn period(s: &str) -> Option<core::time::Duration> {
    let m: u64 = s.strip_prefix("PT")?.strip_suffix('M')?.parse().ok()?;
    Some(core::time::Duration::from_secs(m * 60))
}

pub fn parse(body: &[u8]) -> Result<Vec<ForecastPoint<Power>>, Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    b.forecasts
        .into_iter()
        .map(|i| {
            let end: Timestamp = i.period_end.parse().map_err(Error::parse)?;
            let d = period(&i.period).ok_or_else(|| Error::Parse(format!("period {}", i.period)))?;
            Ok(ForecastPoint {
                interval: Interval::new(openhems_units::interval::sub(end, d), end),
                p50: Power::kilowatts(i.pv_estimate),
                p10: i.pv_estimate10.map(Power::kilowatts),
                p90: i.pv_estimate90.map(Power::kilowatts),
            })
        })
        .collect()
}

#[async_trait]
impl PvSource for Solcast {
    fn id(&self) -> &str {
        "solcast"
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Power>, Error> {
        let mut sum: std::collections::BTreeMap<Interval, ForecastPoint<Power>> = Default::default();
        for site in &self.sites {
            let r = http
                .send(
                    Request::get(format!(
                        "https://api.solcast.com.au/rooftop_sites/{site}/forecasts"
                    ))
                    .query(&[("format", "json")])
                    .bearer(&self.api_key),
                )
                .await?;
            r.check()?;
            for p in parse(&r.body)? {
                let e = sum.entry(p.interval).or_insert(ForecastPoint {
                    interval: p.interval,
                    p50: Power::ZERO,
                    p10: Some(Power::ZERO),
                    p90: Some(Power::ZERO),
                });
                e.p50 += p.p50;
                e.p10 = e.p10.map(|x| x + p.p10.unwrap_or(p.p50));
                e.p90 = e.p90.map(|x| x + p.p90.unwrap_or(p.p50));
            }
        }
        Ok(Forecast::new("solcast", now, sum.into_values().collect()))
    }
    fn refresh(&self) -> core::time::Duration {
        // The free tier allows only a few calls per day.
        core::time::Duration::from_secs(4 * 3600)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let body = br#"{"forecasts":[{"pv_estimate":1.5,"pv_estimate10":1.0,"pv_estimate90":1.8,
            "period_end":"2026-11-30T11:00:00.0000000Z","period":"PT30M"}]}"#;
        let p = parse(body).unwrap();
        assert_eq!(
            p[0].interval.start,
            "2026-11-30T10:30:00Z".parse::<Timestamp>().unwrap()
        );
        assert_eq!(p[0].p90, Some(Power::kilowatts(1.8)));
    }
}
