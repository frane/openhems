//! Heatmiser PRT thermostats (protocol V3) on an RS-485 bus behind a TCP serial gateway
//! (UH1 with an IP adapter, 4800 baud 8N1).
//!
//! A request is `[address, 10 + n, 0x81, function, start lo, start hi, length lo, length hi,
//! payload…, CRC lo, CRC hi]` with the CRC-16/CCITT (init FFFF) over all bytes before. A
//! read (function 0) asks for the whole DCB (start 0, length FFFF); the answer is `[0x81,
//! frame length lo, hi, address, function, start lo, hi, length lo, hi, DCB…, CRC]`. DCB bytes
//! used here: 5 temperature format (0 °C), 13 sensor selection (0 built-in air, 1 remote air,
//! 2 floor, 3 built-in + floor, 4 remote + floor), 18 target, 21 on/off, 23 run mode (1 frost
//! protection, shown as off), 28/29 remote air, 30/31 floor, 32/33 built-in air (big-endian
//! tenths), 35 heating now. A write (function 1) of one byte to 18 sets the target, to 23 the
//! run mode; the thermostat answers with a 7-byte frame.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MASTER: u8 = 0x81;
const HEADER: usize = 9;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeatmiserV3Config {
    pub host: String,
    pub port: u16,
    /// Bus addresses of the thermostats (1..32), separated by commas.
    pub addresses: String,
}

pub fn crc(data: &[u8]) -> [u8; 2] {
    const HI: [u8; 16] = [
        0x00, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x81, 0x91, 0xA1, 0xB1, 0xC1, 0xD1, 0xE1, 0xF1,
    ];
    const LO: [u8; 16] = [
        0x00, 0x21, 0x42, 0x63, 0x84, 0xA5, 0xC6, 0xE7, 0x08, 0x29, 0x4A, 0x6B, 0x8C, 0xAD, 0xCE, 0xEF,
    ];
    let (mut h, mut l) = (0xFFu8, 0xFFu8);
    for b in data {
        for nib in [b >> 4, b & 0x0F] {
            let t = usize::from((h >> 4) ^ nib);
            h = (h << 4) | (l >> 4);
            l <<= 4;
            h ^= HI[t];
            l ^= LO[t];
        }
    }
    [l, h]
}

pub fn request(address: u8, write: Option<(u16, u8)>) -> Vec<u8> {
    let mut m = match write {
        None => vec![address, 10, MASTER, 0, 0, 0, 0xFF, 0xFF],
        Some((start, v)) => {
            let [slo, shi] = start.to_le_bytes();
            vec![address, 11, MASTER, 1, slo, shi, 1, 0, v]
        }
    };
    let c = crc(&m);
    m.extend(c);
    m
}

/// The DCB of a valid read answer from `address`.
pub fn dcb(address: u8, b: &[u8]) -> Option<&[u8]> {
    let n = usize::from(u16::from_le_bytes([*b.get(1)?, *b.get(2)?]));
    if n != b.len() || n < HEADER + 2 || b[0] != MASTER || b[3] != address || b[4] != 0 {
        return None;
    }
    (crc(&b[..n - 2]) == b[n - 2..]).then(|| &b[HEADER..n - 2])
}

fn tenths(d: &[u8], i: usize) -> Option<f64> {
    Some(f64::from(u16::from_be_bytes([*d.get(i)?, *d.get(i + 1)?])) / 10.0)
}

fn to_c(v: f64, fahrenheit: bool) -> f64 {
    if fahrenheit { (v - 32.0) / 1.8 } else { v }
}

pub fn updates(key: &str, d: &[u8], now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let f = d.get(5).is_some_and(|x| *x != 0);
    let room = match d.get(13) {
        Some(1 | 4) => 28,
        Some(2) => 30,
        _ => 32,
    };
    if let Some(t) = tenths(d, room) {
        out.push(ChannelUpdate::new(
            key,
            Channel::Temperature(TempRole::Room),
            Value::Temperature(Temperature::celsius(to_c(t, f))),
            now,
        ));
    }
    if let (Some(on), Some(run)) = (d.get(21), d.get(23)) {
        out.push(ChannelUpdate::new(
            key,
            Channel::SwitchState,
            Value::Bool(*on != 0 && *run != 1),
            now,
        ));
    }
    if let Some(h) = d.get(35) {
        out.push(ChannelUpdate::new(
            key,
            Channel::Active,
            Value::Bool(*h != 0),
            now,
        ));
    }
    out
}

pub struct HeatmiserV3 {
    cfg: HeatmiserV3Config,
    addresses: Vec<u8>,
    fahrenheit: Vec<bool>,
}

impl HeatmiserV3 {
    pub fn new(cfg: HeatmiserV3Config) -> Self {
        let addresses: Vec<u8> = cfg
            .addresses
            .split([',', ' ', ';'])
            .filter_map(|s| s.trim().parse().ok())
            .filter(|a| (1..=32).contains(a))
            .collect();
        Self {
            fahrenheit: vec![false; addresses.len()],
            cfg,
            addresses,
        }
    }

    fn key(a: u8) -> String {
        format!("thermostat_{a}")
    }

    async fn exchange(&self, m: &[u8]) -> Result<Vec<u8>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect((self.cfg.host.trim(), self.cfg.port)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(io)?;
        s.write_all(m).await.map_err(io)?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 256];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if buf.len() >= 3 && buf.len() >= usize::from(u16::from_le_bytes([buf[1], buf[2]])) {
                return Ok(buf);
            }
            let n = tokio::time::timeout_at(deadline, s.read(&mut chunk))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if n == 0 {
                return Err(Error::Protocol("Heatmiser: connection closed".into()));
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }

    async fn read(&self, a: u8) -> Result<Vec<u8>> {
        let r = self.exchange(&request(a, None)).await?;
        dcb(a, &r)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| Error::Protocol(format!("Heatmiser {a}: invalid answer")))
    }

    async fn write(&self, a: u8, at: u16, v: u8) -> Result<()> {
        let r = self.exchange(&request(a, Some((at, v)))).await?;
        let ok = r.len() == 7 && r[0] == MASTER && r[3] == a && r[4] == 1 && crc(&r[..5]) == r[5..];
        if !ok {
            return Err(Error::Protocol(format!("Heatmiser {a}: write not confirmed")));
        }
        Ok(())
    }
}

#[async_trait]
impl Driver for HeatmiserV3 {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Heatmiser".into(),
            model: "PRT thermostat (V3)".into(),
            serial: None,
            firmware: None,
            assets: self
                .addresses
                .iter()
                .map(|a| AssetDescription {
                    key: Self::key(*a),
                    kind: AssetKind::Load,
                    capabilities: vec![
                        Capability::Reads(Channel::Temperature(TempRole::Room)),
                        Capability::Reads(Channel::SwitchState),
                        Capability::Reads(Channel::Active),
                        Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                        Capability::Accepts(Control::Switch),
                    ],
                })
                .collect(),
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if self.addresses.is_empty() {
            return Err(Error::Config("no thermostat address (1..32)".into()));
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        let mut last = None;
        for (i, a) in self.addresses.clone().into_iter().enumerate() {
            match self.read(a).await {
                Ok(d) => {
                    self.fahrenheit[i] = d.get(5).is_some_and(|x| *x != 0);
                    out.extend(updates(&Self::key(a), &d, now));
                }
                Err(e) => last = Some(e),
            }
        }
        match last {
            Some(e) if out.is_empty() => Err(e),
            _ => Ok(out),
        }
    }

    async fn apply(&mut self, _cx: &DriverCx, asset: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let i = self
            .addresses
            .iter()
            .position(|a| Self::key(*a) == asset)
            .ok_or_else(|| Error::Unsupported(format!("asset {asset}")))?;
        let a = self.addresses[i];
        match c {
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                let (t, lo, hi) = if self.fahrenheit[i] {
                    (t * 1.8 + 32.0, 41.0, 95.0)
                } else {
                    (t, 5.0, 35.0)
                };
                self.write(a, 18, t.round().clamp(lo, hi) as u8).await?;
            }
            Control::Switch => {
                let on = v.as_bool().unwrap_or(false);
                self.write(a, 23, u8::from(!on)).await?;
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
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
    fn frames() {
        let r = request(1, None);
        assert_eq!(&r[..8], &[1, 10, 0x81, 0, 0, 0, 0xFF, 0xFF]);
        assert_eq!(r.len(), 10);
        let w = request(3, Some((18, 21)));
        assert_eq!(&w[..9], &[3, 11, 0x81, 1, 18, 0, 1, 0, 21]);

        let mut d = vec![0u8; 64];
        d[13] = 0;
        d[18] = 21;
        d[21] = 1;
        d[23] = 0;
        d[32] = 0x00;
        d[33] = 205;
        d[35] = 1;
        let n = (HEADER + d.len() + 2) as u16;
        let mut a = vec![0x81, n.to_le_bytes()[0], n.to_le_bytes()[1], 1, 0, 0, 0, 64, 0];
        a.extend(&d);
        let c = crc(&a);
        a.extend(c);
        let got = dcb(1, &a).expect("dcb");
        let u = updates("t", got, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u.len(), 3);
        assert_eq!(u[0].value.as_temperature().map(|t| t.c()), Some(20.5));
        assert_eq!(u[1].value.as_bool(), Some(true));
        a[20] ^= 1;
        assert!(dcb(1, &a).is_none());
    }
}
