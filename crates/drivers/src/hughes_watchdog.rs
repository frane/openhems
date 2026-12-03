//! Hughes Power Watchdog surge protectors over Bluetooth LE through BlueZ on Linux.
//!
//! First generation (Bluetooth names `PMD…`, `PWS…`, `PMS…`): the unit notifies on `ffe2`
//! 40-byte packets in two 20-byte chunks, starting `01 03 20`; signed big-endian 32-bit
//! values / 10000 at 3 (voltage), 7 (current), 11 (power, W) and 15 (energy, kWh); bytes
//! 37..40 name the line (`00 00 00` L1, `01 01 01` L2).
//!
//! Second generation (`WD_V5`, `WD_E5`, `WD_V6`, `WD_E6`, `WD_E7`, `WD_V7`): characteristic
//! `ff01` of service `00ff` in both directions. After `!%!%,protocol,open,` the unit sends
//! frames `$yw@`, version, sequence, type, payload length (u16 BE), payload, `q!`. Type 1
//! carries unsigned big-endian 32-bit values / 10000 at 9 (voltage), 13 (current), 17
//! (power) and 21 (energy); with payload length 0x44 a second block holds L2 at 43..59,
//! otherwise byte 42 is the relay state (0 = on). Command 0x0B with 1 (on) or 2 (off)
//! switches the relay.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};

pub const V1_NOTIFY: &str = "0000ffe2-0000-1000-8000-00805f9b34fb";
pub const V2_CHAR: &str = "0000ff01-0000-1000-8000-00805f9b34fb";
pub const V2_OPEN: &[u8] = b"!%!%,protocol,open,";
const V1_HEADER: [u8; 3] = [0x01, 0x03, 0x20];
const V2_HEADER: &[u8] = b"$yw@";
const V2_END: &[u8] = b"q!";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HughesWatchdogConfig {
    pub mac: String,
    #[serde(default = "hci0")]
    pub adapter: String,
    /// `v1` (names PMD/PWS/PMS) or `v2` (names WD_…).
    #[serde(default = "v2")]
    pub generation: String,
}

fn hci0() -> String {
    "hci0".into()
}

fn v2() -> String {
    "v2".into()
}

/// One reading: total power (W), total energy (kWh) and, when reported, the relay state.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub power: f64,
    pub energy: f64,
    pub relay_on: Option<bool>,
}

fn be_i32(b: &[u8], o: usize) -> f64 {
    f64::from(i32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])) / 10000.0
}

fn be_u32(b: &[u8], o: usize) -> f64 {
    f64::from(u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])) / 10000.0
}

/// First generation: (L1 packets seen, L1 (power, energy), L2 (power, energy)).
fn v1_lines(buf: &[u8]) -> (usize, Option<(f64, f64)>, Option<(f64, f64)>) {
    let (mut n1, mut l1, mut l2) = (0, None, None);
    let mut i = 0;
    while i + 40 <= buf.len() {
        if buf[i..i + 3] != V1_HEADER {
            i += 1;
            continue;
        }
        let p = &buf[i..i + 40];
        let v = (be_i32(p, 11), be_i32(p, 15));
        match &p[37..40] {
            [0, 0, 0] => {
                n1 += 1;
                l1 = Some(v);
            }
            [1, 1, 1] => l2 = Some(v),
            _ => {}
        }
        i += 40;
    }
    (n1, l1, l2)
}

/// First generation: complete once both lines arrived, or L1 twice without L2.
pub fn v1_reading(buf: &[u8]) -> Option<Reading> {
    let (n1, l1, l2) = v1_lines(buf);
    let (p1, e1) = l1?;
    if l2.is_none() && n1 < 2 {
        return None;
    }
    let (p2, e2) = l2.unwrap_or((0.0, 0.0));
    Some(Reading {
        power: p1 + p2,
        energy: e1 + e2,
        relay_on: None,
    })
}

/// Second generation: the last complete data frame.
pub fn v2_reading(buf: &[u8]) -> Option<Reading> {
    let mut out = None;
    let mut i = 0;
    while i + 11 <= buf.len() {
        if &buf[i..i + 4] != V2_HEADER {
            i += 1;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([buf[i + 7], buf[i + 8]]));
        let Some(f) = buf.get(i..i + 9 + len + 2) else {
            break;
        };
        if &f[9 + len..] == V2_END && f[6] == 0x01 && f.len() >= 25 {
            let mut r = Reading {
                power: be_u32(f, 17),
                energy: be_u32(f, 21),
                relay_on: None,
            };
            if len == 0x44 && f.len() >= 59 {
                r.power += be_u32(f, 51);
                r.energy += be_u32(f, 55);
            } else if f.len() > 42 {
                r.relay_on = Some(f[42] == 0);
            }
            out = Some(r);
        }
        i += 9 + len + 2;
    }
    out
}

/// A second-generation command frame.
pub fn v2_command(seq: u8, cmd: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = V2_HEADER.to_vec();
    f.extend([0x01, seq, cmd]);
    f.extend((payload.len() as u16).to_be_bytes());
    f.extend(payload);
    f.extend(V2_END);
    f
}

pub struct HughesWatchdog {
    cfg: HughesWatchdogConfig,
    seq: u8,
    #[cfg(target_os = "linux")]
    link: Option<crate::nrgkick_ble::bluez::Link>,
}

impl HughesWatchdog {
    pub fn new(cfg: HughesWatchdogConfig) -> Self {
        Self {
            cfg,
            seq: 0,
            #[cfg(target_os = "linux")]
            link: None,
        }
    }

    fn v2(&self) -> bool {
        !self.cfg.generation.trim().eq_ignore_ascii_case("v1")
    }

    fn next_seq(&mut self) -> u8 {
        self.seq = if self.seq >= 100 { 1 } else { self.seq + 1 };
        self.seq
    }

    /// Opens the link; a second-generation unit gets the opening command once per link.
    #[cfg(target_os = "linux")]
    async fn link(&mut self) -> Result<(&crate::nrgkick_ble::bluez::Link, bool)> {
        let fresh = self.link.is_none();
        if fresh {
            self.link = Some(crate::nrgkick_ble::bluez::Link::open(&self.cfg.adapter, &self.cfg.mac).await?);
        }
        Ok((self.link.as_ref().expect("opened"), fresh))
    }

    #[cfg(target_os = "linux")]
    async fn read(&mut self) -> Result<Reading> {
        let v2 = self.v2();
        let (link, fresh) = self.link().await?;
        let r = if v2 {
            let open = if fresh { V2_OPEN.to_vec() } else { Vec::new() };
            link.exchange(V2_CHAR, V2_CHAR, open, |b| v2_reading(b).is_some())
                .await
                .map(|b| v2_reading(&b))
        } else {
            link.exchange(V1_NOTIFY, V1_NOTIFY, Vec::new(), |b| v1_reading(b).is_some())
                .await
                .map(|b| v1_reading(&b))
        };
        match r {
            Ok(Some(x)) => Ok(x),
            Ok(None) => Err(Error::Protocol("Power Watchdog: no reading".into())),
            Err(e) => {
                self.link = None;
                Err(e)
            }
        }
    }

    #[cfg(target_os = "linux")]
    async fn send(&mut self, frame: Vec<u8>) -> Result<()> {
        let (link, fresh) = self.link().await?;
        if fresh {
            link.write(V2_CHAR, V2_OPEN.to_vec()).await?;
        }
        let r = link.write(V2_CHAR, frame).await;
        if r.is_err() {
            self.link = None;
        }
        r
    }

    #[cfg(not(target_os = "linux"))]
    async fn read(&mut self) -> Result<Reading> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }

    #[cfg(not(target_os = "linux"))]
    async fn send(&mut self, _frame: Vec<u8>) -> Result<()> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }
}

#[async_trait]
impl Driver for HughesWatchdog {
    fn describe(&self) -> DeviceDescription {
        let mut capabilities = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::EnergyIn),
        ];
        if self.v2() {
            capabilities.push(Capability::Reads(Channel::SwitchState));
            capabilities.push(Capability::Accepts(Control::Switch));
        }
        DeviceDescription {
            vendor: "Hughes".into(),
            model: "Power Watchdog".into(),
            serial: Some(self.cfg.mac.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "load".into(),
                kind: AssetKind::Load,
                capabilities,
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.read().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = self.read().await?;
        let now = cx.now();
        let mut out = vec![
            ChannelUpdate::new("load", Channel::Power, Value::Power(Power::watts(r.power)), now),
            ChannelUpdate::new(
                "load",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(r.energy * 1000.0)),
                now,
            ),
        ];
        if let Some(on) = r.relay_on {
            out.push(ChannelUpdate::new(
                "load",
                Channel::SwitchState,
                Value::Bool(on),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch || !self.v2() {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let on = v.as_bool().unwrap_or(false);
        let seq = self.next_seq();
        self.send(v2_command(seq, 0x0B, &[if on { 1 } else { 2 }]))
            .await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            self.link = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v1_packet(line: u8, power: i32, energy: i32) -> Vec<u8> {
        let mut p = vec![0u8; 40];
        p[..3].copy_from_slice(&V1_HEADER);
        p[11..15].copy_from_slice(&power.to_be_bytes());
        p[15..19].copy_from_slice(&energy.to_be_bytes());
        p[37..40].copy_from_slice(&[line; 3]);
        p
    }

    #[test]
    fn first_generation() {
        let mut b = vec![9, 9];
        b.extend(v1_packet(0, 12_345_000, 50_000));
        assert_eq!(v1_reading(&b), None);
        b.extend(v1_packet(1, 2_000_000, 10_000));
        let r = v1_reading(&b).unwrap();
        assert!((r.power - 1434.5).abs() < 1e-9);
        assert!((r.energy - 6.0).abs() < 1e-9);
    }

    #[test]
    fn second_generation() {
        let mut payload = vec![0u8; 34];
        payload[8..12].copy_from_slice(&15_000_000u32.to_be_bytes());
        payload[12..16].copy_from_slice(&123_400u32.to_be_bytes());
        let f = v2_command(3, 0x01, &payload);
        let r = v2_reading(&f).unwrap();
        assert_eq!(r.power, 1500.0);
        assert!((r.energy - 12.34).abs() < 1e-9);
        assert_eq!(r.relay_on, Some(true));
        let mut dual = vec![0u8; 68];
        dual[8..12].copy_from_slice(&10_000_000u32.to_be_bytes());
        dual[42..46].copy_from_slice(&5_000_000u32.to_be_bytes());
        let r = v2_reading(&v2_command(4, 0x01, &dual)).unwrap();
        assert_eq!(r.power, 1500.0);
        assert_eq!(r.relay_on, None);
        assert_eq!(
            v2_command(1, 0x0B, &[2]),
            b"$yw@\x01\x01\x0b\x00\x01\x02q!".to_vec()
        );
    }
}
