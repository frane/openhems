//! Charging control for one charge point: modes, start/stop hysteresis, solar share,
//! battery support, phase switching, welcome charge and keep-alives
//! (requirements R-4.12–R-4.14).
//!
//! Phase switching follows what keeps contactors and vehicles happy:
//! - scale up only after the surplus covered the three-phase minimum for the enable delay,
//!   and drop to the minimum current in the same step so the one-phase current is never
//!   applied to three phases;
//! - scale down only when one phase is sustainable; otherwise stop through the disable
//!   delay instead of switching twice;
//! - a stopped charger picks its phases right before it starts;
//! - after a switch, measurements and the vehicle need a moment: the target is held for
//!   the settle time.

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
    /// Surplus must stay above the start power this long before charging starts (and
    /// before scaling up to three phases).
    pub enable_delay: Duration,
    /// Surplus must stay below the stop power this long before charging stops (and
    /// before scaling down to one phase).
    pub disable_delay: Duration,
    /// Grid import tolerated while charging on surplus before stopping (W).
    pub import_tolerance: Power,
    /// Current resolution of the charger (1 A for most, 0.1 A or finer for some).
    pub current_step: f64,
    /// Share of the minimum charging power that has to come from surplus (1 = all of it,
    /// 0.5 = half may come from the grid).
    pub solar_share: f64,
    /// After a phase switch, hold the target this long (contactors, vehicle, meters).
    pub phase_settle: Duration,
    /// Some vehicles sleep unless charging is enabled when they are plugged in.
    pub welcome_charge: bool,
    pub welcome_duration: Duration,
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
            solar_share: 1.0,
            phase_settle: Duration::from_secs(60),
            welcome_charge: false,
            welcome_duration: Duration::from_secs(60),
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
    /// Surplus needed to start on `phases`.
    pub fn start_power(&self, phases: u8) -> Power {
        self.min_power(phases) * self.solar_share.clamp(0.0, 1.0)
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
    /// When the three-phase minimum started to be covered (scale-up timer).
    pub up_since: Option<Timestamp>,
    /// When the three-phase minimum stopped being covered (scale-down timer).
    pub down_since: Option<Timestamp>,
    pub connected: bool,
    pub welcome_until: Option<Timestamp>,
    /// Last target, held while a phase switch settles.
    #[serde(skip)]
    pub last: Option<EvTarget>,
}

#[derive(Clone, Debug, Default)]
pub struct Inputs {
    pub mode: ChargeMode,
    pub connected: bool,
    /// Power the plan wants for this step (W).
    pub plan: Power,
    /// Power available from surplus for this charger, including what it draws now.
    pub surplus: Power,
    /// Hard cap from load management or grid limits, if any.
    pub cap: Option<Power>,
    /// The vehicle reports full, the goal is reached or the session limit is met.
    pub full: bool,
    /// Charge at full power regardless of surplus (minimum SoC not reached, price or CO₂
    /// below the configured limit).
    pub fast: bool,
    /// Do not draw surplus now (feeding in pays more than the configured limit).
    pub export_priority: bool,
    /// The home battery may hold charging at minimum power instead of stopping.
    pub battery_hold: bool,
    /// The home battery may start charging without surplus.
    pub battery_start: bool,
    /// The vehicle is preconditioning: keep the minimum so the climate keeps running.
    pub climate: bool,
    /// Phases seen drawing current (after a restart the switch position is unknown).
    pub measured_phases: Option<u8>,
    /// Extra room for vehicles that draw less than offered (they would otherwise be
    /// throttled step by step).
    pub headroom: Power,
}

fn elapsed(since: Option<Timestamp>, now: Timestamp) -> Duration {
    since.map_or(Duration::ZERO, |s| {
        Duration::from_secs((now.as_second() - s.as_second()).max(0) as u64)
    })
}

impl EvState {
    /// Whether a phase switch is still settling.
    pub fn settling(&self, cfg: &EvConfig, now: Timestamp) -> bool {
        self.last_phase_switch
            .is_some_and(|t| elapsed(Some(t), now) < cfg.phase_settle)
    }

    fn switch_allowed(&self, cfg: &EvConfig, now: Timestamp) -> bool {
        self.last_phase_switch.is_none() || elapsed(self.last_phase_switch, now) >= cfg.phase_switch_interval
    }

    fn set_phases(&mut self, p: u8, now: Timestamp) -> bool {
        if p != self.phases {
            self.phases = p;
            self.last_phase_switch = Some(now);
            self.up_since = None;
            self.down_since = None;
            true
        } else {
            false
        }
    }

    /// Phases to start on, chosen right before charging starts.
    fn start_phases(&mut self, cfg: &EvConfig, avail: Power, now: Timestamp) {
        if !cfg.phase_switching || cfg.max_phases == 1 {
            self.phases = cfg.max_phases;
            return;
        }
        let want = if avail >= cfg.start_power(3) && avail > cfg.max_power(1) {
            3
        } else {
            1
        };
        if self.phases == 0 {
            self.phases = want;
        } else if self.switch_allowed(cfg, now) {
            self.set_phases(want, now);
        }
    }

    /// Phases while charging. Returns whether a switch to more phases happened now.
    fn running_phases(&mut self, cfg: &EvConfig, avail: Power, may_stop: bool, now: Timestamp) -> bool {
        if !cfg.phase_switching || cfg.max_phases == 1 {
            self.phases = cfg.max_phases;
            return false;
        }
        if self.phases == 3 {
            let short = avail < cfg.min_power(3) - cfg.import_tolerance;
            // Scaling down helps only if one phase is sustainable; otherwise the stop
            // timer decides (one switch instead of two).
            let one_phase_ok = !may_stop || avail >= cfg.start_power(1);
            if short && one_phase_ok {
                self.down_since.get_or_insert(now);
                if elapsed(self.down_since, now) >= cfg.disable_delay && self.switch_allowed(cfg, now) {
                    self.set_phases(1, now);
                }
            } else if !short {
                // The timer keeps running through a short cloud only while still short.
                self.down_since = None;
            }
            false
        } else {
            let more = avail > cfg.max_power(1) && avail >= cfg.start_power(3);
            if more {
                self.up_since.get_or_insert(now);
                if elapsed(self.up_since, now) >= cfg.enable_delay && self.switch_allowed(cfg, now) {
                    return self.set_phases(3, now);
                }
            } else {
                self.up_since = None;
            }
            false
        }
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
        self.up_since = None;
        self.down_since = None;
        self.idle(reason)
    }

    /// Not charging, but keep the hysteresis timers running.
    fn idle(&mut self, reason: &'static str) -> EvTarget {
        self.charging = false;
        self.below_since = None;
        let t = EvTarget {
            enabled: false,
            current: Current::ZERO,
            phases: self.phases.max(1),
            power: Power::ZERO,
            reason,
        };
        self.last = Some(t);
        t
    }

    pub fn step(&mut self, cfg: &EvConfig, inp: &Inputs, now: Timestamp) -> EvTarget {
        // Connection edges: welcome charge for vehicles that sleep otherwise.
        if inp.connected && !self.connected && cfg.welcome_charge {
            self.welcome_until = Some(openhems_units::interval::add(now, cfg.welcome_duration));
        }
        if !inp.connected {
            self.welcome_until = None;
        }
        self.connected = inp.connected;
        if self.phases == 0
            && let Some(m) = inp.measured_phases
        {
            // After a restart: more than one phase drawing means the contactor is on three.
            self.phases = if m > 1 { 3 } else { 1 }.min(cfg.max_phases.max(1));
        }

        if !inp.connected {
            return self.off("not_connected");
        }
        if inp.full && !inp.climate {
            return self.off("goal_reached");
        }
        let cap = inp.cap.unwrap_or(Power::watts(f64::INFINITY));
        let min_any = cfg.min_power(if cfg.phase_switching { 1 } else { cfg.max_phases });
        if cap < min_any {
            return self.off("limit_below_minimum");
        }
        // Hold the target while a phase switch settles (measurements drop, the vehicle
        // re-negotiates).
        if self.charging
            && self.settling(cfg, now)
            && let Some(last) = self.last
        {
            let mut t = last;
            if t.power > cap {
                t = self.target(cfg, cap, t.phases, t.reason);
            }
            return t;
        }
        let welcome = self
            .welcome_until
            .is_some_and(|u| now.as_second() < u.as_second());
        if !welcome
            && self.welcome_until.take().is_some()
            && self.last.is_some_and(|l| l.reason == "welcome_charge")
        {
            // A session the welcome charge started is not surplus charging: decide afresh.
            self.charging = false;
        }
        if welcome
            && matches!(
                inp.mode,
                ChargeMode::Solar | ChargeMode::Boost | ChargeMode::Plan | ChargeMode::MinSolar
            )
        {
            if self.phases == 0 {
                self.phases = if cfg.phase_switching { 1 } else { cfg.max_phases };
            }
            self.charging = true;
            let t = self.target(
                cfg,
                cfg.min_power(self.phases).min(cap),
                self.phases,
                "welcome_charge",
            );
            self.last = Some(t);
            return t;
        }

        let avail_raw = inp.surplus + inp.headroom;
        // Surplus-only charging: start/stop with hysteresis on the solar share.
        let solar = |s: &mut Self, may_stop: bool| -> Option<Power> {
            let avail = avail_raw;
            if s.charging {
                let p = if s.phases == 0 { cfg.max_phases } else { s.phases };
                // With phase switching the stop is judged on one phase: a pending scale
                // down comes first.
                let p_stop = if cfg.phase_switching { 1 } else { p };
                let stop_at = cfg.start_power(p_stop) - cfg.import_tolerance;
                if avail < stop_at && may_stop {
                    s.below_since.get_or_insert(now);
                    if elapsed(s.below_since, now) >= cfg.disable_delay {
                        return None;
                    }
                } else {
                    s.below_since = None;
                }
                Some(avail.max(cfg.min_power(p)))
            } else {
                let start_on = if cfg.phase_switching { 1 } else { cfg.max_phases };
                if avail >= cfg.start_power(start_on) || inp.battery_start {
                    s.above_since.get_or_insert(now);
                    if elapsed(s.above_since, now) >= cfg.enable_delay || inp.battery_start {
                        s.above_since = None;
                        s.start_phases(cfg, avail, now);
                        return Some(avail.max(cfg.min_power(s.phases)));
                    }
                } else {
                    s.above_since = None;
                }
                None
            }
        };
        let may_stop = !inp.battery_hold && !inp.climate;
        let (want, reason) = match inp.mode {
            ChargeMode::Off => return self.off("mode_off"),
            _ if inp.fast => {
                if !self.charging {
                    self.start_phases(cfg, cfg.max_power(cfg.max_phases), now);
                }
                (cfg.max_power(cfg.max_phases), "fast")
            }
            ChargeMode::Now => {
                if !self.charging {
                    self.start_phases(cfg, cfg.max_power(cfg.max_phases), now);
                }
                (cfg.max_power(cfg.max_phases), "mode_now")
            }
            _ if inp.export_priority && !inp.climate => {
                if inp.mode == ChargeMode::MinSolar {
                    // Feed in as much as possible: one phase at the minimum.
                    if cfg.phase_switching && self.switch_allowed(cfg, now) {
                        self.set_phases(1, now);
                    }
                    (cfg.min_power(self.phases.max(1)), "export_priority")
                } else {
                    return self.off("export_priority");
                }
            }
            ChargeMode::MinSolar => {
                if !self.charging {
                    self.start_phases(cfg, avail_raw, now);
                }
                let p = solar(self, false).unwrap_or(min_any);
                (p.max(min_any), "min_plus_solar")
            }
            ChargeMode::Solar | ChargeMode::Boost => match solar(self, may_stop) {
                Some(p) => (
                    p,
                    if inp.battery_hold && avail_raw < cfg.start_power(self.phases.max(1)) {
                        "battery_support"
                    } else {
                        "solar"
                    },
                ),
                None if inp.climate => {
                    if self.phases == 0 {
                        self.start_phases(cfg, avail_raw, now);
                    }
                    (cfg.min_power(self.phases.max(1)), "climate")
                }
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
                    if !self.charging {
                        self.start_phases(cfg, inp.plan.max(avail_raw), now);
                    }
                    // Plan charging: surplus on top of the plan.
                    let surplus = (inp.surplus - inp.plan).max(Power::ZERO);
                    (inp.plan.max(min_any) + surplus, "plan")
                } else {
                    match solar(self, may_stop) {
                        Some(p) => (p, "solar"),
                        None if inp.climate => (cfg.min_power(self.phases.max(1)), "climate"),
                        None => return self.idle("plan_idle"),
                    }
                }
            }
        };
        let want = want.min(cap);
        let surplus_mode = matches!(
            inp.mode,
            ChargeMode::Solar | ChargeMode::Boost | ChargeMode::MinSolar | ChargeMode::Plan
        ) && !inp.fast
            && reason != "plan";
        let scaled_up = if self.charging {
            if surplus_mode {
                self.running_phases(
                    cfg,
                    avail_raw.min(cap),
                    may_stop && matches!(inp.mode, ChargeMode::Solar | ChargeMode::Boost),
                    now,
                )
            } else if cfg.phase_switching
                && self.phases == 1
                && cfg.max_phases == 3
                && want > cfg.max_power(1)
                && self.switch_allowed(cfg, now)
            {
                self.set_phases(3, now)
            } else {
                false
            }
        } else {
            false
        };
        if self.phases == 0 {
            self.phases = cfg.max_phases;
        }
        let phases = self.phases;
        if cap < cfg.min_power(phases) * 0.999 && phases == 1 {
            return self.off("limit_below_minimum");
        }
        self.charging = true;
        let mut t = if scaled_up {
            // Never apply the one-phase current to three phases: start at the minimum.
            self.target(cfg, cfg.min_power(phases), phases, "phase_switch")
        } else {
            self.target(cfg, want, phases, reason)
        };
        if t.power > cap {
            // Stepping and clamping must never exceed the cap.
            let a = (cap.to_current(cfg.voltage, phases).a() / cfg.current_step).floor() * cfg.current_step;
            t.current = Current::amps(a.max(cfg.min_current.a()));
            t.power = Power::from_current(t.current, cfg.voltage, phases);
        }
        self.last = Some(t);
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
            surplus: Power::watts(surplus),
            ..Inputs::default()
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
    fn solar_share_allows_partial_grid() {
        let cfg = EvConfig {
            solar_share: 0.5,
            ..EvConfig::default()
        };
        let mut s = EvState::default();
        // 3p minimum is 4140 W; half of it from surplus is enough to start.
        s.step(&cfg, &inp(ChargeMode::Solar, 2200.0), at(0));
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 2200.0), at(61));
        assert!(t.enabled);
        assert_eq!(t.current, Current::amps(6.0));
        // Stays on while at least half is covered (less tolerance).
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 1900.0), at(500));
        assert!(t.enabled);
    }

    #[test]
    fn battery_holds_and_starts() {
        let cfg = EvConfig::default();
        let mut s = EvState::default();
        let mut i = inp(ChargeMode::Solar, 0.0);
        i.battery_start = true;
        let t = s.step(&cfg, &i, at(0));
        assert!(t.enabled, "starts from the battery");
        let mut i = inp(ChargeMode::Solar, 500.0);
        i.battery_hold = true;
        let t = s.step(&cfg, &i, at(1000));
        assert!(t.enabled);
        assert_eq!(t.reason, "battery_support");
    }

    #[test]
    fn phase_switching_rules() {
        let cfg = EvConfig {
            phase_switching: true,
            ..EvConfig::default()
        };
        let mut s = EvState::default();
        // Starts on one phase when the surplus does not cover three.
        s.step(&cfg, &inp(ChargeMode::Solar, 2500.0), at(0));
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 2500.0), at(61));
        assert_eq!((t.enabled, t.phases), (true, 1));
        assert_eq!(t.current, Current::amps(10.0));
        // More surplus: scale up after the enable delay, at the minimum current.
        s.step(&cfg, &inp(ChargeMode::Solar, 8000.0), at(700));
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 8000.0), at(761));
        assert_eq!(t.phases, 3);
        assert_eq!(t.current, Current::amps(6.0));
        assert_eq!(t.reason, "phase_switch");
        // While settling the target is held.
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 9000.0), at(780));
        assert_eq!(t.current, Current::amps(6.0));
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 8000.0), at(830));
        assert_eq!(t.current, Current::amps(11.0));
        // Surplus drops below the 3p minimum but 1p is sustainable: scale down after
        // the disable delay and the switch interval.
        s.step(&cfg, &inp(ChargeMode::Solar, 2500.0), at(1400));
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 2500.0), at(1581));
        assert_eq!(t.phases, 1);
        // Too little even for 1p: no switch, the stop timer ends it.
        let mut s = EvState {
            charging: true,
            phases: 3,
            ..EvState::default()
        };
        s.step(&cfg, &inp(ChargeMode::Solar, 300.0), at(0));
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 300.0), at(181));
        assert!(!t.enabled);
        assert_eq!(s.phases, 3, "no pointless switch before stopping");
    }

    #[test]
    fn welcome_climate_fast_export() {
        let cfg = EvConfig {
            welcome_charge: true,
            ..EvConfig::default()
        };
        let mut s = EvState::default();
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 0.0), at(0));
        assert_eq!((t.enabled, t.reason), (true, "welcome_charge"));
        let t = s.step(&cfg, &inp(ChargeMode::Solar, 0.0), at(61));
        assert!(!t.enabled);
        let mut i = inp(ChargeMode::Solar, 0.0);
        i.climate = true;
        assert_eq!(s.step(&cfg, &i, at(62)).reason, "climate");
        let mut i = inp(ChargeMode::Solar, 0.0);
        i.fast = true;
        assert_eq!(s.step(&cfg, &i, at(63)).current, Current::amps(16.0));
        let mut i = inp(ChargeMode::Solar, 9000.0);
        i.export_priority = true;
        assert!(!s.step(&cfg, &i, at(64)).enabled);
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

    #[test]
    fn restart_adopts_measured_phases() {
        let cfg = EvConfig {
            phase_switching: true,
            ..EvConfig::default()
        };
        // Fast charging wants three phases whatever the restart found.
        let mut s = EvState::default();
        let mut i = inp(ChargeMode::Now, 0.0);
        i.measured_phases = Some(1);
        assert_eq!(s.step(&cfg, &i, at(0)).phases, 3);
        // Minimum charging without surplus wants one phase.
        let mut s = EvState::default();
        let mut i = inp(ChargeMode::MinSolar, 0.0);
        i.measured_phases = Some(3);
        assert_eq!(s.step(&cfg, &i, at(0)).phases, 1);
        // Without switching the measured phases stand.
        let fixed = EvConfig::default();
        let mut s = EvState::default();
        let mut i = inp(ChargeMode::MinSolar, 0.0);
        i.measured_phases = Some(1);
        assert_eq!(s.step(&fixed, &i, at(0)).phases, 3, "fixed three-phase charger");
    }
}
