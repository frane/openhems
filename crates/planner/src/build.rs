//! Assembles a [`Problem`] from the site, its live state, goals, prices and forecasts.

use core::time::Duration;
use std::collections::BTreeMap;

use jiff::Timestamp;
use openhems_forecast::Forecast;
use openhems_forecast::weather::WeatherForecast;
use openhems_model::{
    Asset, AssetId, AssetKind, Channel, CopPoint, Direction, Goal, HeatPumpParams, HotWaterTank, Site,
    SiteState, Strictness, Target, TempRole, Value,
};
use openhems_tariff::PriceCurve;
use openhems_units::{Co2Intensity, Interval, Power, Temperature, interval};

use crate::problem::*;

/// How the horizon is divided.
#[derive(Clone, Debug)]
pub struct Horizon {
    pub length: Duration,
    pub fine_step: Duration,
    /// Fine steps cover this much of the horizon; coarse steps the rest.
    pub fine_for: Duration,
    pub coarse_step: Duration,
}

impl Default for Horizon {
    fn default() -> Self {
        Self {
            length: Duration::from_secs(36 * 3600),
            fine_step: openhems_units::QUARTER_HOUR,
            fine_for: Duration::from_secs(12 * 3600),
            coarse_step: Duration::from_secs(3600),
        }
    }
}

impl Horizon {
    /// Steps from the quarter hour containing `now`.
    pub fn steps(&self, now: Timestamp) -> Vec<Interval> {
        let start = interval::floor(now, self.fine_step);
        let end = interval::add(start, self.length);
        let fine_end = interval::ceil(interval::add(start, self.fine_for), self.coarse_step).min(end);
        let mut steps = Interval::new(start, fine_end).steps(self.fine_step);
        if fine_end < end {
            steps.extend(Interval::new(fine_end, end).steps(self.coarse_step));
        }
        steps
    }
}

/// A request to run an appliance program within a window.
#[derive(Clone, Debug)]
pub struct ApplianceRequest {
    pub asset: AssetId,
    pub not_before: Timestamp,
    pub done_by: Timestamp,
}

/// Everything the builder needs.
pub struct Inputs<'a> {
    pub site: &'a Site,
    pub state: &'a SiteState,
    pub now: Timestamp,
    pub horizon: Horizon,
    pub import_prices: &'a PriceCurve,
    pub export_prices: Option<&'a PriceCurve>,
    pub pv: Option<&'a Forecast<Power>>,
    pub base_load: Option<&'a Forecast<Power>>,
    /// Space heating demand (heat, W) per heat pump.
    pub heat_demand: BTreeMap<AssetId, &'a Forecast<Power>>,
    pub weather: Option<&'a WeatherForecast>,
    pub co2: Option<&'a Forecast<Co2Intensity>>,
    pub goals: &'a [Goal],
    pub appliances: &'a [ApplianceRequest],
    /// Export cap from feed-in rules (absolute), if any.
    pub export_cap: Option<Power>,
    pub objective: Objective,
    /// Assets excluded from planning (manual mode, read-only, offline).
    pub excluded: &'a [AssetId],
    /// The supply contract, for contracted power limits and the hours peaks count in.
    pub tariff: Option<&'a openhems_tariff::Tariff>,
}

fn price_on(curve: &PriceCurve, s: Interval) -> Option<f64> {
    curve
        .mean_over(s)
        .or_else(|| curve.price_at(s.start))
        .map(|p| p.as_per_kwh())
}

fn forecast_on(f: Option<&Forecast<Power>>, s: Interval) -> Option<f64> {
    f.and_then(|f| f.mean_over(s)).map(|p| p.w())
}

/// COP by bilinear-ish interpolation: nearest points in outdoor temperature, then flow.
pub fn cop_at(points: &[CopPoint], outdoor: f64, flow: f64) -> f64 {
    if points.is_empty() {
        // Typical air-to-water unit: Carnot fraction.
        let lift = (flow + 5.0 - (outdoor - 5.0)).max(10.0);
        return ((flow + 278.15) / lift * 0.45).clamp(1.5, 6.0);
    }
    // Weight points by inverse distance in (outdoor, flow) space.
    let mut sw = 0.0;
    let mut sc = 0.0;
    for p in points {
        let d = ((p.outdoor.c() - outdoor).powi(2) + ((p.flow.c() - flow) * 0.7).powi(2)).sqrt();
        if d < 1e-6 {
            return p.cop;
        }
        let w = 1.0 / (d * d);
        sw += w;
        sc += w * p.cop;
    }
    (sc / sw).clamp(1.0, 8.0)
}

/// The energy a vehicle asks for and when it wants to leave, as it reports them over
/// ISO 15118 (first state that has both wins). Only a departure still ahead counts.
fn vehicle_request(states: &[&openhems_model::AssetState], now: Timestamp) -> Option<(f64, Timestamp)> {
    states.iter().find_map(|s| {
        let wh = s
            .get(Channel::EnergyRequest)
            .and_then(|r| r.value.as_f64())
            .filter(|w| *w > 0.0)?;
        let by = s
            .get(Channel::Departure)
            .and_then(|r| r.value.as_f64())
            .and_then(|t| Timestamp::from_second(t as i64).ok())
            .filter(|t| *t > now)?;
        Some((wh, by))
    })
}

fn tank_capacity(t: &HotWaterTank) -> f64 {
    // Water: 1.163 Wh per litre and kelvin.
    t.volume_litres * 1.163
}

/// Default hot-water draw: 2 kWh/day over the morning and evening peaks.
fn hot_water_draw(s: Interval, cal: &openhems_units::Calendar, daily_wh: f64) -> f64 {
    let m = cal.minute_of_day(s.midpoint());
    let share = match m {
        360..=480 => 0.40 / 2.0,   // 06:00–08:00
        1080..=1320 => 0.45 / 4.0, // 18:00–22:00
        _ => 0.15 / 18.0,
    };
    daily_wh * share // W in that hour
}

pub fn build(inp: &Inputs<'_>) -> Result<Problem, String> {
    let site = inp.site;
    let cal = openhems_units::Calendar::named(&site.timezone).map_err(|e| e.to_string())?;
    let steps = inp.horizon.steps(inp.now);
    let n = steps.len();
    let excluded = |id: &AssetId| inp.excluded.contains(id);
    let step_of = |t: Timestamp| steps.iter().position(|s| s.contains(t) || s.start >= t);

    // Prices: published or forecast; gaps take the nearest known value.
    let mut import_price = Vec::with_capacity(n);
    let mut last = None;
    for s in &steps {
        let v = price_on(inp.import_prices, *s).or(last);
        import_price.push(v);
        last = v.or(last);
    }
    let first_known = import_price
        .iter()
        .flatten()
        .next()
        .copied()
        .ok_or("no import prices")?;
    let import_price: Vec<f64> = import_price
        .into_iter()
        .map(|v| v.unwrap_or(first_known))
        .collect();
    let export_price: Vec<f64> = steps
        .iter()
        .map(|s| inp.export_prices.and_then(|c| price_on(c, *s)).unwrap_or(0.0))
        .collect();

    let pv_w: Vec<f64> = steps
        .iter()
        .map(|s| forecast_on(inp.pv, *s).unwrap_or(0.0).max(0.0))
        .collect();
    let fallback_base = inp
        .base_load
        .and_then(|f| f.points.first().map(|p| p.p50.w()))
        .unwrap_or(400.0);
    let base_load_w: Vec<f64> = steps
        .iter()
        .map(|s| forecast_on(inp.base_load, *s).unwrap_or(fallback_base).max(0.0))
        .collect();

    // Grid limits: connection, operator limits in force (until they end), export cap.
    let max_import = site.grid.max_import().w();
    let mut max_export = site.grid.max_export().w();
    if let Some(c) = inp.export_cap {
        max_export = max_export.min(c.w());
    }
    let import_limit_w: Vec<f64> = steps
        .iter()
        .map(|s| {
            let op = inp
                .state
                .grid_limits
                .iter()
                .filter(|l| {
                    l.direction == Direction::In && l.since <= s.start && l.until.is_none_or(|u| u > s.start)
                })
                .map(|l| l.power.w())
                .fold(f64::INFINITY, f64::min);
            let contracted = inp
                .tariff
                .and_then(|t| t.contracted_limit_kw(s.start, &cal))
                .map_or(f64::INFINITY, |kw| kw * 1000.0);
            max_import.min(op).min(contracted)
        })
        .collect();
    let peak_counts: Vec<bool> = match inp.tariff {
        Some(t)
            if t.capacity
                .iter()
                .filter_map(|c| c.measure())
                .any(|m| !m.when.is_empty()) =>
        {
            steps
                .iter()
                .map(|s| {
                    t.capacity
                        .iter()
                        .filter_map(|c| c.measure())
                        .any(|m| m.counts_at(s.start, &cal))
                })
                .collect()
        }
        _ => Vec::new(),
    };
    let export_limit_w: Vec<f64> = steps
        .iter()
        .map(|s| {
            let op = inp
                .state
                .grid_limits
                .iter()
                .filter(|l| {
                    l.direction == Direction::Out && l.since <= s.start && l.until.is_none_or(|u| u > s.start)
                })
                .map(|l| l.power.w())
                .fold(f64::INFINITY, f64::min);
            max_export.min(op)
        })
        .collect();

    let outdoor: Vec<f64> = steps
        .iter()
        .map(|s| {
            inp.weather
                .and_then(|w| w.mean_temperature(*s))
                .or_else(|| site.grid_meter().and(None))
                .map_or(10.0, |t| t.c())
        })
        .collect();

    let goal_for = |id: &AssetId| -> Option<&Goal> {
        inp.goals
            .iter()
            .filter(|g| &g.asset == id && g.is_active_at(inp.now))
            .min_by_key(|g| g.by)
    };

    let mut batteries = Vec::new();
    let mut vehicles = Vec::new();
    let mut thermal = Vec::new();
    let mut appliances = Vec::new();
    let mut loads = Vec::new();

    for a in site.assets.iter().filter(|a| !a.read_only && !excluded(&a.id)) {
        let st = inp.state.asset(&a.id);
        match a.kind {
            AssetKind::Battery => {
                let Some(b) = a.battery() else { continue };
                let soc = st.and_then(|s| s.soc()).map_or(0.5, |s| s.as_fraction());
                batteries.push(BatteryModel {
                    id: a.id.clone(),
                    capacity_wh: b.capacity.as_wh(),
                    soc,
                    min_soc: b.min_soc.as_fraction(),
                    max_soc: b.max_soc.as_fraction(),
                    max_charge_w: st
                        .and_then(|s| s.get(Channel::MaxChargePower))
                        .and_then(|r| r.value.as_power())
                        .map_or(b.max_charge.w(), |p| p.w().min(b.max_charge.w())),
                    max_discharge_w: st
                        .and_then(|s| s.get(Channel::MaxDischargePower))
                        .and_then(|r| r.value.as_power())
                        .map_or(b.max_discharge.w(), |p| p.w().min(b.max_discharge.w())),
                    eta_charge: b.charge_efficiency,
                    eta_discharge: b.discharge_efficiency,
                    wear_per_kwh: b.cycle_cost_per_kwh,
                    grid_charging: b.grid_charging,
                    export_allowed: b.grid_export_of_grid_energy,
                    terminal_value: None,
                    min_soc_at: Vec::new(),
                    // Behind the same inverter as PV: DC-coupled.
                    dc_coupled: a.parent.as_ref().is_some_and(|p| {
                        site.assets
                            .iter()
                            .any(|x| x.kind == AssetKind::Pv && x.parent.as_ref() == Some(p))
                    }),
                });
            }
            AssetKind::Wallbox => {
                let Some(c) = a.charger() else { continue };
                // The vehicle the charger identified (RFID, eMAID or the ISO 15118 MAC
                // address), else the one modelled behind it.
                let ident = st
                    .and_then(|s| s.get(Channel::Identifier))
                    .and_then(|r| match &r.value {
                        Value::Text(t) if !t.is_empty() => Some(t.as_str()),
                        _ => None,
                    });
                let car = ident
                    .and_then(|i| {
                        site.assets
                            .iter()
                            .find(|v| v.vehicle().is_some_and(|p| p.identifiers.iter().any(|x| x == i)))
                    })
                    .or_else(|| site.children_of(&a.id).find(|x| x.kind == AssetKind::Vehicle));
                let connected = st
                    .and_then(|s| s.flag(Channel::VehicleConnected))
                    .unwrap_or(false);
                if !connected {
                    continue;
                }
                let goal = goal_for(&a.id).or_else(|| car.and_then(|v| goal_for(&v.id)));
                let vp = car.and_then(Asset::vehicle);
                let car_soc = car.and_then(|v| inp.state.asset(&v.id)).and_then(|s| s.soc());
                let capacity = vp.map(|v| v.capacity.as_wh());
                let phases = vp.map_or(c.phases, |v| v.phases.min(c.phases));
                let min_phases = if c.phase_switching { 1 } else { phases };
                let max_current = vp
                    .and_then(|v| v.max_current)
                    .map_or(c.max_current, |m| m.min(c.max_current));
                let min_w = Power::from_current(c.min_current, c.voltage, min_phases).w();
                // What the vehicle reports itself (ISO 15118 or its cloud): on the vehicle,
                // else on the charger.
                let ev_states: Vec<_> = car
                    .and_then(|v| inp.state.asset(&v.id))
                    .into_iter()
                    .chain(st)
                    .collect();
                let reported = ev_states
                    .iter()
                    .find_map(|s| s.get(Channel::MaxChargePower))
                    .and_then(|r| r.value.as_power())
                    .map(|p| p.w())
                    .filter(|w| *w > 0.0);
                let max_w = Power::from_current(max_current, c.voltage, phases).w();
                let max_w = reported.map_or(max_w, |r| max_w.min(r).max(min_w));
                let eta = vp.map_or(0.9, |v| v.charge_efficiency);
                let room_wh = match (capacity, car_soc) {
                    (Some(cap), Some(s)) => (1.0 - s.as_fraction()) * cap,
                    (Some(cap), None) => cap,
                    _ => 100_000.0,
                };
                let (energy_wh, deadline, strictness, max_price) = match goal {
                    Some(g) => {
                        let need = match &g.target {
                            Target::Soc { soc } => match (capacity, car_soc) {
                                (Some(cap), Some(now)) => {
                                    ((soc.as_fraction() - now.as_fraction()) * cap).max(0.0)
                                }
                                // SoC unknown: plan the full amount to the target from empty is
                                // too much; assume half.
                                (Some(cap), None) => (soc.as_fraction() - 0.5).max(0.0) * cap,
                                _ => 0.0,
                            },
                            Target::Energy { energy } => energy.as_wh(),
                            _ => 0.0,
                        };
                        let dl = steps.iter().rposition(|s| s.end <= g.by).or(if g.by > inp.now {
                            Some(0)
                        } else {
                            None
                        });
                        (need, dl, g.strictness, g.max_price.map(|p| p.as_per_kwh()))
                    }
                    // No goal set: the vehicle's own request (ISO 15118 charging needs),
                    // energy by its departure time.
                    None => match vehicle_request(&ev_states, inp.now) {
                        Some((wh, by)) => {
                            let dl = steps.iter().rposition(|s| s.end <= by).or(Some(0));
                            (wh, dl, Strictness::Required, None)
                        }
                        None => (0.0, None, Strictness::Opportunistic, None),
                    },
                };
                let not_before = goal.and_then(|g| g.not_before);
                let available = steps
                    .iter()
                    .map(|s| not_before.is_none_or(|nb| s.end > nb) && deadline.is_none_or(|_| true))
                    .collect();
                let mean_export = export_price.iter().sum::<f64>() / n as f64;
                vehicles.push(VehicleModel {
                    id: a.id.clone(),
                    available,
                    energy_wh,
                    deadline,
                    min_w,
                    max_w,
                    eta,
                    strictness,
                    max_price,
                    // Surplus is worth using when it beats exporting.
                    extra_value: mean_export + 0.01,
                    room_wh,
                    v2h_w: if vp.is_some_and(|v| v.bidirectional) {
                        max_w
                    } else {
                        0.0
                    },
                });
            }
            AssetKind::HeatPump => {
                let Some(hp) = a.heat_pump() else { continue };
                thermal.extend(heat_pump_models(a, hp, inp, &steps, &outdoor, &cal));
            }
            AssetKind::HeatingRod => {
                let Some(r) = a.heating_rod() else { continue };
                let parent_tank = a
                    .parent
                    .as_ref()
                    .and_then(|p| site.asset(p))
                    .and_then(|p| p.heat_pump())
                    .and_then(|h| h.hot_water.clone());
                let tank = parent_tank.unwrap_or(HotWaterTank {
                    volume_litres: 300.0,
                    min: Temperature::celsius(45.0),
                    max: Temperature::celsius(60.0),
                    hygiene_temperature: None,
                    hygiene_every_days: None,
                });
                let max_t = r.max_temperature.unwrap_or(tank.max).c();
                let temp = st
                    .and_then(|s| s.temperature(TempRole::HotWater))
                    .map_or(tank.min.c() + 3.0, |t| t.c());
                let rated = r.steps.iter().map(|p| p.w()).fold(0.0, f64::max);
                thermal.push(ThermalModel {
                    id: a.id.clone(),
                    kind: ThermalKind::HotWater,
                    capacity_wh_per_k: tank_capacity(&tank),
                    temp,
                    // A rod only adds surplus heat: no minimum of its own.
                    min_temp: vec![f64::MIN / 4.0; n],
                    max_temp: vec![max_t; n],
                    loss_w_per_k: 1.5,
                    ambient: vec![20.0; n],
                    demand_w: steps.iter().map(|s| hot_water_draw(*s, &cal, 2000.0)).collect(),
                    cop: vec![1.0; n],
                    rated_w: rated,
                    min_w: 0.0,
                    min_run_steps: 0,
                    min_pause_steps: 0,
                    discomfort_per_kh: 0.05,
                    power_levels: if r.continuous {
                        Vec::new()
                    } else {
                        r.steps.iter().map(|p| p.w()).collect()
                    },
                    group: None,
                });
            }
            AssetKind::Load => {
                let Some(l) = a.load() else { continue };
                let goal = goal_for(&a.id);
                let (energy_wh, from, to) = match goal.map(|g| (&g.target, g)) {
                    Some((Target::Energy { energy }, g)) => (
                        energy.as_wh(),
                        g.not_before.and_then(step_of).unwrap_or(0),
                        steps.iter().rposition(|s| s.end <= g.by).unwrap_or(n - 1),
                    ),
                    _ => (0.0, 0, n - 1),
                };
                let mean_export = export_price.iter().sum::<f64>() / n as f64;
                loads.push(FlexLoadModel {
                    id: a.id.clone(),
                    power_w: l.power.w(),
                    modulated: l.modulated,
                    energy_wh,
                    from,
                    to,
                    value_per_kwh: if energy_wh > 0.0 { 0.0 } else { mean_export + 0.005 },
                });
            }
            _ => {}
        }
    }

    for req in inp.appliances.iter().filter(|r| !excluded(&r.asset)) {
        let Some(a) = site.asset(&req.asset) else { continue };
        let Some(ap) = a.appliance() else { continue };
        let earliest = step_of(req.not_before.max(inp.now)).unwrap_or(0);
        let Some(latest_end) = steps.iter().rposition(|s| s.end <= req.done_by) else {
            continue;
        };
        // Profile in planner steps: average the device profile over each step.
        let mut profile = Vec::new();
        let mut t = steps[earliest].start;
        let total = ap.duration();
        let prof_step = ap.profile_step.as_secs_f64();
        let mut idx = earliest;
        while idx < n && (t.as_second() - steps[earliest].start.as_second()) < total.as_secs() as i64 {
            let s = steps[idx];
            let off0 = (s.start.as_second() - steps[earliest].start.as_second()) as f64;
            let off1 = (s.end.as_second() - steps[earliest].start.as_second()) as f64;
            let mut e = 0.0;
            for (i, p) in ap.profile.iter().enumerate() {
                let (a0, a1) = (i as f64 * prof_step, (i + 1) as f64 * prof_step);
                let ov = (off1.min(a1) - off0.max(a0)).max(0.0);
                e += p.w() * ov;
            }
            profile.push(e / (off1 - off0));
            t = s.end;
            idx += 1;
        }
        if profile.is_empty() || earliest + profile.len() > latest_end + 1 {
            continue;
        }
        appliances.push(ApplianceModel {
            id: a.id.clone(),
            profile_w: profile,
            earliest,
            latest_end,
        });
    }

    let co2_g_per_kwh = inp
        .co2
        .map(|f| {
            steps
                .iter()
                .map(|s| f.mean_over(*s).map_or(f64::NAN, |c| c.raw()))
                .collect::<Vec<f64>>()
        })
        .map(|v| {
            let mean = v.iter().filter(|x| x.is_finite()).sum::<f64>()
                / v.iter().filter(|x| x.is_finite()).count().max(1) as f64;
            v.into_iter()
                .map(|x| if x.is_finite() { x } else { mean })
                .collect()
        });

    let curtailable_pv = site.assets.iter().any(|a| {
        a.has(openhems_model::Capability::Accepts(
            openhems_model::Control::Curtailment,
        )) || a.has(openhems_model::Capability::Accepts(
            openhems_model::Control::PowerLimit(Direction::Out),
        ))
    });

    // Hybrid inverter: the AC limit of PV that shares its inverter with a battery.
    let hybrid_ac_limit_w: Option<f64> = {
        let lim: f64 = site
            .assets
            .iter()
            .filter(|a| a.kind == AssetKind::Pv)
            .filter(|a| {
                a.parent.as_ref().is_some_and(|p| {
                    site.assets
                        .iter()
                        .any(|b| b.kind == AssetKind::Battery && b.parent.as_ref() == Some(p))
                })
            })
            .filter_map(|a| a.pv().and_then(|p| p.inverter_limit))
            .map(|p| p.w())
            .sum();
        (lim > 0.0).then_some(lim)
    };
    let mut pv_w = pv_w;
    if let (Some(lim), false) = (hybrid_ac_limit_w, curtailable_pv) {
        // Without curtailment the inverter clips what neither the AC side nor the DC
        // batteries can take.
        let dc: f64 = batteries
            .iter()
            .filter(|b| b.dc_coupled)
            .map(|b| b.max_charge_w)
            .sum();
        for x in &mut pv_w {
            *x = x.min(lim + dc);
        }
    }
    let p = Problem {
        steps,
        import_price,
        export_price,
        base_load_w,
        pv_w,
        hybrid_ac_limit_w,
        import_limit_w,
        export_limit_w,
        peak_counts,
        curtailable_pv,
        co2_g_per_kwh,
        batteries,
        vehicles,
        thermal,
        appliances,
        loads,
        objective: inp.objective.clone(),
    };
    p.validate()?;
    Ok(p)
}

fn heat_pump_models(
    a: &Asset,
    hp: &HeatPumpParams,
    inp: &Inputs<'_>,
    steps: &[Interval],
    outdoor: &[f64],
    cal: &openhems_units::Calendar,
) -> Vec<ThermalModel> {
    let n = steps.len();
    let st = inp.state.asset(&a.id);
    let step_secs = steps.first().map_or(900.0, |s| s.duration().as_secs_f64());
    let to_steps = |d: Duration| (d.as_secs_f64() / step_secs).ceil() as usize;
    let mut out = Vec::new();
    let group = (hp.heating.is_some() && hp.hot_water.is_some()).then(|| a.id.to_string());
    if let Some(tank) = &hp.hot_water {
        let temp = st
            .and_then(|s| s.temperature(TempRole::HotWater))
            .map_or(tank.min.c() + 3.0, |t| t.c());
        let cop = (0..n)
            .map(|t| cop_at(&hp.cop_points, outdoor[t], tank.max.c() + 5.0))
            .collect();
        out.push(ThermalModel {
            id: if hp.heating.is_some() {
                AssetId::new(format!("{}#hot_water", a.id))
            } else {
                a.id.clone()
            },
            kind: ThermalKind::HotWater,
            capacity_wh_per_k: tank_capacity(tank),
            temp,
            min_temp: vec![tank.min.c(); n],
            max_temp: vec![tank.max.c(); n],
            loss_w_per_k: 1.5,
            ambient: vec![20.0; n],
            demand_w: steps.iter().map(|s| hot_water_draw(*s, cal, 2500.0)).collect(),
            cop,
            rated_w: hp.rated_power.w(),
            min_w: hp.rated_power.w() * hp.min_modulation,
            min_run_steps: to_steps(hp.min_run),
            min_pause_steps: to_steps(hp.min_pause),
            discomfort_per_kh: 0.3,
            power_levels: Vec::new(),
            group: group.clone(),
        });
    }
    if let Some(circ) = &hp.heating {
        let room = st
            .and_then(|s| s.temperature(TempRole::Room))
            .map_or((circ.room_min.c() + circ.room_max.c()) / 2.0, |t| t.c());
        let demand = inp.heat_demand.get(&a.id).copied();
        let demand_w: Vec<f64> = steps
            .iter()
            .zip(outdoor)
            .map(|(s, o)| {
                demand.and_then(|f| f.mean_over(*s)).map_or_else(
                    // Without a learned model: 150 W/K over 15 °C balance point.
                    || (15.0 - o).max(0.0) * 150.0,
                    |p| p.w(),
                )
            })
            .collect();
        let cop = (0..n)
            .map(|t| {
                cop_at(
                    &hp.cop_points,
                    outdoor[t],
                    circ.flow_for(Temperature::celsius(outdoor[t])).c(),
                )
            })
            .collect();
        // Building mass: about 15 kWh/K for underfloor heating, 6 kWh/K for radiators.
        let capacity = if circ.underfloor { 15_000.0 } else { 6_000.0 };
        out.push(ThermalModel {
            id: if hp.hot_water.is_some() {
                AssetId::new(format!("{}#heating", a.id))
            } else {
                a.id.clone()
            },
            kind: ThermalKind::Space,
            capacity_wh_per_k: capacity,
            temp: room,
            min_temp: vec![circ.room_min.c(); n],
            max_temp: vec![circ.room_max.c(); n],
            loss_w_per_k: 0.0,
            ambient: outdoor.to_vec(),
            demand_w,
            cop,
            rated_w: hp.rated_power.w(),
            min_w: hp.rated_power.w() * hp.min_modulation,
            min_run_steps: to_steps(hp.min_run),
            min_pause_steps: to_steps(hp.min_pause),
            discomfort_per_kh: 1.0,
            power_levels: Vec::new(),
            group,
        });
    }
    out
}

/// The asset a thermal model id refers to (`hp#hot_water` → `hp`).
pub fn asset_of(id: &AssetId) -> AssetId {
    AssetId::new(id.as_str().split('#').next().unwrap_or(id.as_str()))
}
