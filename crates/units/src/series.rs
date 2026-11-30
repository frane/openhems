//! Values with provenance, and interval time series.

use core::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::interval::{Interval, add};
use crate::quantity::{Energy, Power};

/// How reliable a value is. Ordered from least to most trustworthy for the same instant,
/// so that a better value can replace a worse one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    /// A prediction.
    Forecast,
    /// Filled in to close a gap (interpolation, substitute values).
    Substituted,
    /// Calculated from other values rather than measured.
    Estimated,
    /// Reported but subject to correction (e.g. preliminary meter data).
    Preliminary,
    /// Measured live by a device.
    #[default]
    Measured,
    /// Settled values that will not change any more (e.g. billing data).
    Final,
}

/// A value at an instant, with its source and quality.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample<T> {
    pub value: T,
    pub at: Timestamp,
    pub quality: Quality,
    /// Where the value came from, e.g. `driver:grid-meter` or `provider:open-meteo`.
    pub source: String,
}

impl<T> Sample<T> {
    pub fn measured(value: T, at: Timestamp, source: impl Into<String>) -> Self {
        Self {
            value,
            at,
            quality: Quality::Measured,
            source: source.into(),
        }
    }

    pub fn with_quality(mut self, quality: Quality) -> Self {
        self.quality = quality;
        self
    }

    /// Age of the sample at `now`.
    pub fn age(&self, now: Timestamp) -> Duration {
        let secs = now.as_second() - self.at.as_second();
        Duration::from_secs(secs.max(0) as u64)
    }

    /// Whether the sample is younger than `max_age` at `now`.
    pub fn is_fresh(&self, now: Timestamp, max_age: Duration) -> bool {
        self.age(now) <= max_age
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Sample<U> {
        Sample {
            value: f(self.value),
            at: self.at,
            quality: self.quality,
            source: self.source,
        }
    }
}

/// One step of a series: a value valid for an interval.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point<T> {
    pub interval: Interval,
    pub value: T,
    pub quality: Quality,
}

/// A time series of non-overlapping interval values, sorted by start.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Series<T> {
    points: Vec<Point<T>>,
}

impl<T> Default for Series<T> {
    fn default() -> Self {
        Self { points: Vec::new() }
    }
}

impl<T: Clone> Series<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a series from points; sorts them and keeps the better quality on overlap.
    pub fn from_points(mut points: Vec<Point<T>>) -> Self {
        points.sort_by_key(|p| p.interval.start);
        let mut s = Self::default();
        for p in points {
            s.upsert(p);
        }
        s
    }

    /// Regular series with constant step from `start`.
    pub fn regular(
        start: Timestamp,
        step: Duration,
        values: impl IntoIterator<Item = T>,
        q: Quality,
    ) -> Self {
        let mut t = start;
        let mut points = Vec::new();
        for v in values {
            let end = add(t, step);
            points.push(Point {
                interval: Interval::new(t, end),
                value: v,
                quality: q,
            });
            t = end;
        }
        Self { points }
    }

    pub fn points(&self) -> &[Point<T>] {
        &self.points
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// Span from the first start to the last end.
    pub fn span(&self) -> Option<Interval> {
        Some(Interval::new(
            self.points.first()?.interval.start,
            self.points.last()?.interval.end,
        ))
    }

    /// Inserts a point, replacing overlapping points of the same or lower quality. A point of
    /// lower quality than an existing overlapping one is dropped.
    pub fn upsert(&mut self, p: Point<T>) {
        let overlapping: Vec<usize> = self
            .points
            .iter()
            .enumerate()
            .filter(|(_, q)| q.interval.overlaps(&p.interval))
            .map(|(i, _)| i)
            .collect();
        if overlapping.iter().any(|&i| self.points[i].quality > p.quality) {
            return;
        }
        for i in overlapping.into_iter().rev() {
            self.points.remove(i);
        }
        let pos = self
            .points
            .partition_point(|q| q.interval.start < p.interval.start);
        self.points.insert(pos, p);
    }

    /// Merges another series in (see [`Series::upsert`]).
    pub fn merge(&mut self, other: Series<T>) {
        for p in other.points {
            self.upsert(p);
        }
    }

    /// The point whose interval contains `t`.
    pub fn at(&self, t: Timestamp) -> Option<&Point<T>> {
        let i = self.points.partition_point(|p| p.interval.end <= t);
        self.points.get(i).filter(|p| p.interval.contains(t))
    }

    pub fn value_at(&self, t: Timestamp) -> Option<T> {
        self.at(t).map(|p| p.value.clone())
    }

    /// Points overlapping `window`.
    pub fn window(&self, window: &Interval) -> impl Iterator<Item = &Point<T>> {
        self.points.iter().filter(move |p| p.interval.overlaps(window))
    }

    /// The last point that ends at or before `t`.
    pub fn last_before(&self, t: Timestamp) -> Option<&Point<T>> {
        self.points.iter().rev().find(|p| p.interval.end <= t)
    }

    pub fn map<U: Clone>(&self, f: impl Fn(&T) -> U) -> Series<U> {
        Series {
            points: self
                .points
                .iter()
                .map(|p| Point {
                    interval: p.interval,
                    value: f(&p.value),
                    quality: p.quality,
                })
                .collect(),
        }
    }

    /// Lowest quality of the points overlapping `window`.
    pub fn quality_in(&self, window: &Interval) -> Option<Quality> {
        self.window(window).map(|p| p.quality).min()
    }

    /// Keeps only points that end after `t`.
    pub fn drop_before(&mut self, t: Timestamp) {
        self.points.retain(|p| p.interval.end > t);
    }
}

impl Series<Power> {
    /// Average power over each target step, weighting by overlap. Steps without any data are
    /// `None`.
    pub fn resample_mean(&self, steps: &[Interval]) -> Vec<Option<Power>> {
        steps
            .iter()
            .map(|step| {
                let mut weighted = 0.0;
                let mut covered = 0.0;
                for p in self.window(step) {
                    let w = step.coverage_by(&p.interval);
                    weighted += p.value.w() * w;
                    covered += w;
                }
                (covered > 0.0).then(|| Power::watts(weighted / covered))
            })
            .collect()
    }

    /// Energy over a window, assuming constant power within each point.
    pub fn energy_in(&self, window: &Interval) -> Energy {
        self.window(window)
            .filter_map(|p| {
                p.interval
                    .intersection(window)
                    .map(|i| p.value.over(i.duration()))
            })
            .sum()
    }
}

impl Series<Energy> {
    /// Energy per target step, splitting source points proportionally by overlap.
    pub fn resample_sum(&self, steps: &[Interval]) -> Vec<Energy> {
        steps
            .iter()
            .map(|step| {
                self.window(step)
                    .map(|p| {
                        let src = p.interval.duration().as_secs_f64();
                        let overlap = p
                            .interval
                            .intersection(step)
                            .map_or(0.0, |i| i.duration().as_secs_f64());
                        if src > 0.0 {
                            p.value * (overlap / src)
                        } else {
                            Energy::ZERO
                        }
                    })
                    .sum()
            })
            .collect()
    }

    pub fn total(&self) -> Energy {
        self.points.iter().map(|p| p.value).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn q() -> Duration {
        Duration::from_secs(900)
    }

    #[test]
    fn regular_lookup() {
        let s = Series::regular(
            ts("2026-01-01T00:00:00Z"),
            q(),
            [1.0, 2.0, 3.0],
            Quality::Forecast,
        );
        assert_eq!(s.value_at(ts("2026-01-01T00:20:00Z")), Some(2.0));
        assert_eq!(s.value_at(ts("2026-01-01T00:45:00Z")), None);
        assert_eq!(s.span().unwrap().duration(), Duration::from_secs(2700));
    }

    #[test]
    fn better_quality_wins() {
        let mut s = Series::regular(ts("2026-01-01T00:00:00Z"), q(), [1.0, 1.0], Quality::Preliminary);
        let fin = Point {
            interval: Interval::starting(ts("2026-01-01T00:00:00Z"), q()),
            value: 5.0,
            quality: Quality::Final,
        };
        s.upsert(fin);
        assert_eq!(s.value_at(ts("2026-01-01T00:05:00Z")), Some(5.0));
        // a forecast does not overwrite the final value
        s.upsert(Point {
            interval: Interval::starting(ts("2026-01-01T00:00:00Z"), q()),
            value: 9.0,
            quality: Quality::Forecast,
        });
        assert_eq!(s.value_at(ts("2026-01-01T00:05:00Z")), Some(5.0));
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn resample_power_to_hour() {
        let s = Series::regular(
            ts("2026-01-01T00:00:00Z"),
            q(),
            [
                Power::watts(1000.0),
                Power::watts(2000.0),
                Power::watts(3000.0),
                Power::watts(4000.0),
            ],
            Quality::Measured,
        );
        let hour = Interval::starting(ts("2026-01-01T00:00:00Z"), Duration::from_secs(3600));
        assert_eq!(s.resample_mean(&[hour]), vec![Some(Power::watts(2500.0))]);
        assert_eq!(s.energy_in(&hour), Energy::wh(2500.0));
    }

    #[test]
    fn resample_energy_split() {
        let hour = Series::regular(
            ts("2026-01-01T00:00:00Z"),
            Duration::from_secs(3600),
            [Energy::wh(400.0)],
            Quality::Final,
        );
        let steps = Interval::starting(ts("2026-01-01T00:00:00Z"), Duration::from_secs(3600)).steps(q());
        let r = hour.resample_sum(&steps);
        assert_eq!(r, vec![Energy::wh(100.0); 4]);
    }

    #[test]
    fn sample_freshness() {
        let s = Sample::measured(1.0, ts("2026-01-01T00:00:00Z"), "test");
        assert!(s.is_fresh(ts("2026-01-01T00:00:05Z"), Duration::from_secs(10)));
        assert!(!s.is_fresh(ts("2026-01-01T00:01:00Z"), Duration::from_secs(10)));
    }
}
