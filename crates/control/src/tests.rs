use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use openhems_model::*;
use openhems_planner::{DeviceStep, Method, Plan, Step};
use openhems_units::{Current, Interval, Power, Quality, Soc};

use crate::*;

fn site() -> Site {
    serde_json::from_value(serde_json::json!({
        "name": "Test", "timezone": "Europe/Berlin", "currency": "EUR",
        "location": {"latitude": 52.5, "longitude": 13.4},
        "grid": {"fuse": 35.0},
        "assets": [
            {"id": "grid", "name": "Grid", "kind": "grid"},
            {"id": "pv", "name": "PV", "kind": "pv",
             "capabilities": [{"control": "power_limit", "of": "out"}],
             "params": {"type": "pv", "arrays": [{"name": "s", "peak_power": 10000.0, "tilt": 30.0, "azimuth": 180.0}],
                        "inverter_limit": 10000.0, "export_cap_fraction": null}},
            {"id": "bat", "name": "Battery", "kind": "battery",
             "capabilities": [{"control": "power_setpoint"}, {"control": "mode"}, {"control": "power_limit", "of": "out"}],
             "params": {"type": "battery", "capacity": 10000.0, "max_charge": 5000.0, "max_discharge": 5000.0}},
            {"id": "wb", "name": "Wallbox", "kind": "wallbox", "grid_controllable": true, "priority": 1,
             "capabilities": [{"control": "current_limit"}],
             "params": {"type": "charger", "min_current": 6.0, "max_current": 16.0, "phases": 3}},
            {"id": "hp", "name": "Heat pump", "kind": "heat_pump", "grid_controllable": true, "priority": 5,
             "capabilities": [{"control": "sg_ready"}],
             "params": {"type": "heat_pump", "rated_power": 3000.0,
               "hot_water": {"volume_litres": 300.0, "min": 45.0, "max": 55.0}}},
            {"id": "pump", "name": "Pool pump", "kind": "load", "priority": 0,
             "capabilities": [{"control": "switch"}],
             "params": {"type": "load", "power": 800.0}}
        ]
    }))
    .unwrap()
}

fn t(s: u64) -> Timestamp {
    openhems_units::interval::add(
        "2026-11-30T10:00:00Z".parse().unwrap(),
        core::time::Duration::from_secs(s),
    )
}

fn state(grid_w: f64, now: Timestamp) -> SiteState {
    let mut s = SiteState::default();
    let set = |s: &mut SiteState, id: &str, ch: Channel, v: Value| {
        s.asset_mut(&AssetId::new(id)).set(ch, v, now, Quality::Measured)
    };
    set(&mut s, "grid", Channel::Power, Value::Power(Power::watts(grid_w)));
    set(&mut s, "pv", Channel::Power, Value::Power(Power::watts(-7000.0)));
    set(&mut s, "bat", Channel::Power, Value::Power(Power::ZERO));
    set(&mut s, "bat", Channel::Soc, Value::Soc(Soc::percent(60.0)));
    set(&mut s, "wb", Channel::VehicleConnected, Value::Bool(true));
    set(&mut s, "wb", Channel::Power, Value::Power(Power::ZERO));
    set(&mut s, "hp", Channel::Power, Value::Power(Power::watts(300.0)));
    s
}

fn find<'a>(o: &'a Output, id: &str, c: Control) -> Option<&'a Command> {
    o.commands
        .iter()
        .find(|x| x.asset.as_str() == id && x.control == c)
}

#[test]
fn solar_surplus_feeds_the_car_then_the_pump() {
    let site = site();
    let mut modes = Modes::default();
    modes
        .defaults
        .insert(AssetId::new("wb"), Mode::Charge(ChargeMode::Solar));
    let mut c = Controller::new(ControlConfig::default());
    let none = BTreeSet::new();
    let st = state(-6000.0, t(0));
    let o = c.cycle(&Input {
        site: &site,
        state: &st,
        plan: None,
        modes: &modes,
        now: t(0),
        goal_reached: &none,
        signals: Signals::default(),
    });
    assert!((o.balance.surplus.w() - 6000.0).abs() < 1.0);
    // Enable delay running: car waits; the pump (800 W) gets surplus.
    assert_eq!(
        find(&o, "wb", Control::CurrentLimit).unwrap().value,
        Value::Current(Current::ZERO)
    );
    let st = state(-6000.0, t(61));
    let o = c.cycle(&Input {
        site: &site,
        state: &st,
        plan: None,
        modes: &modes,
        now: t(61),
        goal_reached: &none,
        signals: Signals::default(),
    });
    // The heat pump has higher priority than the car: it was offered surplus first and
    // reserves about 1.2 kW more than it draws; the car gets the rest (4.8 kW → 6 A).
    let sg = find(&o, "hp", Control::SgReady).unwrap();
    assert_eq!(sg.value, Value::SgReady(SgReady::Recommended));
    let cur = find(&o, "wb", Control::CurrentLimit)
        .unwrap()
        .value
        .as_current()
        .unwrap();
    assert_eq!(cur, Current::amps(6.0));
    // The pool pump started while the car was waiting and keeps running on what is left.
    assert_eq!(
        find(&o, "pump", Control::Switch).unwrap().value,
        Value::Bool(true)
    );
    // Battery without plan: self-consumption.
    assert_eq!(
        find(&o, "bat", Control::Mode).unwrap().value,
        Value::Text("self_consumption".into())
    );
    // PV not curtailed.
    assert_eq!(
        find(&o, "pv", Control::PowerLimit(Direction::Out)).unwrap().value,
        Value::Power(Power::watts(10_000.0))
    );
}

#[test]
fn fuse_protection_caps_the_charger() {
    let site = site();
    let mut modes = Modes::default();
    modes
        .defaults
        .insert(AssetId::new("wb"), Mode::Charge(ChargeMode::Now));
    let mut c = Controller::new(ControlConfig::default());
    let mut st = state(20_000.0, t(0));
    st.asset_mut(&AssetId::new("wb")).set(
        Channel::Power,
        Value::Power(Power::watts(11_000.0)),
        t(0),
        Quality::Measured,
    );
    st.asset_mut(&AssetId::new("grid")).set(
        Channel::PhaseCurrent(Phase::L1),
        Value::Current(Current::amps(38.0)),
        t(0),
        Quality::Measured,
    );
    let none = BTreeSet::new();
    let o = c.cycle(&Input {
        site: &site,
        state: &st,
        plan: None,
        modes: &modes,
        now: t(0),
        goal_reached: &none,
        signals: Signals::default(),
    });
    let cmd = find(&o, "wb", Control::CurrentLimit).unwrap();
    assert_eq!(cmd.origin, Origin::Safety);
    // 38 A on L1 against 33.25 A allowed: about 6 A less than the 16 A it drew.
    let a = cmd.value.as_current().unwrap().a();
    assert!((6.0..=10.0).contains(&a), "{a}");
    assert!(o.notes.iter().any(|r| r.code == "load_shed"));
}

#[test]
fn plan_drives_battery_and_heat_pump() {
    let site = site();
    let modes = Modes::default();
    let mut c = Controller::new(ControlConfig::default());
    let iv = Interval::new(t(0), t(900));
    let mut devices = BTreeMap::new();
    devices.insert(
        AssetId::new("bat"),
        DeviceStep {
            power_w: 4000.0,
            state: Some(0.7),
            on: true,
        },
    );
    devices.insert(
        AssetId::new("hp"),
        DeviceStep {
            power_w: 2800.0,
            state: Some(55.0),
            on: true,
        },
    );
    let plan = Plan {
        created: t(0),
        method: Method::Optimal,
        solve_ms: 1,
        objective: 0.0,
        cost: 0.0,
        steps: vec![Step {
            interval: iv,
            import_w: 7000.0,
            export_w: 0.0,
            pv_w: 0.0,
            curtailed_w: 0.0,
            base_load_w: 500.0,
            import_price: 0.1,
            export_price: 0.08,
            devices,
        }],
        shortfalls: vec![],
        explanation: vec![],
    };
    let mut st = state(7000.0, t(0));
    st.asset_mut(&AssetId::new("pv"))
        .set(Channel::Power, Value::Power(Power::ZERO), t(0), Quality::Measured);
    let none = BTreeSet::new();
    let o = c.cycle(&Input {
        site: &site,
        state: &st,
        plan: Some(&plan),
        modes: &modes,
        now: t(0),
        goal_reached: &none,
        signals: Signals::default(),
    });
    let b = find(&o, "bat", Control::PowerSetpoint).unwrap();
    assert_eq!(b.value, Value::Power(Power::watts(4000.0)));
    assert_eq!(b.valid_until, Some(t(900)));
    assert_eq!(
        find(&o, "hp", Control::SgReady).unwrap().value,
        Value::SgReady(SgReady::Forced)
    );
}

#[test]
fn grid_operator_limit_caps_controllable_devices() {
    let site = site();
    let mut modes = Modes::default();
    modes
        .defaults
        .insert(AssetId::new("wb"), Mode::Charge(ChargeMode::Now));
    let cfg = ControlConfig {
        consumption_control: Some(ConsumptionControl::germany()),
        ..ControlConfig::default()
    };
    let mut c = Controller::new(cfg);
    let mut st = state(12_000.0, t(0));
    st.grid_limits.push(GridLimit {
        direction: Direction::In,
        power: Power::watts(4200.0),
        source: LimitSource::Lpc,
        since: t(0),
        until: None,
    });
    let none = BTreeSet::new();
    let o = c.cycle(&Input {
        site: &site,
        state: &st,
        plan: None,
        modes: &modes,
        now: t(0),
        goal_reached: &none,
        signals: Signals::default(),
    });
    // Two controllable devices: 8.4 kW guaranteed; the heat pump draws 300 W first
    // (higher priority), so the car may take up to 8.1 kW → 11 A on three phases.
    let a = find(&o, "wb", Control::CurrentLimit)
        .unwrap()
        .value
        .as_current()
        .unwrap();
    assert_eq!(a, Current::amps(11.0));
    assert!(o.notes.iter().any(|r| r.code == "grid_limit_active"));
}

#[test]
fn export_limit_curtails_pv() {
    let mut site = site();
    site.grid.export_limit = Some(Power::watts(3000.0));
    let mut modes = Modes::default();
    modes
        .defaults
        .insert(AssetId::new("wb"), Mode::Charge(ChargeMode::Off));
    modes
        .defaults
        .insert(AssetId::new("pump"), Mode::Load(LoadMode::Off));
    let mut c = Controller::new(ControlConfig::default());
    let st = state(-6000.0, t(0));
    let none = BTreeSet::new();
    let o = c.cycle(&Input {
        site: &site,
        state: &st,
        plan: None,
        modes: &modes,
        now: t(0),
        goal_reached: &none,
        signals: Signals::default(),
    });
    let lim = find(&o, "pv", Control::PowerLimit(Direction::Out))
        .unwrap()
        .value
        .as_power()
        .unwrap();
    // 6 kW export against 2.85 kW allowed (with margin): 7 kW production cut by 3.15 kW.
    assert!((lim.w() - (7000.0 - (6000.0 - 2850.0))).abs() < 1.0, "{lim}");
    let rel = c.release(&site, t(10));
    assert!(
        rel.iter()
            .any(|r| r.asset.as_str() == "hp" && r.value == Value::SgReady(SgReady::Normal))
    );
    assert!(
        rel.iter()
            .any(|r| r.asset.as_str() == "bat" && r.control == Control::Mode)
    );
}

#[test]
fn off_grid_keeps_the_reserve() {
    let site = site();
    let mut modes = Modes::default();
    modes
        .defaults
        .insert(AssetId::new("wb"), Mode::Charge(ChargeMode::Solar));
    let none = BTreeSet::new();
    let island = |soc: f64| {
        let mut st = state(0.0, t(0));
        let a = st.asset_mut(&AssetId::new("bat"));
        a.set(
            Channel::Power,
            Value::Power(Power::watts(4000.0)),
            t(0),
            Quality::Measured,
        );
        a.set(
            Channel::Soc,
            Value::Soc(Soc::percent(soc)),
            t(0),
            Quality::Measured,
        );
        st.asset_mut(&AssetId::new("bat"))
            .set(Channel::OffGrid, Value::Bool(true), t(0), Quality::Measured);
        st
    };
    let mut c = Controller::new(ControlConfig::default());
    let st = island(40.0);
    assert!(Controller::off_grid(&site, &st));
    let o = c.cycle(&Input {
        site: &site,
        state: &st,
        plan: None,
        modes: &modes,
        now: t(0),
        goal_reached: &none,
        signals: Signals::default(),
    });
    assert!(o.notes.iter().any(|r| r.code == "off_grid"));
    assert!(o.balance.surplus.w() < 1.0, "{:?}", o.balance);
    let st = island(90.0);
    let o = c.cycle(&Input {
        site: &site,
        state: &st,
        plan: None,
        modes: &modes,
        now: t(1),
        goal_reached: &none,
        signals: Signals::default(),
    });
    assert!((o.balance.surplus.w() - 4000.0).abs() < 1.0, "{:?}", o.balance);
    // Grid meter without voltage also counts.
    let mut st = state(0.0, t(0));
    for p in Phase::ALL {
        st.asset_mut(&AssetId::new("grid")).set(
            Channel::PhaseVoltage(p),
            Value::Number(0.0),
            t(0),
            Quality::Measured,
        );
    }
    assert!(Controller::off_grid(&site, &st));
}

fn run(c: &mut Controller, site: &Site, st: &SiteState, modes: &Modes, now: Timestamp) -> Output {
    let none = BTreeSet::new();
    c.cycle(&Input {
        site,
        state: st,
        plan: None,
        modes,
        now,
        goal_reached: &none,
        signals: Signals::default(),
    })
}

#[test]
fn circuit_limits_the_charger() {
    let mut site = site();
    site.circuits.push(Circuit {
        id: "garage".into(),
        name: "Garage".into(),
        fuse: Current::amps(16.0),
        max_power: Some(Power::watts(5000.0)),
        parent: None,
        assets: vec![AssetId::new("wb")],
    });
    let mut modes = Modes::default();
    modes
        .defaults
        .insert(AssetId::new("wb"), Mode::Charge(ChargeMode::Now));
    let mut c = Controller::new(ControlConfig::default());
    let o = run(&mut c, &site, &state(0.0, t(0)), &modes, t(0));
    let cur = find(&o, "wb", Control::CurrentLimit)
        .unwrap()
        .value
        .as_current()
        .unwrap();
    assert_eq!(cur, Current::amps(7.0), "5 kW on three phases");
}

#[test]
fn peak_shaving_lifts_a_hold() {
    let site = site();
    let mut modes = Modes::default();
    modes
        .defaults
        .insert(AssetId::new("bat"), Mode::Battery(BatteryMode::Hold));
    let cfg = ControlConfig {
        peak_limit: Some(Power::watts(3000.0)),
        ..ControlConfig::default()
    };
    let mut c = Controller::new(cfg);
    let o = run(&mut c, &site, &state(6000.0, t(0)), &modes, t(0));
    let cmd = find(&o, "bat", Control::PowerLimit(Direction::Out)).unwrap();
    assert_eq!(cmd.origin, Origin::Safety);
    assert!(cmd.value.as_power().unwrap().w() > 0.0);
    // Below the limit the hold stands.
    let o = run(&mut c, &site, &state(2000.0, t(1)), &modes, t(1));
    assert_eq!(
        find(&o, "bat", Control::PowerLimit(Direction::Out))
            .unwrap()
            .value,
        Value::Power(Power::ZERO)
    );
}

#[test]
fn boost_drains_the_battery_into_the_car() {
    let site = site();
    let mut modes = Modes::default();
    modes
        .defaults
        .insert(AssetId::new("wb"), Mode::Charge(ChargeMode::Boost));
    let mut c = Controller::new(ControlConfig::default());
    run(&mut c, &site, &state(0.0, t(0)), &modes, t(0));
    let o = run(&mut c, &site, &state(0.0, t(61)), &modes, t(61));
    let cur = find(&o, "wb", Control::CurrentLimit)
        .unwrap()
        .value
        .as_current()
        .unwrap();
    assert!(cur >= Current::amps(6.0), "{cur:?}");
    // Below the floor there is nothing to boost with.
    let mut low = state(0.0, t(62));
    low.asset_mut(&AssetId::new("bat")).set(
        Channel::Soc,
        Value::Soc(Soc::percent(10.0)),
        t(62),
        Quality::Measured,
    );
    let mut c = Controller::new(ControlConfig::default());
    run(&mut c, &site, &low, &modes, t(62));
    let o = run(&mut c, &site, &low, &modes, t(130));
    assert_eq!(
        find(&o, "wb", Control::CurrentLimit).unwrap().value,
        Value::Current(Current::ZERO)
    );
}

#[test]
fn cheap_price_charges_fast_in_solar_mode() {
    let mut site = site();
    if let Some(a) = site.assets.iter_mut().find(|a| a.id.as_str() == "wb")
        && let AssetParams::Charger(c) = &mut a.params
    {
        c.cheap_below = Some(0.15);
    }
    let mut modes = Modes::default();
    modes
        .defaults
        .insert(AssetId::new("wb"), Mode::Charge(ChargeMode::Solar));
    let mut c = Controller::new(ControlConfig::default());
    let none = BTreeSet::new();
    let o = c.cycle(&Input {
        site: &site,
        state: &state(500.0, t(0)),
        plan: None,
        modes: &modes,
        now: t(0),
        goal_reached: &none,
        signals: Signals {
            import: Some(0.12),
            ..Signals::default()
        },
    });
    assert_eq!(
        find(&o, "wb", Control::CurrentLimit).unwrap().value,
        Value::Current(Current::amps(16.0))
    );
}
