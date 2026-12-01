//! Power-based network charges and contracted power.
//!
//! Many European grids charge for the highest power drawn, not only for energy:
//!
//! - **Peak**: a price per kW on the highest interval average of the billing period, or on
//!   the average of the N highest, one per day (monthly capacity charges, the Flemish
//!   capacity tariff, Swedish and Finnish power tariffs). Peaks can count only in certain
//!   hours, weekdays or months.
//! - **Steps**: a fixed amount per period chosen by the bracket the peak measure falls into
//!   (Norwegian capacity steps).
//! - **Contracted**: a fixed price per contracted kW that is also the limit the connection
//!   may draw, optionally per time block (Italy, Spain, Portugal, France, Slovenia).
//!
//! The measure is computed from interval averages of grid import. The planner gets the
//! marginal cost of raising the peak of the running period above what is already reached.

use jiff::Timestamp;
use openhems_units::{Calendar, Interval, Money};
use serde::{Deserialize, Serialize};

use crate::tariff::Period;

/// A local time filter: `from`–`to` (wrapping past midnight when `to` < `from`,
/// `00:00`–`00:00` = whole day), weekdays 1 = Monday … 7 = Sunday, months 1–12.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct When {
    #[serde(default = "midnight")]
    pub from: String,
    #[serde(default = "midnight")]
    pub to: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weekdays: Vec<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub months: Vec<u8>,
}

fn midnight() -> String {
    "00:00".into()
}

pub(crate) fn hhmm(s: &str) -> Option<u16> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 24 && m < 60 && h * 60 + m <= 1440).then_some(h * 60 + m)
}

/// Whether local time `t` lies in the window `from`–`to` on the given weekdays and months.
pub(crate) fn in_window(
    from: &str,
    to: &str,
    weekdays: &[u8],
    months: &[u8],
    t: Timestamp,
    cal: &Calendar,
) -> bool {
    let z = cal.zoned(t);
    if !months.is_empty() && !months.contains(&(z.month() as u8)) {
        return false;
    }
    let (Some(from), Some(to)) = (hhmm(from), hhmm(to)) else {
        return false;
    };
    let minute = z.hour() as u16 * 60 + z.minute() as u16;
    let wd = z.weekday().to_monday_one_offset() as u8;
    let day_ok = |d: u8| weekdays.is_empty() || weekdays.contains(&d);
    if from == to || (from == 0 && to == 1440) {
        return day_ok(wd);
    }
    if from < to {
        day_ok(wd) && from <= minute && minute < to
    } else if minute >= from {
        day_ok(wd)
    } else if minute < to {
        // Morning part of a window that started the evening before.
        day_ok(if wd == 1 { 7 } else { wd - 1 })
    } else {
        false
    }
}

impl When {
    pub fn applies(&self, t: Timestamp, cal: &Calendar) -> bool {
        in_window(&self.from, &self.to, &self.weekdays, &self.months, t, cal)
    }

    pub fn validate(&self) -> Result<(), String> {
        hhmm(&self.from).ok_or_else(|| format!("bad time `{}`", self.from))?;
        hhmm(&self.to).ok_or_else(|| format!("bad time `{}`", self.to))?;
        if self.weekdays.iter().any(|d| !(1..=7).contains(d)) {
            return Err("weekdays must be 1..=7".into());
        }
        if self.months.iter().any(|m| !(1..=12).contains(m)) {
            return Err("months must be 1..=12".into());
        }
        Ok(())
    }
}

fn any_applies(when: &[When], t: Timestamp, cal: &Calendar) -> bool {
    when.is_empty() || when.iter().any(|w| w.applies(t, cal))
}

/// One bracket of a stepped charge: `amount` per period while the measure is below
/// `up_to_kw` (the last bracket has none).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_to_kw: Option<f64>,
    pub amount: Money,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Capacity {
    /// `price` per kW and `per` period on the peak measure.
    Peak {
        price: Money,
        #[serde(default = "month")]
        per: Period,
        #[serde(flatten)]
        measure: Measure,
    },
    /// A fixed amount per `per` period by the bracket the peak measure falls into.
    Steps {
        steps: Vec<Step>,
        #[serde(default = "month")]
        per: Period,
        #[serde(flatten)]
        measure: Measure,
    },
    /// `price` per contracted kW and `per` period. The contracted power is also the most
    /// the connection may draw while `when` applies.
    Contracted {
        kw: f64,
        price: Money,
        #[serde(default = "year")]
        per: Period,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        when: Vec<When>,
    },
}

/// How the peak of a billing period is measured.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Measure {
    /// Averaging interval of the meter (15 or 60 minutes).
    #[serde(default = "fifteen")]
    pub interval_minutes: u32,
    /// Average of the `top` highest peaks.
    #[serde(default = "one")]
    pub top: u32,
    /// Count at most one peak per day.
    #[serde(default)]
    pub distinct_days: bool,
    /// Only intervals in these windows count; empty = all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<When>,
    /// The measure is never below this.
    #[serde(default)]
    pub min_kw: f64,
}

fn month() -> Period {
    Period::Month
}
fn year() -> Period {
    Period::Year
}
fn fifteen() -> u32 {
    15
}
fn one() -> u32 {
    1
}

impl Default for Measure {
    fn default() -> Self {
        Self {
            interval_minutes: 15,
            top: 1,
            distinct_days: false,
            when: Vec::new(),
            min_kw: 0.0,
        }
    }
}

impl Measure {
    /// The measure (kW) of import power samples `(interval, kW)` within one billing period.
    /// Samples are averaged into the meter interval first.
    pub fn of(&self, samples: &[(Interval, f64)], cal: &Calendar) -> f64 {
        let len = i64::from(self.interval_minutes.max(1)) * 60;
        // (bucket start, energy kWh, covered seconds)
        let mut buckets: Vec<(i64, f64, f64)> = Vec::new();
        for (iv, kw) in samples {
            if !any_applies(&self.when, iv.start, cal) {
                continue;
            }
            let secs = iv.duration().as_secs_f64();
            let b = iv.start.as_second().div_euclid(len) * len;
            match buckets.last_mut() {
                Some(last) if last.0 == b => {
                    last.1 += kw.max(0.0) * secs;
                    last.2 += secs;
                }
                _ => buckets.push((b, kw.max(0.0) * secs, secs)),
            }
        }
        // Mean power over the whole meter interval (missing parts count as zero draw).
        let mut peaks: Vec<(Timestamp, f64)> = buckets
            .into_iter()
            .filter_map(|(b, e, _)| Some((Timestamp::from_second(b).ok()?, e / len as f64)))
            .collect();
        if self.distinct_days {
            let mut by_day: Vec<(jiff::civil::Date, f64)> = Vec::new();
            for (t, p) in &peaks {
                let d = cal.zoned(*t).date();
                match by_day.iter_mut().find(|(x, _)| *x == d) {
                    Some(e) => e.1 = e.1.max(*p),
                    None => by_day.push((d, *p)),
                }
            }
            peaks = by_day
                .into_iter()
                .map(|(_, p)| (Timestamp::UNIX_EPOCH, p))
                .collect();
        }
        let mut v: Vec<f64> = peaks.into_iter().map(|(_, p)| p).collect();
        v.sort_by(|a, b| b.total_cmp(a));
        let n = (self.top.max(1) as usize).min(v.len());
        let m = if n == 0 {
            0.0
        } else {
            v[..n].iter().sum::<f64>() / n as f64
        };
        m.max(self.min_kw)
    }

    pub fn counts_at(&self, t: Timestamp, cal: &Calendar) -> bool {
        any_applies(&self.when, t, cal)
    }

    fn validate(&self) -> Result<(), String> {
        if ![15, 30, 60].contains(&self.interval_minutes) {
            return Err(format!(
                "interval_minutes {} must be 15, 30 or 60",
                self.interval_minutes
            ));
        }
        if self.top == 0 {
            return Err("top must be at least 1".into());
        }
        self.when.iter().try_for_each(When::validate)
    }
}

/// A named power-based charge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapacityCharge {
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(flatten)]
    pub kind: Capacity,
}

fn default_name() -> String {
    "Capacity".into()
}

/// Share of a monthly amount in `per` units.
fn per_month(amount: Money, per: Period) -> Money {
    match per {
        Period::Day => amount * (365.25 / 12.0),
        Period::Month => amount,
        Period::Year => amount * (1.0 / 12.0),
    }
}

/// What raising the peak of the running billing period costs, for the planner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PeakCost {
    /// Cost per kW above `floor_kw`.
    pub per_kw: Money,
    /// The measure already reached in the running period.
    pub floor_kw: f64,
}

impl CapacityCharge {
    pub fn measure(&self) -> Option<&Measure> {
        match &self.kind {
            Capacity::Peak { measure, .. } | Capacity::Steps { measure, .. } => Some(measure),
            Capacity::Contracted { .. } => None,
        }
    }

    pub fn validate(&self) -> Vec<String> {
        let mut errs = Vec::new();
        let mut push = |r: Result<(), String>| {
            if let Err(e) = r {
                errs.push(format!("{}: {e}", self.name));
            }
        };
        match &self.kind {
            Capacity::Peak { measure, .. } => push(measure.validate()),
            Capacity::Steps { steps, measure, .. } => {
                push(measure.validate());
                if steps.is_empty() {
                    push(Err("steps must not be empty".into()));
                }
                let bounds: Vec<f64> = steps.iter().filter_map(|s| s.up_to_kw).collect();
                if bounds.windows(2).any(|w| w[0] >= w[1]) {
                    push(Err("steps must rise".into()));
                }
                if steps.iter().rev().skip(1).any(|s| s.up_to_kw.is_none()) {
                    push(Err("only the last step may be open-ended".into()));
                }
            }
            Capacity::Contracted { kw, when, .. } => {
                if *kw <= 0.0 {
                    push(Err("contracted kw must be positive".into()));
                }
                for w in when {
                    push(w.validate());
                }
            }
        }
        errs
    }

    /// The charge for a whole billing period with the given measure.
    pub fn period_cost(&self, measure_kw: f64) -> Money {
        match &self.kind {
            Capacity::Peak { price, .. } => *price * measure_kw,
            Capacity::Steps { steps, .. } => step_of(steps, measure_kw).map_or(Money::ZERO, |s| s.amount),
            Capacity::Contracted { kw, price, .. } => *price * *kw,
        }
    }

    /// The charge prorated to `w` (by days, months or years, as for fixed fees).
    pub fn cost_for(&self, measure_kw: f64, w: Interval, cal: &Calendar) -> Money {
        let per = match &self.kind {
            Capacity::Peak { per, .. } | Capacity::Steps { per, .. } | Capacity::Contracted { per, .. } => {
                *per
            }
        };
        crate::tariff::prorate(self.period_cost(measure_kw), per, w, cal)
    }

    /// Marginal cost of raising the peak above `measure_kw` (the running period's measure).
    pub fn peak_cost(&self, measure_kw: f64) -> Option<PeakCost> {
        match &self.kind {
            Capacity::Peak { price, per, measure } => Some(PeakCost {
                per_kw: per_month(*price, *per) * (1.0 / f64::from(measure.top.max(1))),
                floor_kw: measure_kw,
            }),
            Capacity::Steps { steps, per, measure } => {
                // Slope of the bracket the measure is in: the jump to the next bracket over
                // the headroom left in this one.
                let i = steps
                    .iter()
                    .position(|s| s.up_to_kw.is_none_or(|u| measure_kw < u))?;
                let next = steps.get(i + 1)?;
                let lower = if i == 0 {
                    0.0
                } else {
                    steps[i - 1].up_to_kw.unwrap_or(0.0)
                };
                let upper = steps[i].up_to_kw?;
                let width = (upper - lower).max(0.1);
                let jump = per_month(next.amount - steps[i].amount, *per);
                Some(PeakCost {
                    per_kw: jump * (1.0 / width / f64::from(measure.top.max(1))),
                    floor_kw: measure_kw,
                })
            }
            Capacity::Contracted { .. } => None,
        }
    }

    /// The contracted limit in force at `t`, if this is a contracted charge.
    pub fn limit_kw(&self, t: Timestamp, cal: &Calendar) -> Option<f64> {
        match &self.kind {
            Capacity::Contracted { kw, when, .. } if any_applies(when, t, cal) => Some(*kw),
            _ => None,
        }
    }
}

fn step_of(steps: &[Step], kw: f64) -> Option<&Step> {
    steps
        .iter()
        .find(|s| s.up_to_kw.is_none_or(|u| kw < u))
        .or(steps.last())
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use super::*;

    fn cal() -> Calendar {
        Calendar::named("Europe/Oslo").unwrap()
    }

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn q(start: &str, kw: f64) -> (Interval, f64) {
        (Interval::starting(ts(start), Duration::from_secs(900)), kw)
    }

    #[test]
    fn monthly_peak_of_quarter_hours() {
        let m = Measure::default();
        let s = [
            q("2026-12-01T10:00:00Z", 3.0),
            q("2026-12-01T10:15:00Z", 7.0),
            q("2026-12-02T10:00:00Z", 5.0),
        ];
        assert_eq!(m.of(&s, &cal()), 7.0);
        let m = Measure {
            min_kw: 8.0,
            ..Measure::default()
        };
        assert_eq!(m.of(&s, &cal()), 8.0);
    }

    #[test]
    fn top_three_days_hourly() {
        // Norwegian style: hourly averages, the highest hour of each day, top three days.
        let m = Measure {
            interval_minutes: 60,
            top: 3,
            distinct_days: true,
            ..Measure::default()
        };
        let s = [
            // Day 1: hour averages 6 (two quarters of 12 kW) and 2.
            q("2026-12-01T10:00:00Z", 12.0),
            q("2026-12-01T10:15:00Z", 12.0),
            q("2026-12-01T12:00:00Z", 8.0),
            // Day 2: 4 kW for an hour.
            q("2026-12-02T10:00:00Z", 4.0),
            q("2026-12-02T10:15:00Z", 4.0),
            q("2026-12-02T10:30:00Z", 4.0),
            q("2026-12-02T10:45:00Z", 4.0),
            // Day 3: 1 kW hour, day 4: 2 kW hour.
            q("2026-12-03T10:00:00Z", 4.0),
            q("2026-12-04T10:00:00Z", 8.0),
        ];
        // Daily maxima 6, 4, 1, 2 → top three 6, 4, 2.
        assert!((m.of(&s, &cal()) - 4.0).abs() < 1e-9);
    }

    #[test]
    fn peaks_only_in_window() {
        // Daytime on weekdays in winter only.
        let m = Measure {
            when: vec![When {
                from: "07:00".into(),
                to: "21:00".into(),
                weekdays: vec![1, 2, 3, 4, 5],
                months: vec![11, 12, 1, 2, 3],
            }],
            ..Measure::default()
        };
        // 2026-12-01 is a Tuesday; 23:00 local does not count, 11:00 local does.
        let s = [q("2026-12-01T22:00:00Z", 9.0), q("2026-12-01T10:00:00Z", 4.0)];
        assert_eq!(m.of(&s, &cal()), 4.0);
    }

    #[test]
    fn steps_and_marginal_cost() {
        let c: CapacityCharge = toml::from_str(
            r#"
            name = "Capacity step"
            type = "steps"
            interval_minutes = 60
            top = 3
            distinct_days = true
            steps = [
              { up_to_kw = 2.0, amount = 120.0 },
              { up_to_kw = 5.0, amount = 190.0 },
              { up_to_kw = 10.0, amount = 305.0 },
              { amount = 420.0 },
            ]
            "#,
        )
        .unwrap();
        assert!(c.validate().is_empty(), "{:?}", c.validate());
        assert_eq!(c.period_cost(4.0).amount(), 190.0);
        assert_eq!(c.period_cost(12.0).amount(), 420.0);
        // In the 2–5 kW bracket: 115 more over 3 kW, shared by three days.
        let pc = c.peak_cost(4.0).unwrap();
        assert!((pc.per_kw.amount() - 115.0 / 3.0 / 3.0).abs() < 1e-9);
        assert_eq!(pc.floor_kw, 4.0);
        assert!(c.peak_cost(12.0).is_none());
    }

    #[test]
    fn yearly_peak_price_is_monthly_marginal() {
        // Flemish style: price per kW and year on the monthly peak, at least 2.5 kW.
        let c: CapacityCharge = toml::from_str(
            r#"
            type = "peak"
            price = 48.0
            per = "year"
            min_kw = 2.5
            "#,
        )
        .unwrap();
        let pc = c.peak_cost(3.0).unwrap();
        assert!((pc.per_kw.amount() - 4.0).abs() < 1e-9);
    }

    #[test]
    fn contracted_limit_by_block() {
        let c: CapacityCharge = toml::from_str(
            r#"
            type = "contracted"
            kw = 4.6
            price = 30.0
            when = [{ from = "08:00", to = "00:00" }]
            "#,
        )
        .unwrap();
        let cal = Calendar::named("Europe/Madrid").unwrap();
        assert_eq!(c.limit_kw(ts("2026-12-01T12:00:00Z"), &cal), Some(4.6));
        assert_eq!(c.limit_kw(ts("2026-12-01T03:00:00Z"), &cal), None);
        assert!(c.peak_cost(1.0).is_none());
    }
}
