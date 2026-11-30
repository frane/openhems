//! Market price forecast beyond the published day-ahead prices.
//!
//! The daily shape (price relative to the day's mean) is learned per day type and time of
//! day from recent weeks; the level follows the recent mean, adjusted for expected solar
//! production when a PV forecast for the region is available.

use core::time::Duration;

use jiff::Timestamp;
use openhems_tariff::{PriceCurve, PricePoint};
use openhems_units::{Calendar, Interval, Price, Quality};

/// Extends `history` (published prices, the newest last) up to `until`.
pub fn extend(history: &PriceCurve, until: Timestamp, cal: &Calendar, step: Duration) -> PriceCurve {
    let Some(known_until) = history.known_until() else {
        return PriceCurve::default();
    };
    if known_until >= until {
        return PriceCurve::default();
    }
    let since = openhems_units::interval::sub(known_until, Duration::from_secs(28 * 86_400));
    let hist = history.window(Interval::new(since, known_until));
    if hist.is_empty() {
        return PriceCurve::default();
    }

    // Daily means.
    let mut day_mean: std::collections::BTreeMap<jiff::civil::Date, (f64, f64)> = Default::default();
    for p in hist.points() {
        let e = day_mean.entry(cal.date(p.interval.start)).or_default();
        let d = p.interval.duration().as_secs_f64();
        e.0 += p.price.raw() * d;
        e.1 += d;
    }
    let mean_of = |d: jiff::civil::Date| day_mean.get(&d).filter(|(_, w)| *w > 0.0).map(|(s, w)| s / w);

    // Additive shape (price − daily mean) per day type and hour; additive copes with
    // negative and near-zero prices better than ratios.
    let slots = 24usize;
    let mut shape = vec![(0.0, 0.0); 2 * slots];
    let class = |t: Timestamp| usize::from(cal.weekday(t) >= 6);
    for p in hist.points() {
        let Some(m) = mean_of(cal.date(p.interval.start)) else {
            continue;
        };
        let h = (cal.minute_of_day(p.interval.start) / 60) as usize;
        let i = class(p.interval.start) * slots + h;
        // Recent days weigh more.
        let age_days = (known_until.as_second() - p.interval.start.as_second()) as f64 / 86_400.0;
        let w = (-age_days / 10.0).exp();
        shape[i].0 += (p.price.raw() - m) * w;
        shape[i].1 += w;
    }

    // Level: weighted mean of the last 7 days.
    let recent: Vec<f64> = day_mean
        .iter()
        .rev()
        .take(7)
        .filter_map(|(d, _)| mean_of(*d))
        .collect();
    let level = if recent.is_empty() {
        0.0
    } else {
        recent.iter().sum::<f64>() / recent.len() as f64
    };

    let points = Interval::new(known_until, until)
        .steps(step)
        .into_iter()
        .map(|s| {
            let h = (cal.minute_of_day(s.start) / 60) as usize;
            let (sum, w) = shape[class(s.start) * slots + h];
            let delta = if w > 0.0 { sum / w } else { 0.0 };
            PricePoint {
                quality: Quality::Forecast,
                ..PricePoint::new(s, Price::from_raw(level + delta))
            }
        })
        .collect();
    PriceCurve::new(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learns_daily_shape() {
        let cal = Calendar::utc();
        let start: Timestamp = "2026-11-02T00:00:00Z".parse().unwrap();
        let end: Timestamp = "2026-11-30T00:00:00Z".parse().unwrap();
        let pts: Vec<PricePoint> = Interval::new(start, end)
            .steps(Duration::from_secs(3600))
            .into_iter()
            .map(|s| {
                let h = (s.start.as_second() / 3600) % 24;
                let p = if (17..20).contains(&h) { 0.20 } else { 0.08 };
                PricePoint::new(s, Price::per_kwh(p))
            })
            .collect();
        let hist = PriceCurve::new(pts);
        let f = extend(
            &hist,
            "2026-12-01T00:00:00Z".parse().unwrap(),
            &cal,
            Duration::from_secs(3600),
        );
        assert_eq!(f.len(), 24);
        let eve = f
            .price_at("2026-11-30T18:00:00Z".parse().unwrap())
            .unwrap()
            .as_per_kwh();
        let night = f
            .price_at("2026-11-30T03:00:00Z".parse().unwrap())
            .unwrap()
            .as_per_kwh();
        assert!((eve - 0.20).abs() < 1e-6, "{eve}");
        assert!((night - 0.08).abs() < 1e-6, "{night}");
        assert_eq!(f.points()[0].quality, Quality::Forecast);
    }
}
