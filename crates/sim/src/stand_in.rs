//! A simulated stand-in for any device: it describes itself as the real product and runs
//! its parts in the simulated house. The first device with a part takes the house's own
//! (its roof, battery, car, heat pump, relays); every further one brings equipment of its
//! own, which joins the same balance at the grid point.

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{
    AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome,
};
use openhems_model::{
    ApplyOutcome, AssetKind, Capability, Channel, Control, Direction, Phase, SgReady, TempRole, Value,
};
use openhems_units::{Current, Energy, Power, Soc, Temperature};

use crate::{BatteryMode, World, WorldState, cx_now};

/// Equipment a stand-in brings beyond the house's own.
#[derive(Clone, Debug)]
pub struct Extra {
    pub device: String,
    pub key: String,
    pub token: u64,
    pub kind: AssetKind,
    pub active: bool,
    /// Power now, W (positive into the equipment).
    pub w: f64,
    /// Rated power: the array's peak, the load's draw, the battery's or heat pump's maximum.
    pub rated_w: f64,
    pub on: bool,
    pub limit: f64,
    pub soc: f64,
    pub capacity_wh: f64,
    pub mode: BatteryMode,
    pub charge_limit: f64,
    pub discharge_limit: f64,
    pub connected: bool,
    pub current: f64,
    pub phases: u8,
    pub energy_wh: f64,
    pub sg: SgReady,
    pub temp: f64,
    pub setpoint: f64,
}

impl Extra {
    fn new(device: &str, key: &str, kind: AssetKind, token: u64) -> Self {
        let rated_w = match kind {
            AssetKind::Pv => 6000.0,
            AssetKind::Battery => 5000.0,
            AssetKind::HeatPump => 2500.0,
            AssetKind::HeatingRod => 3000.0,
            AssetKind::Appliance => 2000.0,
            _ => 1000.0,
        };
        Self {
            device: device.to_owned(),
            key: key.to_owned(),
            token,
            kind,
            active: true,
            w: 0.0,
            rated_w,
            on: false,
            limit: f64::INFINITY,
            soc: if kind == AssetKind::Vehicle { 0.6 } else { 0.5 },
            capacity_wh: if matches!(kind, AssetKind::Wallbox | AssetKind::Vehicle) {
                60_000.0
            } else {
                10_000.0
            },
            mode: BatteryMode::SelfConsumption,
            charge_limit: rated_w,
            discharge_limit: rated_w,
            connected: true,
            current: 0.0,
            phases: 3,
            energy_wh: 0.0,
            sg: SgReady::Normal,
            temp: 48.0,
            setpoint: 48.0,
        }
    }
}

/// Where a stand-in's part lives in the house.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// The house's own (roof, battery, car, heat pump).
    Main,
    /// One of the house's four relays.
    Relay(usize),
    /// Equipment of the stand-in's own.
    Extra(usize),
    /// Reads what the house does (grid point, meters, sensors).
    View,
}

fn same(o: &(String, String, u64), device: &str, key: &str) -> bool {
    o.0 == device && o.1 == key
}

impl World {
    /// Gives a device's part its place in the house. Claims of the same device and key
    /// land on the same place again.
    pub fn claim(&self, device: &str, key: &str, kind: AssetKind) -> (Slot, u64) {
        let r = self.claim_in(device, key, kind);
        self.resettle();
        r
    }

    /// Recomputes the powers at the current instant after the house changed.
    fn resettle(&self) {
        self.with(|s| {
            if let Some(t) = s.now {
                World::settle(s, t);
            }
        });
    }

    fn claim_in(&self, device: &str, key: &str, kind: AssetKind) -> (Slot, u64) {
        self.with(|s| {
            let token = s.next_token;
            s.next_token += 1;
            let owned = |s: &mut WorldState| {
                if let Some(o) = s
                    .owners
                    .iter_mut()
                    .find(|(k, d, a, _)| *k == kind && d == device && a == key)
                {
                    o.3 = token;
                    return true;
                }
                if s.owners.iter().any(|(k, ..)| *k == kind) {
                    return false;
                }
                s.owners.push((kind, device.to_owned(), key.to_owned(), token));
                true
            };
            match kind {
                AssetKind::Grid
                | AssetKind::Meter
                | AssetKind::Inverter
                | AssetKind::Sensor
                | AssetKind::ControlInput
                | AssetKind::HouseRest => {
                    owned(s);
                    return (Slot::View, token);
                }
                AssetKind::Load | AssetKind::Appliance | AssetKind::HeatingRod => {
                    let i = s
                        .relay_owners
                        .iter()
                        .position(|o| o.as_ref().is_some_and(|o| same(o, device, key)))
                        .or_else(|| s.relay_owners.iter().position(Option::is_none));
                    if let Some(i) = i {
                        s.relay_owners[i] = Some((device.to_owned(), key.to_owned(), token));
                        return (Slot::Relay(i), token);
                    }
                }
                AssetKind::Pv
                | AssetKind::Battery
                | AssetKind::Wallbox
                | AssetKind::Vehicle
                | AssetKind::HeatPump => {
                    if owned(s) {
                        return (Slot::Main, token);
                    }
                }
            }
            match s
                .extras
                .iter()
                .position(|x| x.kind == kind && x.device == device && x.key == key)
            {
                Some(i) => {
                    let x = &mut s.extras[i];
                    x.token = token;
                    x.active = true;
                    (Slot::Extra(i), token)
                }
                None => {
                    s.extras.push(Extra::new(device, key, kind, token));
                    (Slot::Extra(s.extras.len() - 1), token)
                }
            }
        })
    }

    /// Frees a part when its device goes away (unless the device has claimed it again).
    pub fn unclaim(&self, device: &str, key: &str, token: u64) {
        self.with(|s| {
            s.owners
                .retain(|(_, d, a, t)| !(d == device && a == key && *t == token));
            for o in &mut s.relay_owners {
                if o.as_ref().is_some_and(|o| same(o, device, key) && o.2 == token) {
                    *o = None;
                }
            }
            for x in &mut s.extras {
                if x.device == device && x.key == key && x.token == token {
                    x.active = false;
                    x.on = false;
                    x.w = 0.0;
                }
            }
        });
        self.resettle();
    }

    /// The device and asset key that stands for the house's own part of this kind.
    pub fn main_owner(&self, kind: AssetKind) -> Option<(String, String)> {
        self.with(|s| {
            s.owners
                .iter()
                .find(|(k, ..)| *k == kind)
                .map(|(_, d, a, _)| (d.clone(), a.clone()))
        })
    }
}

/// Powers of the extra equipment at `t`: what it draws and what its panels make, W.
pub(crate) fn settle_extras(s: &mut WorldState, t: Timestamp) -> (f64, f64) {
    let per_w = World::pv_for(s, t, 1.0);
    let (mut load, mut pv) = (0.0, 0.0);
    for x in s.extras.iter_mut() {
        if !x.active {
            x.w = 0.0;
            continue;
        }
        match x.kind {
            AssetKind::Pv => {
                x.w = -(per_w * x.rated_w).min(x.limit);
                pv -= x.w;
            }
            AssetKind::Wallbox => {
                x.w = if x.connected && x.current >= 6.0 && x.soc < 1.0 {
                    x.current * 230.0 * f64::from(x.phases)
                } else {
                    0.0
                };
                load += x.w;
            }
            AssetKind::HeatPump => {
                let (target, run) = match x.sg {
                    SgReady::Blocked => (0.0, false),
                    SgReady::Normal => (x.setpoint, true),
                    SgReady::Recommended => (x.setpoint + 5.0, true),
                    SgReady::Forced => (60.0, true),
                };
                let hyst = if x.w > 0.0 { 0.0 } else { 3.0 };
                x.w = if run && x.temp < target - hyst {
                    x.rated_w
                } else {
                    0.0
                };
                load += x.w;
            }
            AssetKind::Load | AssetKind::Appliance | AssetKind::HeatingRod => {
                x.w = if x.on { x.rated_w } else { 0.0 };
                load += x.w;
            }
            _ => x.w = 0.0,
        }
    }
    (load, pv)
}

/// The extra batteries work on what is left at the grid point; returns the grid power.
pub(crate) fn extra_batteries(s: &mut WorldState, mut grid: f64) -> f64 {
    for x in s
        .extras
        .iter_mut()
        .filter(|x| x.active && x.kind == AssetKind::Battery)
    {
        let full = x.soc >= 1.0;
        let empty = x.soc <= 0.05;
        x.w = match x.mode {
            BatteryMode::SelfConsumption if grid < 0.0 && !full => (-grid).min(x.rated_w).min(x.charge_limit),
            BatteryMode::SelfConsumption if grid > 0.0 && !empty => {
                -grid.min(x.rated_w).min(x.discharge_limit)
            }
            BatteryMode::SelfConsumption => 0.0,
            BatteryMode::Setpoint(w) if (w > 0.0 && full) || (w < 0.0 && empty) => 0.0,
            BatteryMode::Setpoint(w) => w.clamp(-x.rated_w, x.rated_w),
        };
        grid += x.w;
    }
    grid
}

/// Energy of the extra equipment over `h` hours.
pub(crate) fn advance_extras(s: &mut WorldState, h: f64) {
    for x in s.extras.iter_mut().filter(|x| x.active) {
        match x.kind {
            AssetKind::Battery => {
                let e = if x.w >= 0.0 { x.w * 0.95 } else { x.w / 0.95 };
                x.soc = (x.soc + e * h / x.capacity_wh.max(1.0)).clamp(0.0, 1.0);
            }
            AssetKind::Wallbox => {
                x.soc = (x.soc + x.w * 0.9 * h / x.capacity_wh.max(1.0)).min(1.0);
                x.energy_wh += x.w * h;
            }
            AssetKind::HeatPump => {
                let heat = x.w * 3.0 - 1.2 * (x.temp - 20.0) - 80.0;
                x.temp += heat * h / (200.0 * 1.163);
                x.energy_wh += x.w * h;
            }
            AssetKind::Load | AssetKind::Appliance | AssetKind::HeatingRod => {
                x.energy_wh += x.w * h;
            }
            AssetKind::Pv => x.energy_wh -= x.w * h,
            _ => {}
        }
    }
}

/// What a part of each kind reports and accepts.
fn capabilities(kind: AssetKind) -> Vec<Capability> {
    use Capability::{Accepts, Reads};
    match kind {
        AssetKind::Grid => vec![
            Reads(Channel::Power),
            Reads(Channel::EnergyIn),
            Reads(Channel::EnergyOut),
            Reads(Channel::PhaseCurrent(Phase::L1)),
        ],
        AssetKind::Pv => vec![
            Reads(Channel::Power),
            Accepts(Control::PowerLimit(Direction::Out)),
        ],
        AssetKind::Battery => vec![
            Reads(Channel::Power),
            Reads(Channel::Soc),
            Accepts(Control::PowerSetpoint),
            Accepts(Control::PowerLimit(Direction::Out)),
            Accepts(Control::PowerLimit(Direction::In)),
            Accepts(Control::Mode),
        ],
        AssetKind::Wallbox => vec![
            Reads(Channel::Power),
            Reads(Channel::EnergyIn),
            Reads(Channel::VehicleConnected),
            Reads(Channel::PhasesInUse),
            Accepts(Control::CurrentLimit),
            Accepts(Control::Phases),
        ],
        AssetKind::Vehicle => vec![Reads(Channel::Soc)],
        AssetKind::HeatPump => vec![
            Reads(Channel::Power),
            Reads(Channel::Temperature(TempRole::HotWater)),
            Reads(Channel::SgReadyState),
            Accepts(Control::SgReady),
            Accepts(Control::TemperatureSetpoint(TempRole::HotWater)),
        ],
        AssetKind::Load | AssetKind::Appliance | AssetKind::HeatingRod => vec![
            Reads(Channel::Power),
            Reads(Channel::SwitchState),
            Accepts(Control::Switch),
        ],
        AssetKind::Meter | AssetKind::Inverter => vec![Reads(Channel::Power)],
        AssetKind::Sensor => vec![Reads(Channel::Temperature(TempRole::Outdoor))],
        AssetKind::ControlInput | AssetKind::HouseRest => Vec::new(),
    }
}

/// The asset key of a part: the kind's name, numbered from the second part of a kind on.
fn key_of(kind: AssetKind, n: usize) -> String {
    let name = serde_json_kind(kind);
    if n == 0 { name } else { format!("{name}{}", n + 1) }
}

fn serde_json_kind(kind: AssetKind) -> String {
    match kind {
        AssetKind::Grid => "grid",
        AssetKind::Pv => "pv",
        AssetKind::Inverter => "inverter",
        AssetKind::Battery => "battery",
        AssetKind::Wallbox => "wallbox",
        AssetKind::Vehicle => "vehicle",
        AssetKind::HeatPump => "heat_pump",
        AssetKind::HeatingRod => "heating_rod",
        AssetKind::Appliance => "appliance",
        AssetKind::Load => "load",
        AssetKind::Meter => "meter",
        AssetKind::Sensor => "sensor",
        AssetKind::ControlInput => "control_input",
        AssetKind::HouseRest => "house_rest",
    }
    .to_owned()
}

struct Part {
    key: String,
    kind: AssetKind,
    slot: Slot,
    token: u64,
}

/// A device of the catalog, simulated.
pub struct StandIn {
    world: World,
    device: String,
    vendor: String,
    model: String,
    parts: Vec<Part>,
}

/// A stand-in for device `device` (vendor and model as the real product names them) with
/// one part per kind.
pub fn stand_in(world: &World, device: &str, vendor: &str, model: &str, kinds: &[AssetKind]) -> StandIn {
    let mut parts = Vec::new();
    for (i, kind) in kinds.iter().enumerate() {
        let n = kinds[..i].iter().filter(|k| *k == kind).count();
        let key = key_of(*kind, n);
        let (slot, token) = world.claim(device, &key, *kind);
        parts.push(Part {
            key,
            kind: *kind,
            slot,
            token,
        });
    }
    StandIn {
        world: world.clone(),
        device: device.to_owned(),
        vendor: vendor.to_owned(),
        model: model.to_owned(),
        parts,
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        for p in &self.parts {
            self.world.unclaim(&self.device, &p.key, p.token);
        }
    }
}

fn read(p: &Part, s: &WorldState, now: Timestamp, out: &mut Vec<ChannelUpdate>) {
    let k = p.key.as_str();
    let mut put = |c: Channel, v: Value| out.push(ChannelUpdate::new(k, c, v, now));
    let x = match p.slot {
        Slot::Extra(i) => s.extras.get(i),
        _ => None,
    };
    match (p.kind, p.slot) {
        (AssetKind::Grid, _) => {
            put(Channel::Power, Value::Power(Power::watts(s.grid_w)));
            put(Channel::EnergyIn, Value::Energy(Energy::wh(s.import_wh)));
            put(Channel::EnergyOut, Value::Energy(Energy::wh(s.export_wh)));
            put(
                Channel::PhaseCurrent(Phase::L1),
                Value::Current(Current::amps(s.grid_w.max(0.0) / 690.0)),
            );
        }
        (AssetKind::Meter, _) => put(Channel::Power, Value::Power(Power::watts(s.house_w))),
        (AssetKind::Inverter, _) => {
            let extra: f64 = s
                .extras
                .iter()
                .filter(|x| x.active && x.kind == AssetKind::Pv)
                .map(|x| x.w)
                .sum();
            put(Channel::Power, Value::Power(Power::watts(-s.pv_w + extra)));
        }
        (AssetKind::Sensor, _) => put(
            Channel::Temperature(TempRole::Outdoor),
            Value::Temperature(Temperature::celsius(crate::life::outdoor(s, now))),
        ),
        (AssetKind::Pv, Slot::Main) => put(Channel::Power, Value::Power(Power::watts(-s.pv_w))),
        (AssetKind::Battery, Slot::Main) => {
            put(Channel::Power, Value::Power(Power::watts(s.battery_w)));
            put(Channel::Soc, Value::Soc(Soc::fraction(s.battery_soc)));
        }
        (AssetKind::Wallbox, Slot::Main) => {
            put(Channel::Power, Value::Power(Power::watts(s.ev_w)));
            put(Channel::EnergyIn, Value::Energy(Energy::wh(s.ev_energy_wh)));
            put(Channel::VehicleConnected, Value::Bool(s.ev_connected));
            put(Channel::PhasesInUse, Value::Number(f64::from(s.ev_phases)));
        }
        (AssetKind::Vehicle, Slot::Main) => put(Channel::Soc, Value::Soc(Soc::fraction(s.ev_soc))),
        (AssetKind::HeatPump, Slot::Main) => {
            put(Channel::Power, Value::Power(Power::watts(s.hp_w)));
            put(
                Channel::Temperature(TempRole::HotWater),
                Value::Temperature(Temperature::celsius(s.tank_temp)),
            );
            put(Channel::SgReadyState, Value::SgReady(s.sg));
        }
        (_, Slot::Relay(i)) => {
            let on = s.relays[i];
            put(Channel::SwitchState, Value::Bool(on));
            put(
                Channel::Power,
                Value::Power(Power::watts(if on { s.relay_w[i] } else { 0.0 })),
            );
        }
        (kind, Slot::Extra(_)) => {
            let Some(x) = x else { return };
            match kind {
                AssetKind::Pv => put(Channel::Power, Value::Power(Power::watts(x.w))),
                AssetKind::Battery => {
                    put(Channel::Power, Value::Power(Power::watts(x.w)));
                    put(Channel::Soc, Value::Soc(Soc::fraction(x.soc)));
                }
                AssetKind::Wallbox => {
                    put(Channel::Power, Value::Power(Power::watts(x.w)));
                    put(Channel::EnergyIn, Value::Energy(Energy::wh(x.energy_wh)));
                    put(Channel::VehicleConnected, Value::Bool(x.connected));
                    put(Channel::PhasesInUse, Value::Number(f64::from(x.phases)));
                }
                AssetKind::Vehicle => put(Channel::Soc, Value::Soc(Soc::fraction(x.soc))),
                AssetKind::HeatPump => {
                    put(Channel::Power, Value::Power(Power::watts(x.w)));
                    put(
                        Channel::Temperature(TempRole::HotWater),
                        Value::Temperature(Temperature::celsius(x.temp)),
                    );
                    put(Channel::SgReadyState, Value::SgReady(x.sg));
                }
                AssetKind::Load | AssetKind::Appliance | AssetKind::HeatingRod => {
                    put(Channel::SwitchState, Value::Bool(x.on));
                    put(Channel::Power, Value::Power(Power::watts(x.w)));
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn watts(v: &Value) -> f64 {
    v.as_power().map_or(0.0, |p| p.w())
}

fn write(p: &Part, s: &mut WorldState, control: Control, value: &Value) -> Result<ApplyOutcome> {
    let unsupported = || Error::Unsupported(format!("{}: {control}", p.key));
    match (p.slot, p.kind, control) {
        (Slot::Main, AssetKind::Battery, Control::Mode) => {
            s.battery_mode = BatteryMode::SelfConsumption;
            s.battery_discharge_limit = s.cfg.battery_max_w;
            s.battery_charge_limit = s.cfg.battery_max_w;
        }
        (Slot::Main, AssetKind::Battery, Control::PowerSetpoint) => {
            s.battery_mode = BatteryMode::Setpoint(watts(value))
        }
        (Slot::Main, AssetKind::Battery, Control::PowerLimit(Direction::Out)) => {
            s.battery_mode = BatteryMode::SelfConsumption;
            s.battery_discharge_limit = watts(value);
        }
        (Slot::Main, AssetKind::Battery, Control::PowerLimit(Direction::In)) => {
            s.battery_charge_limit = watts(value)
        }
        (Slot::Main, AssetKind::Pv, Control::PowerLimit(Direction::Out)) => {
            s.pv_limit = value.as_power().map_or(f64::INFINITY, |p| p.w())
        }
        (Slot::Main, AssetKind::Wallbox, Control::CurrentLimit) => {
            let a = value.as_current().map_or(0.0, |c| c.a());
            s.ev_current = if a < 6.0 { 0.0 } else { a.min(16.0) };
            return Ok(outcome(
                value,
                Some(Value::Current(Current::amps(s.ev_current))),
                0.5,
            ));
        }
        (Slot::Main, AssetKind::Wallbox, Control::Phases) => {
            s.ev_phases = if value.as_f64().unwrap_or(3.0) <= 1.0 {
                1
            } else {
                3
            };
        }
        (Slot::Main, AssetKind::HeatPump, Control::SgReady) => {
            s.sg = value.as_sg_ready().ok_or_else(unsupported)?;
            return Ok(outcome(value, Some(Value::SgReady(s.sg)), 0.0));
        }
        (Slot::Main, AssetKind::HeatPump, Control::TemperatureSetpoint(TempRole::HotWater)) => {
            s.hot_water_setpoint = value.as_temperature().map_or(48.0, |t| t.c());
        }
        (Slot::Relay(i), _, Control::Switch) => {
            s.relays[i] = value.as_bool().unwrap_or(false);
            return Ok(outcome(value, Some(Value::Bool(s.relays[i])), 0.0));
        }
        (Slot::Extra(i), kind, control) => {
            let x = s.extras.get_mut(i).ok_or_else(unsupported)?;
            match (kind, control) {
                (AssetKind::Battery, Control::Mode) => {
                    x.mode = BatteryMode::SelfConsumption;
                    x.charge_limit = x.rated_w;
                    x.discharge_limit = x.rated_w;
                }
                (AssetKind::Battery, Control::PowerSetpoint) => x.mode = BatteryMode::Setpoint(watts(value)),
                (AssetKind::Battery, Control::PowerLimit(Direction::Out)) => {
                    x.mode = BatteryMode::SelfConsumption;
                    x.discharge_limit = watts(value);
                }
                (AssetKind::Battery, Control::PowerLimit(Direction::In)) => x.charge_limit = watts(value),
                (AssetKind::Pv, Control::PowerLimit(Direction::Out)) => {
                    x.limit = value.as_power().map_or(f64::INFINITY, |p| p.w())
                }
                (AssetKind::Wallbox, Control::CurrentLimit) => {
                    let a = value.as_current().map_or(0.0, |c| c.a());
                    x.current = if a < 6.0 { 0.0 } else { a.min(16.0) };
                    return Ok(outcome(
                        value,
                        Some(Value::Current(Current::amps(x.current))),
                        0.5,
                    ));
                }
                (AssetKind::Wallbox, Control::Phases) => {
                    x.phases = if value.as_f64().unwrap_or(3.0) <= 1.0 {
                        1
                    } else {
                        3
                    };
                }
                (AssetKind::HeatPump, Control::SgReady) => {
                    x.sg = value.as_sg_ready().ok_or_else(unsupported)?;
                    return Ok(outcome(value, Some(Value::SgReady(x.sg)), 0.0));
                }
                (AssetKind::HeatPump, Control::TemperatureSetpoint(TempRole::HotWater)) => {
                    x.setpoint = value.as_temperature().map_or(48.0, |t| t.c());
                }
                (AssetKind::Load | AssetKind::Appliance | AssetKind::HeatingRod, Control::Switch) => {
                    x.on = value.as_bool().unwrap_or(false);
                    return Ok(outcome(value, Some(Value::Bool(x.on)), 0.0));
                }
                _ => return Err(unsupported()),
            }
        }
        _ => return Err(unsupported()),
    }
    Ok(outcome(value, None, 0.0))
}

fn release_part(p: &Part, s: &mut WorldState) {
    match (p.slot, p.kind) {
        (Slot::Main, AssetKind::Battery) => s.battery_mode = BatteryMode::SelfConsumption,
        (Slot::Main, AssetKind::Pv) => s.pv_limit = f64::INFINITY,
        (Slot::Main, AssetKind::Wallbox) => s.ev_current = 16.0,
        (Slot::Main, AssetKind::HeatPump) => s.sg = SgReady::Normal,
        (Slot::Relay(i), _) => s.relays[i] = false,
        (Slot::Extra(i), _) => {
            if let Some(x) = s.extras.get_mut(i) {
                x.mode = BatteryMode::SelfConsumption;
                x.limit = f64::INFINITY;
                x.sg = SgReady::Normal;
                x.on = false;
            }
        }
        _ => {}
    }
}

#[async_trait]
impl Driver for StandIn {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: self.vendor.clone(),
            model: self.model.clone(),
            serial: None,
            firmware: None,
            assets: self
                .parts
                .iter()
                .map(|p| AssetDescription {
                    key: p.key.clone(),
                    kind: p.kind,
                    capabilities: capabilities(p.kind),
                })
                .collect(),
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx_now(cx, &self.world);
        let down = self
            .world
            .with(|s| s.heat_pump_down_until.is_some_and(|t| now < t));
        if down
            && self
                .parts
                .iter()
                .any(|p| p.kind == AssetKind::HeatPump && p.slot == Slot::Main)
        {
            return Err(Error::Timeout);
        }
        Ok(self.world.with(|s| {
            let mut out = Vec::new();
            for p in &self.parts {
                read(p, s, now, &mut out);
            }
            out
        }))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        cx_now(cx, &self.world);
        let p = self
            .parts
            .iter()
            .find(|p| p.key == asset)
            .ok_or_else(|| Error::Unsupported(asset.to_owned()))?;
        let r = self.world.with(|s| {
            s.writes
                .push(format!("{}/{asset} {control} {value}", self.device));
            write(p, s, control, value)
        });
        self.world.resettle();
        r
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.world.with(|s| {
            for p in &self.parts {
                release_part(p, s);
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    struct Clock(AtomicI64);
    impl openhems_driver::Clock for Clock {
        fn now(&self) -> Timestamp {
            Timestamp::from_second(self.0.load(Ordering::SeqCst)).unwrap()
        }
    }

    #[tokio::test]
    async fn stand_ins_share_the_house() {
        let w = World::new(crate::WorldConfig {
            ev_connected: false,
            ..crate::WorldConfig::default()
        });
        let clock = Arc::new(Clock(AtomicI64::new(
            "2026-06-21T11:00:00Z".parse::<Timestamp>().unwrap().as_second(),
        )));
        let cx = DriverCx::new(clock.clone(), Arc::new(openhems_http::ScriptedHttp::new()));
        let mut inv = stand_in(
            &w,
            "inverter",
            "Fronius",
            "Symo GEN24 10.0 Plus",
            &[AssetKind::Pv, AssetKind::Battery, AssetKind::Grid],
        );
        assert_eq!(inv.describe().assets[1].key, "battery");
        assert_eq!(
            w.main_owner(AssetKind::Battery),
            Some(("inverter".into(), "battery".into()))
        );
        let before = inv.poll(&cx).await.unwrap();
        let grid0 = before
            .iter()
            .find(|u| u.asset == "grid" && u.channel == Channel::Power)
            .unwrap()
            .value
            .as_power()
            .unwrap()
            .w();
        // A second array on the garage roof: more export at noon.
        let mut garage = stand_in(&w, "garage", "SMA", "Sunny Boy 5.0", &[AssetKind::Pv]);
        let u = garage.poll(&cx).await.unwrap();
        let pv = u[0].value.as_power().unwrap().w();
        assert!(pv < -1000.0, "{pv}");
        clock.0.fetch_add(10, Ordering::SeqCst);
        let after = inv.poll(&cx).await.unwrap();
        let grid1 = after
            .iter()
            .find(|u| u.asset == "grid" && u.channel == Channel::Power)
            .unwrap()
            .value
            .as_power()
            .unwrap()
            .w();
        assert!(grid1 < grid0 - 1000.0, "{grid0} {grid1}");
        // A second wallbox charges only when told to.
        let wb = stand_in(&w, "wb2", "Keba", "KeContact P30", &[AssetKind::Wallbox]);
        let mut wb1 = stand_in(&w, "wb1", "go-e", "Charger Gemini", &[AssetKind::Wallbox]);
        wb1.poll(&cx).await.unwrap();
        assert_eq!(
            w.main_owner(AssetKind::Wallbox),
            Some(("wb2".into(), "wallbox".into()))
        );
        let p = wb1.poll(&cx).await.unwrap()[0].value.as_power().unwrap().w();
        assert_eq!(p, 0.0);
        wb1.apply(
            &cx,
            "wallbox",
            Control::CurrentLimit,
            &Value::Current(Current::amps(16.0)),
        )
        .await
        .unwrap();
        clock.0.fetch_add(10, Ordering::SeqCst);
        let p = wb1.poll(&cx).await.unwrap()[0].value.as_power().unwrap().w();
        assert!(p > 10_000.0, "{p}");
        // A removed device frees its place; the next one takes the house's own.
        drop(wb);
        assert_eq!(w.main_owner(AssetKind::Wallbox), None);
        let wb3 = stand_in(&w, "wb3", "Easee", "Charge", &[AssetKind::Wallbox]);
        assert_eq!(wb3.parts[0].slot, Slot::Main);
        // Switchable loads take the house's relays first.
        let mut plug = stand_in(&w, "plug", "Shelly", "Pro 1PM", &[AssetKind::Load]);
        assert_eq!(plug.parts[0].slot, Slot::Relay(0));
        plug.apply(&cx, "load", Control::Switch, &Value::Bool(true))
            .await
            .unwrap();
        let u = plug.poll(&cx).await.unwrap();
        assert_eq!(u[1].value.as_power().unwrap().w(), 800.0);
    }
}
