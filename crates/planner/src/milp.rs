//! Mixed-integer linear formulation (powers in kW, energies in kWh, prices per kWh).

use std::collections::BTreeMap;
use std::time::Instant;

use good_lp::{
    Expression, ProblemVariables, ResolutionError, Solution, SolverModel, Variable, WithTimeLimit,
    constraint, microlp, variable,
};
use openhems_model::{Reason, Strictness};

use crate::plan::{DeviceStep, Method, Plan, Shortfall, Step};
use crate::problem::Problem;

/// Solver settings.
#[derive(Clone, Debug)]
pub struct Settings {
    pub time_limit_s: f64,
    /// Integer decisions (minimum power, run times, discrete levels) are modelled exactly for
    /// this many steps; later steps use the linear relaxation (re-planned before they come).
    pub integer_steps: usize,
    /// Penalty per kWh beyond grid limits (keeps the problem feasible and shows violations).
    pub limit_penalty: f64,
    /// Penalty per kWh of a required goal not met.
    pub shortfall_penalty: f64,
    /// Solve without integer variables.
    pub relaxed: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            time_limit_s: 10.0,
            integer_steps: 16,
            limit_penalty: 100.0,
            shortfall_penalty: 20.0,
            relaxed: false,
        }
    }
}

struct Battery {
    ch: Vec<Variable>,
    dis: Vec<Variable>,
    e: Vec<Variable>,
}

struct Vehicle {
    p: Vec<Option<Variable>>,
    dis: Vec<Option<Variable>>,
    short: Variable,
}

struct Thermal {
    p: Vec<Variable>,
    u: Vec<Option<Variable>>,
    temp: Vec<Variable>,
}

struct Appliance {
    starts: Vec<(usize, Variable)>,
}

struct Load {
    p: Vec<Variable>,
    short: Variable,
}

fn quantile(v: &[f64], q: f64) -> f64 {
    let mut s: Vec<f64> = v.iter().copied().filter(|x| x.is_finite()).collect();
    if s.is_empty() {
        return 0.0;
    }
    s.sort_by(f64::total_cmp);
    s[((s.len() - 1) as f64 * q).round() as usize]
}

pub fn solve(p: &Problem, settings: &Settings, created: jiff::Timestamp) -> Result<Plan, String> {
    p.validate()?;
    let started = Instant::now();
    let n = p.len();
    let h: Vec<f64> = (0..n).map(|t| p.hours(t)).collect();
    let kw = |w: f64| w / 1000.0;
    let int_ok = |t: usize| !settings.relaxed && t < settings.integer_steps;

    let mut vars = ProblemVariables::new();
    let mut cons: Vec<good_lp::Constraint> = Vec::new();
    let mut obj = Expression::default();

    // Grid and PV.
    let gi: Vec<Variable> = (0..n).map(|_| vars.add(variable().min(0.0))).collect();
    let ge: Vec<Variable> = (0..n).map(|_| vars.add(variable().min(0.0))).collect();
    let over_i: Vec<Variable> = (0..n).map(|_| vars.add(variable().min(0.0))).collect();
    let over_e: Vec<Variable> = (0..n).map(|_| vars.add(variable().min(0.0))).collect();
    let cur: Vec<Option<Variable>> = (0..n)
        .map(|t| {
            if p.curtailable_pv && p.pv_w[t] > 0.0 {
                Some(vars.add(variable().min(0.0).max(kw(p.pv_w[t]))))
            } else {
                // A hybrid inverter clips what exceeds its AC limit (and nothing else) when
                // it cannot be curtailed on purpose.
                p.hybrid_ac_limit_w
                    .map(|lim| p.pv_w[t] - lim)
                    .filter(|x| *x > 0.0)
                    .map(|x| vars.add(variable().min(0.0).max(kw(x))))
            }
        })
        .collect();
    let peak =
        (p.objective.peak_per_kw > 0.0).then(|| vars.add(variable().min(p.objective.peak_floor_kw.max(0.0))));

    for t in 0..n {
        cons.push(constraint!(gi[t] - over_i[t] <= kw(p.import_limit_w[t].max(0.0))));
        cons.push(constraint!(ge[t] - over_e[t] <= kw(p.export_limit_w[t].max(0.0))));
        let co2 = p
            .co2_g_per_kwh
            .as_ref()
            .map_or(0.0, |c| c[t] / 1000.0 * p.objective.co2_per_kg);
        obj += (p.objective.cost * p.import_price[t] + co2) * h[t] * gi[t];
        obj -= p.objective.cost * p.export_price[t] * h[t] * ge[t];
        obj += settings.limit_penalty * h[t] * (over_i[t] + over_e[t]);
        if p.objective.self_consumption_bonus > 0.0 {
            // Bonus for PV used on site = PV − curtailment − export.
            obj += p.objective.self_consumption_bonus * h[t] * ge[t];
            if let Some(c) = cur[t] {
                obj += p.objective.self_consumption_bonus * h[t] * c;
            }
        }
        if let Some(pk) = peak
            && p.peak_counts.get(t).copied().unwrap_or(true)
        {
            cons.push(constraint!(gi[t] <= pk));
        }
    }
    if let Some(pk) = peak {
        obj += p.objective.peak_per_kw * pk;
    }

    // Batteries.
    let any_neg = p.import_price.iter().any(|x| *x < 0.0)
        || p.import_price.iter().zip(&p.export_price).any(|(i, e)| e > i);
    let mut batteries = Vec::new();
    for b in &p.batteries {
        let cap = b.capacity_wh / 1000.0;
        let lo = b.min_soc.min(b.soc) * cap;
        let hi = b.max_soc.max(b.soc) * cap;
        let ch: Vec<Variable> = (0..n)
            .map(|_| vars.add(variable().min(0.0).max(kw(b.max_charge_w))))
            .collect();
        let dis: Vec<Variable> = (0..n)
            .map(|_| vars.add(variable().min(0.0).max(kw(b.max_discharge_w))))
            .collect();
        let e: Vec<Variable> = (0..n).map(|_| vars.add(variable().min(lo).max(hi))).collect();
        for t in 0..n {
            let prev: Expression = if t == 0 {
                Expression::from(b.soc * cap)
            } else {
                e[t - 1].into()
            };
            cons.push(constraint!(
                e[t] == prev + h[t] * b.eta_charge * ch[t] - h[t] / b.eta_discharge * dis[t]
            ));
            obj += b.wear_per_kwh * h[t] * dis[t];
            if any_neg && int_ok(t) {
                let m = vars.add(variable().binary());
                cons.push(constraint!(ch[t] <= kw(b.max_charge_w) * m));
                cons.push(constraint!(dis[t] <= kw(b.max_discharge_w) * (1.0 - m)));
            }
        }
        for (t, s) in &b.min_soc_at {
            if *t < n {
                cons.push(constraint!(e[*t] >= s.min(b.max_soc) * cap));
            }
        }
        let tv = b
            .terminal_value
            .unwrap_or_else(|| quantile(&p.import_price, 0.25).max(0.0) * b.eta_charge * b.eta_discharge);
        obj -= tv * e[n - 1];
        batteries.push(Battery { ch, dis, e });
    }

    // Vehicles.
    let mut vehicles = Vec::new();
    for v in &p.vehicles {
        let mut pv = Vec::with_capacity(n);
        let mut dv = Vec::with_capacity(n);
        let mut delivered = Expression::default();
        let mut within = Expression::default();
        for t in 0..n {
            let price_ok = v
                .max_price
                .is_none_or(|m| p.import_price[t] <= m || p.pv_w[t] > p.base_load_w[t]);
            if !v.available[t] || !price_ok {
                pv.push(None);
                dv.push(None);
                continue;
            }
            let x = vars.add(variable().min(0.0).max(kw(v.max_w)));
            if v.min_w > 0.0 && int_ok(t) {
                let u = vars.add(variable().binary());
                cons.push(constraint!(x >= kw(v.min_w) * u));
                cons.push(constraint!(x <= kw(v.max_w) * u));
            }
            let d = (v.v2h_w > 0.0).then(|| vars.add(variable().min(0.0).max(kw(v.v2h_w))));
            let mut net: Expression = v.eta * h[t] * x;
            if let Some(d) = d {
                net -= h[t] / v.eta * d;
                obj += 0.02 * h[t] * d;
            }
            delivered += net.clone();
            if v.deadline.is_none_or(|dl| t <= dl) {
                within += net;
            }
            obj -= v.extra_value * v.eta * h[t] * x;
            pv.push(Some(x));
            dv.push(d);
        }
        let short = vars.add(variable().min(0.0));
        let need = v.energy_wh / 1000.0;
        if need > 0.0 {
            cons.push(constraint!(within + short >= need));
        }
        cons.push(constraint!(delivered <= v.room_wh / 1000.0));
        let pen = match v.strictness {
            Strictness::Opportunistic => 0.0,
            Strictness::Required => settings.shortfall_penalty,
            Strictness::Immediate => settings.shortfall_penalty * 10.0,
        };
        // Earlier is better for immediate goals.
        if v.strictness == Strictness::Immediate {
            for (t, x) in pv.iter().enumerate() {
                if let Some(x) = x {
                    obj -= 0.001 * (n - t) as f64 * h[t] * *x;
                }
            }
        }
        obj += pen * short;
        vehicles.push(Vehicle {
            p: pv,
            dis: dv,
            short,
        });
    }

    // Thermal stores.
    let mut thermals = Vec::new();
    for th in &p.thermal {
        let discrete = !th.power_levels.is_empty();
        let needs_u = th.min_w > 0.0 || th.min_run_steps > 1 || th.min_pause_steps > 1;
        let mut ps = Vec::with_capacity(n);
        let mut us = Vec::with_capacity(n);
        let mut temps = Vec::with_capacity(n);
        for t in 0..n {
            let x = vars.add(variable().min(0.0).max(kw(th.rated_w)));
            let mut u = None;
            if int_ok(t) && discrete {
                let zs: Vec<(f64, Variable)> = th
                    .power_levels
                    .iter()
                    .filter(|l| **l > 0.0)
                    .map(|l| (kw(*l), vars.add(variable().binary())))
                    .collect();
                let sum: Expression = zs.iter().map(|(_, z)| Expression::from(*z)).sum();
                let level: Expression = zs.iter().map(|(l, z)| *l * *z).sum();
                cons.push(constraint!(sum.clone() <= 1.0));
                cons.push(constraint!(x == level));
                let uu = vars.add(variable().min(0.0).max(1.0));
                cons.push(constraint!(uu == sum));
                u = Some(uu);
            } else if int_ok(t) && needs_u {
                let uu = vars.add(variable().binary());
                cons.push(constraint!(x >= kw(th.min_w) * uu));
                cons.push(constraint!(x <= kw(th.rated_w) * uu));
                u = Some(uu);
            }
            let temp = vars.add(variable());
            let lo = vars.add(variable().min(0.0));
            let hi = vars.add(variable().min(0.0));
            cons.push(constraint!(temp + lo >= th.min_temp[t]));
            cons.push(constraint!(temp - hi <= th.max_temp[t]));
            obj += th.discomfort_per_kh * h[t] * (lo + hi);
            let prev: Expression = if t == 0 {
                Expression::from(th.temp)
            } else {
                Expression::from(temps[t - 1])
            };
            // C·ΔT = h·(COP·P − UA·(T_prev − T_amb) − demand), with P in kW → W.
            let c = th.capacity_wh_per_k;
            let gain = h[t] * th.cop[t] * 1000.0 / c;
            let loss = h[t] * th.loss_w_per_k / c;
            let draw = h[t] * th.demand_w[t] / c;
            cons.push(constraint!(
                temp == prev.clone() * (1.0 - loss) + loss * th.ambient[t] - draw + gain * x
            ));
            ps.push(x);
            us.push(u);
            temps.push(temp);
        }
        // Minimum run and pause times on the integer part.
        let k = settings.integer_steps.min(n);
        if !settings.relaxed && (th.min_run_steps > 1 || th.min_pause_steps > 1) {
            for t in 1..k {
                let (Some(ut), Some(up)) = (us[t], us[t - 1]) else {
                    continue;
                };
                if th.min_run_steps > 1 {
                    let s = vars.add(variable().min(0.0).max(1.0));
                    cons.push(constraint!(s >= ut - up));
                    let end = (t + th.min_run_steps).min(k);
                    let window: Expression = (t..end).filter_map(|j| us[j]).map(Expression::from).sum();
                    cons.push(constraint!(window >= (end - t) as f64 * s));
                }
                if th.min_pause_steps > 1 {
                    let e = vars.add(variable().min(0.0).max(1.0));
                    cons.push(constraint!(e >= up - ut));
                    let end = (t + th.min_pause_steps).min(k);
                    let window: Expression = (t..end).filter_map(|j| us[j]).map(Expression::from).sum();
                    cons.push(constraint!(window <= (end - t) as f64 * (1.0 - e)));
                }
            }
        }
        thermals.push(Thermal {
            p: ps,
            u: us,
            temp: temps,
        });
    }

    // Stores sharing one generator.
    let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, th) in p.thermal.iter().enumerate() {
        if let Some(g) = &th.group {
            groups.entry(g.as_str()).or_default().push(i);
        }
    }
    for members in groups.values().filter(|m| m.len() > 1) {
        let rated = members.iter().map(|i| p.thermal[*i].rated_w).fold(0.0, f64::max);
        for t in 0..n {
            let sum: Expression = members.iter().map(|i| Expression::from(thermals[*i].p[t])).sum();
            cons.push(constraint!(sum <= kw(rated)));
        }
    }

    // Appliances: one start within the window.
    let mut appliances = Vec::new();
    for a in &p.appliances {
        let len = a.profile_w.len();
        let last = a.latest_end.min(n - 1) + 1 - len;
        let starts: Vec<(usize, Variable)> = (a.earliest..=last)
            .map(|k| {
                (
                    k,
                    vars.add(if settings.relaxed {
                        variable().min(0.0).max(1.0)
                    } else {
                        variable().binary()
                    }),
                )
            })
            .collect();
        let sum: Expression = starts.iter().map(|(_, x)| Expression::from(*x)).sum();
        cons.push(constraint!(sum == 1.0));
        appliances.push(Appliance { starts });
    }
    let appliance_power = |ai: usize, t: usize| -> Expression {
        let a = &p.appliances[ai];
        appliances[ai]
            .starts
            .iter()
            .filter(|(k, _)| *k <= t && t < k + a.profile_w.len())
            .map(|(k, x)| kw(a.profile_w[t - k]) * *x)
            .sum()
    };

    // Flexible loads.
    let mut loads = Vec::new();
    for l in &p.loads {
        let ps: Vec<Variable> = (0..n)
            .map(|t| {
                let x = vars.add(variable().min(0.0).max(kw(l.power_w)));
                if !l.modulated && int_ok(t) {
                    let u = vars.add(variable().binary());
                    cons.push(constraint!(x == kw(l.power_w) * u));
                }
                obj -= l.value_per_kwh * h[t] * x;
                x
            })
            .collect();
        let short = vars.add(variable().min(0.0));
        if l.energy_wh > 0.0 {
            let e: Expression = (l.from..=l.to.min(n - 1)).map(|t| h[t] * ps[t]).sum();
            cons.push(constraint!(e + short >= l.energy_wh / 1000.0));
            obj += settings.shortfall_penalty * short;
        }
        loads.push(Load { p: ps, short });
    }

    // Power balance and coupling constraints.
    let no_grid_charge = p.batteries.iter().any(|b| !b.grid_charging);
    let no_batt_export = p.batteries.iter().any(|b| !b.export_allowed);
    for t in 0..n {
        let mut supply: Expression = kw(p.pv_w[t]) + gi[t] - ge[t];
        if let Some(c) = cur[t] {
            supply -= c;
        }
        let mut demand: Expression = Expression::from(kw(p.base_load_w[t]));
        let mut flexible: Expression = Expression::default();
        let mut grid_chargeable: Expression = Expression::default();
        let mut exportable: Expression = kw(p.pv_w[t]).into();
        if let Some(c) = cur[t] {
            exportable -= c;
        }
        for (bi, b) in batteries.iter().enumerate() {
            supply += b.dis[t] - b.ch[t];
            if p.batteries[bi].grid_charging {
                grid_chargeable += b.ch[t];
            }
            if p.batteries[bi].export_allowed {
                exportable += b.dis[t];
            }
        }
        for v in &vehicles {
            if let Some(x) = v.p[t] {
                flexible += x;
            }
            if let Some(d) = v.dis[t] {
                supply += d;
            }
        }
        for th in &thermals {
            flexible += th.p[t];
        }
        for ai in 0..appliances.len() {
            flexible += appliance_power(ai, t);
        }
        for l in &loads {
            flexible += l.p[t];
        }
        demand += flexible.clone();
        cons.push(constraint!(supply == demand));
        // A hybrid inverter's AC output carries PV and its DC-coupled batteries; PV above
        // the limit can only go into those batteries (or be curtailed).
        if let Some(lim) = p.hybrid_ac_limit_w {
            let mut ac: Expression = kw(p.pv_w[t]).into();
            if let Some(c) = cur[t] {
                ac -= c;
            }
            for (bi, b) in batteries.iter().enumerate() {
                if p.batteries[bi].dc_coupled {
                    ac += b.dis[t] - b.ch[t];
                }
            }
            cons.push(constraint!(ac <= kw(lim)));
        }
        if no_grid_charge {
            cons.push(constraint!(
                gi[t] - over_i[t] <= kw(p.base_load_w[t]) + flexible + grid_chargeable
            ));
        }
        if no_batt_export {
            cons.push(constraint!(ge[t] - over_e[t] <= exportable));
        }
    }

    // Solve.
    let mut model = vars
        .minimise(obj.clone())
        .using(microlp)
        .with_time_limit(settings.time_limit_s);
    for c in cons {
        model = model.with(c);
    }
    let sol = match model.solve() {
        Ok(s) => s,
        Err(ResolutionError::Infeasible) => return Err("infeasible".into()),
        Err(ResolutionError::Unbounded) => return Err("unbounded".into()),
        Err(e) => return Err(e.to_string()),
    };
    let elapsed = started.elapsed();
    let method = if settings.relaxed {
        Method::Relaxed
    } else if elapsed.as_secs_f64() >= settings.time_limit_s * 0.98 {
        Method::TimeLimited
    } else {
        Method::Optimal
    };

    // Extract.
    let val = |v: Variable| sol.value(v);
    let mut steps = Vec::with_capacity(n);
    for t in 0..n {
        let mut devices = BTreeMap::new();
        for (bi, b) in batteries.iter().enumerate() {
            let m = &p.batteries[bi];
            devices.insert(
                m.id.clone(),
                DeviceStep {
                    power_w: (val(b.ch[t]) - val(b.dis[t])) * 1000.0,
                    state: Some(val(b.e[t]) / (m.capacity_wh / 1000.0)),
                    on: val(b.ch[t]) + val(b.dis[t]) > 1e-3,
                },
            );
        }
        for (vi, v) in vehicles.iter().enumerate() {
            let x = v.p[t].map_or(0.0, val) - v.dis[t].map_or(0.0, val);
            devices.insert(
                p.vehicles[vi].id.clone(),
                DeviceStep {
                    power_w: x * 1000.0,
                    state: None,
                    on: x.abs() > 1e-3,
                },
            );
        }
        for (hi, th) in thermals.iter().enumerate() {
            let x = val(th.p[t]);
            let on = th.u[t].map_or(x > 1e-3, |u| val(u) > 0.5);
            devices.insert(
                p.thermal[hi].id.clone(),
                DeviceStep {
                    power_w: x * 1000.0,
                    state: Some(val(th.temp[t])),
                    on,
                },
            );
        }
        for (ai, a) in appliances.iter().enumerate() {
            let pw: f64 = a
                .starts
                .iter()
                .filter(|(k, _)| *k <= t && t < k + p.appliances[ai].profile_w.len())
                .map(|(k, x)| p.appliances[ai].profile_w[t - k] * val(*x))
                .sum();
            let starts_now = a.starts.iter().any(|(k, x)| *k == t && val(*x) > 0.5);
            devices.insert(
                p.appliances[ai].id.clone(),
                DeviceStep {
                    power_w: pw,
                    state: None,
                    on: starts_now,
                },
            );
        }
        for (li, l) in loads.iter().enumerate() {
            let x = val(l.p[t]);
            devices.insert(
                p.loads[li].id.clone(),
                DeviceStep {
                    power_w: x * 1000.0,
                    state: None,
                    on: x > 1e-3,
                },
            );
        }
        steps.push(Step {
            interval: p.steps[t],
            import_w: val(gi[t]) * 1000.0,
            export_w: val(ge[t]) * 1000.0,
            pv_w: p.pv_w[t],
            curtailed_w: cur[t].map_or(0.0, val) * 1000.0,
            base_load_w: p.base_load_w[t],
            import_price: p.import_price[t],
            export_price: p.export_price[t],
            devices,
        });
    }

    let mut shortfalls = Vec::new();
    for (vi, v) in vehicles.iter().enumerate() {
        let s = val(v.short);
        let m = &p.vehicles[vi];
        if s > 0.05 && m.strictness != Strictness::Opportunistic {
            shortfalls.push(Shortfall {
                asset: m.id.clone(),
                missing: s * 1000.0,
                unit: "Wh".into(),
                reason: Reason::new("goal_unreachable").with("missing_kwh", format!("{s:.1}")),
            });
        }
    }
    for (li, l) in loads.iter().enumerate() {
        let s = val(l.short);
        if s > 0.05 {
            shortfalls.push(Shortfall {
                asset: p.loads[li].id.clone(),
                missing: s * 1000.0,
                unit: "Wh".into(),
                reason: Reason::new("energy_need_unreachable").with("missing_kwh", format!("{s:.1}")),
            });
        }
    }
    for t in 0..n {
        let oi = val(over_i[t]);
        if oi > 0.01 {
            shortfalls.push(Shortfall {
                asset: openhems_model::AssetId::new("grid"),
                missing: oi * 1000.0,
                unit: "W".into(),
                reason: Reason::new("import_limit_exceeded").with("at", p.steps[t].start),
            });
            break;
        }
    }

    let cost = steps.iter().map(Step::cost).sum();
    let objective = sol.eval(&obj);
    let mut plan = Plan {
        created,
        method,
        solve_ms: elapsed.as_millis() as u64,
        objective,
        cost,
        steps,
        shortfalls,
        explanation: Vec::new(),
    };
    plan.explanation = crate::explain::explain(p, &plan);
    Ok(plan)
}
