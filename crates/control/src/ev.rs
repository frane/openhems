//! Charging control for one charge point: modes, start/stop hysteresis, current and phase
//! selection (requirements R-4.12–R-4.14).

use core::time::Duration;

use jiff::Timestamp;
use openhems_units::{Current, Power, Voltage};
use serde::{Deserialize, Serialize};

use crate::modes::ChargeMode;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvConfig {
    pub min_current: Current,
    pub max_current: Current,
    pub voltage: Voltage,
    /// Phases with the contactor closed for three-phase charging (1 or 3).
    pub max_phases: u8,
    pub phase_switching: bool,
    pub phase_switch_interval: Duration,
    /// Surplus must stay above the start power this long before charging starts.
    pub enable_delay: Duration,
    /// Surplus must stay below the stop power this long before charging stops.
    pub disable_delay: Duration,
    /// Grid import tolerated while charging on surplus before stopping (W).
    pub import_tolerance: Power,
    /// Current resolution of the charger.
    pub current_step: f64,
}

impl Default for EvConfig {
    fn default() -> Self {
        Self {
            min_current: Current::amps(6.0),
            max_current: Current::amps(16.0),
            voltage: Voltage::NOMINAL_EU,
            max_phases: 3,
            phase_switching: false,
            phase_switch_interval: Duration::from_secs(600),
            enable_delay: Duration::from_secs(60),
            disable_delay: Duration::from_secs(180),
            import_tolerance: Power::watts(200.0),
            current_step: 1.0,
        }
    }
}

impl EvConfig {
    pub fn min_power(&self, phases: u8) -> Power {
        Power::from_current(self.min_current, self.voltage, phases)
    }
    pub fn max_power(&self, phases: u8) -> Power {
        Power::from_current(self.max_current, self.voltage, phases)
    }
}

/// What the charger should do.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvTarget {
    pub enabled: bool,
    pub current: Current,
    pub phases: u8,
    pub power: Power,
    pub reason: &'static str,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EvState {
    pub charging: bool,
    pub phases: u8,
    pub last_phase_switch: Option<Timestamp>,
    pub above_since: Option<Timestamp>,
    pub below_since: Option<Timestamp>,
}

pub struct Inputs {
    pub mode: ChargeMode,
    pub connected: bool,
    /// Power the plan wants for this step (W).
    pub plan: Power,
    /// Power available from surplus for this charger, including what it draws now.
    pub surplus: Power,
    /// Hard cap from load management or grid limits, if any.
    pub cap: Option<Power>,
    /// The vehicle reports full or the goal is reached.
    pub full: bool,
}

fn elapsed(since: Option<Timestamp>, now: Timestamp) -> Duration {
    since.map_or(Duration::ZERO, |s| {
        Duration::from_secs((now.as_second() - s.as_second()).max(0) as u64)
    })
}

impl EvState {
    fn choose_phases(&mut self, cfg: &EvConfig, want: Power, now: Timestamp) -> u8 {
        if self.phases == 0 {
            self.phases = cfg.max_phases;
        }
        if !cfg.phase_switching || cfg.max_phases == 1 {
            self.phases = cfg.max_phases;
            return self.phases;
        }
        let can_switch = elapsed(self.last_phase_switch, now) >= cfg.phase_switch_interval
            || self.last_phase_switch.is_none();
        let want_phases = if self.phases == 3 && want < cfg.min_power(3) * 0.95 {
            1
        } else if self.phases == 1 && want > cfg.max_power(1) * 1.05 && want >= cfg.min_power(3) {
            3
        } else {
            self.phases
        };
        if want_phases != self.phases && can_switch {
            self.phases = want_phases;
            self.last_phase_switch = Some(now);
        }
        self.phases
    }

    fn target(&self, cfg: &EvConfig, power: Power, phases: u8, reason: &'static str) -> EvTarget {
        let raw = power.to_current(cfg.voltage, phases).a();
        let stepped = (raw / cfg.current_step).floor() * cfg.current_step;
        let current = Current::amps(stepped.clamp(cfg.min_current.a(), cfg.max_current.a()));
        EvTarget {
            enabled: true,
            current,
            phases,
            power: Power::from_current(current, cfg.voltage, phases),
            reason,
        }
    }

    fn off(&mut self, reason: &'static str) -> EvTarget {
        self.above_since = None;
        self.below_since = None;
        self.idle(reason)
    }

    /// Not charging, but keep the hysteresis timers running.
    fn idle(&mut self, reason: &'static str) -> EvTarget {
        self.charging = false;
        self.below_since = None;
        EvTarget {
            enabled: false,
            current: Current::ZERO,
            phases: self.phases.max(1),
            power: Power::ZERO,
            reason,
        }
    }

    pub fn step(&mut self, cfg: &EvConfig, inp: &Inputs, now: Timestamp) -> EvTarget {
        if !inp.connected {
            return self.off("not_connected");
        }
        if inp.full {
            return self.off("goal_reached");
        }
        let cap = inp.cap.unwrap_or(Power::watts(f64::INFINITY));
        let min_any = cfg.min_power(if cfg.phase_switching { 1 } else { cfg.max_phases });
        if cap < min_any {
            return self.off("limit_below_minimum");
        }
        let solar_wish = |s: &mut Self, extra: Power| -> Option<Power> {
            // Hysteresis on the surplus available for charging.
            let avail = inp.surplus + extra;
            let start_at = min_any;
            let stop_at = min_any - cfg.import_tolerance;
            if s.charging {
                if avail < stop_at {
                    s.below_since.get_or_insert(now);
                    if elapsed(s.below_since, now) >= cfg.disable_delay {
                        return None;
                    }
                } else {
                    s.below_since = None;
                }
                Some(avail.max(min_any))
            } else {
                if avail >= start_at {
                    s.above_since.get_or_insert(now);
                    if elapsed(s.above_since, now) >= cfg.enable_delay {
                        s.above_since = None;
                        return Some(avail);
                    }
                } else {
                    s.above_since = None;
                }
                None
            }
        };
        let (want, reason) = match inp.mode {
            ChargeMode::Off => return self.off("mode_off"),
            ChargeMode::Now => (cfg.max_power(cfg.max_phases), "mode_now"),
            ChargeMode::MinSolar => {
                let extra = solar_wish(self, Power::ZERO).unwrap_or(min_any);
                (extra.max(min_any), "min_plus_solar")
            }
            ChargeMode::Solar => match solar_wish(self, Power::ZERO) {
                Some(p) => (p, "solar"),
                None => {
                    return self.idle(if self.charging {
                        "surplus_gone"
                    } else {
                        "waiting_for_surplus"
                    });
                }
            },
            ChargeMode::Plan => {
                if inp.plan.w() >= min_any.w() * 0.5 {
                    // Plan charging: surplus on top of the plan.
                    let surplus = (inp.surplus - inp.plan).max(Power::ZERO);
                    (inp.plan.max(min_any) + surplus, "plan")
                } else {
                    match solar_wish(self, Power::ZERO) {
                        Some(p) => (p, "solar"),
                        None => return self.idle("plan_idle"),
                    }
                }
            }
        };
        let want = want.min(cap);
        let phases = self.choose_phases(cfg, want, now);
        if want < cfg.min_power(phases) * 0.999 && phases == 1 && cap < cfg.min_power(1) {
            return self.off("limit_below_minimum");
        }
        self.charging = true;
        let mut t = self.target(cfg, want, phases, reason);
        if t.power > cap {
            // Stepping and clamping must never exceed the cap.
            let a = (cap.to_current(cfg.voltage, phases).a() / cfg.current_step).floor() * cfg.current_step;
            t.current = Current::amps(a.max(cfg.min_current.a()));
            t.power = Power::from_current(t.current, cfg.voltage, phases);
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: u64) -> Timestamp {
        openhems_units::interval::add("2026-11-30T10:00:00Z".parse().unwrap(), Duration::from_secs(s))
    }

    fn inp(mode: ChargeMode, surplus: f64) -> Inputs {
        Inputs {
            mode,
            connected: true,
            plan: Power::ZERO,
            surplus: Power::watts(surplus),
            cap: None,
            full: false,
        }
    }

    #[test]
    fn solar_hysteresis() {
        let cfg = EvConfig::default();
        let mut s = EvState::default();
        // Enough surplus, but only after the enable delay.
        assert!(!s.step(&cfg, &inp(ChargeMode::Solar, 5000.0), at(0)).enabled);
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 5000.0), at(61));
        assert!(t.enabled);
        assert_eq!(t.current, Current::amps(7.0));
        // A cloud: keeps charging at minimum during the disable delay.
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 2000.0), at(100));
        assert!(t.enabled && t.current == Current::amps(6.0));
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 2000.0), at(281));
        assert!(!t.enabled);
        assert_eq!(t.reason, "surplus_gone");
    }

    #[test]
    fn phase_switching_with_interval() {
        let cfg = EvConfig {
            phase_switching: true,
            ..EvConfig::default()
        };
        let mut s = EvState::default();
        // Minimum at once, surplus after the enable delay.
        let t = s.step(&cfg, &inp(ChargeMode::MinSolar, 2500.0), at(0));
        assert_eq!(t.phases, 1);
        assert_eq!(t.current, Current::amps(6.0));
        let t = s.step(&cfg, &inp(ChargeMode::MinSolar, 2500.0), at(61));
        assert_eq!(t.current, Current::amps(10.0));
        // More surplus, but the switch interval has not passed.
        let t = s.step(&cfg, &inp(ChargeMode::MinSolar, 8000.0), at(300));
        assert_eq!(t.phases, 1);
        assert_eq!(t.current, Current::amps(16.0));
        let t = s.step(&cfg, &inp(ChargeMode::MinSolar, 8000.0), at(601));
        assert_eq!(t.phases, 3);
        assert_eq!(t.current, Current::amps(11.0));
    }

    #[test]
    fn plan_cap_and_now() {
        let cfg = EvConfig::default();
        let mut s = EvState::default();
        let mut i = inp(ChargeMode::Plan, 0.0);
        i.plan = Power::watts(11_000.0);
        i.cap = Some(Power::watts(6000.0));
        let t = s.step(&cfg, &i, at(0));
        assert_eq!(t.current, Current::amps(8.0));
        assert!(t.power.w() <= 6000.0);
        i.cap = Some(Power::watts(3000.0));
        assert!(!s.step(&cfg, &i, at(1)).enabled);
        let t = s.step(&cfg, &inp(ChargeMode::Now, 0.0), at(2));
        assert_eq!(t.current, Current::amps(16.0));
        let mut full = inp(ChargeMode::Now, 0.0);
        full.full = true;
        assert!(!s.step(&cfg, &full, at(3)).enabled);
    }
}
