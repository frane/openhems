//! Daikin Madoka thermostats (BRC1H) over Bluetooth LE through BlueZ on Linux. The
//! thermostat has to be paired (bonded) with the host once.
//!
//! GATT: write `2141e112-…`, notify `2141e111-…` (service `2141e110-213a-11e6-b67b-
//! 9e71128cae77`). A message is `length (1), 00, command (u16 BE), parameters` with
//! parameters as `id, size, value` (size `ff`: none); it travels in chunks of up to 20
//! bytes, each led by its index. Commands: 32 power state (parameter `20`: 1 on), 272
//! temperatures (`40` indoor °C, `41` outdoor: `ff` none, else bit 7 the sign and the rest
//! the magnitude), 64 set points (`20` cooling, `21` heating, u16 BE in 1/128 °C); writes
//! are the command plus 16384 (power 16416, set points 16448).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const NOTIFY: &str = "2141e111-213a-11e6-b67b-9e71128cae77";
pub const WRITE: &str = "2141e112-213a-11e6-b67b-9e71128cae77";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MadokaBleConfig {
    pub mac: String,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn hci0() -> String {
    "hci0".into()
}

/// The message for a command with parameters.
pub fn message(cmd: u16, params: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut m = vec![0, 0];
    m.extend_from_slice(&cmd.to_be_bytes());
    for (id, v) in params {
        m.push(*id);
        m.push(v.len() as u8);
        m.extend_from_slice(v);
    }
    if params.is_empty() {
        m.extend_from_slice(&[0, 0]);
    }
    m[0] = m.len() as u8;
    m
}

/// The chunks of a message (index byte, then up to 19 bytes).
pub fn chunks(m: &[u8]) -> Vec<Vec<u8>> {
    m.chunks(19)
        .enumerate()
        .map(|(i, c)| [vec![i as u8], c.to_vec()].concat())
        .collect()
}

/// The message once all chunks arrived (`None` before).
pub fn reassemble(buf: &[u8]) -> Option<Vec<u8>> {
    // The notification stream is the concatenation of chunks; each chunk is at most 20
    // bytes and the message length is in the first byte after the first index.
    let total = usize::from(*buf.get(1)?);
    let n = total.div_ceil(19);
    let mut out = Vec::new();
    let mut i = 0;
    for k in 0..n {
        let take = (total - k * 19).min(19);
        let c = buf.get(i..i + 1 + take)?;
        if usize::from(c[0]) != k {
            return None;
        }
        out.extend_from_slice(&c[1..]);
        i += 1 + take;
    }
    Some(out)
}

/// (command, parameters) of a message.
pub fn parse(m: &[u8]) -> Option<(u16, BTreeMap<u8, Vec<u8>>)> {
    if m.len() < 4 || usize::from(m[0]) != m.len() {
        return None;
    }
    let cmd = u16::from_be_bytes([m[2], m[3]]);
    let mut p = BTreeMap::new();
    let mut i = 4;
    while i + 1 < m.len() {
        let id = m[i];
        let size = if m[i + 1] == 0xFF {
            0
        } else {
            usize::from(m[i + 1])
        };
        let v = m.get(i + 2..i + 2 + size)?.to_vec();
        p.insert(id, v);
        i += 2 + size;
    }
    Some((cmd, p))
}

pub fn outdoor(raw: u8) -> Option<f64> {
    match raw {
        0xFF => None,
        r if r & 0x80 != 0 => Some(-f64::from(r & 0x7F)),
        r => Some(f64::from(r)),
    }
}

pub struct MadokaBle {
    cfg: MadokaBleConfig,
    #[cfg(target_os = "linux")]
    link: Option<crate::nrgkick_ble::bluez::Link>,
}

impl MadokaBle {
    pub fn new(cfg: MadokaBleConfig) -> Self {
        Self {
            cfg,
            #[cfg(target_os = "linux")]
            link: None,
        }
    }

    #[cfg(target_os = "linux")]
    async fn ask(&mut self, cmd: u16, params: &[(u8, Vec<u8>)]) -> Result<BTreeMap<u8, Vec<u8>>> {
        if self.link.is_none() {
            self.link = Some(crate::nrgkick_ble::bluez::Link::open(&self.cfg.adapter, &self.cfg.mac).await?);
        }
        let link = self.link.as_ref().expect("opened");
        let parts = chunks(&message(cmd, params));
        let (last, first) = parts.split_last().expect("one chunk");
        let r = async {
            for c in first {
                link.write_request(WRITE, c.clone()).await?;
            }
            let b = link
                .exchange_as(WRITE, NOTIFY, last.clone(), true, |b| reassemble(b).is_some())
                .await?;
            reassemble(&b)
                .and_then(|m| parse(&m))
                .filter(|(c, _)| *c == cmd)
                .map(|(_, p)| p)
                .ok_or_else(|| Error::Protocol("Madoka: unexpected answer".into()))
        }
        .await;
        if r.is_err() {
            self.link = None;
        }
        r
    }

    #[cfg(not(target_os = "linux"))]
    async fn ask(&mut self, _cmd: u16, _params: &[(u8, Vec<u8>)]) -> Result<BTreeMap<u8, Vec<u8>>> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }
}

#[async_trait]
impl Driver for MadokaBle {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Daikin".into(),
            model: "Madoka thermostat".into(),
            serial: Some(self.cfg.mac.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.ask(32, &[(0x20, vec![0])]).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        let p = self.ask(32, &[(0x20, vec![0])]).await?;
        if let Some(v) = p.get(&0x20).and_then(|v| v.first()) {
            out.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Active,
                Value::Bool(*v == 1),
                now,
            ));
        }
        let t = self.ask(272, &[(0x40, vec![0, 0]), (0x41, vec![0, 0])]).await?;
        let c = |x: f64| Value::Temperature(Temperature::celsius(x));
        if let Some(v) = t.get(&0x40).and_then(|v| v.first()) {
            out.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Temperature(TempRole::Room),
                c(f64::from(*v)),
                now,
            ));
        }
        if let Some(x) = t.get(&0x41).and_then(|v| v.first()).and_then(|v| outdoor(*v)) {
            out.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Temperature(TempRole::Outdoor),
                c(x),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let on = v.as_bool().unwrap_or(false);
        self.ask(16416, &[(0x20, vec![u8::from(on)])]).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        let m = message(272, &[(0x40, vec![0, 0]), (0x41, vec![0, 0])]);
        assert_eq!(m, vec![12, 0, 0x01, 0x10, 0x40, 2, 0, 0, 0x41, 2, 0, 0]);
        let answer = vec![10, 0, 0x01, 0x10, 0x40, 1, 22, 0x41, 1, 0x85];
        let stream: Vec<u8> = chunks(&answer).concat();
        let back = reassemble(&stream).unwrap();
        let (cmd, p) = parse(&back).unwrap();
        assert_eq!(cmd, 272);
        assert_eq!(p[&0x40], vec![22]);
        assert_eq!(outdoor(p[&0x41][0]), Some(-5.0));
        let long: Vec<u8> = (0..30).collect::<Vec<u8>>();
        let mut l = long.clone();
        l[0] = 30;
        assert_eq!(reassemble(&chunks(&l).concat()), Some(l));
    }
}
