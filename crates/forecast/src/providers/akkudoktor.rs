//! Akkudoktor PV forecast (api.akkudoktor.net): hourly AC power per array from location,
//! tilt, azimuth and peak power; no key needed.

use std::collections::BTreeMap;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_model::PvArray;
use openhems_units::{Interval, Power};

use super::PvSource;
use crate::{Error, Forecast, ForecastPoint};

pub struct Akkudoktor {
    pub latitude: f64,
    pub longitude: f64,
    pub arrays: Vec<PvArray>,
    pub inverter_limit: Option<Power>,
}

impl Akkudoktor {
    pub fn request(&self, a: &PvArray) -> Request {
        // The service counts azimuth from south like most PV tools (−90 east, 90 west).
        let az = (a.azimuth - 180.0).round();
        Request::get(format!(
            "https://api.akkudoktor.net/forecast?lat={:.4}&lon={:.4}&tilt={:.0}&azimuth={az:.0}&power={:.0}&powerInverter={:.0}&inverterEfficiency={:.3}&cellCoEff=-0.4&albedo=0.2&range=0&past_days=0&timecycle=hourly&timezone=UTC",
            self.latitude,
            self.longitude,
            a.tilt,
            a.peak_power.w(),
            a.peak_power.w(),
            1.0 - a.losses.clamp(0.0, 0.9),
        ))
    }
}

/// Hourly power in W keyed by hour start (`values` holds one list per plane).
pub fn parse(body: &[u8]) -> Result<BTreeMap<Timestamp, f64>, Error> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(Error::parse)?;
    let mut out = BTreeMap::new();
    let rows = v
        .get("values")
        .and_then(|x| x.as_array())
        .ok_or_else(|| Error::Parse("no values".into()))?;
    for r in rows
        .iter()
        .flat_map(|x| x.as_array().cloned().unwrap_or_else(|| vec![x.clone()]))
    {
        let (Some(t), Some(p)) = (
            r.get("datetime").and_then(openhems_tariff::series::time),
            r.get("power").and_then(serde_json::Value::as_f64),
        ) else {
            continue;
        };
        *out.entry(t).or_insert(0.0) += p.max(0.0);
    }
    Ok(out)
}

#[async_trait]
impl PvSource for Akkudoktor {
    fn id(&self) -> &str {
        "akkudoktor"
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Power>, Error> {
        let mut sum: BTreeMap<Timestamp, f64> = BTreeMap::new();
        for a in &self.arrays {
            let r = http.send(self.request(a)).await?;
            r.check()?;
            for (t, w) in parse(&r.body)? {
                *sum.entry(t).or_insert(0.0) += w;
            }
        }
        let cap = self.inverter_limit.map_or(f64::INFINITY, |p| p.w());
        let pts = sum
            .into_iter()
            .filter_map(|(t, w)| {
                let end = Timestamp::from_second(t.as_second() + 3600).ok()?;
                (end > now).then(|| ForecastPoint::new(Interval::new(t, end), Power::watts(w.min(cap))))
            })
            .collect();
        Ok(Forecast::new("akkudoktor", now, pts))
    }
    fn refresh(&self) -> core::time::Duration {
        core::time::Duration::from_secs(2 * 3600)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sums_planes() {
        let b = br#"{"values":[[{"datetime":"2026-12-01T10:00:00.000+00:00","power":500},{"datetime":"2026-12-01T11:00:00+00:00","power":700}]]}"#;
        let p = super::parse(b).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p.values().sum::<f64>(), 1200.0);
    }
}
