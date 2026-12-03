//! UGREEN PowerRoam power stations over Bluetooth LE through BlueZ on Linux.
//!
//! The unit sends frames as notifications on `abf2` without a request (about every
//! 0.6 s, several frames per notification, padded with zeros): `5A A5`, prefix `C0 A1`,
//! opcode, data length (u16 LE), data, CRC-16/Modbus (u16 LE) over prefix to data.
//! Opcode `0x09` (battery): byte 23 the state of charge (%), u16 LE at 21 the minutes left
//! on battery (`0xFFFF`: no estimate). Opcode `0x0F` (totals): u16 LE input power (W, only
//! while charging, 0 in pass-through) and u16 LE output power (W).
//!
//! The battery power: the input while it is above 5 W; otherwise, with the capacity
//! known, the draw the unit's own estimate implies (capacity × charge ÷ hours left).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};

pub const NOTIFY: &str = "0000abf2-0000-1000-8000-00805f9b34fb";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UgreenBleConfig {
    pub mac: String,
    /// Battery capacity (Wh); 1024 for the GS1200.
    #[serde(default)]
    pub capacity_wh: Option<f64>,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn hci0() -> String {
    "hci0".into()
}

pub fn crc16_modbus(data: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &b in data {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// Complete frames with a good CRC from the unit: (opcode, data).
pub fn frames(buf: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 7 <= buf.len() {
        if buf[i..i + 2] != [0x5A, 0xA5] {
            i += 1;
            continue;
        }
        let n = usize::from(u16::from_le_bytes([buf[i + 5], buf[i + 6]]));
        let total = n + 9;
        if n > 255 || i + total > buf.len() {
            i += 1;
            continue;
        }
        let raw = &buf[i..i + total];
        let crc = u16::from_le_bytes([raw[total - 2], raw[total - 1]]);
        if crc16_modbus(&raw[2..total - 2]) == crc && raw[2..4] == [0xC0, 0xA1] {
            out.push((raw[4], raw[7..total - 2].to_vec()));
            i += total;
        } else {
            i += 1;
        }
    }
    out
}

#[derive(Debug, Default, PartialEq)]
pub struct Status {
    pub soc: Option<f64>,
    pub minutes_left: Option<u16>,
    pub input: Option<f64>,
    pub output: Option<f64>,
}

pub fn status(buf: &[u8]) -> Status {
    let mut s = Status::default();
    let u16_at = |d: &[u8], o: usize| d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    for (op, d) in frames(buf) {
        match op {
            0x09 => {
                if let Some(&p) = d.get(23) {
                    s.soc = Some(f64::from(p));
                }
                s.minutes_left = u16_at(&d, 21).filter(|m| *m != 0xFFFF);
            }
            0x0F => {
                s.input = u16_at(&d, 0).map(f64::from);
                s.output = u16_at(&d, 2).map(f64::from);
            }
            _ => {}
        }
    }
    s
}

/// Battery power (W, positive while charging).
pub fn battery_power(s: &Status, capacity_wh: Option<f64>) -> Option<f64> {
    let (input, output) = (s.input?, s.output?);
    if input > 5.0 {
        return Some(input);
    }
    let cap = capacity_wh?;
    let soc = s.soc?;
    if output <= 5.0 {
        return Some(0.0);
    }
    let draw = match s.minutes_left {
        Some(m) if m > 0 => cap * soc / 100.0 / (f64::from(m) / 60.0),
        _ => 0.0,
    };
    Some(-draw.round())
}

pub struct UgreenBle {
    cfg: UgreenBleConfig,
    #[cfg(target_os = "linux")]
    link: Option<crate::nrgkick_ble::bluez::Link>,
}

impl UgreenBle {
    pub fn new(cfg: UgreenBleConfig) -> Self {
        Self {
            cfg,
            #[cfg(target_os = "linux")]
            link: None,
        }
    }

    #[cfg(target_os = "linux")]
    async fn listen(&mut self) -> Result<Vec<u8>> {
        if self.link.is_none() {
            self.link = Some(crate::nrgkick_ble::bluez::Link::open(&self.cfg.adapter, &self.cfg.mac).await?);
        }
        let link = self.link.as_ref().expect("opened");
        let r = link
            .exchange("", NOTIFY, Vec::new(), |b| {
                let ops: Vec<u8> = frames(b).into_iter().map(|f| f.0).collect();
                ops.contains(&0x09) && ops.contains(&0x0F)
            })
            .await;
        if r.is_err() {
            self.link = None;
        }
        r
    }

    #[cfg(not(target_os = "linux"))]
    async fn listen(&mut self) -> Result<Vec<u8>> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }
}

#[async_trait]
impl Driver for UgreenBle {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "UGREEN".into(),
            model: "PowerRoam power station".into(),
            serial: Some(self.cfg.mac.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.listen().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = status(&self.listen().await?);
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(w) = battery_power(&s, self.cfg.capacity_wh) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(p) = s.soc {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(p)),
                now,
            ));
        }
        Ok(out)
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

    fn frame(op: u8, data: &[u8]) -> Vec<u8> {
        let mut body = vec![0xC0, 0xA1, op];
        body.extend_from_slice(&(data.len() as u16).to_le_bytes());
        body.extend_from_slice(data);
        let mut f = vec![0x5A, 0xA5];
        f.extend_from_slice(&body);
        f.extend_from_slice(&crc16_modbus(&body).to_le_bytes());
        f
    }

    #[test]
    fn stream() {
        let mut bat = vec![0u8; 26];
        bat[21..23].copy_from_slice(&408u16.to_le_bytes());
        bat[23] = 100;
        let mut buf = frame(0x09, &bat);
        buf.extend_from_slice(&frame(0x0F, &[0, 0, 138, 0]));
        buf.extend_from_slice(&[0, 0, 0]);
        let s = status(&buf);
        assert_eq!(
            (s.soc, s.minutes_left, s.input, s.output),
            (Some(100.0), Some(408), Some(0.0), Some(138.0))
        );
        assert_eq!(battery_power(&s, Some(1024.0)), Some(-151.0));
        assert_eq!(battery_power(&s, None), None);
        let charging = Status {
            input: Some(300.0),
            output: Some(0.0),
            ..Status::default()
        };
        assert_eq!(battery_power(&charging, None), Some(300.0));
    }
}
