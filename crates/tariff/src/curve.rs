//! Price curves: piecewise-constant prices over intervals.

use core::time::Duration;

use jiff::Timestamp;
use openhems_units::{Interval, Price, Quality};
use serde::{Deserialize, Serialize};

/// Price components, all per kWh. Missing parts are unknown, not zero.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Components {
    /// Wholesale or supplier energy price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub energy: Option<Price>,
    /// Network charges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid: Option<Price>,
    /// Taxes, levies and surcharges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub levies: Option<Price>,
    /// Value-added tax amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vat: Option<Price>,
}

/// One price interval.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PricePoint {
    pub interval: Interval,
    pub price: Price,
    #[serde(default)]
    pub components: Components,
    /// Measured for published prices, Forecast for predicted ones.
    pub quality: Quality,
}

impl PricePoint {
    pub fn new(interval: Interval, price: Price) -> Self {
        Self {
            interval,
            price,
            components: Components::default(),
            quality: Quality::Final,
        }
    }

    pub fn forecast(interval: Interval, price: Price) -> Self {
        Self {
            interval,
            price,
            components: Components::default(),
            quality: Quality::Forecast,
        }
    }
}

/// A sorted, non-overlapping sequence of price intervals.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct PriceCurve {
    points: Vec<PricePoint>,
}

impl PriceCurve {
    pub fn new(mut points: Vec<PricePoint>) -> Self {
        points.sort_by_key(|p| p.interval.start);
        let mut c = Self {
            points: Vec::with_capacity(points.len()),
        };
        for p in points {
            c.insert(p);
        }
        c
    }

    pub fn points(&self) -> &[PricePoint] {
        &self.points
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// The covered span (first start to last end).
    pub fn span(&self) -> Option<Interval> {
        Some(Interval::new(
            self.points.first()?.interval.start,
            self.points.last()?.interval.end,
        ))
    }

    /// Last instant with a known (non-forecast) price.
    pub fn known_until(&self) -> Option<Timestamp> {
        self.points
            .iter()
            .rev()
            .find(|p| p.quality != Quality::Forecast)
            .map(|p| p.interval.end)
    }

    /// Inserts a point; overlapping points of equal or lower quality are replaced, points of
    /// higher quality keep their part of the time line.
    pub fn insert(&mut self, p: PricePoint) {
        if self
            .points
            .iter()
            .any(|q| q.interval.overlaps(&p.interval) && q.quality > p.quality)
        {
            // Keep the better data; fill only gaps.
            for gap in self.gaps_within(p.interval) {
                self.points.push(PricePoint { interval: gap, ..p });
            }
        } else {
            let mut kept = Vec::with_capacity(self.points.len() + 2);
            for q in self.points.drain(..) {
                if !q.interval.overlaps(&p.interval) {
                    kept.push(q);
                    continue;
                }
                if q.interval.start < p.interval.start {
                    kept.push(PricePoint {
                        interval: Interval::new(q.interval.start, p.interval.start),
                        ..q
                    });
                }
                if q.interval.end > p.interval.end {
                    kept.push(PricePoint {
                        interval: Interval::new(p.interval.end, q.interval.end),
                        ..q
                    });
                }
            }
            kept.push(p);
            self.points = kept;
        }
        self.points.sort_by_key(|p| p.interval.start);
    }

    /// Merges another curve; better quality wins where they overlap.
    pub fn merge(&mut self, other: &PriceCurve) {
        for p in &other.points {
            self.insert(*p);
        }
    }

    fn gaps_within(&self, w: Interval) -> Vec<Interval> {
        let mut gaps = Vec::new();
        let mut t = w.start;
        for q in self.points.iter().filter(|q| q.interval.overlaps(&w)) {
            if q.interval.start > t {
                gaps.push(Interval::new(t, q.interval.start.min(w.end)));
            }
            t = t.max(q.interval.end);
        }
        if t < w.end {
            gaps.push(Interval::new(t, w.end));
        }
        gaps
    }

    pub fn at(&self, t: Timestamp) -> Option<&PricePoint> {
        let i = self.points.partition_point(|p| p.interval.end <= t);
        self.points.get(i).filter(|p| p.interval.contains(t))
    }

    pub fn price_at(&self, t: Timestamp) -> Option<Price> {
        self.at(t).map(|p| p.price)
    }

    /// Time-weighted mean price over `w`; `None` if not fully covered.
    pub fn mean_over(&self, w: Interval) -> Option<Price> {
        let total = w.duration().as_secs_f64();
        if total == 0.0 {
            return self.price_at(w.start);
        }
        let mut covered = 0.0;
        let mut sum = 0.0;
        for p in self.points.iter().filter(|p| p.interval.overlaps(&w)) {
            let d = p
                .interval
                .intersection(&w)
                .map_or(0.0, |i| i.duration().as_secs_f64());
            covered += d;
            sum += p.price.raw() * d;
        }
        ((covered - total).abs() < 1e-6).then(|| Price::from_raw(sum / total))
    }

    /// Lowest quality of the points overlapping `w`.
    pub fn quality_over(&self, w: Interval) -> Option<Quality> {
        self.points
            .iter()
            .filter(|p| p.interval.overlaps(&w))
            .map(|p| p.quality)
            .min()
    }

    /// The curve on a regular grid of `step` over `w` (mean per step); steps without full
    /// coverage are left out.
    pub fn resample(&self, w: Interval, step: Duration) -> PriceCurve {
        let points = w
            .steps(step)
            .into_iter()
            .filter_map(|s| {
                let price = self.mean_over(s)?;
                let quality = self.quality_over(s)?;
                let components = self.at(s.start).map(|p| p.components).unwrap_or_default();
                Some(PricePoint {
                    interval: s,
                    price,
                    components,
                    quality,
                })
            })
            .collect();
        PriceCurve { points }
    }

    pub fn window(&self, w: Interval) -> PriceCurve {
        PriceCurve {
            points: self
                .points
                .iter()
                .filter_map(|p| {
                    p.interval
                        .intersection(&w)
                        .map(|i| PricePoint { interval: i, ..*p })
                })
                .collect(),
        }
    }

    pub fn map(&self, mut f: impl FnMut(&PricePoint) -> PricePoint) -> PriceCurve {
        PriceCurve::new(self.points.iter().map(&mut f).collect())
    }

    pub fn min(&self) -> Option<&PricePoint> {
        self.points
            .iter()
            .min_by(|a, b| a.price.raw().total_cmp(&b.price.raw()))
    }

    pub fn max(&self) -> Option<&PricePoint> {
        self.points
            .iter()
            .max_by(|a, b| a.price.raw().total_cmp(&b.price.raw()))
    }

    /// Unweighted mean over all points.
    pub fn mean(&self) -> Option<Price> {
        let w = self.span()?;
        self.mean_over(w)
    }

    /// The cheapest contiguous window of length `len` within `w` (start of the window).
    pub fn cheapest_window(&self, w: Interval, len: Duration, step: Duration) -> Option<(Interval, Price)> {
        let mut best: Option<(Interval, Price)> = None;
        let mut start = w.start;
        loop {
            let cand = Interval::starting(start, len);
            if cand.end > w.end {
                break;
            }
            if let Some(p) = self.mean_over(cand)
                && best.is_none_or(|(_, b)| p.raw() < b.raw())
            {
                best = Some((cand, p));
            }
            start = openhems_units::interval::add(start, step);
        }
        best
    }

    /// Drops points that ended before `t`.
    pub fn prune_before(&mut self, t: Timestamp) {
        self.points.retain(|p| p.interval.end > t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }
    fn iv(a: &str, b: &str) -> Interval {
        Interval::new(ts(a), ts(b))
    }

    fn hourly(prices: &[f64]) -> PriceCurve {
        let t0 = ts("2026-01-01T00:00:00Z");
        PriceCurve::new(
            prices
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let s = openhems_units::interval::add(t0, Duration::from_secs(3600 * i as u64));
                    PricePoint::new(
                        Interval::starting(s, Duration::from_secs(3600)),
                        Price::per_kwh(*p),
                    )
                })
                .collect(),
        )
    }

    #[test]
    fn lookup_and_mean() {
        let c = hourly(&[0.30, 0.10, 0.20]);
        assert_eq!(c.price_at(ts("2026-01-01T01:30:00Z")), Some(Price::per_kwh(0.10)));
        assert_eq!(c.price_at(ts("2026-01-01T03:00:00Z")), None);
        let m = c
            .mean_over(iv("2026-01-01T00:30:00Z", "2026-01-01T01:30:00Z"))
            .unwrap();
        assert!((m.as_per_kwh() - 0.20).abs() < 1e-9);
        assert!(
            c.mean_over(iv("2026-01-01T02:30:00Z", "2026-01-01T03:30:00Z"))
                .is_none()
        );
    }

    #[test]
    fn better_quality_wins() {
        let mut c = hourly(&[0.30, 0.10]);
        let f = PricePoint::forecast(
            iv("2026-01-01T01:00:00Z", "2026-01-01T03:00:00Z"),
            Price::per_kwh(0.5),
        );
        c.insert(f);
        assert_eq!(c.price_at(ts("2026-01-01T01:30:00Z")), Some(Price::per_kwh(0.10)));
        assert_eq!(c.price_at(ts("2026-01-01T02:30:00Z")), Some(Price::per_kwh(0.5)));
        assert_eq!(c.known_until(), Some(ts("2026-01-01T02:00:00Z")));
        // Published price replaces the forecast.
        c.insert(PricePoint::new(
            iv("2026-01-01T02:00:00Z", "2026-01-01T03:00:00Z"),
            Price::per_kwh(0.05),
        ));
        assert_eq!(c.price_at(ts("2026-01-01T02:30:00Z")), Some(Price::per_kwh(0.05)));
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn resample_and_cheapest() {
        let c = hourly(&[0.30, 0.10, 0.20, 0.05, 0.40]);
        let q = c.resample(c.span().unwrap(), Duration::from_secs(900));
        assert_eq!(q.len(), 20);
        let (w, p) = c
            .cheapest_window(
                c.span().unwrap(),
                Duration::from_secs(7200),
                Duration::from_secs(900),
            )
            .unwrap();
        assert_eq!(w.start, ts("2026-01-01T02:00:00Z"));
        assert!((p.as_per_kwh() - 0.125).abs() < 1e-9);
        assert_eq!(c.min().unwrap().price, Price::per_kwh(0.05));
    }
}
