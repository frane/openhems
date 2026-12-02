//! A simulated household for development, demos and scenario tests.
//!
//! One [`World`] holds the physics (sun, house load, battery, vehicle, hot-water tank,
//! switchable loads); simulated drivers expose it through the normal driver contract, so
//! the whole stack — drivers, controller, planner — runs unchanged. The world advances
//! lazily to the time of each poll, so it works with real and with virtual clocks.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{
    AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome,
};
use openhems_model::{
    ApplyOutcome, AssetKind, Capability, Channel, Control, Direction, Phase, SgReady, TempRole, Value,
};
use openhems_units::{Current, Energy, Power, Soc, Temperature};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorldConfig {
    pub latitude: f64,
    pub longitude: f64,
    pub pv_peak_w: f64,
    /// 0 = clear sky, 1 = overcast.
    pub clouds: f64,
    pub base_load_w: f64,
    pub battery_wh: f64,
    pub battery_max_w: f64,
    pub battery_soc: f64,
    pub ev_capacity_wh: f64,
    pub ev_soc: f64,
    pub ev_connected: bool,
    pub tank_litres: f64,
    pub tank_temp: f64,
    pub heat_pump_w: f64,
    pub outdoor: f64,
}

impl Default for WorldConfig {
    fn default() -> Self {
        Self {
            latitude: 52.5,
            longitude: 13.4,
            pv_peak_w: 10_000.0,
            clouds: 0.2,
            base_load_w: 400.0,
            battery_wh: 10_000.0,
            battery_max_w: 5000.0,
            battery_soc: 0.5,
            ev_capacity_wh: 60_000.0,
            ev_soc: 0.4,
            ev_connected: true,
            tank_litres: 300.0,
            tank_temp: 48.0,
            heat_pump_w: 2500.0,
            outdoor: 5.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum BatteryMode {
    SelfConsumption,
    Setpoint(f64),
}

#[derive(Debug)]
pub struct WorldState {
    pub cfg: WorldConfig,
    pub now: Option<Timestamp>,
    pub battery_soc: f64,
    pub battery_mode: BatteryMode,
    pub battery_discharge_limit: f64,
    pub battery_charge_limit: f64,
    pub battery_w: f64,
    pub pv_limit: f64,
    pub pv_w: f64,
    pub ev_connected: bool,
    pub ev_soc: f64,
    pub ev_current: f64,
    pub ev_phases: u8,
    pub ev_w: f64,
    pub ev_energy_wh: f64,
    pub sg: SgReady,
    pub hp_w: f64,
    pub tank_temp: f64,
    pub hot_water_setpoint: f64,
    /// The heat pump does not answer until then (demo).
    pub heat_pump_down_until: Option<Timestamp>,
    pub relays: [bool; 4],
    pub relay_w: [f64; 4],
    pub grid_w: f64,
    pub import_wh: f64,
    pub export_wh: f64,
    pub writes: Vec<String>,
}

#[derive(Clone)]
pub struct World {
    inner: Arc<Mutex<WorldState>>,
}

impl World {
    pub fn new(cfg: WorldConfig) -> Self {
        let s = WorldState {
            battery_soc: cfg.battery_soc,
            battery_mode: BatteryMode::SelfConsumption,
            battery_discharge_limit: cfg.battery_max_w,
            battery_charge_limit: cfg.battery_max_w,
            battery_w: 0.0,
            pv_limit: f64::INFINITY,
            pv_w: 0.0,
            ev_connected: cfg.ev_connected,
            ev_soc: cfg.ev_soc,
            ev_current: 16.0,
            ev_phases: 3,
            ev_w: 0.0,
            ev_energy_wh: 0.0,
            sg: SgReady::Normal,
            hp_w: 0.0,
            tank_temp: cfg.tank_temp,
            hot_water_setpoint: 48.0,
            heat_pump_down_until: None,
            relays: [false; 4],
            relay_w: [800.0, 2000.0, 0.0, 0.0],
            grid_w: 0.0,
            import_wh: 0.0,
            export_wh: 0.0,
            writes: Vec::new(),
            now: None,
            cfg,
        };
        Self {
            inner: Arc::new(Mutex::new(s)),
        }
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut WorldState) -> R) -> R {
        f(&mut self.inner.lock().unwrap())
    }

    /// The simulated weather ahead, hourly, as a weather forecast — what the household's sky
    /// will do, so the planner of a simulation sees the same sun as the simulated roof.
    pub fn weather(&self, from: Timestamp, hours: u32) -> openhems_forecast::weather::WeatherForecast {
        let s = self.inner.lock().unwrap();
        let start =
            Timestamp::from_second(from.as_second() - from.as_second().rem_euclid(3600)).unwrap_or(from);
        let points = (0..hours)
            .map(|h| {
                let a = openhems_units::interval::add(
                    start,
                    core::time::Duration::from_secs(u64::from(h) * 3600),
                );
                let b = openhems_units::interval::add(a, core::time::Duration::from_secs(3600));
                // Mean of the hour from four samples.
                let ghi = (0..4)
                    .map(|q| {
                        let t =
                            openhems_units::interval::add(a, core::time::Duration::from_secs(450 + q * 900));
                        Self::ghi(&s, t)
                    })
                    .sum::<f64>()
                    / 4.0;
                openhems_forecast::weather::WeatherPoint {
                    interval: openhems_units::Interval::new(a, b),
                    ghi,
                    dni: None,
                    dhi: None,
                    temperature: openhems_units::Temperature::celsius(s.cfg.outdoor),
                    cloud_cover: Some(s.cfg.clouds),
                    wind: None,
                }
            })
            .collect();
        openhems_forecast::weather::WeatherForecast {
            source: "simulation".into(),
            issued: from,
            points,
        }
    }

    fn ghi(s: &WorldState, t: Timestamp) -> f64 {
        let sun = openhems_forecast::sun::position(t, s.cfg.latitude, s.cfg.longitude);
        if !sun.is_up() {
            return 0.0;
        }
        let ghi_clear = 1000.0 * (sun.elevation().to_radians().sin()).max(0.0).powf(1.15);
        ghi_clear * (1.0 - 0.75 * s.cfg.clouds.clamp(0.0, 1.0))
    }

    /// Clear-sky PV estimate reduced by clouds.
    fn pv_available(s: &WorldState, t: Timestamp) -> f64 {
        let sun = openhems_forecast::sun::position(t, s.cfg.latitude, s.cfg.longitude);
        if !sun.is_up() {
            return 0.0;
        }
        let ghi_clear = 1000.0 * (sun.elevation().to_radians().sin()).max(0.0).powf(1.15);
        let ghi = ghi_clear * (1.0 - 0.75 * s.cfg.clouds.clamp(0.0, 1.0));
        let irr = openhems_forecast::sun::decompose(ghi, &sun);
        let poa = openhems_forecast::sun::plane_of_array(&irr, &sun, 30.0, 180.0, 0.2);
        (s.cfg.pv_peak_w * poa / 1000.0 * 0.86).max(0.0)
    }

    fn base_load(s: &WorldState, t: Timestamp) -> f64 {
        let h = (t.as_second().rem_euclid(86_400) as f64 / 3600.0 + s.cfg.longitude / 15.0).rem_euclid(24.0);
        let peak = if (6.5..8.5).contains(&h) || (18.0..21.0).contains(&h) {
            2.5
        } else {
            1.0
        };
        s.cfg.base_load_w * peak
    }

    /// Advances the physics to `now` in steps of at most 10 s.
    pub fn advance(&self, now: Timestamp) {
        let mut s = self.inner.lock().unwrap();
        let Some(mut t) = s.now else {
            s.now = Some(now);
            Self::settle(&mut s, now);
            return;
        };
        while t < now {
            let dt = (now.as_second() - t.as_second()).clamp(1, 10) as f64;
            t = openhems_units::interval::add(t, core::time::Duration::from_secs(dt as u64));
            Self::settle(&mut s, t);
            let h = dt / 3600.0;
            // Battery
            let cap = s.cfg.battery_wh.max(1.0);
            let e = if s.battery_w >= 0.0 {
                s.battery_w * 0.95
            } else {
                s.battery_w / 0.95
            };
            s.battery_soc = (s.battery_soc + e * h / cap).clamp(0.0, 1.0);
            // Vehicle
            if s.ev_connected && s.ev_w > 0.0 {
                s.ev_soc = (s.ev_soc + s.ev_w * 0.9 * h / s.cfg.ev_capacity_wh).min(1.0);
                s.ev_energy_wh += s.ev_w * h;
            }
            // Tank: 1.163 Wh per litre and kelvin; COP 3; losses 1.5 W/K and 100 W tapping.
            let c = s.cfg.tank_litres * 1.163;
            let heat = s.hp_w * 3.0 - 1.5 * (s.tank_temp - 20.0) - 100.0;
            s.tank_temp += heat * h / c;
            if s.grid_w > 0.0 {
                s.import_wh += s.grid_w * h;
            } else {
                s.export_wh -= s.grid_w * h;
            }
        }
        s.now = Some(now);
    }

    /// Recomputes powers for the instant `t`.
    fn settle(s: &mut WorldState, t: Timestamp) {
        s.pv_w = Self::pv_available(s, t).min(s.pv_limit);
        // Vehicle draws what the current allows until full.
        s.ev_w = if s.ev_connected && s.ev_current >= 6.0 && s.ev_soc < 1.0 {
            s.ev_current * 230.0 * f64::from(s.ev_phases)
        } else {
            0.0
        };
        // Heat pump follows SG-Ready and its own thermostat.
        let (target, run) = match s.sg {
            SgReady::Blocked => (0.0, false),
            SgReady::Normal => (s.hot_water_setpoint, true),
            SgReady::Recommended => (s.hot_water_setpoint + 5.0, true),
            SgReady::Forced => (60.0, true),
        };
        let hyst = if s.hp_w > 0.0 { 0.0 } else { 3.0 };
        s.hp_w = if run && s.tank_temp < target - hyst {
            s.cfg.heat_pump_w
        } else {
            0.0
        };
        let relays: f64 = s
            .relays
            .iter()
            .zip(s.relay_w)
            .filter(|(on, _)| **on)
            .map(|(_, w)| w)
            .sum();
        let load = Self::base_load(s, t) + s.ev_w + s.hp_w + relays;
        let net = load - s.pv_w;
        let soc = s.battery_soc;
        let maxw = s.cfg.battery_max_w;
        s.battery_w = match s.battery_mode {
            BatteryMode::SelfConsumption => {
                if net < 0.0 {
                    (-net).min(maxw).min(s.battery_charge_limit).min(if soc >= 1.0 {
                        0.0
                    } else {
                        f64::INFINITY
                    })
                } else {
                    -(net.min(maxw).min(s.battery_discharge_limit).min(if soc <= 0.05 {
                        0.0
                    } else {
                        f64::INFINITY
                    }))
                }
            }
            BatteryMode::Setpoint(w) => {
                if (w > 0.0 && soc >= 1.0) || (w < 0.0 && soc <= 0.05) {
                    0.0
                } else {
                    w.clamp(-maxw, maxw)
                }
            }
        };
        s.grid_w = net + s.battery_w;
    }
}

fn cx_now(cx: &DriverCx, w: &World) -> Timestamp {
    let now = cx.now();
    w.advance(now);
    now
}

/// Hybrid inverter: grid meter, PV and battery.
pub struct SimInverter(pub World);

#[async_trait]
impl Driver for SimInverter {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "openHEMS".into(),
            model: "Simulated hybrid inverter".into(),
            serial: Some("SIM-INV".into()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyIn),
                        Capability::Reads(Channel::EnergyOut),
                        Capability::Reads(Channel::PhaseCurrent(Phase::L1)),
                    ],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Accepts(Control::PowerLimit(Direction::Out)),
                    ],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::Soc),
                        Capability::Accepts(Control::PowerSetpoint),
                        Capability::Accepts(Control::PowerLimit(Direction::Out)),
                        Capability::Accepts(Control::PowerLimit(Direction::In)),
                        Capability::Accepts(Control::Mode),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx_now(cx, &self.0);
        Ok(self.0.with(|s| {
            vec![
                ChannelUpdate::new("grid", Channel::Power, Value::Power(Power::watts(s.grid_w)), now),
                ChannelUpdate::new(
                    "grid",
                    Channel::EnergyIn,
                    Value::Energy(Energy::wh(s.import_wh)),
                    now,
                ),
                ChannelUpdate::new(
                    "grid",
                    Channel::EnergyOut,
                    Value::Energy(Energy::wh(s.export_wh)),
                    now,
                ),
                ChannelUpdate::new(
                    "grid",
                    Channel::PhaseCurrent(Phase::L1),
                    Value::Current(Current::amps(s.grid_w.max(0.0) / 690.0)),
                    now,
                ),
                ChannelUpdate::new("pv", Channel::Power, Value::Power(Power::watts(-s.pv_w)), now),
                ChannelUpdate::new(
                    "battery",
                    Channel::Power,
                    Value::Power(Power::watts(s.battery_w)),
                    now,
                ),
                ChannelUpdate::new(
                    "battery",
                    Channel::Soc,
                    Value::Soc(Soc::fraction(s.battery_soc)),
                    now,
                ),
            ]
        }))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        cx_now(cx, &self.0);
        self.0.with(|s| {
            s.writes.push(format!("{asset} {control} {value}"));
            match (asset, control) {
                ("battery", Control::Mode) => {
                    s.battery_mode = BatteryMode::SelfConsumption;
                    s.battery_discharge_limit = s.cfg.battery_max_w;
                    s.battery_charge_limit = s.cfg.battery_max_w;
                }
                ("battery", Control::PowerSetpoint) => {
                    s.battery_mode = BatteryMode::Setpoint(value.as_power().map_or(0.0, |p| p.w()))
                }
                ("battery", Control::PowerLimit(Direction::Out)) => {
                    s.battery_mode = BatteryMode::SelfConsumption;
                    s.battery_discharge_limit = value.as_power().map_or(0.0, |p| p.w());
                }
                ("battery", Control::PowerLimit(Direction::In)) => {
                    s.battery_charge_limit = value.as_power().map_or(0.0, |p| p.w())
                }
                ("pv", Control::PowerLimit(Direction::Out)) => {
                    s.pv_limit = value.as_power().map_or(f64::INFINITY, |p| p.w())
                }
                _ => return Err(Error::Unsupported(format!("{asset}: {control}"))),
            }
            Ok(outcome(value, None, 0.0))
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.0.with(|s| {
            s.battery_mode = BatteryMode::SelfConsumption;
            s.pv_limit = f64::INFINITY;
        });
        Ok(())
    }
}

/// Charge point with a vehicle.
pub struct SimCharger(pub World);

#[async_trait]
impl Driver for SimCharger {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "openHEMS".into(),
            model: "Simulated charger".into(),
            serial: Some("SIM-EVSE".into()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "charger".into(),
                    kind: AssetKind::Wallbox,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyIn),
                        Capability::Reads(Channel::VehicleConnected),
                        Capability::Reads(Channel::PhasesInUse),
                        Capability::Accepts(Control::CurrentLimit),
                        Capability::Accepts(Control::Phases),
                    ],
                },
                AssetDescription {
                    key: "vehicle".into(),
                    kind: AssetKind::Vehicle,
                    capabilities: vec![Capability::Reads(Channel::Soc)],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx_now(cx, &self.0);
        Ok(self.0.with(|s| {
            vec![
                ChannelUpdate::new("charger", Channel::Power, Value::Power(Power::watts(s.ev_w)), now),
                ChannelUpdate::new(
                    "charger",
                    Channel::EnergyIn,
                    Value::Energy(Energy::wh(s.ev_energy_wh)),
                    now,
                ),
                ChannelUpdate::new(
                    "charger",
                    Channel::VehicleConnected,
                    Value::Bool(s.ev_connected),
                    now,
                ),
                ChannelUpdate::new(
                    "charger",
                    Channel::PhasesInUse,
                    Value::Number(f64::from(s.ev_phases)),
                    now,
                ),
                ChannelUpdate::new("vehicle", Channel::Soc, Value::Soc(Soc::fraction(s.ev_soc)), now),
            ]
        }))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        cx_now(cx, &self.0);
        self.0.with(|s| {
            s.writes.push(format!("charger {control} {value}"));
            match control {
                Control::CurrentLimit => {
                    let a = value.as_current().map_or(0.0, |c| c.a());
                    s.ev_current = if a < 6.0 { 0.0 } else { a.min(16.0) };
                    Ok(outcome(
                        value,
                        Some(Value::Current(Current::amps(s.ev_current))),
                        0.5,
                    ))
                }
                Control::Phases => {
                    s.ev_phases = if value.as_f64().unwrap_or(3.0) <= 1.0 {
                        1
                    } else {
                        3
                    };
                    Ok(ApplyOutcome::Applied { read_back: None })
                }
                c => Err(Error::Unsupported(format!("{c}"))),
            }
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.0.with(|s| s.ev_current = 16.0);
        Ok(())
    }
}

/// Heat pump with a hot-water tank, controlled through SG-Ready and a setpoint.
pub struct SimHeatPump(pub World);

#[async_trait]
impl Driver for SimHeatPump {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "openHEMS".into(),
            model: "Simulated heat pump".into(),
            serial: Some("SIM-HP".into()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Reads(Channel::SgReadyState),
                    Capability::Accepts(Control::SgReady),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::HotWater)),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx_now(cx, &self.0);
        if self.0.with(|s| s.heat_pump_down_until.is_some_and(|t| now < t)) {
            return Err(Error::Timeout);
        }
        Ok(self.0.with(|s| {
            vec![
                ChannelUpdate::new(
                    "heat_pump",
                    Channel::Power,
                    Value::Power(Power::watts(s.hp_w)),
                    now,
                ),
                ChannelUpdate::new(
                    "heat_pump",
                    Channel::Temperature(TempRole::HotWater),
                    Value::Temperature(Temperature::celsius(s.tank_temp)),
                    now,
                ),
                ChannelUpdate::new("heat_pump", Channel::SgReadyState, Value::SgReady(s.sg), now),
            ]
        }))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        cx_now(cx, &self.0);
        self.0.with(|s| {
            s.writes.push(format!("heat_pump {control} {value}"));
            match control {
                Control::SgReady => {
                    s.sg = value
                        .as_sg_ready()
                        .ok_or_else(|| Error::Unsupported(format!("{value}")))?;
                    Ok(outcome(value, Some(Value::SgReady(s.sg)), 0.0))
                }
                Control::TemperatureSetpoint(TempRole::HotWater) => {
                    s.hot_water_setpoint = value.as_temperature().map_or(48.0, |t| t.c());
                    Ok(ApplyOutcome::Applied { read_back: None })
                }
                c => Err(Error::Unsupported(format!("{c}"))),
            }
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.0.with(|s| s.sg = SgReady::Normal);
        Ok(())
    }
}

/// Four relays with fixed loads (pool pump 800 W, heating rod 2 kW, two spare).
pub struct SimRelays(pub World);

#[async_trait]
impl Driver for SimRelays {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "openHEMS".into(),
            model: "Simulated relays".into(),
            serial: None,
            firmware: None,
            assets: (0..4)
                .map(|i| AssetDescription {
                    key: format!("relay{i}"),
                    kind: AssetKind::Load,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::SwitchState),
                        Capability::Accepts(Control::Switch),
                    ],
                })
                .collect(),
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx_now(cx, &self.0);
        Ok(self.0.with(|s| {
            (0..4)
                .flat_map(|i| {
                    let k = format!("relay{i}");
                    [
                        ChannelUpdate::new(&k, Channel::SwitchState, Value::Bool(s.relays[i]), now),
                        ChannelUpdate::new(
                            &k,
                            Channel::Power,
                            Value::Power(Power::watts(if s.relays[i] { s.relay_w[i] } else { 0.0 })),
                            now,
                        ),
                    ]
                })
                .collect()
        }))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        cx_now(cx, &self.0);
        let i: usize = asset
            .trim_start_matches("relay")
            .parse()
            .map_err(|_| Error::Unsupported(asset.into()))?;
        if control != Control::Switch || i >= 4 {
            return Err(Error::Unsupported(format!("{asset}: {control}")));
        }
        self.0.with(|s| {
            s.relays[i] = value.as_bool().unwrap_or(false);
            Ok(outcome(value, Some(Value::Bool(s.relays[i])), 0.0))
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.0.with(|s| s.relays = [false; 4]);
        Ok(())
    }
}

/// Which simulated device to create.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimKind {
    Inverter,
    Charger,
    HeatPump,
    Relays,
}

pub fn driver(kind: SimKind, w: &World) -> Box<dyn Driver> {
    match kind {
        SimKind::Inverter => Box::new(SimInverter(w.clone())),
        SimKind::Charger => Box::new(SimCharger(w.clone())),
        SimKind::HeatPump => Box::new(SimHeatPump(w.clone())),
        SimKind::Relays => Box::new(SimRelays(w.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    struct Clock(AtomicI64);
    impl openhems_driver::Clock for Clock {
        fn now(&self) -> Timestamp {
            Timestamp::from_second(self.0.load(Ordering::SeqCst)).unwrap()
        }
    }

    #[tokio::test]
    async fn battery_balances_and_follows_setpoints() {
        let w = World::new(WorldConfig {
            ev_connected: false,
            ..WorldConfig::default()
        });
        let clock = Arc::new(Clock(AtomicI64::new(
            "2026-06-21T11:00:00Z".parse::<Timestamp>().unwrap().as_second(),
        )));
        let cx = DriverCx::new(clock.clone(), Arc::new(openhems_http::ScriptedHttp::new()));
        let mut inv = SimInverter(w.clone());
        let u = inv.poll(&cx).await.unwrap();
        let grid = u[0].value.as_power().unwrap().w();
        let bat = u[5].value.as_power().unwrap().w();
        // Summer noon: the battery charges at its maximum and the rest is exported.
        assert_eq!(bat, 5000.0);
        assert!(grid < 0.0, "{grid}");
        inv.apply(
            &cx,
            "battery",
            Control::PowerSetpoint,
            &Value::Power(Power::watts(-3000.0)),
        )
        .await
        .unwrap();
        clock.0.fetch_add(3600, Ordering::SeqCst);
        inv.poll(&cx).await.unwrap();
        let soc = w.with(|s| s.battery_soc);
        assert!(soc < 0.5, "{soc}");

        let mut hp = SimHeatPump(w.clone());
        hp.apply(
            &cx,
            "heat_pump",
            Control::SgReady,
            &Value::SgReady(SgReady::Forced),
        )
        .await
        .unwrap();
        let t0 = w.with(|s| s.tank_temp);
        clock.0.fetch_add(1800, Ordering::SeqCst);
        hp.poll(&cx).await.unwrap();
        assert!(w.with(|s| s.tank_temp) > t0 + 3.0);
    }
}
