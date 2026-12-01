//! Cost accounting: what energy flows cost under a tariff, per period, with projections and
//! savings against a baseline.

use openhems_units::{Calendar, Energy, Interval, Money, Price, Quality};
use serde::{Deserialize, Serialize};

use crate::curve::PriceCurve;
use crate::tariff::Tariff;

/// Grid exchange in one interval.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Flow {
    pub interval: Interval,
    pub import: Energy,
    pub export: Energy,
    pub quality: Quality,
}

impl Flow {
    pub fn new(interval: Interval, import: Energy, export: Energy) -> Self {
        Self {
            interval,
            import,
            export,
            quality: Quality::Measured,
        }
    }

    /// From a net energy value (positive = import).
    pub fn net(interval: Interval, net: Energy) -> Self {
        Self::new(interval, net.positive(), net.negative())
    }
}

/// Costs over a period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct CostSummary {
    pub period: Option<Interval>,
    pub import: Energy,
    pub export: Energy,
    pub import_cost: Money,
    pub export_revenue: Money,
    pub fees: Money,
    /// import_cost + fees − export_revenue
    pub total: Money,
    /// Import energy for which no price was known (not included in the cost).
    pub unpriced_import: Energy,
    pub unpriced_export: Energy,
    /// Lowest quality of the flows and prices that went in.
    pub quality: Option<Quality>,
}

impl CostSummary {
    /// Energy-weighted average import price (energy part only, without fees).
    pub fn mean_import_price(&self) -> Option<Price> {
        let priced = self.import - self.unpriced_import;
        (priced.as_kwh() > 1e-9).then(|| Price::per_kwh(self.import_cost.amount() / priced.as_kwh()))
    }

    /// Average price per imported kWh including fees.
    pub fn all_in_price(&self) -> Option<Price> {
        let priced = self.import - self.unpriced_import;
        (priced.as_kwh() > 1e-9)
            .then(|| Price::per_kwh((self.import_cost + self.fees).amount() / priced.as_kwh()))
    }

    pub fn add(&mut self, o: &CostSummary) {
        self.period = match (self.period, o.period) {
            (Some(a), Some(b)) => Some(Interval::new(a.start.min(b.start), a.end.max(b.end))),
            (a, b) => a.or(b),
        };
        self.import += o.import;
        self.export += o.export;
        self.import_cost += o.import_cost;
        self.export_revenue += o.export_revenue;
        self.fees += o.fees;
        self.total += o.total;
        self.unpriced_import += o.unpriced_import;
        self.unpriced_export += o.unpriced_export;
        self.quality = match (self.quality, o.quality) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
}

fn price_for(curve: &PriceCurve, i: Interval) -> Option<(Price, Quality)> {
    let p = curve.mean_over(i).or_else(|| curve.price_at(i.midpoint()))?;
    Some((p, curve.quality_over(i).unwrap_or(Quality::Estimated)))
}

/// Costs of `flows` within `period`. Flows partly outside the period count pro rata.
/// Fixed fees of the tariff are added for the whole period when `with_fees` is set.
pub fn summarize(
    flows: &[Flow],
    period: Interval,
    import_prices: &PriceCurve,
    export_prices: Option<&PriceCurve>,
    tariff: &Tariff,
    cal: &Calendar,
    with_fees: bool,
) -> CostSummary {
    let mut s = CostSummary {
        period: Some(period),
        ..Default::default()
    };
    for f in flows {
        let Some(part) = f.interval.intersection(&period) else {
            continue;
        };
        let share = part.duration().as_secs_f64() / f.interval.duration().as_secs_f64().max(1e-9);
        let (imp, exp) = (f.import * share, f.export * share);
        s.import += imp;
        s.export += exp;
        let mut q = f.quality;
        match price_for(import_prices, part) {
            Some((p, pq)) => {
                s.import_cost += imp * p;
                q = q.min(pq);
            }
            None => s.unpriced_import += imp,
        }
        if exp.raw() > 0.0 {
            match export_prices.and_then(|c| price_for(c, part)) {
                Some((p, pq)) => {
                    s.export_revenue += exp * p;
                    q = q.min(pq);
                }
                None => s.unpriced_export += exp,
            }
        }
        s.quality = Some(s.quality.map_or(q, |x| x.min(q)));
    }
    if with_fees {
        s.fees = tariff.fees_for(period, cal);
    }
    s.total = s.import_cost + s.fees - s.export_revenue;
    s
}

/// Month-to-date (or any period) plus the expected remainder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Projection {
    pub actual: CostSummary,
    pub remainder: CostSummary,
    pub total: Money,
    pub import: Energy,
}

/// Projects a period: `actual` flows up to `now`, `expected` flows after it. Where expected
/// flows are missing, the remainder is extrapolated from the actual average per hour.
#[allow(clippy::too_many_arguments)]
pub fn project(
    period: Interval,
    now: openhems_units::Timestamp,
    actual: &[Flow],
    expected: &[Flow],
    import_prices: &PriceCurve,
    export_prices: Option<&PriceCurve>,
    tariff: &Tariff,
    cal: &Calendar,
) -> Projection {
    let now = now.clamp(period.start, period.end);
    let past = Interval::new(period.start, now);
    let future = Interval::new(now, period.end);
    let mut a = summarize(actual, past, import_prices, export_prices, tariff, cal, false);
    a.fees = tariff.fees_for(past, cal);
    a.total = a.import_cost + a.fees - a.export_revenue;

    let mut r = if expected.iter().any(|f| f.interval.overlaps(&future)) {
        summarize(expected, future, import_prices, export_prices, tariff, cal, false)
    } else {
        // Extrapolate from the actual rate.
        let elapsed = past.duration().as_secs_f64();
        let ratio = if elapsed > 0.0 {
            future.duration().as_secs_f64() / elapsed
        } else {
            0.0
        };
        CostSummary {
            period: Some(future),
            import: a.import * ratio,
            export: a.export * ratio,
            import_cost: a.import_cost * ratio,
            export_revenue: a.export_revenue * ratio,
            unpriced_import: a.unpriced_import * ratio,
            unpriced_export: a.unpriced_export * ratio,
            quality: Some(Quality::Forecast),
            ..Default::default()
        }
    };
    r.fees = tariff.fees_for(future, cal);
    r.total = r.import_cost + r.fees - r.export_revenue;
    r.quality = Some(Quality::Forecast);
    Projection {
        total: a.total + r.total,
        import: a.import + r.import,
        actual: a,
        remainder: r,
    }
}

/// What the household saved compared to a baseline (e.g. the same consumption without
/// optimisation, or without PV and battery).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Savings {
    pub baseline: CostSummary,
    pub actual: CostSummary,
    pub saved: Money,
}

pub fn savings(baseline: CostSummary, actual: CostSummary) -> Savings {
    Savings {
        saved: baseline.total - actual.total,
        baseline,
        actual,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curve::PricePoint;
    use crate::tariff::{Fee, Period};
    use core::time::Duration;
    use jiff::Timestamp;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn summary_and_projection() {
        let cal = Calendar::named("Europe/Berlin").unwrap();
        let mut tariff = Tariff::fixed(Price::per_kwh(0.30));
        tariff.fees.push(Fee {
            name: "Base".into(),
            amount: Money::units(30.0),
            per: Period::Month,
        });
        let month = cal.month(ts("2026-11-15T12:00:00Z"));
        let prices = tariff.import_curve(month, Duration::from_secs(3600), &cal, None, None);
        let hour = Duration::from_secs(3600);
        // 1 kWh per hour for the first 15 days.
        let start = month.start;
        let flows: Vec<Flow> = (0..15 * 24)
            .map(|h| {
                let i = Interval::starting(openhems_units::interval::add(start, hour * h), hour);
                Flow::net(i, Energy::kwh(1.0))
            })
            .collect();
        let now = openhems_units::interval::add(start, hour * (15 * 24));
        let s = summarize(
            &flows,
            Interval::new(start, now),
            &prices,
            None,
            &tariff,
            &cal,
            true,
        );
        assert!((s.import.as_kwh() - 360.0).abs() < 1e-9);
        assert!((s.import_cost.amount() - 108.0).abs() < 1e-9);
        assert!((s.fees.amount() - 15.0).abs() < 1e-9);
        assert_eq!(
            s.mean_import_price().map(|p| (p.as_per_kwh() * 100.0).round()),
            Some(30.0)
        );

        let p = project(month, now, &flows, &[], &prices, None, &tariff, &cal);
        assert!(
            (p.total.amount() - (216.0 + 30.0)).abs() < 1e-6,
            "{}",
            p.total.amount()
        );
        assert!((p.import.as_kwh() - 720.0).abs() < 1e-6);
    }

    #[test]
    fn export_and_unpriced() {
        let cal = Calendar::utc();
        let mut tariff = Tariff::fixed(Price::per_kwh(0.30));
        tariff.export = Some(crate::tariff::ExportTariff {
            price: crate::tariff::ExportPrice::Fixed {
                price: Price::per_kwh(0.08),
            },
            zero_when_spot_negative: false,
            fee: Price::ZERO,
        });
        let w = Interval::new(ts("2026-01-01T00:00:00Z"), ts("2026-01-01T02:00:00Z"));
        let first = Interval::new(w.start, ts("2026-01-01T01:00:00Z"));
        let imp = PriceCurve::new(vec![PricePoint::new(first, Price::per_kwh(0.30))]);
        let exp = tariff.export_curve(w, Duration::from_secs(3600), None);
        let flows = vec![
            Flow::net(first, Energy::kwh(2.0)),
            Flow::net(Interval::new(first.end, w.end), Energy::kwh(-5.0)),
            Flow::new(Interval::new(first.end, w.end), Energy::kwh(1.0), Energy::ZERO),
        ];
        let s = summarize(&flows, w, &imp, Some(&exp), &tariff, &cal, false);
        assert!((s.import_cost.amount() - 0.6).abs() < 1e-9);
        assert!((s.export_revenue.amount() - 0.4).abs() < 1e-9);
        assert!((s.unpriced_import.as_kwh() - 1.0).abs() < 1e-9);
        assert!((s.total.amount() - 0.2).abs() < 1e-9);
    }
}
