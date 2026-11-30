//! Time intervals `[start, end)` in UTC, and calendar arithmetic in a site's time zone.

use core::fmt;
use core::time::Duration;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, ToSpan, ZonedDateTime};
use serde::{Deserialize, Serialize};

/// A half-open time interval `[start, end)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Interval {
    pub start: Timestamp,
    pub end: Timestamp,
}

impl Interval {
    /// Creates an interval; panics in debug builds if `end < start`.
    pub fn new(start: Timestamp, end: Timestamp) -> Self {
        debug_assert!(end >= start, "interval end before start");
        Self { start, end }
    }

    /// An interval of `len` starting at `start`.
    pub fn starting(start: Timestamp, len: Duration) -> Self {
        Self {
            start,
            end: add(start, len),
        }
    }

    pub fn duration(&self) -> Duration {
        let secs = self.end.as_second() - self.start.as_second();
        let nanos = i64::from(self.end.subsec_nanosecond()) - i64::from(self.start.subsec_nanosecond());
        let total = secs as i128 * 1_000_000_000 + nanos as i128;
        if total <= 0 {
            Duration::ZERO
        } else {
            Duration::from_nanos(total as u64)
        }
    }

    pub fn contains(&self, t: Timestamp) -> bool {
        self.start <= t && t < self.end
    }

    pub fn overlaps(&self, other: &Interval) -> bool {
        self.start < other.end && other.start < self.end
    }

    /// The overlapping part of two intervals, if any.
    pub fn intersection(&self, other: &Interval) -> Option<Interval> {
        let start = self.start.max(other.start);
        let end = self.end.min(other.end);
        (start < end).then_some(Interval { start, end })
    }

    /// Fraction of `self` covered by `other`.
    pub fn coverage_by(&self, other: &Interval) -> f64 {
        let total = self.duration().as_secs_f64();
        if total == 0.0 {
            return 0.0;
        }
        self.intersection(other)
            .map_or(0.0, |i| i.duration().as_secs_f64() / total)
    }

    /// Splits the interval into consecutive steps of `step` (the last one may be shorter).
    pub fn steps(&self, step: Duration) -> Vec<Interval> {
        assert!(!step.is_zero(), "step must be positive");
        let mut out = Vec::new();
        let mut t = self.start;
        while t < self.end {
            let next = add(t, step).min(self.end);
            out.push(Interval { start: t, end: next });
            t = next;
        }
        out
    }

    pub fn midpoint(&self) -> Timestamp {
        add(self.start, self.duration() / 2)
    }
}

impl fmt::Display for Interval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{} – {})", self.start, self.end)
    }
}

/// `t + d` for a std duration.
pub fn add(t: Timestamp, d: Duration) -> Timestamp {
    let span = Span::new()
        .seconds(d.as_secs() as i64)
        .nanoseconds(d.subsec_nanos() as i64);
    t.checked_add(span).expect("timestamp overflow")
}

/// `t - d` for a std duration.
pub fn sub(t: Timestamp, d: Duration) -> Timestamp {
    let span = Span::new()
        .seconds(d.as_secs() as i64)
        .nanoseconds(d.subsec_nanos() as i64);
    t.checked_sub(span).expect("timestamp underflow")
}

/// Rounds `t` down to a multiple of `step` since the Unix epoch (works for steps that
/// divide an hour, which keeps quarter hours aligned in every time zone with whole-hour
/// or half-hour offsets).
pub fn floor(t: Timestamp, step: Duration) -> Timestamp {
    let s = step.as_secs() as i64;
    assert!(s > 0, "step must be at least one second");
    let secs = t.as_second();
    Timestamp::from_second(secs - secs.rem_euclid(s)).expect("in range")
}

/// Rounds `t` up to a multiple of `step`.
pub fn ceil(t: Timestamp, step: Duration) -> Timestamp {
    let f = floor(t, step);
    if f == t { f } else { add(f, step) }
}

/// Calendar helpers in a site's time zone. Days are computed on the civil calendar, so a
/// daylight-saving day has 23 or 25 hours.
#[derive(Clone, Debug)]
pub struct Calendar {
    tz: TimeZone,
}

impl Calendar {
    pub fn new(tz: TimeZone) -> Self {
        Self { tz }
    }

    /// From an IANA name such as `Europe/Berlin`.
    pub fn named(name: &str) -> Result<Self, jiff::Error> {
        Ok(Self {
            tz: TimeZone::get(name)?,
        })
    }

    pub fn utc() -> Self {
        Self { tz: TimeZone::UTC }
    }

    pub fn tz(&self) -> &TimeZone {
        &self.tz
    }

    pub fn zoned(&self, t: Timestamp) -> ZonedDateTime {
        t.to_zoned_datetime(self.tz.clone())
    }

    pub fn date(&self, t: Timestamp) -> Date {
        self.zoned(t).date()
    }

    /// Start of the civil day `d` (local midnight, or the first instant of the day).
    pub fn day_start(&self, d: Date) -> Timestamp {
        d.to_zoned_datetime(self.tz.clone())
            .expect("valid date")
            .start_of_day()
            .expect("valid day")
            .timestamp()
    }

    /// The whole civil day containing `t`.
    pub fn day(&self, t: Timestamp) -> Interval {
        self.day_of(self.date(t))
    }

    pub fn day_of(&self, d: Date) -> Interval {
        let next = d.checked_add(1.day()).expect("valid date");
        Interval {
            start: self.day_start(d),
            end: self.day_start(next),
        }
    }

    /// The calendar month containing `t`.
    pub fn month(&self, t: Timestamp) -> Interval {
        let d = self.date(t);
        let first = d.first_of_month();
        let next = first.checked_add(1.month()).expect("valid date");
        Interval {
            start: self.day_start(first),
            end: self.day_start(next),
        }
    }

    /// The previous calendar month relative to the one containing `t`.
    pub fn previous_month(&self, t: Timestamp) -> Interval {
        let this = self.month(t);
        self.month(sub(this.start, Duration::from_secs(1)))
    }

    /// The calendar year containing `t`.
    pub fn year(&self, t: Timestamp) -> Interval {
        let d = self.date(t);
        let first = Date::new(d.year(), 1, 1).expect("valid date");
        let next = Date::new(d.year() + 1, 1, 1).expect("valid date");
        Interval {
            start: self.day_start(first),
            end: self.day_start(next),
        }
    }

    /// Local time of day as minutes since midnight (wall clock).
    pub fn minute_of_day(&self, t: Timestamp) -> u16 {
        let z = self.zoned(t);
        z.hour() as u16 * 60 + z.minute() as u16
    }

    /// ISO weekday 1 = Monday … 7 = Sunday.
    pub fn weekday(&self, t: Timestamp) -> u8 {
        self.zoned(t).weekday().to_monday_one_offset() as u8
    }

    /// The instant at a local wall-clock time on a given date (the earlier one if the time
    /// occurs twice, the later one if it does not exist).
    pub fn at(&self, d: Date, hour: i8, minute: i8) -> Timestamp {
        d.at(hour, minute, 0, 0)
            .to_zoned_datetime(self.tz.clone())
            .expect("valid time")
            .timestamp()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn steps_and_duration() {
        let i = Interval::new(ts("2026-01-01T00:00:00Z"), ts("2026-01-01T01:00:00Z"));
        assert_eq!(i.duration(), Duration::from_secs(3600));
        let s = i.steps(Duration::from_secs(900));
        assert_eq!(s.len(), 4);
        assert_eq!(s[3].end, i.end);
        assert!(i.contains(ts("2026-01-01T00:59:59Z")));
        assert!(!i.contains(i.end));
    }

    #[test]
    fn intersection_and_coverage() {
        let a = Interval::new(ts("2026-01-01T00:00:00Z"), ts("2026-01-01T01:00:00Z"));
        let b = Interval::new(ts("2026-01-01T00:45:00Z"), ts("2026-01-01T02:00:00Z"));
        assert_eq!(a.intersection(&b).unwrap().duration(), Duration::from_secs(900));
        assert_eq!(a.coverage_by(&b), 0.25);
    }

    #[test]
    fn floor_and_ceil() {
        let q = Duration::from_secs(900);
        assert_eq!(floor(ts("2026-01-01T10:07:30Z"), q), ts("2026-01-01T10:00:00Z"));
        assert_eq!(ceil(ts("2026-01-01T10:07:30Z"), q), ts("2026-01-01T10:15:00Z"));
        assert_eq!(ceil(ts("2026-01-01T10:15:00Z"), q), ts("2026-01-01T10:15:00Z"));
    }

    #[test]
    fn dst_days() {
        let cal = Calendar::named("Europe/Berlin").unwrap();
        let autumn = cal.day(ts("2026-10-25T12:00:00Z"));
        assert_eq!(autumn.duration(), Duration::from_secs(25 * 3600));
        let spring = cal.day(ts("2026-03-29T12:00:00Z"));
        assert_eq!(spring.duration(), Duration::from_secs(23 * 3600));
        assert_eq!(autumn.start, ts("2026-10-24T22:00:00Z"));
    }

    #[test]
    fn months_and_years() {
        let cal = Calendar::named("Europe/Berlin").unwrap();
        let m = cal.month(ts("2026-11-30T09:00:00Z"));
        assert_eq!(m.start, ts("2026-10-31T23:00:00Z"));
        assert_eq!(m.end, ts("2026-11-30T23:00:00Z"));
        let prev = cal.previous_month(ts("2026-11-30T09:00:00Z"));
        assert_eq!(prev.start, ts("2026-09-30T22:00:00Z"));
        let y = cal.year(ts("2026-06-01T00:00:00Z"));
        assert_eq!(y.start, ts("2025-12-31T23:00:00Z"));
    }

    #[test]
    fn local_clock() {
        let cal = Calendar::named("Europe/Berlin").unwrap();
        assert_eq!(cal.minute_of_day(ts("2026-11-30T09:07:00Z")), 10 * 60 + 7);
        assert_eq!(cal.weekday(ts("2026-11-30T09:07:00Z")), 1);
        let d = cal.date(ts("2026-11-30T09:07:00Z"));
        assert_eq!(cal.at(d, 7, 0), ts("2026-11-30T06:00:00Z"));
    }
}
