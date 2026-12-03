//! Helpers for grid operator portals that publish metering data a day late.
//!
//! The intervals become power samples (the interval's average) dated at the interval
//! start, so the history shows the load curve once the portal has it.

use jiff::Timestamp;
use openhems_driver::ChannelUpdate;
use openhems_model::{Channel, Value};
use openhems_units::Power;

/// One metering interval: start, length in minutes, energy in kWh.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Interval {
    pub start: Timestamp,
    pub minutes: i64,
    pub kwh: f64,
}

/// Power samples for the intervals after `last`; `last` moves to the newest start.
pub fn power_updates(
    asset: &str,
    intervals: &[Interval],
    last: &mut Option<Timestamp>,
) -> Vec<ChannelUpdate> {
    let mut v: Vec<&Interval> = intervals
        .iter()
        .filter(|i| i.minutes > 0 && last.is_none_or(|l| i.start > l))
        .collect();
    v.sort_by_key(|i| i.start);
    let out = v
        .iter()
        .map(|i| {
            ChannelUpdate::new(
                asset,
                Channel::Power,
                Value::Power(Power::watts(i.kwh * 60_000.0 / i.minutes as f64)),
                i.start,
            )
        })
        .collect();
    if let Some(i) = v.last() {
        *last = Some(i.start);
    }
    out
}

/// A timestamp from ISO text; text without an offset is read as `assume` (`Z` for UTC).
pub fn parse_time(text: &str, assume: &str) -> Option<Timestamp> {
    let t = text.trim();
    t.parse::<Timestamp>()
        .ok()
        .or_else(|| format!("{t}{assume}").parse().ok())
        .or_else(|| format!("{t}:00{assume}").parse().ok())
}

/// The local calendar day `back` days before `now` (`YYYY-MM-DD`).
pub fn local_day(now: Timestamp, back: i64) -> String {
    let off = jiff::tz::TimeZone::system().to_offset(now).seconds();
    Timestamp::from_second(now.as_second() + i64::from(off) - back * 86_400)
        .map(|t| t.strftime("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals() {
        let t = |s: &str| parse_time(s, "Z").unwrap();
        let iv = [
            Interval {
                start: t("2024-11-12T00:15:00"),
                minutes: 15,
                kwh: 0.25,
            },
            Interval {
                start: t("2024-11-12T00:00:00"),
                minutes: 15,
                kwh: 0.1,
            },
        ];
        let mut last = None;
        let u = power_updates("meter", &iv, &mut last);
        assert_eq!(u.len(), 2);
        assert_eq!(u[0].value.as_f64(), Some(400.0));
        assert_eq!(u[1].value.as_f64(), Some(1000.0));
        assert_eq!(last, Some(t("2024-11-12T00:15:00")));
        assert!(power_updates("meter", &iv, &mut last).is_empty());
        assert_eq!(t("2024-11-12T01:00:00+01:00"), t("2024-11-12T00:00"));
    }
}
