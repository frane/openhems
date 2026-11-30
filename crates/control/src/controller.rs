//! The control cycle (architecture §5.1): from the live state, the plan and the modes to the
//! commands for this cycle.

use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use openhems_grid::{Claim, allocate};
use openhems_model::{
    Asset, AssetId, AssetKind, Capability, Channel, Command, ConsumptionControl, Control, Direction, Origin,
    Phase, Reason, SgReady, Site, SiteState, TempRole, Value,
};
use openhems_planner::Plan;
use openhems_units::{Current, Power, Soc, Temperature, interval};
use serde::{Deserialize, Serialize};

use crate::arbiter::{self, Cap};
use crate::ev::{self, EvConfig, EvState};
use crate::modes::{BatteryMode, ChargeMode, HeatMode, LoadMode, Modes};
use crate::sgready::{self, SgReadyConfig, SgReadyState};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControlConfig {
    /// Below this SoC the battery charges before surplus goes to other consumers.
    pub battery_priority_soc: Soc,
    /// Command lifetime for real-time decisions.
    pub ttl: Duration,
    pub ev: BTreeMap<AssetId, EvConfig>,
    pub sg_ready: BTreeMap<AssetId, SgReadyConfig>,
    /// Grid-operator control of consumption, if the site takes part.
    pub consumption_control: Option<ConsumptionControl>,
    /// Hot-water setpoint when not boosting.
    pub hot_water_normal: Option<Temperature>,
    /// Power threshold below which a plan step counts as idle.
    pub idle_w: f64,
    /// Off grid, the battery keeps at least this much for the house: flexible consumers
    /// only get what the battery would otherwise store above it.
    pub off_grid_reserve: Soc,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            battery_priority_soc: Soc::percent(20.0),
            ttl: Duration::from_secs(60),
            ev: BTreeMap::new(),
            sg_ready: BTreeMap::new(),
            consumption_control: None,
            hot_water_normal: None,
            idle_w: 100.0,
            off_grid_reserve: Soc::percent(60.0),
        }
    }
}

/// The site's energy balance in this cycle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Balance {
    /// Grid exchange, positive = import.
    pub grid: Power,
    /// PV production (positive).
    pub pv: Power,
    /// Battery power, positive = charging.
    pub battery: Power,
    /// House consumption including flexible devices.
    pub consumption: Power,
    /// Power available for flexible consumers (export + their own draw + yielding battery).
    pub surplus: Power,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Output {
    pub commands: Vec<Command>,
    pub balance: Balance,
    /// Notes for the decision log (things the controller chose not to do, limits hit).
    pub notes: Vec<Reason>,
}

/// Inputs of one cycle.
pub struct Input<'a> {
    pub site: &'a Site,
    pub state: &'a SiteState,
    pub plan: Option<&'a Plan>,
    pub modes: &'a Modes,
    pub now: Timestamp,
    /// Whether a goal of the asset is reached (vehicle full or target SoC reached).
    pub goal_reached: &'a BTreeSet<AssetId>,
}

#[derive(Default)]
pub struct Controller {
    pub cfg: ControlConfig,
    ev: BTreeMap<AssetId, EvState>,
    sg: BTreeMap<AssetId, SgReadyState>,
    started: BTreeSet<(AssetId, Timestamp)>,
    loads: BTreeMap<AssetId, (bool, Timestamp)>,
}

fn accepts(a: &Asset, c: Control) -> bool {
    a.has(Capability::Accepts(c))
}

fn power_of(state: &SiteState, id: &AssetId) -> Power {
    state.power_of(id).unwrap_or(Power::ZERO)
}

impl Controller {
    pub fn new(cfg: ControlConfig) -> Self {
        Self {
            cfg,
            ..Default::default()
        }
    }

    /// Whether the site runs off grid: a device says so, or the grid meter reports no
    /// voltage on any phase.
    pub fn off_grid(site: &Site, st: &SiteState) -> bool {
        let flagged = site
            .assets
            .iter()
            .any(|a| st.asset(&a.id).and_then(|s| s.flag(Channel::OffGrid)) == Some(true));
        let dead = site.grid_meter().and_then(|m| st.asset(&m.id)).is_some_and(|s| {
            let v: Vec<f64> = Phase::ALL
                .iter()
                .filter_map(|p| s.get(Channel::PhaseVoltage(*p)).and_then(|r| r.value.as_f64()))
                .collect();
            !v.is_empty() && v.iter().all(|v| *v < 50.0)
        });
        flagged || dead
    }

    pub fn sg_state(&self, id: &AssetId) -> Option<&SgReadyState> {
        self.sg.get(id)
    }

    pub fn ev_state(&self, id: &AssetId) -> Option<&EvState> {
        self.ev.get(id)
    }

    /// Energy balance from the live state.
    pub fn balance(&self, site: &Site, state: &SiteState) -> Balance {
        let grid = site.grid_meter().map_or(Power::ZERO, |g| power_of(state, &g.id));
        // PV: production assets report negative power (out of the asset).
        let pv: Power = site
            .assets
            .iter()
            .filter(|a| a.kind == AssetKind::Pv)
            .map(|a| -power_of(state, &a.id))
            .sum::<Power>()
            .max(Power::ZERO);
        let battery: Power = site
            .assets_of(AssetKind::Battery)
            .map(|a| power_of(state, &a.id))
            .sum();
        let consumption = grid + pv - battery;
        Balance {
            grid,
            pv,
            battery,
            consumption,
            surplus: Power::ZERO,
        }
    }

    pub fn cycle(&mut self, inp: &Input<'_>) -> Output {
        let now = inp.now;
        let site = inp.site;
        let st = inp.state;
        let until = interval::add(now, self.cfg.ttl);
        let mut out = Output {
            balance: self.balance(site, st),
            ..Default::default()
        };
        let mut cmds: Vec<Command> = Vec::new();
        let mut caps: Vec<Cap> = Vec::new();
        // Off grid the plan (made for grid prices) does not apply: the house runs on the
        // battery and PV, and flexible consumers only get surplus.
        let off_grid = Self::off_grid(site, st);
        let step = if off_grid {
            None
        } else {
            inp.plan.and_then(|p| p.step_at(now))
        };
        let priority_soc = if off_grid {
            self.cfg.battery_priority_soc.max(self.cfg.off_grid_reserve)
        } else {
            self.cfg.battery_priority_soc
        };
        if off_grid {
            out.notes.push(Reason::new("off_grid"));
        }
        let step_end = step.map(|s| s.interval.end).unwrap_or(until);

        let controllable = |a: &Asset| {
            !a.read_only
                && !inp.modes.is_manual(&a.id, now)
                && st
                    .asset(&a.id)
                    .is_none_or(|s| s.health != openhems_model::Health::Offline)
        };

        // ---- Caps: fuse protection (Safety) and grid operator limits (Grid). ----
        let mut ev_caps: BTreeMap<AssetId, Power> = BTreeMap::new();
        if let Some(meter) = site.grid_meter() {
            let ms = st.asset(&meter.id);
            let fuse = site.grid.max_phase_current().a();
            let overload = Phase::ALL
                .iter()
                .filter_map(|p| {
                    ms.and_then(|s| s.get(Channel::PhaseCurrent(*p)))
                        .and_then(|r| r.value.as_current())
                })
                .map(|c| c.a() - fuse)
                .fold(0.0, f64::max);
            let import_over = (out.balance.grid - site.grid.max_import()).max(Power::ZERO);
            if overload > 0.0 || import_over.w() > 0.0 {
                let mut need_a = overload;
                let mut need_w = import_over;
                let mut evs: Vec<&Asset> = site
                    .assets_of(AssetKind::Wallbox)
                    .filter(|a| controllable(a))
                    .collect();
                evs.sort_by_key(|a| a.priority);
                for a in evs {
                    if need_a <= 0.0 && need_w.w() <= 0.0 {
                        break;
                    }
                    let now_p = power_of(st, &a.id);
                    let phases = st
                        .asset(&a.id)
                        .and_then(|s| s.get(Channel::PhasesInUse))
                        .and_then(|r| r.value.as_f64())
                        .unwrap_or(3.0);
                    let v = a.charger().map_or(230.0, |c| c.voltage.v());
                    let cut = Power::watts((need_a + 1.0) * v * phases).max(need_w + Power::watts(200.0));
                    let cap = (now_p - cut).max(Power::ZERO);
                    ev_caps.insert(a.id.clone(), cap);
                    need_a -= cut.w() / (v * phases);
                    need_w -= cut;
                    out.notes.push(
                        Reason::new("load_shed")
                            .with("asset", &a.id)
                            .with("cap_w", format!("{:.0}", cap.w())),
                    );
                }
            }
        }
        if let (Some(cc), Some(limit)) = (&self.cfg.consumption_control, st.grid_limit(Direction::In, now)) {
            let devices: Vec<&Asset> = site.assets.iter().filter(|a| a.grid_controllable).collect();
            let n = devices.len() as u32;
            let guaranteed = cc.guaranteed_power(n);
            let allowed = limit.power.max(guaranteed);
            let min_each = openhems_grid::minimum_share(cc, n);
            let claims: Vec<Claim> = devices
                .iter()
                .map(|a| Claim {
                    asset: a.id.clone(),
                    priority: a.priority,
                    demand: power_of(st, &a.id).max(Power::ZERO).max(match a.kind {
                        AssetKind::Wallbox => a.charger().map_or(Power::ZERO, |c| c.max_power(c.phases)),
                        _ => Power::ZERO,
                    }),
                    minimum: a.grid_min_power.unwrap_or(min_each),
                })
                .collect();
            for (id, p) in allocate(allowed, &claims) {
                let Some(a) = site.asset(&id) else { continue };
                let reason =
                    Reason::new("grid_operator_limit").with("limit_w", format!("{:.0}", limit.power.w()));
                if a.kind == AssetKind::Wallbox {
                    let e = ev_caps.entry(id.clone()).or_insert(p);
                    *e = e.min(p);
                } else if accepts(a, Control::PowerLimit(Direction::In)) {
                    caps.push(Cap {
                        asset: id,
                        control: Control::PowerLimit(Direction::In),
                        max: p.w(),
                        origin: Origin::Grid,
                        reason,
                    });
                }
            }
            out.notes
                .push(Reason::new("grid_limit_active").with("allowed_w", format!("{:.0}", allowed.w())));
        }

        // ---- Surplus pool. ----
        let flexible_now: Power = site
            .assets
            .iter()
            .filter(|a| {
                matches!(
                    a.kind,
                    AssetKind::Wallbox | AssetKind::HeatingRod | AssetKind::Load
                ) && controllable(a)
            })
            .map(|a| power_of(st, &a.id).max(Power::ZERO))
            .sum();
        let yielding: Power = site
            .assets_of(AssetKind::Battery)
            .filter(|a| {
                st.asset(&a.id)
                    .and_then(|s| s.soc())
                    .is_some_and(|s| s >= priority_soc)
            })
            .map(|a| power_of(st, &a.id).max(Power::ZERO))
            .sum();
        let mut pool = (-out.balance.grid) + flexible_now + yielding;
        out.balance.surplus = pool.max(Power::ZERO);

        // ---- Batteries. ----
        for a in site.assets_of(AssetKind::Battery).filter(|a| controllable(a)) {
            let mode = inp.modes.battery(&a.id, now);
            let origin = if inp.modes.is_override(&a.id, now) {
                Origin::Owner
            } else {
                Origin::Plan
            };
            let soc = st.asset(&a.id).and_then(|s| s.soc());
            let bp = a.battery();
            let setpoint = |w: f64, why: Reason| {
                Command::new(
                    a.id.clone(),
                    Control::PowerSetpoint,
                    Value::Power(Power::watts(w)),
                    origin,
                    why,
                )
            };
            let self_consumption = |why: Reason| {
                Command::new(
                    a.id.clone(),
                    Control::Mode,
                    Value::Text("self_consumption".into()),
                    origin,
                    why,
                )
            };
            let hold = |why: Reason| {
                Command::new(
                    a.id.clone(),
                    Control::PowerLimit(Direction::Out),
                    Value::Power(Power::ZERO),
                    origin,
                    why,
                )
            };
            let c = match mode {
                BatteryMode::Auto => match step.and_then(|s| s.devices.get(&a.id).map(|d| (s, d))) {
                    Some((s, d)) => {
                        let p = d.power_w;
                        if p > self.cfg.idle_w && s.import_w > s.base_load_w + self.cfg.idle_w {
                            Some(
                                setpoint(p, Reason::new("plan_grid_charge").with("w", format!("{p:.0}")))
                                    .until(step_end),
                            )
                        } else if p < -self.cfg.idle_w && s.export_w > self.cfg.idle_w {
                            Some(
                                setpoint(
                                    p,
                                    Reason::new("plan_discharge_export").with("w", format!("{p:.0}")),
                                )
                                .until(step_end),
                            )
                        } else if p.abs() <= self.cfg.idle_w && s.import_w > self.cfg.idle_w {
                            Some(hold(Reason::new("plan_hold")).until(step_end))
                        } else {
                            Some(self_consumption(Reason::new("plan_self_consumption")).until(step_end))
                        }
                    }
                    None => Some(self_consumption(Reason::new("no_plan"))),
                },
                BatteryMode::SelfConsumption => Some(self_consumption(Reason::new("mode_self_consumption"))),
                BatteryMode::Hold => Some(hold(Reason::new("mode_hold"))),
                BatteryMode::Off => Some(setpoint(0.0, Reason::new("mode_off"))),
                BatteryMode::ChargeTo { soc: target, power } => {
                    if soc.is_some_and(|s| s < target) {
                        let w = power.or(bp.map(|b| b.max_charge)).map_or(0.0, |p| p.w());
                        Some(setpoint(
                            w,
                            Reason::new("mode_charge_to").with("soc", format!("{:.0}", target.as_percent())),
                        ))
                    } else {
                        Some(hold(Reason::new("target_reached")))
                    }
                }
                BatteryMode::DischargeTo { soc: target, power } => {
                    if soc.is_some_and(|s| s > target) {
                        let w = power.or(bp.map(|b| b.max_discharge)).map_or(0.0, |p| p.w());
                        Some(setpoint(
                            -w,
                            Reason::new("mode_discharge_to")
                                .with("soc", format!("{:.0}", target.as_percent())),
                        ))
                    } else {
                        Some(hold(Reason::new("target_reached")))
                    }
                }
            };
            if let Some(c) = c {
                if accepts(a, c.control) {
                    cmds.push(c);
                } else if c.control == Control::PowerLimit(Direction::Out)
                    && accepts(a, Control::PowerSetpoint)
                {
                    // A setpoint of zero realises a hold on batteries without limits.
                    let until = c.valid_until;
                    let mut z = Command::new(
                        a.id.clone(),
                        Control::PowerSetpoint,
                        Value::Power(Power::ZERO),
                        c.origin,
                        c.reason,
                    );
                    z.valid_until = until;
                    cmds.push(z);
                }
                // A mode request on a battery without modes: nothing to send; the device
                // keeps its own behaviour once our setpoints lapse.
            }
        }

        // ---- Consumers in priority order. ----
        let mut consumers: Vec<&Asset> = site
            .assets
            .iter()
            .filter(|a| {
                matches!(
                    a.kind,
                    AssetKind::Wallbox
                        | AssetKind::HeatPump
                        | AssetKind::HeatingRod
                        | AssetKind::Load
                        | AssetKind::Appliance
                )
            })
            .filter(|a| controllable(a))
            .collect();
        consumers.sort_by_key(|a| core::cmp::Reverse(a.priority));

        for a in consumers {
            let override_ = inp.modes.is_override(&a.id, now);
            let origin = if override_ { Origin::Owner } else { Origin::Plan };
            let plan_dev = step.and_then(|s| s.devices.get(&a.id));
            let plan_w = plan_dev.map_or(0.0, |d| d.power_w);
            let draw = power_of(st, &a.id).max(Power::ZERO);
            match a.kind {
                AssetKind::Wallbox => {
                    let cfg = self.cfg.ev.get(&a.id).cloned().unwrap_or_else(|| {
                        let c = a.charger();
                        EvConfig {
                            min_current: c.map_or(Current::amps(6.0), |c| c.min_current),
                            max_current: c.map_or(Current::amps(16.0), |c| c.max_current),
                            voltage: c.map_or(openhems_units::Voltage::NOMINAL_EU, |c| c.voltage),
                            max_phases: c.map_or(3, |c| c.phases),
                            phase_switching: c.is_some_and(|c| c.phase_switching)
                                && accepts(a, Control::Phases),
                            phase_switch_interval: c
                                .map_or(Duration::from_secs(600), |c| c.phase_switch_interval),
                            ..EvConfig::default()
                        }
                    });
                    let connected = st
                        .asset(&a.id)
                        .and_then(|s| s.flag(Channel::VehicleConnected))
                        .unwrap_or(false);
                    let mode = inp.modes.charge(&a.id, now);
                    let full = inp.goal_reached.contains(&a.id)
                        && mode == ChargeMode::Plan
                        && plan_w < self.cfg.idle_w;
                    let es = self.ev.entry(a.id.clone()).or_default();
                    let t = es.step(
                        &cfg,
                        &ev::Inputs {
                            mode,
                            connected,
                            plan: Power::watts(plan_w),
                            surplus: pool.max(Power::ZERO),
                            cap: ev_caps.get(&a.id).copied(),
                            full,
                        },
                        now,
                    );
                    pool -= t.power.max(draw);
                    pool += draw;
                    let origin = if ev_caps.contains_key(&a.id) {
                        Origin::Safety
                    } else {
                        origin
                    };
                    let reason = Reason::new(t.reason).with("w", format!("{:.0}", t.power.w()));
                    if accepts(a, Control::CurrentLimit) {
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::CurrentLimit,
                                Value::Current(t.current),
                                origin,
                                reason.clone(),
                            )
                            .until(until),
                        );
                    } else if accepts(a, Control::PowerLimit(Direction::In)) {
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::PowerLimit(Direction::In),
                                Value::Power(t.power),
                                origin,
                                reason.clone(),
                            )
                            .until(until),
                        );
                    }
                    if accepts(a, Control::Phases) && t.enabled {
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::Phases,
                                Value::Number(f64::from(t.phases)),
                                origin,
                                reason.clone(),
                            )
                            .until(until),
                        );
                    }
                    if accepts(a, Control::Switch) {
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::Switch,
                                Value::Bool(t.enabled),
                                origin,
                                reason,
                            )
                            .until(until),
                        );
                    }
                }
                AssetKind::HeatPump => {
                    let Some(hp) = a.heat_pump() else { continue };
                    let mode = inp.modes.heat(&a.id, now);
                    // The plan splits heat pumps into stores (`id#hot_water`, `id#heating`).
                    let part = |suffix: &str| {
                        step.and_then(|s| {
                            s.devices
                                .get(&AssetId::new(format!("{}#{suffix}", a.id)))
                                .or_else(|| {
                                    s.devices.get(&a.id).filter(|_| match suffix {
                                        "hot_water" => hp.heating.is_none(),
                                        _ => hp.hot_water.is_none(),
                                    })
                                })
                                .copied()
                        })
                    };
                    let hw = part("hot_water");
                    let heating = part("heating");
                    let total = hw.map_or(0.0, |d| d.power_w) + heating.map_or(0.0, |d| d.power_w);
                    if mode == HeatMode::Device {
                        continue;
                    }
                    if accepts(a, Control::SgReady) {
                        let cfg = self.cfg.sg_ready.get(&a.id).cloned().unwrap_or_default();
                        let s = self.sg.entry(a.id.clone()).or_default();
                        // Learn the response to the state in force.
                        if draw.w() >= 0.0 {
                            s.response.observe(s.state, draw);
                        }
                        let want = match mode {
                            HeatMode::Off => SgReady::Blocked,
                            HeatMode::BoostHotWater => SgReady::Forced,
                            HeatMode::SurplusOnly => {
                                if pool.w() > 0.3 * hp.rated_power.w() {
                                    SgReady::Recommended
                                } else {
                                    SgReady::Normal
                                }
                            }
                            HeatMode::Comfort { .. } => SgReady::Recommended,
                            _ => sgready::state_for(
                                Power::watts(total),
                                hp.rated_power,
                                pool.max(Power::ZERO),
                                &s.response,
                            ),
                        };
                        let (state, changed) = s.step(&cfg, want, now);
                        if state != want {
                            out.notes.push(
                                Reason::new("sg_ready_held")
                                    .with("asset", &a.id)
                                    .with("want", want.number())
                                    .with("state", state.number()),
                            );
                        }
                        let _ = changed;
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::SgReady,
                                Value::SgReady(state),
                                origin,
                                Reason::new("sg_ready").with("state", state.number()),
                            )
                            .until(until),
                        );
                        if matches!(state, SgReady::Recommended | SgReady::Forced) {
                            // Reserve what the state is expected to draw beyond the current draw.
                            let expected = s.response.expected(state).unwrap_or(hp.rated_power * 0.5);
                            pool -= (expected - draw).max(Power::ZERO);
                        }
                    }
                    if accepts(a, Control::PowerSetpoint) && mode == HeatMode::Auto {
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::PowerSetpoint,
                                Value::Power(Power::watts(total)),
                                origin,
                                Reason::new("plan_heat"),
                            )
                            .until(step_end),
                        );
                    }
                    let hw_role = Control::TemperatureSetpoint(TempRole::HotWater);
                    if let Some(tank) = &hp.hot_water
                        && accepts(a, hw_role)
                    {
                        let normal = self
                            .cfg
                            .hot_water_normal
                            .unwrap_or(Temperature::celsius((tank.min.c() + 5.0).min(tank.max.c())));
                        let (target, why) = match mode {
                            HeatMode::BoostHotWater => (tank.max, "boost_hot_water"),
                            HeatMode::Off => (tank.min, "mode_off"),
                            _ => match hw {
                                Some(d) if d.power_w > self.cfg.idle_w => (
                                    Temperature::celsius(
                                        d.state.unwrap_or(tank.max.c()).clamp(normal.c(), tank.max.c()),
                                    ),
                                    "plan_hot_water",
                                ),
                                _ => (normal, "hot_water_normal"),
                            },
                        };
                        let rounded = Temperature::celsius((target.c() * 2.0).round() / 2.0);
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                hw_role,
                                Value::Temperature(rounded),
                                origin,
                                Reason::new(why),
                            )
                            .until(step_end),
                        );
                    }
                    let room_role = Control::TemperatureSetpoint(TempRole::Room);
                    if let Some(circ) = &hp.heating
                        && accepts(a, room_role)
                    {
                        let mid = (circ.room_min.c() + circ.room_max.c()) / 2.0;
                        let target = match mode {
                            HeatMode::Comfort { offset } => mid + offset,
                            HeatMode::Off => circ.room_min.c(),
                            _ => heating.and_then(|d| d.state).unwrap_or(mid),
                        };
                        let target =
                            ((target.clamp(circ.room_min.c(), circ.room_max.c())) * 2.0).round() / 2.0;
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                room_role,
                                Value::Temperature(Temperature::celsius(target)),
                                origin,
                                Reason::new("plan_room"),
                            )
                            .until(step_end),
                        );
                    }
                    if accepts(a, Control::Switch) && !accepts(a, Control::SgReady) {
                        let on = match mode {
                            HeatMode::Off => false,
                            HeatMode::BoostHotWater => true,
                            _ => total > self.cfg.idle_w,
                        };
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::Switch,
                                Value::Bool(on),
                                origin,
                                Reason::new("plan_heat"),
                            )
                            .until(step_end),
                        );
                    }
                }
                AssetKind::HeatingRod => {
                    let Some(r) = a.heating_rod() else { continue };
                    let mode = inp.modes.heat(&a.id, now);
                    let full = st
                        .asset(&a.id)
                        .and_then(|s| s.temperature(TempRole::HotWater))
                        .zip(r.max_temperature)
                        .is_some_and(|(t, m)| t >= m);
                    let avail = pool.max(Power::ZERO);
                    let want = match mode {
                        HeatMode::Off | HeatMode::Device => Power::ZERO,
                        HeatMode::BoostHotWater => r.steps.iter().copied().fold(Power::ZERO, Power::max),
                        _ if full => Power::ZERO,
                        _ => {
                            let fit = if r.continuous {
                                avail.min(r.steps.iter().copied().fold(Power::ZERO, Power::max))
                            } else {
                                r.steps
                                    .iter()
                                    .copied()
                                    .filter(|p| *p <= avail)
                                    .fold(Power::ZERO, Power::max)
                            };
                            fit.max(Power::watts(plan_w))
                        }
                    };
                    pool -= want.max(draw);
                    pool += draw;
                    let reason = Reason::new(if plan_w > self.cfg.idle_w {
                        "plan_heat"
                    } else {
                        "surplus_heat"
                    })
                    .with("w", format!("{:.0}", want.w()));
                    if accepts(a, Control::PowerSetpoint) {
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::PowerSetpoint,
                                Value::Power(want),
                                origin,
                                reason,
                            )
                            .until(until),
                        );
                    } else if accepts(a, Control::Switch) {
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::Switch,
                                Value::Bool(want.w() > 0.0),
                                origin,
                                reason,
                            )
                            .until(until),
                        );
                    }
                }
                AssetKind::Appliance => {
                    if let (Some(s), Some(d)) = (step, plan_dev)
                        && d.on
                        && self.started.insert((a.id.clone(), s.interval.start))
                        && accepts(a, Control::Start)
                    {
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::Start,
                                Value::Bool(true),
                                origin,
                                Reason::new("plan_start"),
                            )
                            .until(s.interval.end),
                        );
                    }
                }
                AssetKind::Load => {
                    let Some(l) = a.load() else { continue };
                    let mode = inp.modes.load(&a.id, now);
                    let (on_now, since) = *self.loads.get(&a.id).unwrap_or(&(draw.w() > 1.0, now));
                    let held = Duration::from_secs((now.as_second() - since.as_second()).max(0) as u64);
                    let surplus_ok = pool.w() >= l.power.w();
                    let want = match mode {
                        LoadMode::On => true,
                        LoadMode::Off => false,
                        LoadMode::Surplus => surplus_ok || (on_now && pool.w() > -100.0),
                        LoadMode::Auto => {
                            plan_w > self.cfg.idle_w || surplus_ok || (on_now && pool.w() > -100.0)
                        }
                    };
                    // Minimum on and off times.
                    let want = if on_now && !want && held < l.min_on {
                        true
                    } else if !on_now && want && held < l.min_off && since != now {
                        false
                    } else {
                        want
                    };
                    if want != on_now {
                        self.loads.insert(a.id.clone(), (want, now));
                    } else {
                        self.loads.entry(a.id.clone()).or_insert((on_now, since));
                    }
                    if want {
                        pool -= l.power.max(draw);
                        pool += draw;
                    }
                    if l.modulated && accepts(a, Control::PowerSetpoint) {
                        let w = if want {
                            l.power
                                .min(pool.max(Power::ZERO) + l.power)
                                .max(Power::watts(plan_w))
                        } else {
                            Power::ZERO
                        };
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::PowerSetpoint,
                                Value::Power(w),
                                origin,
                                Reason::new("load"),
                            )
                            .until(until),
                        );
                    } else if accepts(a, Control::Switch) {
                        cmds.push(
                            Command::new(
                                a.id.clone(),
                                Control::Switch,
                                Value::Bool(want),
                                origin,
                                Reason::new(if plan_w > 0.0 { "plan_load" } else { "surplus_load" }),
                            )
                            .until(until),
                        );
                    }
                }
                _ => {}
            }
        }

        // ---- PV: plan curtailment and export limit. ----
        let max_export = site.grid.max_export();
        let export_limit_op = st.grid_limit(Direction::Out, now).map(|l| l.power);
        let export_cap = export_limit_op.map_or(max_export, |l| l.min(max_export));
        let exporting = (-out.balance.grid).max(Power::ZERO);
        let over = (exporting - export_cap).max(Power::ZERO);
        let plan_curtail = step.map_or(0.0, |s| s.curtailed_w);
        let pv_assets: Vec<&Asset> = site
            .assets
            .iter()
            .filter(|a| matches!(a.kind, AssetKind::Pv | AssetKind::Inverter) && controllable(a))
            .filter(|a| accepts(a, Control::PowerLimit(Direction::Out)))
            .collect();
        if !pv_assets.is_empty() {
            let cut = over.max(Power::watts(plan_curtail));
            let share = cut / pv_assets.len() as f64;
            for a in pv_assets {
                let prod = (-power_of(st, &a.id)).max(Power::ZERO);
                let (value, reason, origin) = if cut.w() > 1.0 {
                    let why = if over.w() > 0.0 {
                        "export_limit"
                    } else {
                        "plan_curtail"
                    };
                    let o = if over.w() > 0.0 && export_limit_op.is_some() {
                        Origin::Grid
                    } else {
                        Origin::Plan
                    };
                    (
                        (prod - share).max(Power::ZERO),
                        Reason::new(why).with("cut_w", format!("{:.0}", share.w())),
                        o,
                    )
                } else {
                    // No limit wanted: allow the inverter's full power.
                    let peak = a.pv().map_or(Power::kilowatts(1000.0), |p| {
                        p.inverter_limit.unwrap_or(p.peak_power())
                    });
                    (peak, Reason::new("no_curtailment"), Origin::Plan)
                };
                cmds.push(
                    Command::new(
                        a.id.clone(),
                        Control::PowerLimit(Direction::Out),
                        Value::Power(value),
                        origin,
                        reason,
                    )
                    .until(until),
                );
            }
        }

        out.commands = arbiter::resolve(cmds, &caps, now);
        out
    }

    /// Commands that hand every controlled point back to the device (shutdown, manual mode).
    pub fn release(&mut self, site: &Site, now: Timestamp) -> Vec<Command> {
        let mut out = Vec::new();
        for a in site.assets.iter().filter(|a| !a.read_only) {
            let r = Reason::new("release");
            let mut push = |c: Control, v: Value| {
                if accepts(a, c) {
                    out.push(Command::new(a.id.clone(), c, v, Origin::Default, r.clone()));
                }
            };
            match a.kind {
                AssetKind::Battery => {
                    push(Control::Mode, Value::Text("self_consumption".into()));
                }
                AssetKind::HeatPump => {
                    if let Some(s) = self.sg.get_mut(&a.id) {
                        s.release(now);
                    }
                    push(Control::SgReady, Value::SgReady(SgReady::Normal));
                }
                AssetKind::Pv | AssetKind::Inverter => {
                    let peak = a.pv().map_or(Power::kilowatts(1000.0), |p| {
                        p.inverter_limit.unwrap_or(p.peak_power())
                    });
                    push(Control::PowerLimit(Direction::Out), Value::Power(peak));
                }
                AssetKind::Wallbox => {
                    // Chargers fall back to their own maximum (watchdog failsafe current).
                    if let Some(c) = a.charger() {
                        push(Control::CurrentLimit, Value::Current(c.max_current));
                    }
                }
                AssetKind::HeatingRod | AssetKind::Load => push(Control::Switch, Value::Bool(false)),
                _ => {}
            }
        }
        out
    }
}
