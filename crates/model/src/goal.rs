//! Owner goals: what must be true by when.

use jiff::Timestamp;
use openhems_units::{Energy, Soc, Temperature};
use serde::{Deserialize, Serialize};

use crate::asset::AssetId;

/// How strictly the planner must meet a goal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Strictness {
    /// Meet it if it pays (only cheap or surplus energy).
    Opportunistic,
    /// Meet it at the lowest cost; a shortfall is heavily penalised.
    #[default]
    Required,
    /// Meet it now at full power, regardless of cost.
    Immediate,
}

/// What a goal asks for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    /// A vehicle (or battery) reaches a state of charge.
    Soc { soc: Soc },
    /// A given amount of energy is delivered (e.g. EV without SoC reading).
    Energy { energy: Energy },
    /// A hot-water tank (or buffer) reaches a temperature.
    Temperature { temperature: Temperature },
    /// An appliance program has completed.
    Completed,
    /// A comfort band is held over the whole window (room temperature).
    ComfortBand { min: Temperature, max: Temperature },
}

/// A goal for one asset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    pub id: String,
    pub asset: AssetId,
    pub target: Target,
    /// Earliest start (default: now).
    #[serde(default)]
    pub not_before: Option<Timestamp>,
    /// Deadline.
    pub by: Timestamp,
    #[serde(default)]
    pub strictness: Strictness,
    /// Cost cap per kWh above which the goal is not pursued (opportunistic goals).
    #[serde(default)]
    pub max_price: Option<openhems_units::Price>,
}

impl Goal {
    pub fn is_active_at(&self, now: Timestamp) -> bool {
        now < self.by && self.not_before.is_none_or(|t| t <= now)
    }
}

/// A recurring goal in local wall-clock time, expanded into concrete goals day by day.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecurringGoal {
    pub id: String,
    pub asset: AssetId,
    pub target: Target,
    /// ISO weekdays 1 = Monday … 7 = Sunday; empty = every day.
    #[serde(default)]
    pub weekdays: Vec<u8>,
    /// Local time `HH:MM`.
    pub at: String,
    #[serde(default)]
    pub strictness: Strictness,
    #[serde(default)]
    pub max_price: Option<openhems_units::Price>,
}

impl RecurringGoal {
    /// Parses `at` into hour and minute.
    pub fn time(&self) -> Option<(i8, i8)> {
        let (h, m) = self.at.split_once(':')?;
        let (h, m): (i8, i8) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
        ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h, m))
    }

    /// The next concrete goal whose deadline lies after `now`.
    pub fn next_after(&self, now: Timestamp, cal: &openhems_units::Calendar) -> Option<Goal> {
        let (h, m) = self.time()?;
        let mut d = cal.date(now);
        for _ in 0..8 {
            let at = cal.at(d, h, m);
            let wd = d.weekday().to_monday_one_offset() as u8;
            if at > now && (self.weekdays.is_empty() || self.weekdays.contains(&wd)) {
                return Some(Goal {
                    id: format!("{}@{}", self.id, d),
                    asset: self.asset.clone(),
                    target: self.target.clone(),
                    not_before: None,
                    by: at,
                    strictness: self.strictness,
                    max_price: self.max_price,
                });
            }
            d = d.tomorrow().ok()?;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_units::Calendar;

    #[test]
    fn recurring_goal_next() {
        let cal = Calendar::named("Europe/Berlin").unwrap();
        let g = RecurringGoal {
            id: "car-morning".into(),
            asset: AssetId::new("car"),
            target: Target::Soc {
                soc: Soc::percent(80.0),
            },
            weekdays: vec![1, 2, 3, 4, 5],
            at: "07:00".into(),
            strictness: Strictness::Required,
            max_price: None,
        };
        // Saturday 2026-11-28 12:00 local → next Monday 07:00 local = 06:00Z
        let now: Timestamp = "2026-11-28T11:00:00Z".parse().unwrap();
        let next = g.next_after(now, &cal).unwrap();
        assert_eq!(next.by, "2026-11-30T06:00:00Z".parse::<Timestamp>().unwrap());
        assert!(next.is_active_at(now));
    }
}
