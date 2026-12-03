//! Declarative Modbus profiles and the driver that executes them.
//!
//! Values in profiles are in base units after scaling: W, Wh, A, V, °C, Hz, % for state of
//! charge, 0/1 for flags. `register = (value − offset) / scale` when writing,
//! `value = register × scale + offset` when reading.

use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, SgReady, Value};
use openhems_units::{Current, Energy, Power, Soc, Temperature};
use serde::{Deserialize, Serialize};

use crate::codec::{RegType, WordOrder, decode, decode_text, encode};
use crate::modbus::{Bus, Table};
use crate::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Register {
    #[serde(default = "holding")]
    pub table: Table,
    pub address: u16,
    #[serde(rename = "type", default = "u16t")]
    pub ty: RegType,
    #[serde(default)]
    pub word_order: Option<WordOrder>,
    /// Write function for this register, overriding the profile's.
    #[serde(default)]
    pub write: Option<WriteMode>,
    /// Distance between circuits for this register, overriding the profile's `stride`
    /// (devices whose register groups have different widths per circuit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stride: Option<u16>,
    /// Modbus unit of this register, overriding the device's (systems whose converter
    /// and battery management answer on units of their own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<u8>,
}

fn holding() -> Table {
    Table::Holding
}
fn u16t() -> RegType {
    RegType::U16
}
fn one() -> f64 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Read {
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(flatten)]
    pub channel: Channel,
    #[serde(flatten)]
    pub reg: Register,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub offset: f64,
    /// Flip the sign (devices with the opposite convention).
    #[serde(default)]
    pub negate: bool,
    /// For flags: raw values that mean "true".
    #[serde(default)]
    pub true_when: Vec<f64>,
    /// For status channels: raw value (or text, for string registers) → text.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// For flags read from string registers: texts that mean "true".
    #[serde(default)]
    pub true_when_text: Vec<String>,
    /// Raw values above this are "not available" markers and are skipped.
    #[serde(default)]
    pub max_raw: Option<f64>,
    /// Raw values below this are "not available" markers and are skipped.
    #[serde(default)]
    pub min_raw: Option<f64>,
    /// Bit field: the raw value is shifted right by `shift` and masked with `mask` before
    /// scaling (status nibbles, packed flags).
    #[serde(default)]
    pub shift: u8,
    #[serde(default)]
    pub mask: Option<u64>,
    /// Multiply by the value of another register (e.g. power from voltage and current).
    #[serde(default)]
    pub times: Option<Factor>,
    /// Multiply by ten to the power of the signed low byte of this register (meters that
    /// give a mantissa and a shared exponent).
    #[serde(default)]
    pub exponent: Option<Register>,
    /// Read only every n-th poll (slow-changing values).
    #[serde(default)]
    pub every: Option<u32>,
    /// Only on firmware at or above / below this version (numeric part).
    #[serde(default)]
    pub firmware_min: Option<f64>,
    #[serde(default)]
    pub firmware_max: Option<f64>,
    /// Add to the value of the previous read of the same asset and channel (totals from
    /// per-string or per-phase registers).
    #[serde(default)]
    pub add: bool,
    /// Devices that report a magnitude and the direction in a status bit.
    #[serde(default)]
    pub sign_from: Option<SignFlag>,
    /// The value is in % of the device's nominal power, which the user enters.
    #[serde(default)]
    pub percent_of_nominal: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Factor {
    #[serde(flatten)]
    pub reg: Register,
    #[serde(default = "one")]
    pub scale: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignFlag {
    #[serde(flatten)]
    pub reg: Register,
    pub bit: u8,
    /// The value is negative while the bit is set (otherwise while it is clear).
    #[serde(default = "yes")]
    pub negative_when_set: bool,
}

fn yes() -> bool {
    true
}

/// How a device wants holding registers written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteMode {
    /// Function 06 for one register, 16 for more.
    #[default]
    Auto,
    /// Function 06 only, register by register (devices that reject 16).
    Single,
    /// Function 16 only, even for one register (devices that reject 06).
    Multiple,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Contact {
    #[serde(default = "coil")]
    pub table: Table,
    pub address: u16,
    /// For register-emulated contacts: values for open and closed.
    #[serde(default)]
    pub values: Option<(u16, u16)>,
}

fn coil() -> Table {
    Table::Coil
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlDef {
    #[serde(default)]
    pub asset: Option<String>,
    /// Devices that take a direction command plus a magnitude: written before the value
    /// depending on its sign (the value itself is then written as its magnitude).
    #[serde(default)]
    pub when_positive: Vec<Write>,
    #[serde(default)]
    pub when_negative: Vec<Write>,
    #[serde(default)]
    pub when_zero: Vec<Write>,
    /// Magnitude register for negative values, when it differs from `register`.
    #[serde(default)]
    pub register_negative: Option<Register>,
    /// Further registers that receive the same value (e.g. a minimum and a maximum).
    #[serde(default)]
    pub mirror: Vec<Register>,
    /// Only on firmware at or above / below this version (numeric part).
    #[serde(default)]
    pub firmware_min: Option<f64>,
    #[serde(default)]
    pub firmware_max: Option<f64>,
    #[serde(flatten)]
    pub control: Control,
    /// Target register (not needed for contact-based SG-Ready).
    #[serde(default)]
    pub register: Option<Register>,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub offset: f64,
    #[serde(default)]
    pub negate: bool,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    /// Values between 0 and this become 0 (devices that reject small non-zero values).
    #[serde(default)]
    pub zero_below: Option<f64>,
    /// Text or enum values → raw register value.
    #[serde(default)]
    pub values: BTreeMap<String, f64>,
    /// SG-Ready over two contacts.
    #[serde(default)]
    pub contacts: Option<[Contact; 2]>,
    /// Modes set by a series of writes each (e.g. `self_consumption`, `hold`, `charge`).
    #[serde(default)]
    pub sequences: BTreeMap<String, Vec<Write>>,
    #[serde(default)]
    pub read_back: Option<Register>,
    #[serde(default)]
    pub tolerance: f64,
    /// Value written on release (engineering units, or a key of `values`).
    #[serde(default)]
    pub release: Option<toml::Value>,
    /// Writes needed before this control works (e.g. enable remote control).
    #[serde(default)]
    pub before: Vec<Write>,
    /// Writes made before every value (a mode register that other controls change too).
    #[serde(default)]
    pub before_each: Vec<Write>,
    /// The register is stored in flash: the write policy must budget it.
    #[serde(default)]
    pub flash: bool,
    /// With `when_zero`: a zero only runs those writes and leaves the value register as
    /// it is (devices with a separate enable that reject a zero current).
    #[serde(default)]
    pub hold_on_zero: bool,
    /// Discrete stages as `[value, raw]` pairs in rising order (relay stages of a heater):
    /// a request gets the highest stage at or below it.
    #[serde(default)]
    pub stages: Vec<[f64; 2]>,
    /// The device takes the value in % of its nominal power, read from this register
    /// (times `percent_of_scale` for W). `scale` then applies to the percentage.
    #[serde(default)]
    pub percent_of: Option<Register>,
    #[serde(default = "one")]
    pub percent_of_scale: f64,
    /// The device takes the value in % of its nominal power, which it does not report:
    /// the user enters it with the device.
    #[serde(default)]
    pub percent_of_nominal: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Write {
    #[serde(flatten)]
    pub reg: Register,
    #[serde(default)]
    pub value: f64,
    /// Read the register and set these bits, leaving the others as they are (configuration
    /// flags); `value` is then ignored.
    #[serde(default)]
    pub set_bits: Option<u64>,
    /// Write the raw value of this register instead of `value` (e.g. a reserve raised to
    /// the current state of charge to hold the battery).
    #[serde(default)]
    pub from: Option<Register>,
    /// Write a value that changes on every write and keepalive (a watchdog the device
    /// expects to see moving); `value` is then ignored.
    #[serde(default)]
    pub heartbeat: bool,
    /// Factor applied to the raw value of `from` (a state of charge in % written to a
    /// reserve in 0.1 %).
    #[serde(default = "one")]
    pub from_scale: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keepalive {
    #[serde(with = "openhems_model::asset::humantime_secs")]
    pub every: Duration,
    #[serde(default)]
    pub writes: Vec<Write>,
    /// Also write the last control values again (devices that fall back to a safe value
    /// unless the setpoint is refreshed).
    #[serde(default)]
    pub repeat: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Info {
    #[serde(default)]
    pub serial: Option<Register>,
    #[serde(default)]
    pub firmware: Option<Register>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProfileAsset {
    pub key: String,
    pub kind: AssetKind,
}

/// A device profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub vendor: String,
    pub model: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "unit1")]
    pub unit: u8,
    #[serde(default)]
    pub word_order: WordOrder,
    #[serde(default = "five", with = "openhems_model::asset::humantime_secs")]
    pub poll: Duration,
    /// Default transport parameters (e.g. port, baud rate) as a hint for configuration.
    #[serde(default)]
    pub defaults: BTreeMap<String, toml::Value>,
    pub assets: Vec<ProfileAsset>,
    #[serde(default)]
    pub read: Vec<Read>,
    #[serde(default)]
    pub control: Vec<ControlDef>,
    #[serde(default)]
    pub init: Vec<Write>,
    #[serde(default)]
    pub keepalive: Option<Keepalive>,
    #[serde(default)]
    pub release: Vec<Write>,
    #[serde(default)]
    pub info: Option<Info>,
    /// Documented deviations of this device from its protocol.
    #[serde(default)]
    pub quirks: Vec<String>,
    /// Further products this profile covers ("Brand Model"), for search and discovery.
    #[serde(default)]
    pub products: Vec<String>,
    #[serde(default)]
    pub write: WriteMode,
    /// Read contiguous registers in blocks of at most this many (0 = one read per value,
    /// for devices that refuse reads across their own block boundaries).
    #[serde(default)]
    pub block: u16,
    /// Power readings below this magnitude are reported as zero (standby noise), W.
    #[serde(default)]
    pub standby_w: Option<f64>,
    /// Devices with several identical circuits or connectors, each a block of registers
    /// `stride` apart (the profile describes circuit 1).
    #[serde(default)]
    pub circuits: Option<Circuits>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Circuits {
    pub count: u16,
    pub stride: u16,
    /// Registers below `from` or at and above `until` are shared by all circuits and stay
    /// as they are.
    #[serde(default)]
    pub from: u16,
    #[serde(default)]
    pub until: Option<u16>,
}

fn unit1() -> u8 {
    1
}
fn five() -> Duration {
    Duration::from_secs(5)
}

impl Profile {
    /// The profile for circuit `n` (1-based) of a multi-circuit device.
    pub fn for_circuit(mut self, n: u16) -> Result<Self> {
        let Some(c) = self.circuits.clone() else {
            return if n == 1 {
                Ok(self)
            } else {
                Err(Error::Config(format!("profile {} has one circuit", self.id)))
            };
        };
        if n == 0 || n > c.count {
            return Err(Error::Config(format!(
                "profile {}: circuit {n} of 1–{}",
                self.id, c.count
            )));
        }
        let off = (n - 1) * c.stride;
        let shared = |a: u16| a < c.from || c.until.is_some_and(|u| a >= u);
        let mv = |r: &mut Register| {
            if !shared(r.address) {
                r.address += r.stride.map_or(off, |s| (n - 1) * s);
            }
        };
        let mvw = |ws: &mut Vec<Write>| {
            ws.iter_mut().for_each(|w| {
                mv(&mut w.reg);
                if let Some(f) = &mut w.from {
                    mv(f);
                }
            })
        };
        for r in &mut self.read {
            mv(&mut r.reg);
            if let Some(f) = &mut r.times {
                mv(&mut f.reg);
            }
            if let Some(f) = &mut r.sign_from {
                mv(&mut f.reg);
            }
            if let Some(e) = &mut r.exponent {
                mv(e);
            }
        }
        for d in &mut self.control {
            if let Some(r) = &mut d.register {
                mv(r);
            }
            if let Some(r) = &mut d.register_negative {
                mv(r);
            }
            if let Some(r) = &mut d.read_back {
                mv(r);
            }
            if let Some(r) = &mut d.percent_of {
                mv(r);
            }
            d.mirror.iter_mut().for_each(&mv);
            mvw(&mut d.when_positive);
            mvw(&mut d.when_negative);
            mvw(&mut d.when_zero);
            mvw(&mut d.before);
            mvw(&mut d.before_each);
            d.sequences.values_mut().for_each(&mvw);
            if let Some(cs) = &mut d.contacts {
                for x in cs {
                    if !shared(x.address) {
                        x.address += off;
                    }
                }
            }
        }
        mvw(&mut self.init);
        mvw(&mut self.release);
        if let Some(k) = &mut self.keepalive {
            mvw(&mut k.writes);
        }
        Ok(self)
    }

    pub fn parse(s: &str) -> Result<Self> {
        let p: Profile = toml::from_str(s).map_err(|e| Error::Config(e.to_string()))?;
        p.validate()?;
        Ok(p)
    }

    pub fn validate(&self) -> Result<()> {
        if self.assets.is_empty() {
            return Err(Error::Config(format!("profile {}: no assets", self.id)));
        }
        let key_ok = |k: &Option<String>| k.as_ref().is_none_or(|k| self.assets.iter().any(|a| &a.key == k));
        for r in &self.read {
            if !key_ok(&r.asset) {
                return Err(Error::Config(format!(
                    "profile {}: unknown asset in read {:?}",
                    self.id, r.asset
                )));
            }
        }
        for c in &self.control {
            if !key_ok(&c.asset) {
                return Err(Error::Config(format!(
                    "profile {}: unknown asset in control {:?}",
                    self.id, c.asset
                )));
            }
            let split = !(c.when_positive.is_empty() && c.when_negative.is_empty() && c.when_zero.is_empty());
            if c.register.is_none() && c.contacts.is_none() && c.sequences.is_empty() && !split {
                return Err(Error::Config(format!(
                    "profile {}: control {} has no register",
                    self.id, c.control
                )));
            }
        }
        Ok(())
    }

    fn asset_of(&self, k: &Option<String>) -> String {
        k.clone().unwrap_or_else(|| self.assets[0].key.clone())
    }

    pub fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: self.vendor.clone(),
            model: self.model.clone(),
            serial: None,
            firmware: None,
            assets: self
                .assets
                .iter()
                .map(|a| {
                    let mut caps: Vec<Capability> = self
                        .read
                        .iter()
                        .filter(|r| self.asset_of(&r.asset) == a.key)
                        .map(|r| Capability::Reads(r.channel))
                        .collect();
                    caps.extend(
                        self.control
                            .iter()
                            .filter(|c| self.asset_of(&c.asset) == a.key)
                            .map(|c| Capability::Accepts(c.control)),
                    );
                    caps.dedup();
                    AssetDescription {
                        key: a.key.clone(),
                        kind: a.kind,
                        capabilities: caps,
                    }
                })
                .collect(),
        }
    }
}

/// Converts a scaled raw number into the value type of a channel.
pub fn channel_value(ch: Channel, x: f64, read: Option<&Read>) -> Value {
    match ch {
        Channel::Power
        | Channel::PhasePower(_)
        | Channel::PowerLimit
        | Channel::MaxChargePower
        | Channel::MaxDischargePower => Value::Power(Power::watts(x)),
        Channel::EnergyIn | Channel::EnergyOut | Channel::StoredEnergy | Channel::EnergyRequest => {
            Value::Energy(Energy::wh(x))
        }
        Channel::PhaseCurrent(_) | Channel::CurrentLimit => Value::Current(Current::amps(x)),
        Channel::Soc => Value::Soc(Soc::percent(x)),
        Channel::Temperature(_) => Value::Temperature(Temperature::celsius(x)),
        Channel::VehicleConnected
        | Channel::Active
        | Channel::SwitchState
        | Channel::Contact
        | Channel::AtHome => {
            let t = read.map(|r| &r.true_when).filter(|v| !v.is_empty());
            Value::Bool(t.map_or(x != 0.0, |v| v.iter().any(|y| (y - x).abs() < 1e-9)))
        }
        Channel::SgReadyState => SgReady::from_number(x as u8).map_or(Value::Number(x), Value::SgReady),
        Channel::Status => {
            let key = format!("{}", x as i64);
            read.and_then(|r| r.labels.get(&key))
                .map_or(Value::Number(x), |l| Value::Text(l.clone()))
        }
        _ => Value::Number(x),
    }
}

/// Value of a channel read from a string register.
pub fn text_value(ch: Channel, text: &str, read: &Read) -> Value {
    match ch {
        Channel::VehicleConnected
        | Channel::Active
        | Channel::SwitchState
        | Channel::Contact
        | Channel::AtHome => Value::Bool(read.true_when_text.iter().any(|t| t == text)),
        _ => Value::Text(read.labels.get(text).cloned().unwrap_or_else(|| text.to_owned())),
    }
}

/// Engineering number of a control value.
/// The key a value has in `values` and `sequences` maps.
pub fn value_key(v: &Value) -> Option<String> {
    match v {
        Value::Text(t) => Some(t.clone()),
        Value::Number(n) if n.fract() == 0.0 => Some(format!("{}", *n as i64)),
        Value::SgReady(s) => Some(s.number().to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub fn control_number(def: &ControlDef, v: &Value) -> Result<f64> {
    if let Some(k) = value_key(v)
        && let Some(x) = def.values.get(&k)
    {
        return Ok(*x);
    }
    match v {
        Value::Power(p) => Ok(p.w()),
        Value::Current(c) => Ok(c.a()),
        Value::Temperature(t) => Ok(t.c()),
        Value::Soc(s) => Ok(s.as_percent()),
        Value::Energy(e) => Ok(e.as_wh()),
        Value::Number(n) => Ok(*n),
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        Value::SgReady(s) => Ok(f64::from(s.number())),
        Value::Text(t) => Err(Error::Unsupported(format!("value `{t}` for {}", def.control))),
    }
}

fn to_raw(def: &ControlDef, x: f64) -> f64 {
    let mut x = x;
    if let Some(m) = def.min {
        x = x.max(m);
    }
    if let Some(m) = def.max {
        x = x.min(m);
    }
    if let Some(z) = def.zero_below
        && x.abs() < z
    {
        x = 0.0;
    }
    if !def.stages.is_empty() {
        return def
            .stages
            .iter()
            .rev()
            .find(|[v, _]| *v <= x + 1e-6)
            .or(def.stages.first())
            .map_or(0.0, |s| s[1]);
    }
    let x = if def.negate { -x } else { x };
    (x - def.offset) / def.scale
}

fn from_raw(def: &ControlDef, raw: f64) -> f64 {
    if let Some([v, _]) = def.stages.iter().find(|[_, r]| (*r - raw).abs() < 1e-9) {
        return *v;
    }
    let x = raw * def.scale + def.offset;
    if def.negate { -x } else { x }
}

/// Value type of a control's read-back.
fn control_value(c: Control, x: f64, def: &ControlDef) -> Value {
    if let Some((k, _)) = def.values.iter().find(|(_, v)| (**v - x).abs() < 1e-9) {
        return match c {
            Control::SgReady => k
                .parse::<u8>()
                .ok()
                .and_then(SgReady::from_number)
                .map_or(Value::Text(k.clone()), Value::SgReady),
            Control::Switch | Control::Start => Value::Bool(k == "true"),
            _ => Value::Text(k.clone()),
        };
    }
    match c {
        Control::PowerSetpoint | Control::PowerLimit(_) => Value::Power(Power::watts(x)),
        Control::CurrentLimit => Value::Current(Current::amps(x)),
        Control::TemperatureSetpoint(_) => Value::Temperature(Temperature::celsius(x)),
        Control::TargetSoc => Value::Soc(Soc::percent(x)),
        Control::Switch | Control::Start => Value::Bool(x != 0.0),
        Control::SgReady => SgReady::from_number(x as u8).map_or(Value::Number(x), Value::SgReady),
        _ => Value::Number(x),
    }
}

/// The generic Modbus driver: executes a [`Profile`] over any [`Bus`].
pub struct ProfileDriver {
    pub profile: Profile,
    bus: Box<dyn Bus>,
    unit: u8,
    polls: u64,
    serial: Option<String>,
    firmware: Option<String>,
    last_keepalive: Option<jiff::Timestamp>,
    prepared: std::collections::BTreeSet<(String, Control)>,
    /// Registers the device answered with an exception: skipped until this poll.
    unsupported: BTreeMap<(Table, u16), u64>,
    /// Control writes in the order they were made, for `keepalive.repeat`.
    last: Vec<(Register, f64)>,
    /// Nominal power entered by the user, W (controls with `percent_of_nominal`).
    nominal_w: Option<f64>,
    /// Registers last written as a heartbeat: keepalive writes a new value.
    heartbeats: Vec<Register>,
}

/// A value between 1 and 30000 that changes every second.
fn heartbeat() -> f64 {
    (jiff::Timestamp::now().as_second().rem_euclid(30000) + 1) as f64
}

/// The leading number of a firmware string ("3.52.1" → 3.52, "v352" → 352).
pub fn firmware_number(s: &str) -> Option<f64> {
    let t: String = s
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let mut parts = t.split('.');
    let a = parts.next()?;
    let b = parts.next().unwrap_or("");
    format!("{a}.{b}").trim_end_matches('.').parse().ok()
}

impl ProfileDriver {
    pub fn new(profile: Profile, bus: Box<dyn Bus>, unit: Option<u8>) -> Self {
        let unit = unit.unwrap_or(profile.unit);
        Self {
            profile,
            bus,
            unit,
            polls: 0,
            serial: None,
            firmware: None,
            last_keepalive: None,
            prepared: Default::default(),
            unsupported: BTreeMap::new(),
            last: Vec::new(),
            nominal_w: None,
            heartbeats: Vec::new(),
        }
    }

    /// Nominal power of the device in W, for controls given in % of it.
    pub fn with_nominal(mut self, w: Option<f64>) -> Self {
        self.nominal_w = w;
        self
    }

    fn firmware_ok(&self, min: Option<f64>, max: Option<f64>) -> bool {
        let Some(fw) = self.firmware.as_deref().and_then(firmware_number) else {
            // Unknown firmware: only unconditional entries.
            return min.is_none() && max.is_none();
        };
        min.is_none_or(|m| fw >= m) && max.is_none_or(|m| fw < m)
    }

    fn order(&self, r: &Register) -> WordOrder {
        r.word_order.unwrap_or(self.profile.word_order)
    }

    async fn read_reg(&mut self, r: &Register) -> Result<Option<f64>> {
        let w = self
            .bus
            .read(r.unit.unwrap_or(self.unit), r.table, r.address, r.ty.words())
            .await?;
        if r.ty.is_unimplemented(&w) {
            return Ok(None);
        }
        Ok(decode(&w, r.ty, self.order(r)))
    }

    async fn write_reg(&mut self, r: &Register, raw: f64) -> Result<()> {
        match r.table {
            Table::Coil => self.bus.write_coil(self.unit, r.address, raw != 0.0).await,
            Table::Holding => {
                let words = encode(raw, r.ty, self.order(r));
                match r.write.unwrap_or(self.profile.write) {
                    WriteMode::Auto => self.bus.write_registers(self.unit, r.address, &words).await,
                    WriteMode::Single => {
                        for (i, w) in words.iter().enumerate() {
                            self.bus
                                .write_registers(self.unit, r.address + i as u16, &[*w])
                                .await?;
                        }
                        Ok(())
                    }
                    WriteMode::Multiple => self.bus.write_multiple(self.unit, r.address, &words).await,
                }
            }
            t => Err(Error::Config(format!("cannot write to {t:?} table"))),
        }
    }

    async fn write_all(&mut self, writes: &[Write]) -> Result<()> {
        for w in writes {
            if let Some(bits) = w.set_bits {
                let Some(cur) = self.read_reg(&w.reg).await? else {
                    continue;
                };
                let cur = cur as u64;
                if cur & bits != bits {
                    self.write_reg(&w.reg, (cur | bits) as f64).await?;
                }
                continue;
            }
            let v = match &w.from {
                Some(r) => {
                    self.read_reg(r)
                        .await?
                        .ok_or_else(|| Error::Protocol(format!("no value at {}", r.address)))?
                        * w.from_scale
                }
                None => w.value,
            };
            self.write_reg(&w.reg, v).await?;
        }
        Ok(())
    }

    /// A control write, remembered for `keepalive.repeat`.
    async fn write_control(&mut self, r: &Register, raw: f64) -> Result<()> {
        self.write_reg(r, raw).await?;
        self.last
            .retain(|(x, _)| (x.table, x.address) != (r.table, r.address));
        self.last.push((r.clone(), raw));
        Ok(())
    }

    async fn write_controls(&mut self, writes: &[Write]) -> Result<()> {
        for w in writes {
            if w.heartbeat {
                self.write_control(&w.reg, heartbeat()).await?;
                self.heartbeats.push(w.reg.clone());
                continue;
            }
            self.heartbeats
                .retain(|x| (x.table, x.address) != (w.reg.table, w.reg.address));
            let v = match &w.from {
                Some(r) => {
                    self.read_reg(r)
                        .await?
                        .ok_or_else(|| Error::Protocol(format!("no value at {}", r.address)))?
                        * w.from_scale
                }
                None => w.value,
            };
            self.write_control(&w.reg, v).await?;
        }
        Ok(())
    }

    fn def(&self, asset: &str, control: Control) -> Option<ControlDef> {
        self.profile
            .control
            .iter()
            .find(|c| c.control == control && self.profile.asset_of(&c.asset) == asset)
            .cloned()
    }
}

#[async_trait]
impl Driver for ProfileDriver {
    fn describe(&self) -> DeviceDescription {
        let mut d = self.profile.describe();
        d.serial = self.serial.clone();
        d.firmware = self.firmware.clone();
        d
    }

    fn poll_interval(&self) -> Duration {
        self.profile.poll
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if let Some(info) = self.profile.info.clone() {
            for (reg, slot) in [(info.serial, 0), (info.firmware, 1)] {
                let Some(r) = reg else { continue };
                let s = match r.ty {
                    RegType::Str(n) | RegType::Utf16(n) | RegType::StrSwapped(n) | RegType::Hex(n) => {
                        decode_text(&self.bus.read(self.unit, r.table, r.address, n).await?, r.ty)
                    }
                    _ => self
                        .read_reg(&r)
                        .await?
                        .map(|x| format!("{x}"))
                        .unwrap_or_default(),
                };
                if slot == 0 {
                    self.serial = Some(s);
                } else {
                    self.firmware = Some(s);
                }
            }
        }
        let init = self.profile.init.clone();
        self.write_all(&init).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.polls += 1;
        let now = cx.now();
        let reads: Vec<Read> = self
            .profile
            .read
            .clone()
            .into_iter()
            .filter(|r| self.firmware_ok(r.firmware_min, r.firmware_max))
            .filter(|r| {
                !r.every
                    .is_some_and(|n| n > 1 && !(self.polls - 1).is_multiple_of(u64::from(n)))
            })
            .filter(|r| {
                self.unsupported
                    .get(&(r.reg.table, r.reg.address))
                    .is_none_or(|until| self.polls >= *until)
            })
            .collect();
        let mut out = Vec::with_capacity(reads.len());
        // Optional block reads: one request per run of nearby registers.
        let mut words: BTreeMap<(Table, u16), u16> = BTreeMap::new();
        if self.profile.block > 0 {
            let mut spans: Vec<(Table, u16, u16)> = reads
                .iter()
                .filter(|r| r.reg.unit.is_none())
                .map(|r| (r.reg.table, r.reg.address, r.reg.address + r.reg.ty.words()))
                .collect();
            spans.sort();
            let mut blocks: Vec<(Table, u16, u16)> = Vec::new();
            for (t, a, e) in spans {
                match blocks.last_mut() {
                    Some((bt, ba, be)) if *bt == t && a <= *be + 8 && e - *ba <= self.profile.block => {
                        *be = (*be).max(e);
                    }
                    _ => blocks.push((t, a, e)),
                }
            }
            for (t, a, e) in blocks {
                match self.bus.read(self.unit, t, a, e - a).await {
                    Ok(w) => {
                        for (i, v) in w.into_iter().enumerate() {
                            words.insert((t, a + i as u16), v);
                        }
                    }
                    // A refused block falls back to single reads below.
                    Err(Error::Device(_)) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        for r in &reads {
            let n = r.reg.ty.words();
            let cached: Option<Vec<u16>> = if r.reg.unit.is_some() {
                None
            } else {
                (0..n)
                    .map(|i| words.get(&(r.reg.table, r.reg.address + i)).copied())
                    .collect()
            };
            if r.reg.ty.is_text() {
                let w = match cached {
                    Some(w) => w,
                    None => match self
                        .bus
                        .read(r.reg.unit.unwrap_or(self.unit), r.reg.table, r.reg.address, n)
                        .await
                    {
                        Ok(w) => w,
                        Err(Error::Device(_)) => {
                            self.unsupported
                                .insert((r.reg.table, r.reg.address), self.polls + 100);
                            continue;
                        }
                        Err(e) => return Err(e),
                    },
                };
                let text = decode_text(&w, r.reg.ty);
                out.push(ChannelUpdate::new(
                    self.profile.asset_of(&r.asset),
                    r.channel,
                    text_value(
                        r.channel,
                        text.trim_matches(|c: char| c == '\0' || c.is_whitespace()),
                        r,
                    ),
                    now,
                ));
                continue;
            }
            let raw = match cached {
                Some(w) if !r.reg.ty.is_unimplemented(&w) => decode(&w, r.reg.ty, self.order(&r.reg)),
                Some(_) => None,
                None => match self.read_reg(&r.reg).await {
                    Ok(v) => v,
                    Err(Error::Device(e)) => {
                        // The device does not have this register (exception): skip it for
                        // a while instead of failing the whole device.
                        tracing::debug!("{}: register {} skipped: {e}", self.profile.id, r.reg.address);
                        self.unsupported
                            .insert((r.reg.table, r.reg.address), self.polls + 100);
                        None
                    }
                    Err(e) => return Err(e),
                },
            };
            let Some(mut raw) = raw else {
                continue;
            };
            if r.max_raw.is_some_and(|m| raw > m) || r.min_raw.is_some_and(|m| raw < m) {
                continue;
            }
            if r.shift > 0 || r.mask.is_some() {
                let bits = (raw as i64 as u64) >> r.shift;
                raw = (bits & r.mask.unwrap_or(u64::MAX)) as f64;
            }
            let mut x = raw * r.scale + r.offset;
            if let Some(f) = &r.times {
                match self.read_reg(&f.reg).await {
                    Ok(Some(y)) => x *= y * f.scale,
                    _ => continue,
                }
            }
            if r.percent_of_nominal {
                let Some(n) = self.nominal_w else { continue };
                x = x * n / 100.0;
            }
            if let Some(e) = &r.exponent {
                match self.read_reg(e).await {
                    Ok(Some(y)) => x *= 10f64.powi(i32::from((y as i64 & 0xFF) as u8 as i8)),
                    _ => continue,
                }
            }
            if r.negate {
                x = -x;
            }
            if let Some(sf) = &r.sign_from
                && let Ok(Some(flags)) = self.read_reg(&sf.reg).await
            {
                let set = (flags as u64 >> sf.bit) & 1 == 1;
                if set == sf.negative_when_set {
                    x = -x.abs();
                } else {
                    x = x.abs();
                }
            }
            if r.add {
                let asset = self.profile.asset_of(&r.asset).to_owned();
                if let Some(prev) = out
                    .iter_mut()
                    .rev()
                    .find(|u: &&mut ChannelUpdate| u.asset == asset && u.channel == r.channel)
                    && let Some(p) = prev.value.as_f64()
                {
                    let mut x2 = p + x;
                    if let Some(sb) = self.profile.standby_w
                        && matches!(r.channel, Channel::Power | Channel::PhasePower(_))
                        && x2.abs() < sb
                    {
                        x2 = 0.0;
                    }
                    prev.value = channel_value(r.channel, x2, Some(r));
                    continue;
                }
            }
            if let Some(sb) = self.profile.standby_w
                && matches!(r.channel, Channel::Power | Channel::PhasePower(_))
                && x.abs() < sb
            {
                x = 0.0;
            }
            out.push(ChannelUpdate::new(
                self.profile.asset_of(&r.asset),
                r.channel,
                channel_value(r.channel, x, Some(r)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let def = self
            .def(asset, control)
            .ok_or_else(|| Error::Unsupported(format!("{asset}: {control}")))?;
        if !self.firmware_ok(def.firmware_min, def.firmware_max) {
            return Err(Error::Unsupported(format!(
                "{asset}: {control} needs other firmware than {}",
                self.firmware.as_deref().unwrap_or("unknown")
            )));
        }
        if !def.before.is_empty() && self.prepared.insert((asset.to_owned(), control)) {
            self.write_all(&def.before).await?;
        }
        if !def.before_each.is_empty() {
            self.write_controls(&def.before_each).await?;
        }
        if let Some(contacts) = &def.contacts {
            let s = value
                .as_sg_ready()
                .ok_or_else(|| Error::Unsupported(format!("{value} for SG-Ready")))?;
            let (c1, c2) = s.contacts();
            for (c, on) in contacts.iter().zip([c1, c2]) {
                match (c.table, c.values) {
                    (Table::Coil, _) => self.bus.write_coil(self.unit, c.address, on).await?,
                    (_, Some((off, onv))) => {
                        self.bus
                            .write_registers(self.unit, c.address, &[if on { onv } else { off }])
                            .await?
                    }
                    (_, None) => {
                        self.bus
                            .write_registers(self.unit, c.address, &[u16::from(on)])
                            .await?
                    }
                }
            }
            // Read back both contacts.
            let mut states = Vec::new();
            for c in contacts {
                let w = self.bus.read(self.unit, c.table, c.address, 1).await?;
                states.push(match c.values {
                    Some((_, onv)) => w[0] == onv,
                    None => w[0] != 0,
                });
            }
            let rb = Value::SgReady(SgReady::from_contacts(states[0], states[1]));
            return Ok(outcome(value, Some(rb), 0.0));
        }
        if !def.sequences.is_empty() {
            let key = value_key(value).ok_or_else(|| Error::Unsupported(format!("{value} for {control}")))?;
            let seq = def
                .sequences
                .get(&key)
                .ok_or_else(|| Error::Unsupported(format!("{asset}: {control} {key}")))?
                .clone();
            self.write_controls(&seq).await?;
            return Ok(ApplyOutcome::Applied { read_back: None });
        }
        let mut x = control_number(&def, value)?;
        let negative = x < 0.0;
        let split =
            !(def.when_positive.is_empty() && def.when_negative.is_empty() && def.when_zero.is_empty());
        if split {
            let pre = if x > 0.0 {
                def.when_positive.clone()
            } else if x < 0.0 {
                def.when_negative.clone()
            } else {
                def.when_zero.clone()
            };
            self.write_controls(&pre).await?;
            x = x.abs();
            if def.register.is_none() || (x == 0.0 && def.hold_on_zero) {
                // Direction-only control (e.g. a work mode per sign).
                return Ok(ApplyOutcome::Applied { read_back: None });
            }
        }
        let reg = match (&def.register_negative, negative) {
            (Some(r), true) => r.clone(),
            _ => def.register.clone().expect("validated"),
        };
        // Nominal power for devices that take a percentage.
        let nominal = match &def.percent_of {
            None if def.percent_of_nominal => {
                let n = self
                    .nominal_w
                    .filter(|n| *n > 0.0)
                    .ok_or_else(|| Error::Config("nominal power of the device not set".into()))?;
                x = x / n * 100.0;
                Some(n)
            }
            Some(r) => {
                let n = self
                    .read_reg(r)
                    .await?
                    .map(|n| n * def.percent_of_scale)
                    .filter(|n| *n > 0.0)
                    .ok_or_else(|| Error::Protocol(format!("no nominal power at {}", r.address)))?;
                x = x / n * 100.0;
                Some(n)
            }
            None => None,
        };
        let watts = |p: f64| nominal.map_or(p, |n| p * n / 100.0);
        let raw = to_raw(&def, x);
        self.write_control(&reg, raw).await?;
        for m in &def.mirror {
            self.write_control(m, raw).await?;
        }
        if split {
            // The read-back of a magnitude says nothing about the direction.
            return Ok(ApplyOutcome::Applied { read_back: None });
        }
        let rb_reg = def.read_back.clone().unwrap_or(reg);
        let rb = self
            .read_reg(&rb_reg)
            .await?
            .map(|r| control_value(control, watts(from_raw(&def, r)), &def));
        // The value actually requested after clamping.
        let effective = control_value(control, watts(from_raw(&def, raw)), &def);
        let tolerance = def.tolerance.max(watts(def.scale.abs() / 2.0));
        Ok(outcome(&effective, rb, tolerance))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        for def in self.profile.control.clone() {
            let Some(rel) = &def.release else { continue };
            if let toml::Value::String(k) = rel
                && let Some(seq) = def.sequences.get(k)
            {
                self.write_all(seq).await?;
                continue;
            }
            let x = match rel {
                toml::Value::String(k) => *def
                    .values
                    .get(k)
                    .ok_or_else(|| Error::Config(format!("release value {k}")))?,
                toml::Value::Integer(i) => *i as f64,
                toml::Value::Float(f) => *f,
                toml::Value::Boolean(b) => f64::from(u8::from(*b)),
                _ => continue,
            };
            if let Some(contacts) = &def.contacts {
                let s = SgReady::from_number(x as u8).unwrap_or(SgReady::Normal);
                let (c1, c2) = s.contacts();
                for (c, on) in contacts.iter().zip([c1, c2]) {
                    if c.table == Table::Coil {
                        self.bus.write_coil(self.unit, c.address, on).await?;
                    }
                }
            } else if let Some(reg) = &def.register {
                let raw = to_raw(&def, x);
                self.write_reg(reg, raw).await?;
            }
        }
        let rel = self.profile.release.clone();
        self.write_all(&rel).await?;
        self.prepared.clear();
        self.last.clear();
        self.heartbeats.clear();
        Ok(())
    }

    fn keepalive_interval(&self) -> Option<Duration> {
        self.profile.keepalive.as_ref().map(|k| k.every)
    }

    async fn keepalive(&mut self, cx: &DriverCx) -> Result<()> {
        let Some(k) = self.profile.keepalive.clone() else {
            return Ok(());
        };
        let now = cx.now();
        if self
            .last_keepalive
            .is_none_or(|t| now.as_second() - t.as_second() >= k.every.as_secs() as i64)
        {
            self.write_all(&k.writes).await?;
            if k.repeat {
                for (r, raw) in self.last.clone() {
                    let beat = self
                        .heartbeats
                        .iter()
                        .any(|x| (x.table, x.address) == (r.table, r.address));
                    self.write_reg(&r, if beat { heartbeat() } else { raw }).await?;
                }
            }
            self.last_keepalive = Some(now);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn circuit_strides_per_register() {
        let p = Profile::parse(include_str!(
            "../../../profiles/modbus/enecess-ecomain-channel.toml"
        ))
        .unwrap()
        .for_circuit(12)
        .unwrap();
        let a: Vec<u16> = p.read.iter().map(|r| r.reg.address).collect();
        // Second channel of the first ecoSub: power, energy in/out, voltage, current.
        assert_eq!(a, vec![1030, 76, 236, 1242, 1243]);
    }

    #[test]
    fn stages_pick_the_highest_at_or_below() {
        let def: ControlDef = toml::from_str(
            "control = \"power_setpoint\"\nstages = [[0, 0], [3000, 1], [6000, 3], [9000, 7]]\nmax = 9000.0",
        )
        .unwrap();
        let raw: Vec<f64> = [0.0, 2999.0, 3000.0, 7500.0, 12000.0]
            .iter()
            .map(|x| super::to_raw(&def, *x))
            .collect();
        assert_eq!(raw, [0.0, 0.0, 1.0, 3.0, 7.0]);
        assert_eq!(super::from_raw(&def, 3.0), 6000.0);
    }

    use super::*;
    use crate::modbus::Bank;
    use std::sync::Arc;

    const PROFILE: &str = r#"
id = "test-charger"
vendor = "Test"
model = "Charger"
unit = 1
poll = "5s"

[[assets]]
key = "charger"
kind = "wallbox"

[[read]]
channel = "power"
table = "input"
address = 14
type = "u16"

[[read]]
channel = "phase_current"
of = "l1"
table = "input"
address = 6
scale = 0.1

[[read]]
channel = "vehicle_connected"
table = "input"
address = 5
true_when = [2, 3, 4]

[[control]]
control = "current_limit"
register = { table = "holding", address = 261 }
scale = 0.1
max = 16.0
zero_below = 6.0
release = 16.0

[[control]]
control = "sg_ready"
contacts = [{ address = 0 }, { address = 1 }]
release = 2

[keepalive]
every = "30s"
writes = [{ table = "holding", address = 257, value = 60000 }]

[[init]]
table = "holding"
address = 262
value = 0
"#;

    fn cx() -> DriverCx {
        struct C;
        impl crate::Clock for C {
            fn now(&self) -> jiff::Timestamp {
                "2026-11-30T10:00:00Z".parse().unwrap()
            }
        }
        DriverCx::new(Arc::new(C), Arc::new(openhems_http::ScriptedHttp::new()))
    }

    #[tokio::test]
    async fn mantissa_and_exponent() {
        let p = Profile::parse(include_str!("../../../profiles/modbus/gossen-energymid.toml")).unwrap();
        let bank = Bank::new();
        bank.set(1, Table::Input, 203, &[1234]);
        // Exponent in the low byte: 0x00FF = -1.
        bank.set(1, Table::Input, 212, &[0x00FF]);
        bank.set(1, Table::Input, 300, &[0, 500]);
        bank.set(1, Table::Input, 308, &[0, 10]);
        let mut drv = ProfileDriver::new(p, Box::new(bank.client()), None);
        let cx = cx();
        drv.connect(&cx).await.unwrap();
        let u = drv.poll(&cx).await.unwrap();
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(123.4)))
        );
        assert!(u.iter().any(|x| x.channel == Channel::EnergyIn
            && x.value == Value::Energy(openhems_units::Energy::wh(5000.0))));
    }

    #[tokio::test]
    async fn percent_of_nominal_and_soc_copy() {
        // Sungrow: 10 kW nominal in 0.1 kW, a 4 kW limit is 40 % in 0.1 %.
        let p = Profile::parse(include_str!("../../../profiles/modbus/sungrow-inverter.toml")).unwrap();
        let bank = Bank::new();
        bank.set(1, Table::Input, 5000, &[100]);
        let mut drv = ProfileDriver::new(p, Box::new(bank.client()), None);
        let cx = cx();
        drv.connect(&cx).await.unwrap();
        let o = drv
            .apply(
                &cx,
                "pv",
                Control::PowerLimit(openhems_model::Direction::Out),
                &Value::Power(Power::watts(4000.0)),
            )
            .await
            .unwrap();
        assert!(matches!(o, ApplyOutcome::Applied { .. }), "{o:?}");
        assert_eq!(bank.get(1, Table::Holding, 5006, 2), vec![170, 400]);
        drv.release(&cx).await.unwrap();
        assert_eq!(bank.get(1, Table::Holding, 5006, 1), vec![85]);

        // Victron: hold copies the state of charge in % into the ESS minimum in 0.1 %.
        let p = Profile::parse(include_str!("../../../profiles/modbus/victron-energy.toml")).unwrap();
        let bank = Bank::new();
        bank.set(100, Table::Input, 843, &[57]);
        let mut drv = ProfileDriver::new(p, Box::new(bank.client()), None);
        drv.connect(&cx).await.unwrap();
        drv.apply(&cx, "battery", Control::Mode, &Value::Text("hold".into()))
            .await
            .unwrap();
        assert_eq!(bank.get(100, Table::Holding, 2901, 1), vec![570]);
    }

    #[tokio::test]
    async fn heartbeat_and_mode_before_each_value() {
        let p = Profile::parse(include_str!("../../../profiles/modbus/solarmax-maxstorage.toml")).unwrap();
        let bank = Bank::new();
        let mut drv = ProfileDriver::new(p, Box::new(bank.client()), None);
        let cx = cx();
        drv.connect(&cx).await.unwrap();
        drv.apply(&cx, "battery", Control::Mode, &Value::Text("hold".into()))
            .await
            .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 140, 2), vec![0, 0]);
        assert_ne!(bank.get(1, Table::Holding, 142, 1), vec![0]);

        // Solplanet: the custom mode goes in before every setpoint, charging counts negative.
        let p = Profile::parse(include_str!("../../../profiles/modbus/solplanet-modbus.toml")).unwrap();
        let bank = Bank::new();
        let mut drv = ProfileDriver::new(p, Box::new(bank.client()), None).with_nominal(Some(5000.0));
        drv.connect(&cx).await.unwrap();
        drv.apply(
            &cx,
            "battery",
            Control::Mode,
            &Value::Text("self_consumption".into()),
        )
        .await
        .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 1103, 1), vec![2]);
        drv.apply(
            &cx,
            "battery",
            Control::PowerSetpoint,
            &Value::Power(Power::watts(1500.0)),
        )
        .await
        .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 1103, 1), vec![4]);
        assert_eq!(bank.get(1, Table::Holding, 1152, 1), vec![(-1500i16) as u16]);
        drv.apply(
            &cx,
            "pv",
            Control::PowerLimit(openhems_model::Direction::Out),
            &Value::Power(Power::watts(3000.0)),
        )
        .await
        .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 5402, 1), vec![6000]);
        assert_eq!(bank.get(1, Table::Holding, 4000, 1), vec![1]);
    }

    #[tokio::test]
    async fn profile_driver_end_to_end() {
        let p = Profile::parse(PROFILE).unwrap();
        let d = p.describe();
        assert!(
            d.assets[0]
                .capabilities
                .contains(&Capability::Accepts(Control::CurrentLimit))
        );
        let bank = Bank::new();
        bank.set(1, Table::Input, 5, &[3]);
        bank.set(1, Table::Input, 6, &[123]);
        bank.set(1, Table::Input, 14, &[7400]);
        let mut drv = ProfileDriver::new(p, Box::new(bank.client()), None);
        let cx = cx();
        drv.connect(&cx).await.unwrap();
        assert_eq!(bank.get(1, Table::Holding, 262, 1), vec![0]);
        let u = drv.poll(&cx).await.unwrap();
        assert_eq!(u.len(), 3);
        assert_eq!(u[0].value, Value::Power(Power::watts(7400.0)));
        assert_eq!(u[1].value, Value::Current(Current::amps(12.3)));
        assert_eq!(u[2].value, Value::Bool(true));

        let o = drv
            .apply(
                &cx,
                "charger",
                Control::CurrentLimit,
                &Value::Current(Current::amps(10.0)),
            )
            .await
            .unwrap();
        assert!(o.is_applied(), "{o:?}");
        assert_eq!(bank.get(1, Table::Holding, 261, 1), vec![100]);
        // Below the minimum: zero (pause).
        drv.apply(
            &cx,
            "charger",
            Control::CurrentLimit,
            &Value::Current(Current::amps(3.0)),
        )
        .await
        .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 261, 1), vec![0]);
        // Clamped to the maximum.
        drv.apply(
            &cx,
            "charger",
            Control::CurrentLimit,
            &Value::Current(Current::amps(32.0)),
        )
        .await
        .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 261, 1), vec![160]);

        let o = drv
            .apply(&cx, "charger", Control::SgReady, &Value::SgReady(SgReady::Forced))
            .await
            .unwrap();
        assert!(o.is_applied());
        assert_eq!(bank.get(1, Table::Coil, 0, 2), vec![1, 1]);

        drv.keepalive(&cx).await.unwrap();
        assert_eq!(bank.get(1, Table::Holding, 257, 1), vec![60000]);

        drv.release(&cx).await.unwrap();
        assert_eq!(bank.get(1, Table::Coil, 0, 2), vec![0, 0]);
        assert_eq!(bank.get(1, Table::Holding, 261, 1), vec![160]);
    }

    #[tokio::test]
    async fn ignored_write_is_reported() {
        let p = Profile::parse(PROFILE).unwrap();
        let bank = Bank::new();
        // The device keeps 6 A whatever we write: read-back from another register.
        let mut p2 = p.clone();
        p2.control[0].read_back = Some(Register {
            table: Table::Holding,
            address: 300,
            ty: RegType::U16,
            word_order: None,
            write: None,
            stride: None,
            unit: None,
        });
        bank.set(1, Table::Holding, 300, &[60]);
        let mut drv = ProfileDriver::new(p2, Box::new(bank.client()), None);
        let o = drv
            .apply(
                &cx(),
                "charger",
                Control::CurrentLimit,
                &Value::Current(Current::amps(10.0)),
            )
            .await
            .unwrap();
        assert!(matches!(o, ApplyOutcome::Ignored { .. }), "{o:?}");
    }

    const BLOCKY: &str = r#"
id = "blocky"
vendor = "Test"
model = "Blocky"
block = 20
write = "single"
standby_w = 15.0
[info]
firmware = { table = "holding", address = 100, type = "u16" }
[[assets]]
key = "m"
kind = "meter"
[[read]]
channel = "power"
table = "input"
address = 0
type = "i16"
[[read]]
channel = "energy_in"
table = "input"
address = 2
type = "u32"
[[read]]
channel = "frequency"
table = "input"
address = 10
type = "u16"
scale = 0.01
[[read]]
channel = "power_factor"
table = "input"
address = 50
type = "i16"
firmware_min = 352.0
[[control]]
control = "power_limit"
of = "out"
register = { table = "holding", address = 200, type = "u32" }
"#;

    #[tokio::test]
    async fn registers_on_units_of_their_own() {
        let p = Profile::parse(
            r#"
id = "two-units"
vendor = "x"
model = "y"
block = 20
[[assets]]
key = "battery"
kind = "battery"
[[read]]
channel = "power"
table = "input"
address = 10
type = "i16"
unit = 2
[[read]]
channel = "soc"
table = "input"
address = 4
unit = 34
"#,
        )
        .unwrap();
        let bank = Bank::new();
        bank.set(2, Table::Input, 10, &[1500]);
        bank.set(34, Table::Input, 4, &[57]);
        let mut drv = ProfileDriver::new(p, Box::new(bank.client()), None);
        let cx = cx();
        drv.connect(&cx).await.unwrap();
        let u = drv.poll(&cx).await.unwrap();
        assert_eq!(u.len(), 2, "{u:?}");
        assert_eq!(u[0].value, Value::Power(Power::watts(1500.0)));
    }

    #[tokio::test]
    async fn blocks_exceptions_firmware_standby_single_writes() {
        let p = Profile::parse(BLOCKY).unwrap();
        let bank = Bank::new();
        bank.set(1, Table::Holding, 100, &[351]);
        bank.set(1, Table::Input, 0, &[9]);
        bank.set(1, Table::Input, 2, &[0, 1000]);
        bank.set(1, Table::Input, 10, &[5000]);
        let mut drv = ProfileDriver::new(p, Box::new(bank.client()), None);
        let cx = cx();
        drv.connect(&cx).await.unwrap();
        let before = bank.read_count();
        let u = drv.poll(&cx).await.unwrap();
        // One block for addresses 0..11; power factor needs firmware 352.
        assert_eq!(bank.read_count() - before, 1);
        assert_eq!(u.len(), 3);
        // 9 W is standby noise.
        assert_eq!(u[0].value, Value::Power(Power::ZERO));
        // A register the device lacks: the block falls back to single reads and the
        // missing one is skipped, not the device.
        bank.missing(1, 10);
        let u = drv.poll(&cx).await.unwrap();
        assert_eq!(u.len(), 2);
        // Function 06 register by register.
        drv.apply(
            &cx,
            "m",
            Control::PowerLimit(openhems_model::Direction::Out),
            &Value::Power(Power::watts(70_000.0)),
        )
        .await
        .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 200, 2), vec![1, 4464]);
        assert_eq!(firmware_number("v3.52.1"), Some(3.52));
        assert_eq!(firmware_number("352"), Some(352.0));
    }

    const WALLBOX: &str = r#"
id = "test-wallbox"
vendor = "Test"
model = "Wallbox"

[[assets]]
key = "charger"
kind = "wallbox"

[[read]]
channel = "status"
table = "holding"
address = 10
type = { string = 2 }
labels = { "C2" = "charging" }

[[read]]
channel = "vehicle_connected"
table = "holding"
address = 10
type = { string = 2 }
true_when_text = ["B1", "B2", "C1", "C2"]

[[read]]
channel = "energy_in"
table = "holding"
address = 20
type = "u32"
max_raw = 2147483647

[[control]]
control = "current_limit"
register = { table = "holding", address = 30 }
when_positive = [{ table = "holding", address = 31, value = 1 }]
when_zero = [{ table = "holding", address = 31, value = 0 }]
hold_on_zero = true
min = 0.0
max = 16.0
zero_below = 6.0

[[control]]
control = "phases"
register = { table = "holding", address = 40 }
values = { "1" = 3725, "3" = 65535 }

[keepalive]
every = "25s"
repeat = true
"#;

    #[tokio::test]
    async fn text_status_enable_register_repeat_and_markers() {
        let p = Profile::parse(WALLBOX).unwrap();
        let bank = Bank::new();
        bank.set(1, Table::Holding, 10, &[u16::from_be_bytes(*b"C2"), 0]);
        bank.set(1, Table::Holding, 20, &[0xFFFF, 0xFFFF]);
        let mut drv = ProfileDriver::new(p, Box::new(bank.client()), None);
        let cx = cx();
        drv.connect(&cx).await.unwrap();
        let u = drv.poll(&cx).await.unwrap();
        // The meter reports "not available": skipped.
        assert_eq!(u.len(), 2);
        assert_eq!(u[0].value, Value::Text("charging".into()));
        assert_eq!(u[1].value, Value::Bool(true));

        drv.apply(
            &cx,
            "charger",
            Control::CurrentLimit,
            &Value::Current(Current::amps(10.0)),
        )
        .await
        .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 30, 2), vec![10, 1]);
        // Pause: only the enable register, the current stays.
        drv.apply(
            &cx,
            "charger",
            Control::CurrentLimit,
            &Value::Current(Current::ZERO),
        )
        .await
        .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 30, 2), vec![10, 0]);
        drv.apply(&cx, "charger", Control::Phases, &Value::Number(1.0))
            .await
            .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 40, 1), vec![3725]);

        // The device fell back; the keepalive writes the last values again.
        bank.set(1, Table::Holding, 30, &[6, 1]);
        drv.keepalive(&cx).await.unwrap();
        assert_eq!(bank.get(1, Table::Holding, 30, 2), vec![10, 0]);
    }
}
