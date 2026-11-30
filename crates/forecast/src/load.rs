//! Base load: a robust profile by day type and time of day, corrected by the latest
//! measurements.

use core::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use openhems_units::{Calendar, Interval, Power};
use serde::{Deserialize, Serialize};

use crate::{Error, Forecast, ForecastPoint};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DayType {
    Workday,
    Saturday,
    /// Sundays and public holidays.
    Sunday,
}

#[derive(Clone, Debug)]
pub struct LoadModel {
    pub cal: Calendar,
    pub step: Duration,
    /// How many weeks of history the profile uses.
    pub weeks: u32,
    /// Public holidays (treated like Sundays).
    pub holidays: Vec<Date>,
    /// How quickly the correction from recent measurements fades with lead time.
    pub correction_decay: Duration,
}

impl LoadModel {
    pub fn new(cal: Calendar) -> Self {
        Self {
            cal,
            step: openhems_units::QUARTER_HOUR,
            weeks: 4,
            holidays: Vec::new(),
            correction_decay: Duration::from_secs(3 * 3600),
        }
    }

    pub fn day_type(&self, t: Timestamp) -> DayType {
        let d = self.cal.date(t);
        if self.holidays.contains(&d) {
            return DayType::Sunday;
        }
        match self.cal.weekday(t) {
            6 => DayType::Saturday,
            7 => DayType::Sunday,
            _ => DayType::Workday,
        }
    }

    fn slot(&self, t: Timestamp) -> usize {
        (u64::from(self.cal.minute_of_day(t)) * 60 / self.step.as_secs()) as usize
    }

    fn slots(&self) -> usize {
        (86_400 / self.step.as_secs()) as usize
    }

    /// Forecast over `horizon` from `history` (mean power per interval of the base load
    /// without controllable devices).
    pub fn forecast(
        &self,
        history: &[(Interval, Power)],
        now: Timestamp,
        horizon: Interval,
    ) -> Result<Forecast<Power>, Error> {
        let n = self.slots();
        let since =
            openhems_units::interval::sub(now, Duration::from_secs(u64::from(self.weeks) * 7 * 86_400));
        let mut buckets: Vec<Vec<f64>> = vec![Vec::new(); 3 * n];
        let idx = |dt: DayType| match dt {
            DayType::Workday => 0,
            DayType::Saturday => 1,
            DayType::Sunday => 2,
        };
        let mut all = Vec::new();
        for (i, p) in history.iter().filter(|(i, _)| i.start >= since && i.end <= now) {
            let t = i.midpoint();
            buckets[idx(self.day_type(t)) * n + self.slot(t)].push(p.w());
            all.push(p.w());
        }
        if all.len() < 24 {
            return Err(Error::NoHistory(format!("{} base load samples", all.len())));
        }
        for b in &mut buckets {
            b.sort_by(f64::total_cmp);
        }
        all.sort_by(f64::total_cmp);
        let q = |v: &[f64], p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
        let profile = |t: Timestamp| -> (f64, f64, f64) {
            let b = &buckets[idx(self.day_type(t)) * n + self.slot(t)];
            // Neighbouring slots help when the history is short.
            let v: Vec<f64> = if b.len() >= 3 {
                b.clone()
            } else {
                let s = self.slot(t);
                let d = idx(self.day_type(t));
                let mut v: Vec<f64> = [s.wrapping_sub(1) % n, s, (s + 1) % n]
                    .iter()
                    .flat_map(|x| buckets[d * n + x].iter().copied())
                    .collect();
                if v.len() < 3 {
                    v = all.clone();
                }
                v.sort_by(f64::total_cmp);
                v
            };
            (q(&v, 0.5), q(&v, 0.1), q(&v, 0.9))
        };

        // Correction from the last two hours: ratio of measured to profile.
        let recent_start = openhems_units::interval::sub(now, Duration::from_secs(7200));
        let recent: Vec<&(Interval, Power)> = history
            .iter()
            .filter(|(i, _)| i.start >= recent_start && i.end <= now)
            .collect();
        let ratio = if recent.is_empty() {
            1.0
        } else {
            let measured: f64 = recent.iter().map(|(_, p)| p.w()).sum::<f64>() / recent.len() as f64;
            let expected: f64 =
                recent.iter().map(|(i, _)| profile(i.midpoint()).0).sum::<f64>() / recent.len() as f64;
            if expected > 1.0 {
                (measured / expected).clamp(0.5, 2.0)
            } else {
                1.0
            }
        };

        let points = horizon
            .steps(self.step)
            .into_iter()
            .map(|s| {
                let (p50, p10, p90) = profile(s.midpoint());
                let lead = (s.start.as_second() - now.as_second()).max(0) as f64;
                let k = 1.0 + (ratio - 1.0) * (-lead / self.correction_decay.as_secs_f64()).exp();
                ForecastPoint {
                    interval: s,
                    p50: Power::watts(p50 * k),
                    p10: Some(Power::watts(p10 * k)),
                    p90: Some(Power::watts(p90 * k)),
                }
            })
            .collect();
        Ok(Forecast::new("load:profile", now, points))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_follows_day_type_and_recent_level() {
        let cal = Calendar::utc();
        let m = LoadModel::new(cal);
        let step = Duration::from_secs(900);
        let start: Timestamp = "2026-11-02T00:00:00Z".parse().unwrap(); // Monday
        let now: Timestamp = "2026-11-30T00:00:00Z".parse().unwrap();
        let history: Vec<(Interval, Power)> = Interval::new(start, now)
            .steps(step)
            .into_iter()
            .map(|i| {
                let wd = cal_weekday(i.start);
                let hour = (i.start.as_second() / 3600) % 24;
                let w = if wd >= 6 {
                    600.0
                } else if (7..9).contains(&hour) {
                    1500.0
                } else {
                    300.0
                };
                (i, Power::watts(w))
            })
            .collect();
        let f = m
            .forecast(
                &history,
                now,
                Interval::starting(now, Duration::from_secs(2 * 86_400)),
            )
            .unwrap();
        // Monday 07:30
        assert_eq!(
            f.at("2026-11-30T07:30:00Z".parse().unwrap()).unwrap().p50,
            Power::watts(1500.0)
        );
        assert_eq!(
            f.at("2026-11-30T12:00:00Z".parse().unwrap()).unwrap().p50,
            Power::watts(300.0)
        );

        // Recent level twice the profile: the near term follows, later fades out.
        let mut h2 = history.clone();
        for (i, p) in h2.iter_mut() {
            if i.start >= "2026-11-29T22:00:00Z".parse::<Timestamp>().unwrap() {
                *p = Power::watts(1200.0);
            }
        }
        let f = m
            .forecast(&h2, now, Interval::starting(now, Duration::from_secs(86_400)))
            .unwrap();
        let first = f.points[0].p50.w();
        let late = f.at("2026-11-30T20:00:00Z".parse().unwrap()).unwrap().p50.w();
        assert!(first > 550.0, "{first}");
        assert!((late - 300.0).abs() < 20.0, "{late}");
    }

    fn cal_weekday(t: Timestamp) -> u8 {
        Calendar::utc().weekday(t)
    }
}
