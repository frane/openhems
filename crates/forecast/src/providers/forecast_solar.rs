//! Forecast.Solar: PV power per array (free tier without key, more with key).

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_model::PvArray;
use openhems_units::{Interval, Power};
use serde::Deserialize;

use super::{PvSource, intervals_from_starts};
use crate::{Error, Forecast, ForecastPoint};

pub struct ForecastSolar {
    pub latitude: f64,
    pub longitude: f64,
    pub arrays: Vec<PvArray>,
    pub api_key: Option<String>,
    pub inverter_limit: Option<Power>,
}

impl ForecastSolar {
    pub fn request(&self, a: &PvArray) -> Request {
        // The service counts azimuth from south (−90 east, 90 west).
        let az = (a.azimuth - 180.0).round();
        let base = match &self.api_key {
            Some(k) => format!("https://api.forecast.solar/{k}/estimate"),
            None => "https://api.forecast.solar/estimate".into(),
        };
        Request::get(format!(
            "{base}/{:.4}/{:.4}/{:.0}/{:.0}/{:.3}",
            self.latitude,
            self.longitude,
            a.tilt,
            az,
            a.peak_power.kw()
        ))
        .query(&[("time", "iso8601"), ("damping", "0")])
    }
}

#[derive(Deserialize)]
struct Body {
    result: Result_,
}

#[derive(Deserialize)]
struct Result_ {
    watts: std::collections::BTreeMap<String, f64>,
}

/// Instantaneous watts at timestamps; converted to interval means between them.
pub fn parse(body: &[u8]) -> Result<Vec<(Interval, Power)>, Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    let mut pts: Vec<(Timestamp, f64)> = b
        .result
        .watts
        .iter()
        .map(|(k, v)| {
            let t = k
                .parse::<jiff::ZonedDateTime>()
                .map(|z| z.timestamp())
                .or_else(|_| k.parse::<Timestamp>());
            t.map(|t| (t, *v)).map_err(Error::parse)
        })
        .collect::<Result<_, _>>()?;
    pts.sort_by_key(|p| p.0);
    // Trapezoid between consecutive points on the same day; first/last points are the
    // zero crossings at sunrise and sunset.
    let starts: Vec<Timestamp> = pts.iter().map(|p| p.0).collect();
    let ivs = intervals_from_starts(&starts, core::time::Duration::from_secs(3600));
    Ok(pts
        .windows(2)
        .zip(ivs)
        .filter(|(w, iv)| iv.end == w[1].0)
        .map(|(w, iv)| (iv, Power::watts((w[0].1 + w[1].1) / 2.0)))
        .collect())
}

#[async_trait]
impl PvSource for ForecastSolar {
    fn id(&self) -> &str {
        "forecast_solar"
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Power>, Error> {
        let mut sum: std::collections::BTreeMap<Interval, Power> = Default::default();
        for a in &self.arrays {
            let r = http.send(self.request(a)).await?;
            r.check()?;
            for (iv, p) in parse(&r.body)? {
                *sum.entry(iv).or_default() += p;
            }
        }
        let cap = self.inverter_limit;
        let pts = sum
            .into_iter()
            .map(|(iv, p)| ForecastPoint::new(iv, cap.map_or(p, |c| p.min(c))))
            .collect();
        Ok(Forecast::new("forecast_solar", now, pts).with_band(0.6, 1.25))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_builds_url() {
        let body = br#"{"result":{"watts":{"2026-11-30T08:00:00+01:00":0,"2026-11-30T09:00:00+01:00":400,
            "2026-11-30T10:00:00+01:00":1000},"watt_hours":{}},"message":{"code":0}}"#;
        let p = parse(body).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[1].1, Power::watts(700.0));
        assert_eq!(p[0].0.start, "2026-11-30T07:00:00Z".parse::<Timestamp>().unwrap());
        let f = ForecastSolar {
            latitude: 52.5,
            longitude: 13.4,
            arrays: vec![],
            api_key: None,
            inverter_limit: None,
        };
        let a = PvArray {
            name: "e".into(),
            peak_power: Power::kilowatts(5.0),
            tilt: 30.0,
            azimuth: 90.0,
            losses: 0.1,
        };
        assert!(
            f.request(&a)
                .url
                .contains("/estimate/52.5000/13.4000/30/-90/5.000?")
        );
    }
}
