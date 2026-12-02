//! Victron Energy devices through their Bluetooth "Instant readout" advertisements, received
//! passively through BlueZ on Linux (no connection, no pairing).
//!
//! The manufacturer data of company 0x02E1 starts with 0x10; then follow the model ID
//! (2 bytes), the record type (1 byte), a 16-bit counter and the encrypted record. The
//! record is AES-128-CTR with the device's advertisement key (VictronConnect: product info,
//! "Instant readout details"); the counter value is the initial counter, little endian, and
//! the first encrypted byte must equal the first key byte. Records are bit fields packed from
//! the least significant bit:
//!
//! * 0x01 solar charger: state 8, error 8, battery voltage i16 (10 mV), battery current i16
//!   (0.1 A), yield today u16 (10 Wh), PV power u16 (W)
//! * 0x02 battery monitor: remaining minutes 16, voltage i16 (10 mV), alarm 16, aux 16,
//!   aux mode 2, current i22 (mA), consumed 20 (0.1 Ah), state of charge 10 (0.1 %)
//! * 0x0A Lynx Smart BMS: errors 8, remaining minutes 16, voltage i16 (10 mV), current i16
//!   (0.1 A), I/O 16, alarms 18, state of charge 10 (0.1 %)
//! * 0x0B Multi RS: state 8, error 8, battery current i16 (0.1 A), battery voltage 14 bits
//!   (10 mV) and AC-in state 2 bits, AC in power i16 (W), AC out power i16 (W), PV power u16
//! * 0x0C VE.Bus: state 8, error 8, battery current i16 (0.1 A), battery voltage 14 (10 mV),
//!   AC-in state 2, AC in power i19 (W), AC out power i19 (W), alarm 2, battery temperature 7,
//!   state of charge 7 (%)
//!
//! Battery current is positive while charging; AC in power is positive while drawing.

use aes::Aes128;
use async_trait::async_trait;
use ctr::cipher::{KeyIvInit, StreamCipher};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};

pub const COMPANY: u16 = 0x02E1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VictronBleKind {
    #[default]
    BatteryMonitor,
    SolarCharger,
    LynxBms,
    MultiRs,
    VeBus,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VictronBleConfig {
    /// Bluetooth address of the device.
    pub mac: String,
    /// Advertisement key, 32 hex digits.
    pub encryption_key: String,
    #[serde(default)]
    pub kind: VictronBleKind,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn hci0() -> String {
    "hci0".into()
}

pub struct VictronBle {
    cfg: VictronBleConfig,
    #[cfg(target_os = "linux")]
    scanner: Option<crate::nrgkick_ble::bluez::Scanner>,
}

fn parse_key(hex: &str) -> Result<[u8; 16]> {
    let h: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    if h.len() != 32 {
        return Err(Error::Config("Victron: the key has 32 hex digits".into()));
    }
    let mut k = [0u8; 16];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&h[i * 2..i * 2 + 2], 16)
            .map_err(|_| Error::Config("Victron: the key has 32 hex digits".into()))?;
    }
    Ok(k)
}

/// The record type and the decrypted record of an advertisement.
pub fn decrypt(data: &[u8], key: &[u8; 16]) -> Result<(u8, Vec<u8>)> {
    if data.len() < 9 || data[0] != 0x10 {
        return Err(Error::Protocol("not an instant readout".into()));
    }
    if data[7] != key[0] {
        return Err(Error::Config("Victron: the key does not match the device".into()));
    }
    let iv = u128::from(u16::from_le_bytes([data[5], data[6]])).to_le_bytes();
    let mut rec = data[8..].to_vec();
    let mut c = ctr::Ctr128LE::<Aes128>::new(key.into(), &iv.into());
    c.apply_keystream(&mut rec);
    Ok((data[4], rec))
}

struct Bits<'a> {
    d: &'a [u8],
    i: usize,
}

impl Bits<'_> {
    fn u(&mut self, n: usize) -> u32 {
        let mut v = 0u32;
        for p in 0..n {
            let bit = self.d.get(self.i >> 3).map_or(0, |b| (b >> (self.i & 7)) & 1);
            v |= u32::from(bit) << p;
            self.i += 1;
        }
        v
    }

    fn i(&mut self, n: usize) -> i32 {
        let v = self.u(n);
        if v & (1 << (n - 1)) != 0 {
            v as i32 - (1 << n)
        } else {
            v as i32
        }
    }
}

/// Channel updates from a decrypted record.
pub fn updates(kind: u8, r: &[u8], now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |a: &str, c: Channel, v: Value| out.push(ChannelUpdate::new(a, c, v, now));
    let w = |x: f64| Value::Power(Power::watts((x * 10.0).round() / 10.0));
    let mut b = Bits { d: r, i: 0 };
    match kind {
        0x01 => {
            b.u(16);
            b.i(16);
            b.i(16);
            b.u(16);
            let pv = b.u(16);
            if pv != 0xFFFF {
                push("pv", Channel::Power, w(f64::from(pv)));
            }
        }
        0x02 => {
            b.u(16);
            let v = b.i(16);
            b.u(16);
            b.u(16);
            b.u(2);
            let a = b.i(22);
            b.u(20);
            let soc = b.u(10);
            if v != 0x7FFF && a != 0x1F_FFFF && a != -1 {
                push(
                    "battery",
                    Channel::Power,
                    w(f64::from(v) / 100.0 * f64::from(a) / 1000.0),
                );
            }
            if soc != 0x3FF {
                push(
                    "battery",
                    Channel::Soc,
                    Value::Soc(Soc::percent(f64::from(soc) / 10.0)),
                );
            }
        }
        0x0A => {
            b.u(8);
            b.u(16);
            let v = b.i(16);
            let a = b.i(16);
            b.u(16);
            b.u(18);
            let soc = b.u(10);
            if v != 0x7FFF && a != 0x7FFF {
                push(
                    "battery",
                    Channel::Power,
                    w(f64::from(v) / 100.0 * f64::from(a) / 10.0),
                );
            }
            if soc < 1001 {
                push(
                    "battery",
                    Channel::Soc,
                    Value::Soc(Soc::percent(f64::from(soc) / 10.0)),
                );
            }
        }
        0x0B => {
            b.u(16);
            let a = b.i(16);
            let v = b.u(14);
            b.u(2);
            let ac_in = b.i(16);
            let ac_out = b.i(16);
            let pv = b.u(16);
            if a != 0x7FFF && v != 0x3FFF {
                push(
                    "battery",
                    Channel::Power,
                    w(f64::from(v) / 100.0 * f64::from(a) / 10.0),
                );
            }
            if ac_in != 0x7FFF {
                push("grid", Channel::Power, w(f64::from(ac_in)));
            }
            if ac_out != 0x7FFF {
                push("load", Channel::Power, w(f64::from(ac_out)));
            }
            if pv != 0xFFFF {
                push("pv", Channel::Power, w(f64::from(pv)));
            }
        }
        0x0C => {
            b.u(16);
            let a = b.i(16);
            let v = b.u(14);
            b.u(2);
            let ac_in = b.i(19);
            let ac_out = b.i(19);
            b.u(2);
            b.u(7);
            let soc = b.u(7);
            if a != 0x7FFF && v != 0x3FFF {
                push(
                    "battery",
                    Channel::Power,
                    w(f64::from(v) / 100.0 * f64::from(a) / 10.0),
                );
            }
            if ac_in != 0x3FFFF {
                push("grid", Channel::Power, w(f64::from(ac_in)));
            }
            if ac_out != 0x3FFFF {
                push("load", Channel::Power, w(f64::from(ac_out)));
            }
            if soc != 0x7F {
                push("battery", Channel::Soc, Value::Soc(Soc::percent(f64::from(soc))));
            }
        }
        _ => {}
    }
    out
}

impl VictronBle {
    pub fn new(cfg: VictronBleConfig) -> Self {
        Self {
            cfg,
            #[cfg(target_os = "linux")]
            scanner: None,
        }
    }

    #[cfg(target_os = "linux")]
    async fn advertisement(&mut self) -> Result<Vec<u8>> {
        if self.scanner.is_none() {
            self.scanner = Some(crate::nrgkick_ble::bluez::Scanner::open(&self.cfg.adapter).await?);
        }
        let s = self.scanner.as_ref().expect("opened");
        for _ in 0..20 {
            match s.manufacturer_data(&self.cfg.mac, COMPANY).await {
                Ok(Some(d)) if d.first() == Some(&0x10) => return Ok(d),
                Ok(_) => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
                Err(e) => {
                    self.scanner = None;
                    return Err(e);
                }
            }
        }
        Err(Error::Connect(
            "Victron: no instant readout received; is it switched on in VictronConnect?".into(),
        ))
    }

    #[cfg(not(target_os = "linux"))]
    async fn advertisement(&mut self) -> Result<Vec<u8>> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }

    async fn read(&mut self, now: jiff::Timestamp) -> Result<Vec<ChannelUpdate>> {
        let key = parse_key(&self.cfg.encryption_key)?;
        let d = self.advertisement().await?;
        let (kind, rec) = decrypt(&d, &key)?;
        Ok(updates(kind, &rec, now))
    }
}

#[async_trait]
impl Driver for VictronBle {
    fn describe(&self) -> DeviceDescription {
        let power = || vec![Capability::Reads(Channel::Power)];
        let asset = |key: &str, kind: AssetKind, capabilities: Vec<Capability>| AssetDescription {
            key: key.into(),
            kind,
            capabilities,
        };
        let battery_soc = || {
            asset(
                "battery",
                AssetKind::Battery,
                vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            )
        };
        let (model, assets) = match self.cfg.kind {
            VictronBleKind::BatteryMonitor => ("Battery monitor (instant readout)", vec![battery_soc()]),
            VictronBleKind::LynxBms => ("Lynx Smart BMS (instant readout)", vec![battery_soc()]),
            VictronBleKind::SolarCharger => (
                "Solar charger (instant readout)",
                vec![asset("pv", AssetKind::Pv, power())],
            ),
            VictronBleKind::MultiRs => (
                "Multi RS (instant readout)",
                vec![
                    asset("battery", AssetKind::Battery, power()),
                    asset("grid", AssetKind::Grid, power()),
                    asset("load", AssetKind::Load, power()),
                    asset("pv", AssetKind::Pv, power()),
                ],
            ),
            VictronBleKind::VeBus => (
                "VE.Bus inverter/charger (instant readout)",
                vec![
                    battery_soc(),
                    asset("grid", AssetKind::Grid, power()),
                    asset("load", AssetKind::Load, power()),
                ],
            ),
        };
        DeviceDescription {
            vendor: "Victron Energy".into(),
            model: model.into(),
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

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Put(Vec<u8>, usize);

    impl Put {
        fn put(&mut self, v: i64, n: usize) {
            for p in 0..n {
                if self.1 >> 3 >= self.0.len() {
                    self.0.push(0);
                }
                let bit = ((v >> p) & 1) as u8;
                let i = self.1 >> 3;
                self.0[i] |= bit << (self.1 & 7);
                self.1 += 1;
            }
        }
    }

    #[test]
    fn battery_monitor_round_trip() {
        let key = parse_key("0df4d0395b7d1a876c0c33ecb9e70dcd").unwrap();
        let mut r = Put(Vec::new(), 0);
        r.put(0xFFFF, 16);
        r.put(1325, 16);
        r.put(0, 16);
        r.put(0, 16);
        r.put(3, 2);
        r.put(-8_000, 22);
        r.put(120, 20);
        r.put(874, 10);
        // Encrypt with the same keystream (CTR is symmetric).
        let iv = u128::from(0x1234u16).to_le_bytes();
        let mut enc = r.0.clone();
        ctr::Ctr128LE::<Aes128>::new((&key).into(), &iv.into()).apply_keystream(&mut enc);
        let mut adv = vec![0x10, 0x02, 0x89, 0xA3, 0x02, 0x34, 0x12, key[0]];
        adv.extend_from_slice(&enc);
        let (kind, rec) = decrypt(&adv, &key).unwrap();
        assert_eq!(kind, 2);
        let u = updates(kind, &rec, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-106.0)));
        assert_eq!(u[1].value, Value::Soc(Soc::percent(87.4)));
        let mut bad = adv.clone();
        bad[7] ^= 1;
        assert!(decrypt(&bad, &key).is_err());
    }

    #[test]
    fn ve_bus_record() {
        let mut r = Put(Vec::new(), 0);
        r.put(9, 8);
        r.put(0, 8);
        r.put(-155, 16);
        r.put(5240, 14);
        r.put(0, 2);
        r.put(1200, 19);
        r.put(950, 19);
        r.put(0, 2);
        r.put(60, 7);
        r.put(71, 7);
        let u = updates(0x0C, &r.0, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-812.2)));
        assert_eq!(u[1].value, Value::Power(Power::watts(1200.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(950.0)));
        assert_eq!(u[3].value, Value::Soc(Soc::percent(71.0)));
    }
}
