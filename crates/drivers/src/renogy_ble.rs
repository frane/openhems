//! Renogy charge controllers and DC-DC chargers with a BT-1 or BT-2 module, and the Smart
//! Shunt 300, over Bluetooth LE through BlueZ on Linux.
//!
//! Controllers and DC-DC chargers take Modbus RTU frames (unit 255 by default, CRC little
//! endian) on the characteristic `ffd1` and answer as notifications on `fff1`. Registers
//! from `0x0100`: battery state of charge (%), battery voltage (0.1 V), charging current
//! (0.01 A), temperatures, load (DC-DC chargers: alternator) voltage, current and power (W),
//! PV voltage, current and power (W); `0x011C`/`0x011D` total generation (controllers: kWh,
//! DC-DC chargers: Wh). On controllers the high bit of `0x0120` is the load output state,
//! written through register `0x010A` (1 on, 0 off).
//!
//! The Smart Shunt sends 110-byte notifications on `c411` without a request: current at
//! byte 21 (three bytes, signed, mA, positive while charging; the manual names a negative
//! reading while charging as reversed wiring), voltage at byte 25 (three bytes, mV), state
//! of charge at byte 34 (two bytes, 0.1 %).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power, Soc};
use serde::{Deserialize, Serialize};

pub const NOTIFY: &str = "0000fff1-0000-1000-8000-00805f9b34fb";
pub const WRITE: &str = "0000ffd1-0000-1000-8000-00805f9b34fb";
pub const SHUNT_NOTIFY: &str = "0000c411-0000-1000-8000-00805f9b34fb";
const LOAD: u16 = 0x010A;
const SHUNT_LEN: usize = 110;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenogyKind {
    #[default]
    Controller,
    Dcc,
    Shunt,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RenogyBleConfig {
    /// Bluetooth address of the BT module or the shunt.
    pub mac: String,
    #[serde(default)]
    pub kind: RenogyKind,
    #[serde(default = "unit")]
    pub unit_id: u8,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn unit() -> u8 {
    255
}

fn hci0() -> String {
    "hci0".into()
}

pub struct RenogyBle {
    cfg: RenogyBleConfig,
    load_off: bool,
    #[cfg(target_os = "linux")]
    link: Option<crate::nrgkick_ble::bluez::Link>,
}

fn frame(unit: u8, f: u8, a: u16, b: u16) -> Vec<u8> {
    let mut v = vec![unit, f];
    v.extend_from_slice(&a.to_be_bytes());
    v.extend_from_slice(&b.to_be_bytes());
    let c = openhems_driver::modbus::crc16_modbus(&v);
    v.extend_from_slice(&c.to_le_bytes());
    v
}

/// The read request for `count` registers from `addr`.
pub fn request(unit: u8, addr: u16, count: u16) -> Vec<u8> {
    frame(unit, 3, addr, count)
}

/// The write request for one register.
pub fn write_request(unit: u8, addr: u16, value: u16) -> Vec<u8> {
    frame(unit, 6, addr, value)
}

/// The register words of a complete, valid read answer.
pub fn words(answer: &[u8]) -> Option<Vec<u16>> {
    if *answer.get(1)? != 3 {
        return None;
    }
    let n = usize::from(*answer.get(2)?);
    let frame = answer.get(..n + 5)?;
    let crc = openhems_driver::modbus::crc16_modbus(&frame[..n + 3]).to_le_bytes();
    if frame[n + 3..] != crc {
        return None;
    }
    Some(
        frame[3..n + 3]
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect(),
    )
}

/// Channel updates from the registers from `0x0100`.
pub fn updates(kind: RenogyKind, w: &[u16], now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |asset: &str, ch: Channel, v: Value| out.push(ChannelUpdate::new(asset, ch, v, now));
    let f = |i: usize| w.get(i).map(|v| f64::from(*v));
    if let Some(s) = f(0) {
        push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
    }
    if let (Some(v), Some(a)) = (f(1), f(2)) {
        push(
            "battery",
            Channel::Power,
            Value::Power(Power::watts((v * 0.1 * a * 0.01 * 10.0).round() / 10.0)),
        );
    }
    if let Some(p) = f(9) {
        push("pv", Channel::Power, Value::Power(Power::watts(-p)));
    }
    if let (Some(hi), Some(lo)) = (f(28), f(29)) {
        let raw = hi * 65536.0 + lo;
        let wh = if kind == RenogyKind::Dcc {
            raw
        } else {
            raw * 1000.0
        };
        push("pv", Channel::EnergyOut, Value::Energy(Energy::wh(wh)));
    }
    if let Some(p) = f(6) {
        let asset = if kind == RenogyKind::Dcc {
            "alternator"
        } else {
            "load"
        };
        push(asset, Channel::Power, Value::Power(Power::watts(p)));
    }
    if kind == RenogyKind::Controller
        && let Some(s) = w.get(32)
    {
        push("load", Channel::SwitchState, Value::Bool(s & 0x8000 != 0));
    }
    out
}

/// State of charge and battery power from a Smart Shunt notification stream (the first
/// plausible 110-byte window).
pub fn shunt(b: &[u8]) -> Option<(f64, f64)> {
    let num = |w: &[u8], o: usize, l: usize| w[o..o + l].iter().fold(0u32, |a, x| a << 8 | u32::from(*x));
    (0..=b.len().checked_sub(SHUNT_LEN)?).find_map(|o| {
        let w = &b[o..o + SHUNT_LEN];
        let raw = num(w, 21, 3);
        let ma = if raw & 0x80_0000 != 0 {
            f64::from(raw) - f64::from(0x100_0000u32)
        } else {
            f64::from(raw)
        };
        let volts = f64::from(num(w, 25, 3)) * 0.001;
        let soc = f64::from(num(w, 34, 2)) / 10.0;
        ((6.0..=80.0).contains(&volts) && (0.0..=100.0).contains(&soc))
            .then(|| (soc, (volts * ma / 1000.0 * 10.0).round() / 10.0))
    })
}

impl RenogyBle {
    pub fn new(cfg: RenogyBleConfig) -> Self {
        Self {
            cfg,
            load_off: false,
            #[cfg(target_os = "linux")]
            link: None,
        }
    }

    fn count(&self) -> u16 {
        if self.cfg.kind == RenogyKind::Dcc { 32 } else { 34 }
    }

    #[cfg(target_os = "linux")]
    async fn exchange(&mut self, data: Vec<u8>, done: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>> {
        if self.link.is_none() {
            self.link = Some(crate::nrgkick_ble::bluez::Link::open(&self.cfg.adapter, &self.cfg.mac).await?);
        }
        let link = self.link.as_ref().expect("opened");
        let r = if self.cfg.kind == RenogyKind::Shunt {
            link.exchange("", SHUNT_NOTIFY, Vec::new(), done).await
        } else {
            link.exchange(WRITE, NOTIFY, data, done).await
        };
        if r.is_err() {
            self.link = None;
        }
        r
    }

    #[cfg(not(target_os = "linux"))]
    async fn exchange(&mut self, _data: Vec<u8>, _done: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }

    async fn read(&mut self, now: jiff::Timestamp) -> Result<Vec<ChannelUpdate>> {
        if self.cfg.kind == RenogyKind::Shunt {
            let b = self.exchange(Vec::new(), |b| shunt(b).is_some()).await?;
            let (s, w) = shunt(&b).ok_or_else(|| Error::Protocol("bad shunt data".into()))?;
            return Ok(vec![
                ChannelUpdate::new("battery", Channel::Soc, Value::Soc(Soc::percent(s)), now),
                ChannelUpdate::new("battery", Channel::Power, Value::Power(Power::watts(w)), now),
            ]);
        }
        let b = self
            .exchange(request(self.cfg.unit_id, 0x0100, self.count()), |b| {
                words(b).is_some()
            })
            .await?;
        let w = words(&b).ok_or_else(|| Error::Protocol("bad answer".into()))?;
        Ok(updates(self.cfg.kind, &w, now))
    }

    async fn set_load(&mut self, on: bool) -> Result<()> {
        let req = write_request(self.cfg.unit_id, LOAD, u16::from(on));
        let echo = req.clone();
        let b = self
            .exchange(req, |b| b.len() >= 8 || b.get(1).is_some_and(|f| f & 0x80 != 0))
            .await?;
        if b.get(..8) != Some(&echo[..]) {
            return Err(Error::Device(
                "Renogy: the controller refused the load switch".into(),
            ));
        }
        Ok(())
    }
}

#[async_trait]
impl Driver for RenogyBle {
    fn describe(&self) -> DeviceDescription {
        let battery = AssetDescription {
            key: "battery".into(),
            kind: AssetKind::Battery,
            capabilities: vec![Capability::Reads(Channel::Soc), Capability::Reads(Channel::Power)],
        };
        let mut assets = vec![battery];
        if self.cfg.kind != RenogyKind::Shunt {
            assets.push(AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyOut),
                ],
            });
        }
        match self.cfg.kind {
            RenogyKind::Controller => assets.push(AssetDescription {
                key: "load".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::SwitchState),
                    Capability::Accepts(Control::Switch),
                ],
            }),
            RenogyKind::Dcc => assets.push(AssetDescription {
                key: "alternator".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }),
            RenogyKind::Shunt => {}
        }
        DeviceDescription {
            vendor: "Renogy".into(),
            model: match self.cfg.kind {
                RenogyKind::Controller => "Charge controller (BT-1/BT-2)",
                RenogyKind::Dcc => "DC-DC charger (BT-1/BT-2)",
                RenogyKind::Shunt => "Smart Shunt 300",
            }
            .into(),
            serial: None,
            firmware: None,
            assets,
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.read(cx.now()).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.read(cx.now()).await
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch || self.cfg.kind != RenogyKind::Controller {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let on = v.as_bool().unwrap_or(false);
        self.set_load(on).await?;
        self.load_off = !on;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        if self.load_off {
            self.set_load(true).await?;
            self.load_off = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(w: &[u16]) -> Vec<u8> {
        let mut a = vec![255, 3, (w.len() * 2) as u8];
        for v in w {
            a.extend_from_slice(&v.to_be_bytes());
        }
        let c = openhems_driver::modbus::crc16_modbus(&a).to_le_bytes();
        a.extend_from_slice(&c);
        a
    }

    #[test]
    fn controller_block() {
        assert_eq!(&request(255, 0x0100, 34)[..6], &[255, 3, 1, 0, 0, 34]);
        let mut w = vec![0u16; 34];
        w[0] = 76;
        w[1] = 132;
        w[2] = 850;
        w[6] = 40;
        w[9] = 118;
        w[29] = 321;
        w[32] = 0x8004;
        let w = words(&answer(&w)).unwrap();
        let u = updates(RenogyKind::Controller, &w, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Soc(Soc::percent(76.0)));
        assert_eq!(u[1].value, Value::Power(Power::watts(112.2)));
        assert_eq!(u[2].value, Value::Power(Power::watts(-118.0)));
        assert_eq!(u[3].value, Value::Energy(Energy::wh(321_000.0)));
        assert_eq!(u[4].value, Value::Power(Power::watts(40.0)));
        assert_eq!(u[5].value, Value::Bool(true));
        assert!(words(&answer(&[1, 2])[..5]).is_none());
    }

    #[test]
    fn shunt_frame() {
        let mut b = vec![0u8; 3];
        let mut w = vec![0u8; SHUNT_LEN];
        w[21..24].copy_from_slice(&[0xFF, 0xD8, 0xF0]);
        w[25..28].copy_from_slice(&[0x00, 0x33, 0x90]);
        w[34..36].copy_from_slice(&[0x02, 0x9E]);
        b.extend_from_slice(&w);
        assert_eq!(shunt(&b), Some((67.0, -132.0)));
        assert_eq!(shunt(&b[..50]), None);
    }
}
