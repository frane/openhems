//! When to actually write a control point (requirements R-7.2, R-7.3; architecture §5.2).

use core::time::Duration;
use std::collections::BTreeMap;

use jiff::Timestamp;
use openhems_model::{AssetId, Control, Value};
use serde::{Deserialize, Serialize};

/// Rules for one control point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PointPolicy {
    /// Changes smaller than this are not written (in the value's base unit).
    pub deadband: f64,
    pub min_interval: Duration,
    /// Writes per day (flash-backed registers); `None` = unlimited.
    pub daily_budget: Option<u32>,
    /// Tolerance when comparing a read-back.
    pub tolerance: f64,
    /// Re-write the same value at least this often (keep-alive for watchdogs).
    pub refresh: Option<Duration>,
    pub retries: u8,
}

impl Default for PointPolicy {
    fn default() -> Self {
        Self {
            deadband: 0.0,
            min_interval: Duration::from_secs(5),
            daily_budget: None,
            tolerance: 0.0,
            refresh: None,
            retries: 2,
        }
    }
}

impl PointPolicy {
    /// Sensible defaults per control kind.
    pub fn for_control(c: Control) -> Self {
        match c {
            Control::PowerSetpoint | Control::PowerLimit(_) => Self {
                deadband: 100.0,
                min_interval: Duration::from_secs(10),
                tolerance: 100.0,
                ..Self::default()
            },
            Control::CurrentLimit => Self {
                deadband: 0.5,
                min_interval: Duration::from_secs(10),
                tolerance: 0.5,
                ..Self::default()
            },
            Control::Phases => Self {
                min_interval: Duration::from_secs(600),
                ..Self::default()
            },
            Control::SgReady | Control::Switch => Self {
                min_interval: Duration::from_secs(60),
                ..Self::default()
            },
            Control::TemperatureSetpoint(_) => Self {
                deadband: 0.5,
                min_interval: Duration::from_secs(300),
                tolerance: 0.5,
                // Many heat pumps store setpoints in flash.
                daily_budget: Some(96),
                ..Self::default()
            },
            Control::Mode => Self {
                min_interval: Duration::from_secs(30),
                ..Self::default()
            },
            Control::Start => Self {
                min_interval: Duration::from_secs(300),
                ..Self::default()
            },
            Control::TargetSoc => Self {
                deadband: 0.01,
                min_interval: Duration::from_secs(600),
                daily_budget: Some(24),
                ..Self::default()
            },
            Control::Curtailment => Self {
                deadband: 0.02,
                min_interval: Duration::from_secs(10),
                tolerance: 0.02,
                ..Self::default()
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct PointState {
    pub last_written: Option<Value>,
    pub last_write_at: Option<Timestamp>,
    pub day: Option<jiff::civil::Date>,
    pub writes_today: u32,
    pub failures: u8,
    /// Set when the device holds a value we did not write: we pause and report.
    pub conflict: Option<Value>,
    pub conflict_since: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    Write(Value),
    Skip(&'static str),
    /// Another controller changed the value; writing is paused.
    Conflict {
        device: Value,
        ours: Value,
    },
}

/// Policies and state of all control points.
#[derive(Clone, Debug, Default)]
pub struct WritePolicy {
    pub policies: BTreeMap<(AssetId, Control), PointPolicy>,
    pub state: BTreeMap<(AssetId, Control), PointState>,
    /// How long to pause after a conflict before trying again.
    pub conflict_pause: Duration,
}

impl WritePolicy {
    pub fn new() -> Self {
        Self {
            conflict_pause: Duration::from_secs(1800),
            ..Default::default()
        }
    }

    fn policy(&self, key: &(AssetId, Control)) -> PointPolicy {
        self.policies
            .get(key)
            .cloned()
            .unwrap_or_else(|| PointPolicy::for_control(key.1))
    }

    /// Decides whether to write `want`. `device` is the value the device currently reports
    /// for this point, if readable.
    pub fn decide(
        &mut self,
        asset: &AssetId,
        control: Control,
        want: &Value,
        device: Option<&Value>,
        now: Timestamp,
    ) -> Decision {
        let key = (asset.clone(), control);
        let pol = self.policy(&key);
        let st = self.state.entry(key).or_default();
        let today = now.to_zoned_datetime(jiff::tz::TimeZone::UTC).date();
        if st.day != Some(today) {
            st.day = Some(today);
            st.writes_today = 0;
        }

        // Foreign write: the device reports something other than what we wrote, and we did
        // not write recently (a fresh write may not be visible yet).
        if let (Some(ours), Some(dev)) = (&st.last_written, device) {
            // A write may take effect only after the point's own interval (devices or
            // protocols that space writes hold a change back until then).
            let settle = 30 + pol.min_interval.as_secs() as i64;
            let settled = st
                .last_write_at
                .is_none_or(|t| now.as_second() - t.as_second() > settle);
            if settled && !dev.close_to(ours, pol.tolerance) && st.conflict.is_none() {
                st.conflict = Some(dev.clone());
                st.conflict_since = Some(now);
            }
        }
        if let (Some(c), Some(since)) = (&st.conflict, st.conflict_since) {
            if now.as_second() - since.as_second() < self.conflict_pause.as_secs() as i64 {
                return Decision::Conflict {
                    device: c.clone(),
                    ours: st.last_written.clone().unwrap_or(want.clone()),
                };
            }
            // Pause over: take control again from the device's current value.
            st.conflict = None;
            st.conflict_since = None;
            st.last_written = device.cloned();
        }

        let since_last = st.last_write_at.map(|t| now.as_second() - t.as_second());
        let unchanged = st
            .last_written
            .as_ref()
            .is_some_and(|l| l.close_to(want, pol.deadband))
            && device.is_none_or(|d| d.close_to(want, pol.tolerance.max(pol.deadband)));
        if unchanged {
            if let (Some(r), Some(s)) = (pol.refresh, since_last)
                && s >= r.as_secs() as i64
            {
                // Keep-alive within the budget.
                if pol.daily_budget.is_none_or(|b| st.writes_today < b) {
                    return Decision::Write(want.clone());
                }
            }
            return Decision::Skip("unchanged");
        }
        if since_last.is_some_and(|s| s < pol.min_interval.as_secs() as i64) {
            return Decision::Skip("min_interval");
        }
        if pol.daily_budget.is_some_and(|b| st.writes_today >= b) {
            return Decision::Skip("daily_budget");
        }
        Decision::Write(want.clone())
    }

    /// Reports a write result; `read_back` is the value read after writing.
    pub fn written(&mut self, asset: &AssetId, control: Control, value: &Value, ok: bool, now: Timestamp) {
        let key = (asset.clone(), control);
        let st = self.state.entry(key).or_default();
        st.last_write_at = Some(now);
        st.writes_today += 1;
        if ok {
            st.last_written = Some(value.clone());
            st.failures = 0;
        } else {
            st.failures = st.failures.saturating_add(1);
        }
    }

    /// Whether a point failed more often than its retries allow.
    pub fn exhausted(&self, asset: &AssetId, control: Control) -> bool {
        let key = (asset.clone(), control);
        let pol = self.policy(&key);
        self.state.get(&key).is_some_and(|s| s.failures > pol.retries)
    }

    /// Forgets what we wrote (after release on shutdown or when the device restarted).
    pub fn forget(&mut self, asset: &AssetId) {
        self.state.retain(|(a, _), _| a != asset);
    }

    /// Control points we have written and not released (for release on shutdown).
    pub fn held(&self) -> Vec<(AssetId, Control)> {
        self.state
            .iter()
            .filter(|(_, s)| s.last_written.is_some())
            .map(|(k, _)| k.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_units::{Power, Temperature};

    fn t(s: u64) -> Timestamp {
        openhems_units::interval::add("2026-11-30T10:00:00Z".parse().unwrap(), Duration::from_secs(s))
    }

    #[test]
    fn deadband_interval_budget() {
        let mut w = WritePolicy::new();
        let a = AssetId::new("bat");
        let c = Control::PowerSetpoint;
        let v = |x| Value::Power(Power::watts(x));
        assert_eq!(
            w.decide(&a, c, &v(1000.0), None, t(0)),
            Decision::Write(v(1000.0))
        );
        w.written(&a, c, &v(1000.0), true, t(0));
        assert_eq!(
            w.decide(&a, c, &v(1050.0), Some(&v(1000.0)), t(20)),
            Decision::Skip("unchanged")
        );
        assert_eq!(
            w.decide(&a, c, &v(2000.0), Some(&v(1000.0)), t(5)),
            Decision::Skip("min_interval")
        );
        assert_eq!(
            w.decide(&a, c, &v(2000.0), Some(&v(1000.0)), t(20)),
            Decision::Write(v(2000.0))
        );

        let s = Control::TemperatureSetpoint(openhems_model::TempRole::HotWater);
        let tv = |x| Value::Temperature(Temperature::celsius(x));
        for i in 0..96u64 {
            let x = 45.0 + (i % 2) as f64 * 5.0;
            assert!(
                matches!(w.decide(&a, s, &tv(x), None, t(i * 400)), Decision::Write(_)),
                "{i}"
            );
            w.written(&a, s, &tv(x), true, t(i * 400));
        }
        // 96 writes spent within the same UTC day.
        assert_eq!(
            w.decide(&a, s, &tv(52.0), None, t(96 * 400)),
            Decision::Skip("daily_budget")
        );
    }

    #[test]
    fn foreign_write_pauses() {
        let mut w = WritePolicy::new();
        let a = AssetId::new("wb");
        let c = Control::CurrentLimit;
        let v = |x| Value::Current(openhems_units::Current::amps(x));
        w.written(&a, c, &v(16.0), true, t(0));
        // Someone set 10 A.
        let d = w.decide(&a, c, &v(16.0), Some(&v(10.0)), t(60));
        assert!(matches!(d, Decision::Conflict { .. }));
        assert!(matches!(
            w.decide(&a, c, &v(16.0), Some(&v(10.0)), t(600)),
            Decision::Conflict { .. }
        ));
        // After the pause we take over again.
        assert_eq!(
            w.decide(&a, c, &v(16.0), Some(&v(10.0)), t(60 + 1800)),
            Decision::Write(v(16.0))
        );
    }
}
