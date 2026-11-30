//! Turns a plan into reasons a person can read ("charging 01:00–04:30: cheapest hours
//! before 07:00, avg 21.4 ct/kWh").

use openhems_model::{AssetId, Reason};

use crate::plan::Plan;
use crate::problem::Problem;

/// Contiguous runs of steps where `f` holds.
fn blocks(n: usize, f: impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for t in 0..=n {
        let on = t < n && f(t);
        match (on, start) {
            (true, None) => start = Some(t),
            (false, Some(s)) => {
                out.push((s, t - 1));
                start = None;
            }
            _ => {}
        }
    }
    out
}

fn weighted_price(plan: &Plan, id: &AssetId, from: usize, to: usize) -> (f64, f64) {
    let mut e = 0.0;
    let mut c = 0.0;
    for s in &plan.steps[from..=to] {
        let h = s.interval.duration().as_secs_f64() / 3600.0;
        let w = s.devices.get(id).map_or(0.0, |d| d.power_w.max(0.0));
        // Surplus PV is valued at the export price.
        let surplus = (s.pv_w - s.curtailed_w - s.base_load_w).max(0.0);
        let from_pv = w.min(surplus);
        let price = (from_pv * s.export_price + (w - from_pv) * s.import_price) / w.max(1e-9);
        e += w * h / 1000.0;
        c += price * w * h / 1000.0;
    }
    (e, if e > 0.0 { c / e } else { 0.0 })
}

fn pv_share(plan: &Plan, id: &AssetId, from: usize, to: usize) -> f64 {
    let (mut pv, mut all) = (0.0, 0.0);
    for s in &plan.steps[from..=to] {
        let w = s.devices.get(id).map_or(0.0, |d| d.power_w.max(0.0));
        let surplus = (s.pv_w - s.curtailed_w - s.base_load_w).max(0.0);
        pv += w.min(surplus);
        all += w;
    }
    if all > 0.0 { pv / all } else { 0.0 }
}

pub fn explain(p: &Problem, plan: &Plan) -> Vec<Reason> {
    let n = plan.steps.len();
    let mean_price = p.import_price.iter().sum::<f64>() / n.max(1) as f64;
    let mut out = Vec::new();
    let cents = |x: f64| format!("{:.1}", x * 100.0);

    for v in &p.vehicles {
        for (a, b) in blocks(n, |t| {
            plan.steps[t].devices.get(&v.id).is_some_and(|d| d.power_w > 1.0)
        }) {
            let (kwh, price) = weighted_price(plan, &v.id, a, b);
            let mut r = Reason::new("vehicle_charging")
                .with("asset", &v.id)
                .with("from", plan.steps[a].interval.start)
                .with("to", plan.steps[b].interval.end)
                .with("kwh", format!("{kwh:.1}"))
                .with("avg_ct", cents(price))
                .with("horizon_avg_ct", cents(mean_price))
                .with("pv_share", format!("{:.0}", pv_share(plan, &v.id, a, b) * 100.0));
            if let Some(d) = v.deadline {
                r = r.with("deadline", plan.steps[d].interval.end);
            }
            out.push(r);
        }
    }

    for b in &p.batteries {
        let charging = |t: usize| plan.steps[t].devices.get(&b.id).is_some_and(|d| d.power_w > 50.0);
        let grid_charge = |t: usize| charging(t) && plan.steps[t].import_w > plan.steps[t].base_load_w + 50.0;
        for (a, z) in blocks(n, grid_charge) {
            let (kwh, price) = weighted_price(plan, &b.id, a, z);
            out.push(
                Reason::new("battery_grid_charging")
                    .with("asset", &b.id)
                    .with("from", plan.steps[a].interval.start)
                    .with("to", plan.steps[z].interval.end)
                    .with("kwh", format!("{kwh:.1}"))
                    .with("avg_ct", cents(price))
                    .with("horizon_avg_ct", cents(mean_price)),
            );
        }
        // Holding back: battery idle while importing at a below-average price, with energy
        // in store, because a more expensive period follows.
        let hold = |t: usize| {
            let s = &plan.steps[t];
            s.import_w > 100.0
                && s.import_price < mean_price
                && s.devices
                    .get(&b.id)
                    .is_some_and(|d| d.power_w.abs() < 50.0 && d.state.unwrap_or(0.0) > b.min_soc + 0.05)
        };
        for (a, z) in blocks(n, hold) {
            out.push(
                Reason::new("battery_holding")
                    .with("asset", &b.id)
                    .with("from", plan.steps[a].interval.start)
                    .with("to", plan.steps[z].interval.end)
                    .with("price_ct", cents(plan.steps[a].import_price)),
            );
        }
    }

    for th in &p.thermal {
        for (a, z) in blocks(n, |t| {
            plan.steps[t]
                .devices
                .get(&th.id)
                .is_some_and(|d| d.power_w > 50.0)
        }) {
            let (kwh, price) = weighted_price(plan, &th.id, a, z);
            let end_temp = plan.steps[z]
                .devices
                .get(&th.id)
                .and_then(|d| d.state)
                .unwrap_or(f64::NAN);
            let pv = pv_share(plan, &th.id, a, z);
            let code = if pv > 0.5 {
                "heat_on_surplus"
            } else if price < mean_price {
                "heat_on_cheap_power"
            } else {
                "heat_to_keep_comfort"
            };
            out.push(
                Reason::new(code)
                    .with("asset", &th.id)
                    .with("from", plan.steps[a].interval.start)
                    .with("to", plan.steps[z].interval.end)
                    .with("kwh", format!("{kwh:.1}"))
                    .with("avg_ct", cents(price))
                    .with("temp", format!("{end_temp:.1}")),
            );
        }
    }

    for ap in &p.appliances {
        if let Some(t) = (0..n).find(|t| plan.steps[*t].devices.get(&ap.id).is_some_and(|d| d.on)) {
            let len = ap.profile_w.len();
            let (kwh, price) = weighted_price(plan, &ap.id, t, (t + len - 1).min(n - 1));
            out.push(
                Reason::new("appliance_start")
                    .with("asset", &ap.id)
                    .with("at", plan.steps[t].interval.start)
                    .with("kwh", format!("{kwh:.2}"))
                    .with("avg_ct", cents(price))
                    .with("latest_end", plan.steps[ap.latest_end.min(n - 1)].interval.end),
            );
        }
    }

    for (a, z) in blocks(n, |t| plan.steps[t].curtailed_w > 50.0) {
        out.push(
            Reason::new("pv_curtailed")
                .with("from", plan.steps[a].interval.start)
                .with("to", plan.steps[z].interval.end)
                .with("export_ct", cents(plan.steps[a].export_price)),
        );
    }

    for (a, z) in blocks(n, |t| {
        plan.steps[t].import_w >= p.import_limit_w[t] - 1.0 && p.import_limit_w[t] > 0.0
    }) {
        out.push(
            Reason::new("import_limit_binding")
                .with("from", plan.steps[a].interval.start)
                .with("to", plan.steps[z].interval.end)
                .with("limit_w", format!("{:.0}", p.import_limit_w[a])),
        );
    }

    for s in &plan.shortfalls {
        out.push(s.reason.clone().with("asset", &s.asset));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_detection() {
        let v = [false, true, true, false, true];
        assert_eq!(blocks(5, |t| v[t]), vec![(1, 2), (4, 4)]);
    }
}
