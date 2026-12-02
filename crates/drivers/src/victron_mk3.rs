//! Victron VE.Bus devices (MultiPlus, Quattro, Phoenix inverters) through the MK3-USB
//! interface (a serial port at 2400 baud 8N1).
//!
//! Frames: length (bytes after it, without the checksum), `0xFF`, command letter, data,
//! checksum (all bytes sum to 0 modulo 256). Answers to commands start with `0xFF` and
//! the letter; info answers start with `0x20`, the configuration answer with `0x41`.
//! The interface sends a version frame every second on its own.
//!
//! RAM variables are read with `X`/`Y`/`Z` (rotating): `0x36 id 0` gives the variable's
//! scale (`0x8E`, 16 bit, above 0x8000 signed with 0x10000 − scale, then above 0x4000 the
//! reciprocal of 0x8000 − scale) and offset (`0x8F`, signed 16 bit), value = scale ×
//! (raw + offset). `0x30 14 15 16` reads DC power (W, positive while charging), AC input
//! power (W, negative while drawn from the input) and inverter power (`0x85`, 16 bit each).
//! `F 0` answers DC voltage (variable 4) and currents; `F 5` the configuration with the
//! switch register (0x10 charger on, 0x20 inverter on). `S state limit_lo limit_hi 0x01 0x80`
//! sets the remote switch: 1 charger only, 2 inverter only, 3 on, 4 off; a limit of 0x8000
//! keeps the maximum input current.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_serial::SerialStream;

pub const MODES: [(&str, u8); 4] = [("charger_only", 1), ("inverter_only", 2), ("on", 3), ("off", 4)];
const VARS: [u8; 3] = [14, 15, 16];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VictronMk3Config {
    /// Serial port of the MK3-USB, e.g. `/dev/ttyUSB0`.
    pub device_path: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VarInfo {
    pub signed: bool,
    pub scale: f64,
    pub offset: i32,
}

impl VarInfo {
    /// Scale and offset as the device reports them.
    pub fn new(raw_scale: u16, offset: i16) -> Option<Self> {
        if raw_scale == 0 {
            return None;
        }
        let mut scale = f64::from(raw_scale);
        let mut signed = false;
        if raw_scale >= 0x8000 {
            scale = f64::from(0x10000 - u32::from(raw_scale));
            signed = true;
        }
        if scale >= f64::from(0x4000) {
            let d = f64::from(0x8000) - scale;
            if d == 0.0 {
                return None;
            }
            scale = 1.0 / d;
        }
        Some(Self {
            signed,
            scale,
            offset: i32::from(offset),
        })
    }

    pub fn value(&self, lo: u8, hi: u8) -> f64 {
        let raw = u16::from_le_bytes([lo, hi]);
        let raw = if self.signed {
            i32::from(raw as i16)
        } else {
            i32::from(raw)
        };
        self.scale * f64::from(raw + self.offset)
    }
}

pub fn frame(cmd: u8, data: &[u8]) -> Vec<u8> {
    let mut v = vec![(data.len() + 2) as u8, 0xFF, cmd];
    v.extend_from_slice(data);
    let sum = v.iter().fold(0u8, |a, b| a.wrapping_add(*b));
    v.push(0u8.wrapping_sub(sum));
    v
}

/// The payload of one frame at the start of `buf` (without length and checksum), and the
/// bytes it took; `None` while incomplete. A bad checksum drops one byte.
pub fn take_frame(buf: &[u8]) -> Option<(Option<Vec<u8>>, usize)> {
    let n = usize::from(*buf.first()?);
    if buf.len() < n + 2 {
        return None;
    }
    let sum = buf[..n + 2].iter().fold(0u8, |a, b| a.wrapping_add(*b));
    if sum == 0 {
        Some((Some(buf[1..n + 1].to_vec()), n + 2))
    } else {
        Some((None, 1))
    }
}

pub struct VictronMk3 {
    cfg: VictronMk3Config,
    port: Option<SerialStream>,
    buf: Vec<u8>,
    nonce: u8,
    vars: BTreeMap<u8, VarInfo>,
    switch_before: Option<u8>,
}

impl VictronMk3 {
    pub fn new(cfg: VictronMk3Config) -> Self {
        Self {
            cfg,
            port: None,
            buf: Vec::new(),
            nonce: 0,
            vars: BTreeMap::new(),
            switch_before: None,
        }
    }

    fn open(&mut self) -> Result<&mut SerialStream> {
        if self.port.is_none() {
            let p = SerialStream::open(&tokio_serial::new(self.cfg.device_path.trim(), 2400))
                .map_err(|e| Error::Connect(format!("{}: {e}", self.cfg.device_path)))?;
            self.port = Some(p);
            self.buf.clear();
        }
        Ok(self.port.as_mut().expect("opened"))
    }

    /// Sends a frame and waits for the first answer `want` accepts.
    async fn ask(&mut self, cmd: u8, data: &[u8], want: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>> {
        let f = frame(cmd, data);
        let io = |e: std::io::Error| Error::Device(e.to_string());
        self.open()?.write_all(&f).await.map_err(io)?;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        loop {
            while let Some((p, used)) = take_frame(&self.buf) {
                self.buf.drain(..used);
                if let Some(p) = p
                    && want(&p)
                {
                    return Ok(p);
                }
            }
            let mut b = [0u8; 64];
            let port = self.port.as_mut().expect("opened");
            let n = match tokio::time::timeout_at(deadline, port.read(&mut b)).await {
                Ok(r) => r.map_err(io)?,
                Err(_) => {
                    self.port = None;
                    return Err(Error::Timeout);
                }
            };
            self.buf.extend_from_slice(&b[..n]);
        }
    }

    async fn ram(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        self.nonce = (self.nonce + 1) % 3;
        let letter = b"XYZ"[usize::from(self.nonce)];
        self.ask(letter, data, move |p| {
            p.len() >= 3 && p[0] == 0xFF && p[1] == letter
        })
        .await
    }

    async fn switch(&mut self, state: u8) -> Result<()> {
        self.ask(b'S', &[state, 0x00, 0x80, 0x01, 0x80], |p| {
            p.len() >= 2 && p[0] == 0xFF && p[1] == b'S'
        })
        .await
        .map(|_| ())
    }
}

#[async_trait]
impl Driver for VictronMk3 {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Victron Energy".into(),
            model: "VE.Bus inverter/charger (MK3-USB)".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Accepts(Control::Mode),
                    ],
                },
                AssetDescription {
                    key: "ac_in".into(),
                    kind: AssetKind::Meter,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.vars.clear();
        for id in VARS {
            // Address 0 on VE.Bus; the interface may not answer this.
            let f = frame(b'A', &[1, 0]);
            self.open()?
                .write_all(&f)
                .await
                .map_err(|e| Error::Device(e.to_string()))?;
            let p = self.ram(&[0x36, id, 0]).await?;
            if p.len() >= 8
                && p[2] == 0x8E
                && p[5] == 0x8F
                && let Some(v) =
                    VarInfo::new(u16::from_le_bytes([p[3], p[4]]), i16::from_le_bytes([p[6], p[7]]))
            {
                self.vars.insert(id, v);
            }
        }
        let c = self.ask(b'F', &[5], |p| p.len() >= 13 && p[0] == 0x41).await?;
        self.switch_before = Some(match (c[12] & 0x10 != 0, c[12] & 0x20 != 0) {
            (true, true) => 3,
            (true, false) => 1,
            (false, true) => 2,
            (false, false) => 4,
        });
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let p = self.ram(&[0x30, 14, 15, 16]).await?;
        if p.len() < 9 || p[2] != 0x85 {
            return Err(Error::Protocol("power variables not available".into()));
        }
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(v) = self.vars.get(&14) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(v.value(p[3], p[4]))),
                now,
            ));
        }
        if let Some(v) = self.vars.get(&15) {
            out.push(ChannelUpdate::new(
                "ac_in",
                Channel::Power,
                Value::Power(Power::watts(-v.value(p[5], p[6]))),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (Control::Mode, Value::Text(m)) = (c, v) else {
            return Err(Error::Unsupported(format!("{c} {v:?}")));
        };
        let s = MODES
            .iter()
            .find(|(n, _)| *n == m.as_str())
            .map(|(_, s)| *s)
            .ok_or_else(|| Error::Unsupported(format!("mode {m}")))?;
        self.switch(s).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        if let Some(s) = self.switch_before {
            self.switch(s).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_variables() {
        let f = frame(b'F', &[0]);
        assert_eq!(f, vec![0x03, 0xFF, b'F', 0x00, 0xB8]);
        let (p, used) = take_frame(&f).unwrap();
        assert_eq!(used, 5);
        assert_eq!(p.unwrap(), vec![0xFF, b'F', 0x00]);
        // Scale 1, signed (0xFFFF), offset 0: raw −1234 W.
        let v = VarInfo::new(0xFFFF, 0).unwrap();
        let raw = (-1234i16).to_le_bytes();
        assert_eq!(v.value(raw[0], raw[1]), -1234.0);
        // Scale 1/100 (0x8000 − 100 = 0x7F9C).
        let v = VarInfo::new(0x7F9C, 0).unwrap();
        assert!((v.value(0x10, 0x27) - 100.0).abs() < 1e-9);
    }
}
