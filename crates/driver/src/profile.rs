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
    /// For status channels: raw value → text.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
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
    /// The register is stored in flash: the write policy must budget it.
    #[serde(default)]
    pub flash: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Write {
    #[serde(flatten)]
    pub reg: Register,
    pub value: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keepalive {
    #[serde(with = "openhems_model::asset::humantime_secs")]
    pub every: Duration,
    pub writes: Vec<Write>,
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
    #[serde(default)]
    pub write: WriteMode,
    /// Read contiguous registers in blocks of at most this many (0 = one read per value,
    /// for devices that refuse reads across their own block boundaries).
    #[serde(default)]
    pub block: u16,
    /// Power readings below this magnitude are reported as zero (standby noise), W.
    #[serde(default)]
    pub standby_w: Option<f64>,
}

fn unit1() -> u8 {
    1
}
fn five() -> Duration {
    Duration::from_secs(5)
}

impl Profile {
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
            if c.register.is_none() && c.contacts.is_none() && !split {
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
        Channel::EnergyIn | Channel::EnergyOut | Channel::StoredEnergy => Value::Energy(Energy::wh(x)),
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

/// Engineering number of a control value.
pub fn control_number(def: &ControlDef, v: &Value) -> Result<f64> {
    let key = match v {
        Value::Text(t) => Some(t.clone()),
        Value::SgReady(s) => Some(s.number().to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    };
    if let Some(k) = key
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
    let x = if def.negate { -x } else { x };
    (x - def.offset) / def.scale
}

fn from_raw(def: &ControlDef, raw: f64) -> f64 {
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
        }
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
        let w = self.bus.read(self.unit, r.table, r.address, r.ty.words()).await?;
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
            self.write_reg(&w.reg, w.value).await?;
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
                    RegType::Str(n) | RegType::Utf16(n) | RegType::StrSwapped(n) => {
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
            let cached: Option<Vec<u16>> = (0..n)
                .map(|i| words.get(&(r.reg.table, r.reg.address + i)).copied())
                .collect();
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
            let Some(raw) = raw else {
                continue;
            };
            let mut x = raw * r.scale + r.offset;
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
                if let Some(prev) = out.iter_mut().rev().find(|u: &&mut ChannelUpdate| u.asset == asset && u.channel == r.channel)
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
        let mut x = control_number(&def, value)?;
        let negative = x < 0.0;
        let split = !(def.when_positive.is_empty() && def.when_negative.is_empty() && def.when_zero.is_empty());
        if split {
            let pre = if x > 0.0 {
                def.when_positive.clone()
            } else if x < 0.0 {
                def.when_negative.clone()
            } else {
                def.when_zero.clone()
            };
            self.write_all(&pre).await?;
            x = x.abs();
            if def.register.is_none() {
                // Direction-only control (e.g. a work mode per sign).
                return Ok(ApplyOutcome::Applied { read_back: None });
            }
        }
        let reg = match (&def.register_negative, negative) {
            (Some(r), true) => r.clone(),
            _ => def.register.clone().expect("validated"),
        };
        let raw = to_raw(&def, x);
        self.write_reg(&reg, raw).await?;
        for m in &def.mirror {
            self.write_reg(m, raw).await?;
        }
        if split {
            // The read-back of a magnitude says nothing about the direction.
            return Ok(ApplyOutcome::Applied { read_back: None });
        }
        let rb_reg = def.read_back.clone().unwrap_or(reg);
        let rb = self
            .read_reg(&rb_reg)
            .await?
            .map(|r| control_value(control, from_raw(&def, r), &def));
        // The value actually requested after clamping.
        let effective = control_value(control, from_raw(&def, raw), &def);
        Ok(outcome(&effective, rb, def.tolerance.max(def.scale.abs() / 2.0)))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        for def in self.profile.control.clone() {
            let Some(rel) = &def.release else { continue };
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
        Ok(())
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
            self.last_keepalive = Some(now);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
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
}
