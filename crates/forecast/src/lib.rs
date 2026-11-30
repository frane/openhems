//! Forecasts: weather, PV production, base load, heat demand, prices and grid carbon
//! intensity, each with uncertainty bands and tracked accuracy.

use core::time::Duration;

use jiff::Timestamp;
use openhems_units::{Interval, Quality, Quantity};
use serde::{Deserialize, Serialize};

pub mod accuracy;
pub mod carbon;
pub mod heat;
pub mod load;
pub mod price;
pub mod providers;
pub mod pv;
pub mod sun;
pub mod weather;

/// One forecast interval with an optional uncertainty band.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(bound(deserialize = "Q: Deserialize<'de>"))]
pub struct ForecastPoint<Q> {
    pub interval: Interval,
    /// Median (expected) value.
    pub p50: Q,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p10: Option<Q>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p90: Option<Q>,
}

impl<Q: Quantity> ForecastPoint<Q> {
    pub fn new(interval: Interval, p50: Q) -> Self {
        Self {
            interval,
            p50,
            p10: None,
            p90: None,
        }
    }
}

/// A forecast: a sorted sequence of intervals.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Forecast<Q> {
    pub source: String,
    pub issued: Timestamp,
    pub quality: Quality,
    pub points: Vec<ForecastPoint<Q>>,
}

impl<Q: Quantity> Forecast<Q> {
    pub fn new(source: impl Into<String>, issued: Timestamp, mut points: Vec<ForecastPoint<Q>>) -> Self {
        points.sort_by_key(|p| p.interval.start);
        Self {
            source: source.into(),
            issued,
            quality: Quality::Forecast,
            points,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn span(&self) -> Option<Interval> {
        Some(Interval::new(
            self.points.first()?.interval.start,
            self.points.last()?.interval.end,
        ))
    }

    pub fn at(&self, t: Timestamp) -> Option<&ForecastPoint<Q>> {
        let i = self.points.partition_point(|p| p.interval.end <= t);
        self.points.get(i).filter(|p| p.interval.contains(t))
    }

    fn weighted(&self, w: Interval, pick: impl Fn(&ForecastPoint<Q>) -> Option<Q>) -> Option<Q> {
        let total = w.duration().as_secs_f64();
        if total == 0.0 {
            return self.at(w.start).and_then(&pick);
        }
        let mut covered = 0.0;
        let mut sum = 0.0;
        for p in self.points.iter().filter(|p| p.interval.overlaps(&w)) {
            let d = p
                .interval
                .intersection(&w)
                .map_or(0.0, |i| i.duration().as_secs_f64());
            sum += pick(p)?.raw() * d;
            covered += d;
        }
        (covered > 0.0 && (covered - total).abs() < 1.0).then(|| Q::from_raw(sum / covered))
    }

    /// Time-weighted mean of the median over `w` (requires full coverage).
    pub fn mean_over(&self, w: Interval) -> Option<Q> {
        self.weighted(w, |p| Some(p.p50))
    }

    /// The forecast on a regular grid over `w`. Steps without full coverage are omitted.
    pub fn resample(&self, w: Interval, step: Duration) -> Forecast<Q> {
        let points = w
            .steps(step)
            .into_iter()
            .filter_map(|s| {
                Some(ForecastPoint {
                    interval: s,
                    p50: self.mean_over(s)?,
                    p10: self.weighted(s, |p| p.p10),
                    p90: self.weighted(s, |p| p.p90),
                })
            })
            .collect();
        Forecast {
            source: self.source.clone(),
            issued: self.issued,
            quality: self.quality,
            points,
        }
    }

    /// Values on a grid; missing steps filled with `fill`.
    pub fn values(&self, w: Interval, step: Duration, fill: Q) -> Vec<Q> {
        w.steps(step)
            .into_iter()
            .map(|s| self.mean_over(s).unwrap_or(fill))
            .collect()
    }

    /// Fills `p10`/`p90` from relative error quantiles where the source gave none.
    pub fn with_band(mut self, lower: f64, upper: f64) -> Self {
        for p in &mut self.points {
            let v = p.p50.raw();
            p.p10.get_or_insert(Q::from_raw(v * lower));
            p.p90.get_or_insert(Q::from_raw(v * upper));
        }
        self
    }

    /// Combines forecasts with weights (e.g. by measured accuracy). Steps present in only
    /// some forecasts use the available ones.
    pub fn blend(
        forecasts: &[(&Forecast<Q>, f64)],
        w: Interval,
        step: Duration,
        source: &str,
    ) -> Forecast<Q> {
        let issued = forecasts.iter().map(|(f, _)| f.issued).max().unwrap_or(w.start);
        let points = w
            .steps(step)
            .into_iter()
            .filter_map(|s| {
                let mut sw = 0.0;
                let (mut a, mut lo, mut hi) = (0.0, 0.0, 0.0);
                for (f, weight) in forecasts {
                    if let Some(v) = f.mean_over(s) {
                        let lo_v = f.weighted(s, |p| p.p10).unwrap_or(v).raw();
                        let hi_v = f.weighted(s, |p| p.p90).unwrap_or(v).raw();
                        a += v.raw() * weight;
                        lo += lo_v * weight;
                        hi += hi_v * weight;
                        sw += weight;
                    }
                }
                (sw > 0.0).then(|| ForecastPoint {
                    interval: s,
                    p50: Q::from_raw(a / sw),
                    p10: Some(Q::from_raw(lo / sw)),
                    p90: Some(Q::from_raw(hi / sw)),
                })
            })
            .collect();
        Forecast {
            source: source.into(),
            issued,
            quality: Quality::Forecast,
            points,
        }
    }

    pub fn map(&self, f: impl Fn(Interval, Q) -> Q) -> Forecast<Q> {
        Forecast {
            source: self.source.clone(),
            issued: self.issued,
            quality: self.quality,
            points: self
                .points
                .iter()
                .map(|p| ForecastPoint {
                    interval: p.interval,
                    p50: f(p.interval, p.p50),
                    p10: p.p10.map(|v| f(p.interval, v)),
                    p90: p.p90.map(|v| f(p.interval, v)),
                })
                .collect(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Http(#[from] openhems_http::Error),
    #[error("unexpected response: {0}")]
    Parse(String),
    #[error("configuration: {0}")]
    Config(String),
    #[error("not enough history: {0}")]
    NoHistory(String),
}

impl Error {
    pub fn parse(e: impl core::fmt::Display) -> Self {
        Error::Parse(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_units::Power;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn resample_and_blend() {
        let h = Duration::from_secs(3600);
        let a = Forecast::new(
            "a",
            ts("2026-01-01T00:00:00Z"),
            vec![
                ForecastPoint::new(
                    Interval::starting(ts("2026-01-01T10:00:00Z"), h),
                    Power::watts(1000.0),
                ),
                ForecastPoint::new(
                    Interval::starting(ts("2026-01-01T11:00:00Z"), h),
                    Power::watts(2000.0),
                ),
            ],
        );
        let q = a.resample(a.span().unwrap(), Duration::from_secs(900));
        assert_eq!(q.points.len(), 8);
        assert_eq!(q.points[4].p50, Power::watts(2000.0));
        let half = Interval::new(ts("2026-01-01T10:30:00Z"), ts("2026-01-01T11:30:00Z"));
        assert_eq!(a.mean_over(half), Some(Power::watts(1500.0)));

        let b = a.map(|_, p| p * 2.0);
        let bl = Forecast::blend(&[(&a, 3.0), (&b, 1.0)], a.span().unwrap(), h, "blend");
        assert_eq!(bl.points[0].p50, Power::watts(1250.0));
    }
}
