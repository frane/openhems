//! Assets: anything that produces, stores, consumes or measures energy.

use core::fmt;
use core::time::Duration;

use openhems_units::{Current, Energy, Power, Soc, Temperature, Voltage};
use serde::{Deserialize, Serialize};

use crate::capability::Capability;

/// Stable identifier of an asset, chosen in the configuration (e.g. `battery`, `wallbox-garage`).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AssetId(pub String);

impl AssetId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AssetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for AssetId {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

/// What an asset is. The kind supplies defaults (icon, which planner model applies); the
/// behaviour comes from capabilities and parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    /// The connection to the public grid (the grid-point meter).
    Grid,
    Pv,
    Inverter,
    Battery,
    Wallbox,
    Vehicle,
    HeatPump,
    HeatingRod,
    /// An appliance that runs a program once it is started (washing machine, dishwasher).
    Appliance,
    /// A load that can be switched or modulated (pool pump, socket, fan).
    Load,
    /// A meter that measures something without being controllable.
    Meter,
    /// A sensor (temperature, contact, …).
    Sensor,
    /// An input from the grid operator's control equipment.
    ControlInput,
    /// Everything not measured separately (computed).
    HouseRest,
}

impl AssetKind {
    /// Whether the asset normally consumes energy from the site's point of view.
    pub fn is_consumer(self) -> bool {
        matches!(
            self,
            Self::Wallbox
                | Self::Vehicle
                | Self::HeatPump
                | Self::HeatingRod
                | Self::Appliance
                | Self::Load
                | Self::HouseRest
        )
    }

    pub fn is_producer(self) -> bool {
        matches!(self, Self::Pv)
    }

    pub fn is_storage(self) -> bool {
        matches!(self, Self::Battery | Self::Vehicle)
    }
}

/// Static parameters of an asset, by kind. Values the device reports itself override these
/// at runtime.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssetParams {
    #[default]
    None,
    Battery(BatteryParams),
    Pv(PvParams),
    Charger(ChargerParams),
    Vehicle(VehicleParams),
    HeatPump(HeatPumpParams),
    HeatingRod(HeatingRodParams),
    Appliance(ApplianceParams),
    Load(LoadParams),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatteryParams {
    pub capacity: Energy,
    pub max_charge: Power,
    pub max_discharge: Power,
    /// One-way charging efficiency (AC → stored).
    #[serde(default = "default_efficiency")]
    pub charge_efficiency: f64,
    /// One-way discharging efficiency (stored → AC).
    #[serde(default = "default_efficiency")]
    pub discharge_efficiency: f64,
    /// Lowest SoC the system may plan to (backup reserve, cell protection).
    #[serde(default = "default_min_soc")]
    pub min_soc: Soc,
    #[serde(default = "default_max_soc")]
    pub max_soc: Soc,
    /// Wear cost per kWh discharged (degradation), in currency units per kWh.
    #[serde(default = "default_cycle_cost")]
    pub cycle_cost_per_kwh: f64,
    /// Whether the battery may charge from the grid.
    #[serde(default = "yes")]
    pub grid_charging: bool,
    /// Whether energy charged from the grid may be fed back into the grid.
    #[serde(default)]
    pub grid_export_of_grid_energy: bool,
}

fn default_efficiency() -> f64 {
    0.95
}
fn default_min_soc() -> Soc {
    Soc::percent(5.0)
}
fn default_max_soc() -> Soc {
    Soc::FULL
}
fn default_cycle_cost() -> f64 {
    0.03
}
fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PvArray {
    pub name: String,
    pub peak_power: Power,
    /// Degrees from horizontal (0 = flat, 90 = vertical).
    pub tilt: f64,
    /// Degrees clockwise from north (180 = south).
    pub azimuth: f64,
    /// Total system losses as a fraction (wiring, soiling, mismatch, inverter).
    #[serde(default = "default_losses")]
    pub losses: f64,
}

fn default_losses() -> f64 {
    0.14
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PvParams {
    pub arrays: Vec<PvArray>,
    /// AC limit of the inverter(s); production is clipped here.
    pub inverter_limit: Option<Power>,
    /// Remuneration-free export cap as a fraction of peak power (e.g. 0.6), if one applies.
    pub export_cap_fraction: Option<f64>,
}

impl PvParams {
    pub fn peak_power(&self) -> Power {
        self.arrays.iter().map(|a| a.peak_power).sum()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChargerParams {
    pub min_current: Current,
    pub max_current: Current,
    /// Phases normally used.
    pub phases: u8,
    /// Whether the charger can switch between one and three phases.
    #[serde(default)]
    pub phase_switching: bool,
    /// Minimum time between phase switches (contactor wear, car behaviour).
    #[serde(default = "default_phase_switch_interval", with = "humantime_secs")]
    pub phase_switch_interval: Duration,
    #[serde(default = "default_voltage")]
    pub voltage: Voltage,
    /// Share of the minimum charging power that must come from surplus (1 = all; 0.5 =
    /// half may come from the grid).
    #[serde(default = "one_f")]
    pub solar_share: f64,
    /// Surplus must last this long before charging starts.
    #[serde(default = "sixty", with = "humantime_secs")]
    pub enable_delay: Duration,
    /// Missing surplus must last this long before charging stops.
    #[serde(default = "one_eighty", with = "humantime_secs")]
    pub disable_delay: Duration,
    /// Smallest current step the charger takes (A).
    #[serde(default = "one_f")]
    pub current_step: f64,
    /// Enable charging for a minute when a vehicle is plugged in (vehicles that otherwise
    /// go to sleep).
    #[serde(default)]
    pub welcome_charge: bool,
    /// In surplus modes, charge at full power while the import price is at or below this
    /// (currency per kWh).
    #[serde(default)]
    pub cheap_below: Option<f64>,
    /// … or while the grid's CO₂ intensity is at or below this (g/kWh).
    #[serde(default)]
    pub clean_below: Option<f64>,
    /// In surplus modes, pause while the export price is at or above this: feeding in pays
    /// more.
    #[serde(default)]
    pub export_above: Option<f64>,
}

fn one_f() -> f64 {
    1.0
}
fn sixty() -> Duration {
    Duration::from_secs(60)
}
fn one_eighty() -> Duration {
    Duration::from_secs(180)
}

fn default_phase_switch_interval() -> Duration {
    Duration::from_secs(600)
}
fn default_voltage() -> Voltage {
    Voltage::NOMINAL_EU
}

impl ChargerParams {
    pub fn min_power(&self, phases: u8) -> Power {
        Power::from_current(self.min_current, self.voltage, phases)
    }
    pub fn max_power(&self, phases: u8) -> Power {
        Power::from_current(self.max_current, self.voltage, phases)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VehicleParams {
    pub capacity: Energy,
    /// Losses between wallbox and battery.
    #[serde(default = "default_charge_efficiency")]
    pub charge_efficiency: f64,
    /// Phases the car's onboard charger uses.
    #[serde(default = "three")]
    pub phases: u8,
    pub max_current: Option<Current>,
    /// Whether the car can feed energy back (V2H/V2G) through a suitable charger.
    #[serde(default)]
    pub bidirectional: bool,
    /// Below this SoC the car charges at full power whatever the mode.
    #[serde(default)]
    pub min_soc: Option<Soc>,
    /// Stop at this SoC in every mode.
    #[serde(default)]
    pub limit_soc: Option<Soc>,
    /// The car sleeps unless charging is enabled when it is plugged in.
    #[serde(default)]
    pub welcome_charge: bool,
    /// The car only follows whole amperes.
    #[serde(default)]
    pub coarse_current: bool,
    /// Identifiers a charger reports for this car (RFID cards, vehicle id).
    #[serde(default)]
    pub identifiers: Vec<String>,
}

fn default_charge_efficiency() -> f64 {
    0.9
}
fn three() -> u8 {
    3
}

/// Efficiency of a heat pump as a function of temperatures: COP measured at reference points.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CopPoint {
    pub outdoor: Temperature,
    pub flow: Temperature,
    pub cop: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeatPumpParams {
    /// Electrical power at full load.
    pub rated_power: Power,
    /// Lowest modulation as a fraction of rated power (0 for on/off units).
    #[serde(default)]
    pub min_modulation: f64,
    #[serde(default)]
    pub cop_points: Vec<CopPoint>,
    #[serde(default = "default_min_run", with = "humantime_secs")]
    pub min_run: Duration,
    #[serde(default = "default_min_pause", with = "humantime_secs")]
    pub min_pause: Duration,
    #[serde(default = "default_max_starts")]
    pub max_starts_per_hour: u8,
    /// Space heating circuit, if the pump heats the building.
    pub heating: Option<HeatingCircuit>,
    /// Domestic hot water tank, if the pump heats one.
    pub hot_water: Option<HotWaterTank>,
}

fn default_min_run() -> Duration {
    Duration::from_secs(20 * 60)
}
fn default_min_pause() -> Duration {
    Duration::from_secs(15 * 60)
}
fn default_max_starts() -> u8 {
    3
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeatingCircuit {
    /// Comfort band of the room temperature.
    pub room_min: Temperature,
    pub room_max: Temperature,
    /// Heating curve: flow temperature at -10 °C and +15 °C outdoor.
    pub flow_at_minus_10: Temperature,
    pub flow_at_plus_15: Temperature,
    /// Underfloor heating reacts slowly; radiators faster.
    #[serde(default)]
    pub underfloor: bool,
}

impl HeatingCircuit {
    /// Flow temperature of the heating curve at an outdoor temperature (linear, clamped).
    pub fn flow_for(&self, outdoor: Temperature) -> Temperature {
        let (x0, x1) = (-10.0, 15.0);
        let (y0, y1) = (self.flow_at_minus_10.c(), self.flow_at_plus_15.c());
        let x = outdoor.c().clamp(x0, x1);
        Temperature::celsius(y0 + (y1 - y0) * (x - x0) / (x1 - x0))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HotWaterTank {
    pub volume_litres: f64,
    pub min: Temperature,
    pub max: Temperature,
    /// Target temperature for hygiene cycles and how often (days).
    pub hygiene_temperature: Option<Temperature>,
    pub hygiene_every_days: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeatingRodParams {
    /// Selectable power steps (e.g. 0, 2000, 4000, 6000 W) or a continuous range.
    pub steps: Vec<Power>,
    #[serde(default)]
    pub continuous: bool,
    pub max_temperature: Option<Temperature>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplianceParams {
    /// Power profile of one program run in fixed steps.
    pub profile: Vec<Power>,
    #[serde(default = "default_step", with = "humantime_secs")]
    pub profile_step: Duration,
}

fn default_step() -> Duration {
    Duration::from_secs(900)
}

impl ApplianceParams {
    pub fn energy(&self) -> Energy {
        self.profile.iter().map(|p| p.over(self.profile_step)).sum()
    }
    pub fn duration(&self) -> Duration {
        self.profile_step * self.profile.len() as u32
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoadParams {
    /// Power when switched on (for switched loads), or the maximum for modulated loads.
    pub power: Power,
    #[serde(default)]
    pub modulated: bool,
    #[serde(default, with = "humantime_secs")]
    pub min_on: Duration,
    #[serde(default, with = "humantime_secs")]
    pub min_off: Duration,
    /// Maximum switching operations per day (relay wear).
    pub max_switches_per_day: Option<u32>,
}

/// An asset as configured.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Asset {
    pub id: AssetId,
    pub name: String,
    pub kind: AssetKind,
    #[serde(default)]
    pub area: Option<String>,
    /// The asset this one sits behind (PV and battery behind a hybrid inverter, a car on a
    /// wallbox, a load on a circuit).
    #[serde(default)]
    pub parent: Option<AssetId>,
    /// Higher priority receives surplus first and is limited last.
    #[serde(default)]
    pub priority: i32,
    /// Measure only, never write.
    #[serde(default)]
    pub read_only: bool,
    /// Whether this consumer counts as a controllable consumption device for grid-operator
    /// limits (§14a EnWG and equivalents).
    #[serde(default)]
    pub grid_controllable: bool,
    /// Power that must remain available under a grid-operator limit.
    #[serde(default)]
    pub grid_min_power: Option<Power>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub params: AssetParams,
}

impl Asset {
    pub fn new(id: impl Into<String>, name: impl Into<String>, kind: AssetKind) -> Self {
        Self {
            id: AssetId::new(id),
            name: name.into(),
            kind,
            area: None,
            parent: None,
            priority: 0,
            read_only: false,
            grid_controllable: false,
            grid_min_power: None,
            capabilities: Vec::new(),
            params: AssetParams::None,
        }
    }

    pub fn with_params(mut self, params: AssetParams) -> Self {
        self.params = params;
        self
    }

    pub fn with_capabilities(mut self, caps: impl IntoIterator<Item = Capability>) -> Self {
        self.capabilities.extend(caps);
        self
    }

    pub fn has(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    pub fn battery(&self) -> Option<&BatteryParams> {
        match &self.params {
            AssetParams::Battery(p) => Some(p),
            _ => None,
        }
    }
    pub fn pv(&self) -> Option<&PvParams> {
        match &self.params {
            AssetParams::Pv(p) => Some(p),
            _ => None,
        }
    }
    pub fn charger(&self) -> Option<&ChargerParams> {
        match &self.params {
            AssetParams::Charger(p) => Some(p),
            _ => None,
        }
    }
    pub fn vehicle(&self) -> Option<&VehicleParams> {
        match &self.params {
            AssetParams::Vehicle(p) => Some(p),
            _ => None,
        }
    }
    pub fn heat_pump(&self) -> Option<&HeatPumpParams> {
        match &self.params {
            AssetParams::HeatPump(p) => Some(p),
            _ => None,
        }
    }
    pub fn heating_rod(&self) -> Option<&HeatingRodParams> {
        match &self.params {
            AssetParams::HeatingRod(p) => Some(p),
            _ => None,
        }
    }
    pub fn appliance(&self) -> Option<&ApplianceParams> {
        match &self.params {
            AssetParams::Appliance(p) => Some(p),
            _ => None,
        }
    }
    pub fn load(&self) -> Option<&LoadParams> {
        match &self.params {
            AssetParams::Load(p) => Some(p),
            _ => None,
        }
    }
}

/// (De)serialises durations as whole seconds or strings like `"10m"`, `"2h"`, `"90s"`.
pub mod humantime_secs {
    use core::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(d.as_secs())
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Secs(u64),
        Text(String),
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        match Raw::deserialize(d)? {
            Raw::Secs(s) => Ok(Duration::from_secs(s)),
            Raw::Text(t) => parse(&t).map_err(serde::de::Error::custom),
        }
    }

    /// Parses `"90"`, `"90s"`, `"10m"`, `"2h"`, `"1d"`, `"1h30m"`.
    pub fn parse(t: &str) -> Result<Duration, String> {
        let t = t.trim();
        if let Ok(s) = t.parse::<u64>() {
            return Ok(Duration::from_secs(s));
        }
        let mut total = 0u64;
        let mut num = String::new();
        for c in t.chars() {
            if c.is_ascii_digit() {
                num.push(c);
                continue;
            }
            let n: u64 = num.parse().map_err(|_| format!("invalid duration `{t}`"))?;
            num.clear();
            total += n * match c {
                's' => 1,
                'm' => 60,
                'h' => 3600,
                'd' => 86400,
                _ => return Err(format!("invalid unit `{c}` in duration `{t}`")),
            };
        }
        if !num.is_empty() {
            return Err(format!("missing unit in duration `{t}`"));
        }
        Ok(Duration::from_secs(total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heating_curve() {
        let c = HeatingCircuit {
            room_min: Temperature::celsius(20.5),
            room_max: Temperature::celsius(22.5),
            flow_at_minus_10: Temperature::celsius(38.0),
            flow_at_plus_15: Temperature::celsius(25.0),
            underfloor: true,
        };
        assert_eq!(c.flow_for(Temperature::celsius(-10.0)).c(), 38.0);
        assert_eq!(c.flow_for(Temperature::celsius(2.5)).c(), 31.5);
        assert_eq!(c.flow_for(Temperature::celsius(30.0)).c(), 25.0);
    }

    #[test]
    fn durations() {
        assert_eq!(humantime_secs::parse("1h30m").unwrap(), Duration::from_secs(5400));
        assert_eq!(humantime_secs::parse("600").unwrap(), Duration::from_secs(600));
        assert!(humantime_secs::parse("10x").is_err());
    }

    #[test]
    fn charger_power() {
        let c = ChargerParams {
            min_current: Current::amps(6.0),
            max_current: Current::amps(16.0),
            phases: 3,
            phase_switching: true,
            phase_switch_interval: Duration::from_secs(600),
            voltage: Voltage::NOMINAL_EU,
            solar_share: 1.0,
            enable_delay: Duration::from_secs(60),
            disable_delay: Duration::from_secs(180),
            current_step: 1.0,
            welcome_charge: false,
            cheap_below: None,
            clean_below: None,
            export_above: None,
        };
        assert_eq!(c.min_power(1), Power::watts(1380.0));
        assert_eq!(c.max_power(3), Power::watts(11040.0));
    }

    #[test]
    fn params_from_toml() {
        let a: Asset = toml::from_str(
            r#"
            id = "battery"
            name = "Battery"
            kind = "battery"
            [params]
            type = "battery"
            capacity = 15000.0
            max_charge = 7700.0
            max_discharge = 7700.0
            "#,
        )
        .unwrap();
        let b = a.battery().unwrap();
        assert_eq!(b.capacity, Energy::kwh(15.0));
        assert_eq!(b.charge_efficiency, 0.95);
        assert!(b.grid_charging);
    }
}
