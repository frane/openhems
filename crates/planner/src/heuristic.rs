//! Rule-based fallback when the optimiser fails or runs out of time (requirements R-5.5):
//! goals go to the cheapest admissible intervals, heat stores are kept inside their band,
//! batteries run for self-consumption.

use std::collections::BTreeMap;

use openhems_model::Reason;

use crate::plan::{DeviceStep, Method, Plan, Shortfall, Step};
use crate::problem::Problem;

fn cheapest(order: &mut [usize], price: &[f64]) {
    order.sort_by(|a, b| price[*a].total_cmp(&price[*b]).then(a.cmp(b)));
}

pub fn solve(p: &Problem, created: jiff::Timestamp) -> Result<Plan, String> {
    p.validate()?;
    let n = p.len();
    let h: Vec<f64> = (0..n).map(|t| p.hours(t)).collect();
    let mut demand: Vec<f64> = p.base_load_w.clone();
    let mut devices: Vec<BTreeMap<openhems_model::AssetId, DeviceStep>> = vec![BTreeMap::new(); n];
    let mut shortfalls = Vec::new();
    // Effective price: surplus PV counts at the export price.
    let eff = |t: usize, demand: &[f64]| {
        if p.pv_w[t] > demand[t] {
            p.export_price[t]
        } else {
            p.import_price[t]
        }
    };

    // Vehicles.
    for v in &p.vehicles {
        let last = v.deadline.unwrap_or(n - 1);
        let mut order: Vec<usize> = (0..=last).filter(|t| v.available[*t]).collect();
        let prices: Vec<f64> = (0..n).map(|t| eff(t, &demand)).collect();
        cheapest(&mut order, &prices);
        let mut need = v.energy_wh.min(v.room_wh);
        for t in order {
            if need <= 0.0 {
                break;
            }
            if v.max_price.is_some_and(|m| prices[t] > m) {
                continue;
            }
            let w = (need / (v.eta * h[t])).min(v.max_w).max(v.min_w).min(v.max_w);
            demand[t] += w;
            need -= w * v.eta * h[t];
            devices[t].insert(
                v.id.clone(),
                DeviceStep {
                    power_w: w,
                    state: None,
                    on: true,
                },
            );
        }
        if need > 50.0 && v.strictness != openhems_model::Strictness::Opportunistic {
            shortfalls.push(Shortfall {
                asset: v.id.clone(),
                missing: need,
                unit: "Wh".into(),
                reason: Reason::new("goal_unreachable").with("missing_kwh", format!("{:.1}", need / 1000.0)),
            });
        }
    }

    // Appliances: cheapest start.
    for a in &p.appliances {
        let len = a.profile_w.len();
        let last = a.latest_end.min(n - 1) + 1 - len;
        let best = (a.earliest..=last)
            .min_by(|x, y| {
                let c = |k: usize| {
                    (0..len)
                        .map(|i| eff(k + i, &demand) * a.profile_w[i] * h[k + i])
                        .sum::<f64>()
                };
                c(*x).total_cmp(&c(*y))
            })
            .unwrap_or(a.earliest);
        for (i, w) in a.profile_w.iter().enumerate() {
            demand[best + i] += w;
            devices[best + i].insert(
                a.id.clone(),
                DeviceStep {
                    power_w: *w,
                    state: None,
                    on: i == 0,
                },
            );
        }
    }

    // Flexible loads with an energy need.
    for l in &p.loads {
        let mut order: Vec<usize> = (l.from..=l.to.min(n - 1)).collect();
        let prices: Vec<f64> = (0..n).map(|t| eff(t, &demand)).collect();
        cheapest(&mut order, &prices);
        let mut need = l.energy_wh;
        for t in order {
            if need <= 0.0 {
                break;
            }
            let w = if l.modulated {
                (need / h[t]).min(l.power_w)
            } else {
                l.power_w
            };
            demand[t] += w;
            need -= w * h[t];
            devices[t].insert(
                l.id.clone(),
                DeviceStep {
                    power_w: w,
                    state: None,
                    on: true,
                },
            );
        }
    }

    // Heat stores: run when cheap and not full, or when needed to stay in the band.
    for th in &p.thermal {
        let mut sorted = p.import_price.clone();
        sorted.sort_by(f64::total_cmp);
        let cheap = sorted[sorted.len() / 3];
        let mut temp = th.temp;
        let mut running_for = 0usize;
        for t in 0..n {
            let c = th.capacity_wh_per_k;
            let passive = temp - h[t] * (th.loss_w_per_k * (temp - th.ambient[t]) + th.demand_w[t]) / c;
            let gain_full = h[t] * th.cop[t] * th.rated_w / c;
            let want = passive < th.min_temp[t]
                || (eff(t, &demand) <= cheap && passive + gain_full <= th.max_temp[t])
                || (running_for > 0 && running_for < th.min_run_steps);
            let w = if want {
                let needed = ((th.max_temp[t] - passive) * c / (h[t] * th.cop[t])).clamp(0.0, th.rated_w);
                if th.min_w > 0.0 {
                    needed.max(th.min_w)
                } else {
                    needed
                }
            } else {
                0.0
            };
            running_for = if w > 0.0 { running_for + 1 } else { 0 };
            temp = passive + h[t] * th.cop[t] * w / c;
            demand[t] += w;
            devices[t].insert(
                th.id.clone(),
                DeviceStep {
                    power_w: w,
                    state: Some(temp),
                    on: w > 0.0,
                },
            );
        }
    }

    // Batteries: self-consumption.
    let mut socs: Vec<f64> = p.batteries.iter().map(|b| b.soc).collect();
    let mut steps = Vec::with_capacity(n);
    for t in 0..n {
        let mut net = demand[t] - p.pv_w[t];
        for (bi, b) in p.batteries.iter().enumerate() {
            let cap = b.capacity_wh;
            let w = if net < 0.0 {
                let room = (b.max_soc - socs[bi]).max(0.0) * cap / (b.eta_charge * h[t]);
                (-net).min(b.max_charge_w).min(room)
            } else {
                let avail = (socs[bi] - b.min_soc).max(0.0) * cap * b.eta_discharge / h[t];
                -(net.min(b.max_discharge_w).min(avail))
            };
            socs[bi] += if w >= 0.0 {
                w * b.eta_charge * h[t] / cap
            } else {
                w / b.eta_discharge * h[t] / cap
            };
            net += w;
            devices[t].insert(
                b.id.clone(),
                DeviceStep {
                    power_w: w,
                    state: Some(socs[bi]),
                    on: w.abs() > 1.0,
                },
            );
        }
        let curtailed = if p.curtailable_pv && p.export_price[t] < 0.0 && net < 0.0 {
            -net
        } else {
            0.0
        };
        let net = net + curtailed;
        steps.push(Step {
            interval: p.steps[t],
            import_w: net.max(0.0),
            export_w: (-net).max(0.0),
            pv_w: p.pv_w[t],
            curtailed_w: curtailed,
            base_load_w: p.base_load_w[t],
            import_price: p.import_price[t],
            export_price: p.export_price[t],
            devices: std::mem::take(&mut devices[t]),
        });
    }
    let cost: f64 = steps.iter().map(Step::cost).sum();
    let mut plan = Plan {
        created,
        method: Method::Heuristic,
        solve_ms: 0,
        objective: cost,
        cost,
        steps,
        shortfalls,
        explanation: Vec::new(),
    };
    plan.explanation = crate::explain::explain(p, &plan);
    Ok(plan)
}
