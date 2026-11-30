//! SG-Ready as a protocol (requirements R-4.6a): dwell times, limits on the blocked state,
//! release to normal, and learning what each state does on the device.

use core::time::Duration;

use jiff::Timestamp;
use openhems_model::SgReady;
use openhems_units::Power;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SgReadyConfig {
    /// Minimum time in a state before changing (compressor protection).
    pub min_dwell: Duration,
    /// Longest single blocked period.
    pub max_block: Duration,
    /// Blocked periods allowed per day.
    pub max_blocks_per_day: u32,
    /// Minimum time between blocked periods.
    pub min_between_blocks: Duration,
    /// Whether state 4 (forced on) may be used.
    pub allow_forced: bool,
    /// Whether state 1 (blocked) may be used at all.
    pub allow_blocked: bool,
}

impl Default for SgReadyConfig {
    fn default() -> Self {
        Self {
            min_dwell: Duration::from_secs(600),
            max_block: Duration::from_secs(2 * 3600),
            max_blocks_per_day: 3,
            min_between_blocks: Duration::from_secs(3600),
            allow_forced: true,
            allow_blocked: false,
        }
    }
}

/// What the device draws in each state, learned from measurements.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Response {
    /// Mean power per state 1–4 and number of samples.
    pub mean: [(f64, u64); 4],
}

impl Response {
    pub fn observe(&mut self, state: SgReady, power: Power) {
        let (m, n) = &mut self.mean[state.number() as usize - 1];
        *n += 1;
        let a = (1.0 / *n as f64).max(0.01);
        *m += a * (power.w() - *m);
    }

    pub fn expected(&self, state: SgReady) -> Option<Power> {
        let (m, n) = self.mean[state.number() as usize - 1];
        (n >= 10).then(|| Power::watts(m))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SgReadyState {
    pub state: SgReady,
    pub since: Option<Timestamp>,
    pub blocks_today: u32,
    pub day: Option<i64>,
    pub last_block_end: Option<Timestamp>,
    pub response: Response,
}

impl Default for SgReadyState {
    fn default() -> Self {
        Self {
            state: SgReady::Normal,
            since: None,
            blocks_today: 0,
            day: None,
            last_block_end: None,
            response: Response::default(),
        }
    }
}

fn secs(a: Timestamp, b: Option<Timestamp>) -> i64 {
    b.map_or(i64::MAX, |b| a.as_second() - b.as_second())
}

impl SgReadyState {
    /// Decides the state to apply given the wanted one. Returns the state and whether it
    /// differs from the current one.
    pub fn step(&mut self, cfg: &SgReadyConfig, want: SgReady, now: Timestamp) -> (SgReady, bool) {
        let day = now.as_second().div_euclid(86_400);
        if self.day != Some(day) {
            self.day = Some(day);
            self.blocks_today = 0;
        }
        let mut want = want;
        if want == SgReady::Forced && !cfg.allow_forced {
            want = SgReady::Recommended;
        }
        if want == SgReady::Blocked {
            let allowed = cfg.allow_blocked
                && (self.state == SgReady::Blocked
                    || (self.blocks_today < cfg.max_blocks_per_day
                        && secs(now, self.last_block_end) >= cfg.min_between_blocks.as_secs() as i64));
            if !allowed {
                want = SgReady::Normal;
            }
        }
        // A block ends after its maximum duration regardless of the dwell time.
        if self.state == SgReady::Blocked && secs(now, self.since) >= cfg.max_block.as_secs() as i64 {
            want = if want == SgReady::Blocked {
                SgReady::Normal
            } else {
                want
            };
            return self.set(want, now);
        }
        if want == self.state {
            return (self.state, false);
        }
        if secs(now, self.since) < cfg.min_dwell.as_secs() as i64 {
            return (self.state, false);
        }
        self.set(want, now)
    }

    fn set(&mut self, s: SgReady, now: Timestamp) -> (SgReady, bool) {
        if s == self.state {
            return (s, false);
        }
        if self.state == SgReady::Blocked {
            self.last_block_end = Some(now);
        }
        if s == SgReady::Blocked {
            self.blocks_today += 1;
        }
        self.state = s;
        self.since = Some(now);
        (s, true)
    }

    /// Release: back to normal operation regardless of dwell times.
    pub fn release(&mut self, now: Timestamp) -> SgReady {
        self.set(SgReady::Normal, now).0
    }
}

/// The SG-Ready state that best realises a planned electrical power.
pub fn state_for(plan_power: Power, rated: Power, surplus: Power, response: &Response) -> SgReady {
    if plan_power.w() <= 1.0 {
        // Surplus alone recommends running.
        return if surplus.w() > 0.3 * rated.w() {
            SgReady::Recommended
        } else {
            SgReady::Normal
        };
    }
    let forced = response.expected(SgReady::Forced).unwrap_or(rated);
    let recommended = response.expected(SgReady::Recommended).unwrap_or(rated * 0.6);
    if plan_power.w() >= (forced.w() + recommended.w()) / 2.0 {
        SgReady::Forced
    } else {
        SgReady::Recommended
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: u64) -> Timestamp {
        openhems_units::interval::add("2026-11-30T00:00:00Z".parse().unwrap(), Duration::from_secs(s))
    }

    #[test]
    fn dwell_and_block_limits() {
        let cfg = SgReadyConfig {
            allow_blocked: true,
            ..SgReadyConfig::default()
        };
        let mut s = SgReadyState::default();
        assert_eq!(
            s.step(&cfg, SgReady::Recommended, at(0)),
            (SgReady::Recommended, true)
        );
        // Too early to change.
        assert_eq!(
            s.step(&cfg, SgReady::Normal, at(300)),
            (SgReady::Recommended, false)
        );
        assert_eq!(s.step(&cfg, SgReady::Blocked, at(700)), (SgReady::Blocked, true));
        // A block ends after two hours.
        assert_eq!(
            s.step(&cfg, SgReady::Blocked, at(700 + 7200)),
            (SgReady::Normal, true)
        );
        // Not again within the minimum gap.
        assert_eq!(
            s.step(&cfg, SgReady::Blocked, at(700 + 7200 + 900)).0,
            SgReady::Normal
        );
        assert_eq!(
            s.step(&cfg, SgReady::Blocked, at(700 + 7200 + 3700)),
            (SgReady::Blocked, true)
        );
        assert_eq!(s.blocks_today, 2);
        assert_eq!(s.release(at(20_000)), SgReady::Normal);
    }

    #[test]
    fn blocked_disallowed_by_default_and_response() {
        let cfg = SgReadyConfig::default();
        let mut s = SgReadyState::default();
        assert_eq!(s.step(&cfg, SgReady::Blocked, at(0)).0, SgReady::Normal);
        let mut r = Response::default();
        for _ in 0..20 {
            r.observe(SgReady::Forced, Power::watts(2800.0));
            r.observe(SgReady::Recommended, Power::watts(1200.0));
        }
        assert_eq!(
            state_for(Power::watts(2500.0), Power::watts(3000.0), Power::ZERO, &r),
            SgReady::Forced
        );
        assert_eq!(
            state_for(Power::watts(1300.0), Power::watts(3000.0), Power::ZERO, &r),
            SgReady::Recommended
        );
        assert_eq!(
            state_for(Power::ZERO, Power::watts(3000.0), Power::watts(1500.0), &r),
            SgReady::Recommended
        );
    }
}
