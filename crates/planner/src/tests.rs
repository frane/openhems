use core::time::Duration;

use jiff::Timestamp;
use openhems_model::{AssetId, Strictness};
use openhems_units::Interval;

use crate::problem::*;
use crate::{Method, Settings, heuristic, milp, plan};

fn t0() -> Timestamp {
    "2026-11-30T00:00:00Z".parse().unwrap()
}

/// Hourly horizon with night 10 ct, day 30 ct, evening 50 ct.
fn base_problem(hours: usize) -> Problem {
    let steps =
        Interval::starting(t0(), Duration::from_secs(3600 * hours as u64)).steps(Duration::from_secs(3600));
    let price: Vec<f64> = (0..hours)
        .map(|h| match h % 24 {
            0..=5 => 0.10,
            17..=20 => 0.50,
            _ => 0.30,
        })
        .collect();
    Problem {
        steps,
        import_price: price,
        export_price: vec![0.08; hours],
        base_load_w: vec![500.0; hours],
        pv_w: vec![0.0; hours],
        import_limit_w: vec![20_000.0; hours],
        export_limit_w: vec![20_000.0; hours],
        peak_counts: vec![],
        curtailable_pv: false,
        hybrid_ac_limit_w: None,
        co2_g_per_kwh: None,
        batteries: vec![],
        vehicles: vec![],
        thermal: vec![],
        appliances: vec![],
        loads: vec![],
        objective: Objective::default(),
    }
}

fn battery() -> BatteryModel {
    BatteryModel {
        id: AssetId::new("bat"),
        capacity_wh: 10_000.0,
        soc: 0.1,
        min_soc: 0.1,
        max_soc: 1.0,
        max_charge_w: 5000.0,
        max_discharge_w: 5000.0,
        eta_charge: 0.95,
        eta_discharge: 0.95,
        wear_per_kwh: 0.02,
        grid_charging: true,
        export_allowed: false,
        terminal_value: Some(0.0),
        min_soc_at: vec![],
        dc_coupled: false,
    }
}

#[test]
fn battery_arbitrage() {
    let mut p = base_problem(24);
    p.batteries.push(battery());
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    let id = AssetId::new("bat");
    let night: f64 = plan.steps[0..6].iter().map(|s| s.devices[&id].power_w).sum();
    let evening: f64 = plan.steps[17..21].iter().map(|s| s.devices[&id].power_w).sum();
    assert!(night > 5000.0, "charges at night: {night}");
    assert!(evening < -1500.0, "discharges in the evening: {evening}");
    // No export of battery energy.
    assert!(plan.steps.iter().all(|s| s.export_w < 1.0));
    assert!(plan.explanation.iter().any(|r| r.code == "battery_grid_charging"));
    // Cheaper than without the battery.
    let without = milp::solve(&base_problem(24), &Settings::default(), t0()).unwrap();
    assert!(
        plan.cost < without.cost - 0.5,
        "{} vs {}",
        plan.cost,
        without.cost
    );
}

#[test]
fn no_grid_charging_when_forbidden() {
    let mut p = base_problem(24);
    let mut b = battery();
    b.grid_charging = false;
    b.terminal_value = Some(0.3);
    p.batteries.push(b);
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    assert!(
        plan.steps
            .iter()
            .all(|s| s.devices[&AssetId::new("bat")].power_w < 1.0)
    );
}

fn vehicle(need_kwh: f64, deadline: usize, n: usize) -> VehicleModel {
    VehicleModel {
        id: AssetId::new("ev"),
        available: vec![true; n],
        energy_wh: need_kwh * 1000.0,
        deadline: Some(deadline),
        min_w: 4140.0,
        max_w: 11_000.0,
        eta: 0.9,
        strictness: Strictness::Required,
        max_price: None,
        extra_value: 0.0,
        room_wh: 60_000.0,
        v2h_w: 0.0,
    }
}

#[test]
fn vehicle_charges_in_cheapest_hours_before_deadline() {
    let mut p = base_problem(24);
    p.vehicles.push(vehicle(20.0, 7, 24));
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    let id = AssetId::new("ev");
    let delivered: f64 = plan.steps[..=7]
        .iter()
        .map(|s| s.devices[&id].power_w * 0.9)
        .sum::<f64>()
        / 1000.0;
    assert!((delivered - 20.0).abs() < 0.1, "{delivered}");
    // Only in the 10 ct hours, and above the minimum power where charging.
    for s in &plan.steps[..=7] {
        let w = s.devices[&id].power_w;
        if w > 1.0 {
            assert!(s.import_price < 0.2, "charges at {}", s.import_price);
            assert!(w >= 4139.0, "{w}");
        }
    }
    assert!(plan.shortfalls.is_empty());
    assert!(plan.explanation.iter().any(|r| r.code == "vehicle_charging"));
}

#[test]
fn unreachable_goal_reports_shortfall() {
    let mut p = base_problem(4);
    p.vehicles.push(vehicle(100.0, 1, 4));
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    assert_eq!(plan.shortfalls.len(), 1);
    assert!((plan.shortfalls[0].missing - (100_000.0 - 2.0 * 11_000.0 * 0.9)).abs() < 50.0);
}

#[test]
fn import_limit_is_respected() {
    let mut p = base_problem(24);
    p.import_limit_w = vec![6000.0; 24];
    p.vehicles.push(vehicle(20.0, 7, 24));
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    assert!(plan.steps.iter().all(|s| s.import_w <= 6000.0 + 1.0));
}

#[test]
fn peak_charge_spreads_charging() {
    // A capacity charge makes a new monthly peak expensive: the car charges at low power
    // over more hours instead of fast in the cheapest ones, up to the peak already reached.
    let mut p = base_problem(24);
    p.vehicles.push(vehicle(20.0, 7, 24));
    p.objective.peak_per_kw = 5.0;
    p.objective.peak_floor_kw = 5.0;
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    let max = plan.steps.iter().map(|s| s.import_w).fold(0.0, f64::max);
    assert!(max <= 5000.0 + 1.0, "{max}");
    assert!(plan.shortfalls.is_empty());
    // Hours that do not count for the peak are free to go higher.
    p.peak_counts = (0..24).map(|t| t >= 4).collect();
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    let max_counting = plan.steps[4..].iter().map(|s| s.import_w).fold(0.0, f64::max);
    assert!(max_counting <= 5000.0 + 1.0, "{max_counting}");
}

#[test]
fn pv_surplus_goes_to_vehicle() {
    let mut p = base_problem(24);
    for h in 10..15 {
        p.pv_w[h] = 6000.0;
    }
    let mut v = vehicle(0.0, 23, 24);
    v.deadline = None;
    v.strictness = Strictness::Opportunistic;
    v.extra_value = 0.09;
    v.min_w = 1380.0;
    p.vehicles.push(v);
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    let id = AssetId::new("ev");
    for h in 10..15 {
        assert!(
            (plan.steps[h].devices[&id].power_w - 5500.0).abs() < 1.0,
            "{:?}",
            plan.steps[h]
        );
        assert!(plan.steps[h].export_w < 1.0);
    }
    assert!(plan.steps[0].devices[&id].power_w < 1.0);
}

fn tank() -> ThermalModel {
    ThermalModel {
        id: AssetId::new("hp"),
        kind: ThermalKind::HotWater,
        capacity_wh_per_k: 300.0 * 1.163,
        temp: 48.0,
        min_temp: vec![45.0; 24],
        max_temp: vec![58.0; 24],
        loss_w_per_k: 1.5,
        ambient: vec![20.0; 24],
        demand_w: (0..24)
            .map(|h| if h == 7 || h == 19 { 1500.0 } else { 50.0 })
            .collect(),
        cop: vec![3.0; 24],
        rated_w: 2000.0,
        min_w: 600.0,
        min_run_steps: 1,
        min_pause_steps: 1,
        discomfort_per_kh: 1.0,
        power_levels: vec![],
        group: None,
    }
}

#[test]
fn hot_water_stays_in_band_and_prefers_cheap_hours() {
    let mut p = base_problem(24);
    p.thermal.push(tank());
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    let id = AssetId::new("hp");
    for (t, s) in plan.steps.iter().enumerate() {
        let d = s.devices[&id];
        let temp = d.state.unwrap();
        assert!((44.9..=58.1).contains(&temp), "{temp} at {}", s.interval.start);
        // Minimum modulation is exact within the integer part of the horizon.
        if d.power_w > 1.0 && t < Settings::default().integer_steps {
            assert!(d.power_w >= 599.0);
        }
    }
    let night: f64 = plan.steps[..6].iter().map(|s| s.devices[&id].power_w).sum();
    let evening: f64 = plan.steps[17..21].iter().map(|s| s.devices[&id].power_w).sum();
    assert!(night > evening, "{night} {evening}");
}

#[test]
fn appliance_in_cheapest_window() {
    let mut p = base_problem(24);
    p.appliances.push(ApplianceModel {
        id: AssetId::new("dw"),
        profile_w: vec![2000.0, 200.0],
        earliest: 8,
        latest_end: 23,
    });
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    let start = plan
        .steps
        .iter()
        .position(|s| s.devices[&AssetId::new("dw")].on)
        .unwrap();
    // 30 ct before 17:00 or after 21:00; never in the 50 ct block.
    assert!(!(16..=20).contains(&start), "{start}");
    assert!(plan.explanation.iter().any(|r| r.code == "appliance_start"));
}

#[test]
fn negative_export_price_curtails() {
    let mut p = base_problem(6);
    p.curtailable_pv = true;
    p.pv_w = vec![8000.0; 6];
    p.export_price = vec![-0.05; 6];
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    assert!(
        plan.steps
            .iter()
            .all(|s| s.export_w < 1.0 && (s.curtailed_w - 7500.0).abs() < 1.0)
    );
}

#[test]
fn heuristic_and_fallback_chain() {
    let mut p = base_problem(24);
    p.batteries.push(battery());
    p.vehicles.push(vehicle(20.0, 7, 24));
    p.thermal.push(tank());
    p.appliances.push(ApplianceModel {
        id: AssetId::new("dw"),
        profile_w: vec![2000.0],
        earliest: 0,
        latest_end: 23,
    });
    let h = heuristic::solve(&p, t0()).unwrap();
    assert_eq!(h.method, Method::Heuristic);
    let ev: f64 = h.steps[..=7]
        .iter()
        .map(|s| s.devices.get(&AssetId::new("ev")).map_or(0.0, |d| d.power_w))
        .sum();
    assert!(ev * 0.9 >= 19_900.0, "{ev}");
    let full = plan(&p, &Settings::default(), t0()).unwrap();
    assert!(matches!(full.method, Method::Optimal | Method::TimeLimited));
    assert!(full.cost <= h.cost + 0.01, "{} vs {}", full.cost, h.cost);
}

#[test]
fn quarter_hour_horizon_solves_quickly() {
    // 12 h of quarter hours + 24 h of hours, everything at once.
    let horizon = crate::Horizon::default();
    let steps = horizon.steps(t0());
    let n = steps.len();
    assert_eq!(n, 48 + 24);
    let mut p = base_problem(n);
    p.steps = steps;
    p.import_price = (0..n).map(|i| 0.2 + 0.1 * ((i as f64) / 7.0).sin()).collect();
    p.batteries.push(battery());
    let mut v = vehicle(15.0, 40, n);
    v.available = vec![true; n];
    p.vehicles.push(v);
    let mut th = tank();
    th.min_temp = vec![45.0; n];
    th.max_temp = vec![58.0; n];
    th.ambient = vec![20.0; n];
    th.demand_w = vec![150.0; n];
    th.cop = vec![3.0; n];
    th.min_run_steps = 2;
    th.min_pause_steps = 2;
    p.thermal.push(th);
    let started = std::time::Instant::now();
    let plan = plan(
        &p,
        &Settings {
            time_limit_s: 20.0,
            ..Settings::default()
        },
        t0(),
    )
    .unwrap();
    assert!(started.elapsed().as_secs_f64() < 30.0);
    assert!(plan.shortfalls.is_empty(), "{:?}", plan.shortfalls);
}

mod build {
    use std::collections::BTreeMap;

    use openhems_model::*;
    use openhems_tariff::{PriceCurve, PricePoint};
    use openhems_units::{Interval, Price, Quality, Soc};

    use super::t0;
    use crate::build::{Horizon, Inputs, build};
    use crate::problem::Objective;
    use crate::{Settings, plan};

    fn site() -> Site {
        serde_json::from_value(serde_json::json!({
            "name": "Test", "timezone": "Europe/Berlin", "currency": "EUR",
            "location": {"latitude": 52.5, "longitude": 13.4},
            "grid": {"fuse": 35.0},
            "assets": [
                {"id": "grid", "name": "Grid", "kind": "grid"},
                {"id": "bat", "name": "Battery", "kind": "battery",
                 "capabilities": [{"control": "power_setpoint"}],
                 "params": {"type": "battery", "capacity": 10000.0, "max_charge": 5000.0, "max_discharge": 5000.0}},
                {"id": "wb", "name": "Wallbox", "kind": "wallbox",
                 "params": {"type": "charger", "min_current": 6.0, "max_current": 16.0, "phases": 3}},
                {"id": "car", "name": "Car", "kind": "vehicle", "parent": "wb",
                 "params": {"type": "vehicle", "capacity": 60000.0}},
                {"id": "hp", "name": "Heat pump", "kind": "heat_pump",
                 "params": {"type": "heat_pump", "rated_power": 3000.0, "min_modulation": 0.3,
                   "heating": {"room_min": 20.0, "room_max": 22.5, "flow_at_minus_10": 45.0, "flow_at_plus_15": 28.0},
                   "hot_water": {"volume_litres": 300.0, "min": 45.0, "max": 55.0}}}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn builds_and_plans_a_whole_site() {
        let site = site();
        assert!(site.validate().is_empty(), "{:?}", site.validate());
        let now = t0();
        let mut state = SiteState::default();
        state.asset_mut(&AssetId::new("bat")).set(
            Channel::Soc,
            Value::Soc(Soc::percent(30.0)),
            now,
            Quality::Measured,
        );
        state.asset_mut(&AssetId::new("wb")).set(
            Channel::VehicleConnected,
            Value::Bool(true),
            now,
            Quality::Measured,
        );
        state.asset_mut(&AssetId::new("car")).set(
            Channel::Soc,
            Value::Soc(Soc::percent(40.0)),
            now,
            Quality::Measured,
        );
        let span = Interval::starting(now, core::time::Duration::from_secs(48 * 3600));
        let prices = PriceCurve::new(
            span.steps(core::time::Duration::from_secs(3600))
                .into_iter()
                .enumerate()
                .map(|(i, s)| {
                    let p = if i % 24 < 6 { 0.15 } else { 0.35 };
                    PricePoint {
                        quality: Quality::Final,
                        ..PricePoint::new(s, Price::per_kwh(p))
                    }
                })
                .collect(),
        );
        let goals = vec![Goal {
            id: "car".into(),
            asset: AssetId::new("car"),
            target: Target::Soc {
                soc: Soc::percent(80.0),
            },
            not_before: None,
            by: "2026-11-30T06:00:00Z".parse().unwrap(),
            strictness: Strictness::Required,
            max_price: None,
        }];
        let inputs = Inputs {
            site: &site,
            state: &state,
            now,
            horizon: Horizon::default(),
            import_prices: &prices,
            export_prices: None,
            pv: None,
            base_load: None,
            heat_demand: BTreeMap::new(),
            weather: None,
            co2: None,
            goals: &goals,
            appliances: &[],
            export_cap: None,
            objective: Objective::default(),
            excluded: &[],
            tariff: None,
        };
        let p = build(&inputs).unwrap();
        assert_eq!(p.batteries.len(), 1);
        assert_eq!(p.vehicles.len(), 1);
        assert!((p.vehicles[0].energy_wh - 24_000.0).abs() < 1.0);
        assert_eq!(p.thermal.len(), 2);
        assert_eq!(p.thermal[0].group.as_deref(), Some("hp"));
        let plan = plan(&p, &Settings::default(), now).unwrap();
        assert!(plan.shortfalls.is_empty(), "{:?}", plan.shortfalls);
        let charged: f64 = plan.device_energy_wh(&AssetId::new("wb"));
        assert!(charged * 0.9 >= 23_900.0, "{charged}");
    }

    #[test]
    fn vehicle_request_without_goal() {
        // No goal set: the vehicle asks over ISO 15118 for 30 kWh by the morning and accepts
        // at most 7 kW.
        let site = site();
        let now = t0();
        let mut state = SiteState::default();
        let set = |st: &mut SiteState, a: &str, c: Channel, v: Value| {
            st.asset_mut(&AssetId::new(a)).set(c, v, now, Quality::Measured);
        };
        set(&mut state, "wb", Channel::VehicleConnected, Value::Bool(true));
        set(
            &mut state,
            "car",
            Channel::EnergyRequest,
            Value::Energy(openhems_units::Energy::wh(30_000.0)),
        );
        let by: jiff::Timestamp = "2026-11-30T06:00:00Z".parse().unwrap();
        set(
            &mut state,
            "car",
            Channel::Departure,
            Value::Number(by.as_second() as f64),
        );
        set(
            &mut state,
            "car",
            Channel::MaxChargePower,
            Value::Power(openhems_units::Power::watts(7000.0)),
        );
        let span = Interval::starting(now, core::time::Duration::from_secs(48 * 3600));
        let prices = PriceCurve::new(
            span.steps(core::time::Duration::from_secs(3600))
                .into_iter()
                .map(|s| PricePoint {
                    quality: Quality::Final,
                    ..PricePoint::new(s, Price::per_kwh(0.3))
                })
                .collect(),
        );
        let inputs = Inputs {
            site: &site,
            state: &state,
            now,
            horizon: Horizon::default(),
            import_prices: &prices,
            export_prices: None,
            pv: None,
            base_load: None,
            heat_demand: BTreeMap::new(),
            weather: None,
            co2: None,
            goals: &[],
            appliances: &[],
            export_cap: None,
            objective: Objective::default(),
            excluded: &[],
            tariff: None,
        };
        let p = build(&inputs).unwrap();
        let v = &p.vehicles[0];
        assert!((v.energy_wh - 30_000.0).abs() < 1.0);
        assert!(v.deadline.is_some());
        assert!((v.max_w - 7000.0).abs() < 1.0);
    }
}

#[test]
fn hybrid_inverter_stores_pv_above_its_ac_limit() {
    let mut p = base_problem(24);
    // 10 kW of PV at noon behind a 6 kW inverter; export pays, so without the limit the
    // battery would not need to take anything.
    for h in 10..14 {
        p.pv_w[h] = 10_000.0;
    }
    p.export_price = vec![0.20; 24];
    p.hybrid_ac_limit_w = Some(6000.0);
    let mut b = battery();
    b.dc_coupled = true;
    b.soc = 0.1;
    b.grid_charging = false;
    b.terminal_value = Some(0.3);
    p.batteries.push(b);
    let plan = milp::solve(&p, &Settings::default(), t0()).unwrap();
    let id = AssetId::new("bat");
    for h in 10..14 {
        let s = &plan.steps[h];
        let bat = s.devices[&id].power_w;
        let ac = s.pv_w - s.curtailed_w - bat;
        assert!(ac <= 6000.0 + 1.0, "hour {h}: AC {ac} W (battery {bat} W)");
    }
    let stored: f64 = plan.steps[10..14]
        .iter()
        .map(|s| s.devices[&id].power_w.max(0.0))
        .sum();
    // Room for 9 kWh; 16 kWh exceed the AC limit, so the battery fills from the clipped PV.
    assert!(stored >= 8000.0, "the battery takes the clipped PV: {stored}");
}
