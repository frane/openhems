//! Off-grid and hybrid inverters with the Voltronic protocol (Axpert, MPP Solar, EASUN,
//! PowMr and other relabelled units) over USB (Linux hidraw, USB 0665:5161), the RS232
//! port (2400 baud 8N1) or their EyeBond Wi-Fi collector (see `openhems_driver::eybond`).
//!
//! A command is ASCII followed by its CRC-16/XMODEM (high byte first; a CRC byte equal to
//! `(`, CR or LF is incremented) and CR; the answer is `(`, the data, the CRC and CR. Over
//! USB the command goes out in 8-byte reports and the answer arrives zero-padded.
//!
//! PI18 units (newer Axpert/MPP models) take `^P005GS` and answer `^D` + three digits +
//! comma-separated fields: 5 AC output active power (W), 7 battery voltage (0.1 V), 10
//! battery discharge current (A), 11 battery charging current (A), 12 battery capacity (%),
//! 16 and 17 PV1 and PV2 input power (W). Their CRC has no byte substitution.
//!
//! `QPIGS` answers space-separated fields: 0 grid voltage, 2 AC output voltage, 5 AC output
//! active power (W), 8 battery voltage (V), 9 battery charging current (A), 10 battery
//! capacity (%), 12 PV input current (A), 13 PV input voltage (V), 15 battery discharge
//! current (A), 19 PV charging power (W, not on every firmware). `QPIRI` field 16 is the
//! output source priority (0 utility first, 1 solar first, 2 solar-battery-utility), set
//! with `POP00`, `POP01`, `POP02` (answer `ACK`).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const MODES: [(&str, &str); 3] = [("utility_first", "00"), ("solar_first", "01"), ("sbu", "02")];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VoltronicConfig {
    /// `/dev/hidrawN` for USB, a serial port (e.g. `/dev/ttyUSB0`) for RS232; empty when
    /// the inverter is reached through its Wi-Fi collector.
    #[serde(default)]
    pub device_path: String,
    /// IP address of the EyeBond Wi-Fi collector, asked to connect back to OpenHEMS.
    #[serde(default)]
    pub collector: String,
    /// TCP port OpenHEMS listens on for the collector (8899 when empty).
    #[serde(default)]
    pub collector_port: Option<u16>,
    /// `pi30` (default) or `pi18`.
    #[serde(default)]
    pub protocol: Option<String>,
}

pub struct Voltronic {
    cfg: VoltronicConfig,
    priority_before: Option<String>,
    collector: Option<openhems_driver::eybond::Collector>,
}

pub fn crc(data: &[u8]) -> [u8; 2] {
    let mut c: u16 = 0;
    for &b in data {
        c ^= u16::from(b) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x1021
            } else {
                c << 1
            };
        }
    }
    let fix = |b: u8| if matches!(b, 0x28 | 0x0d | 0x0a) { b + 1 } else { b };
    [fix((c >> 8) as u8), fix(c as u8)]
}

/// The bytes sent for a command.
pub fn frame(cmd: &str) -> Vec<u8> {
    let mut v = cmd.as_bytes().to_vec();
    v.extend_from_slice(&crc(cmd.as_bytes()));
    v.push(b'\r');
    v
}

/// The data of an answer (without `(`, CRC and CR), checked against its CRC.
pub fn answer(raw: &[u8]) -> Result<String> {
    let raw: Vec<u8> = raw.iter().copied().filter(|b| *b != 0).collect();
    let end = raw
        .iter()
        .position(|b| *b == b'\r')
        .ok_or_else(|| Error::Protocol("no answer".into()))?;
    let body = &raw[..end];
    if body.len() < 3 {
        return Err(Error::Protocol("short answer".into()));
    }
    let (data, c) = body.split_at(body.len() - 2);
    if crc(data) != [c[0], c[1]] {
        return Err(Error::Protocol("CRC mismatch".into()));
    }
    Ok(String::from_utf8_lossy(data.strip_prefix(b"(").unwrap_or(data)).to_string())
}

/// A PI18 command: the text, its plain CRC-16/XMODEM and CR.
pub fn pi18_frame(cmd: &str) -> Vec<u8> {
    let mut c: u16 = 0;
    for &b in cmd.as_bytes() {
        c ^= u16::from(b) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x1021
            } else {
                c << 1
            };
        }
    }
    let mut v = cmd.as_bytes().to_vec();
    v.extend_from_slice(&c.to_be_bytes());
    v.push(b'\r');
    v
}

/// The fields of a PI18 answer (after `^D` and the three length digits).
pub fn pi18_answer(raw: &[u8]) -> Result<String> {
    let raw: Vec<u8> = raw.iter().copied().filter(|b| *b != 0).collect();
    let end = raw
        .iter()
        .position(|b| *b == b'\r')
        .ok_or_else(|| Error::Protocol("no answer".into()))?;
    if end < 6 {
        return Err(Error::Protocol("short answer".into()));
    }
    let body = &raw[..end - 2];
    let want = pi18_frame(std::str::from_utf8(body).map_err(|_| Error::Protocol("not text".into()))?);
    if want[want.len() - 3..want.len() - 1] != raw[end - 2..end] {
        return Err(Error::Protocol("CRC mismatch".into()));
    }
    let text = String::from_utf8_lossy(body);
    let rest = text
        .strip_prefix("^D")
        .filter(|r| r.len() >= 3 && r[..3].bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| Error::Protocol(format!("unexpected answer {text}")))?;
    let data = rest[3..].to_owned();
    if matches!(data.as_str(), "NAK" | "NOA" | "ERCRC") {
        return Err(Error::Device(format!("inverter answered {data}")));
    }
    Ok(data)
}

/// Channel updates from a PI18 `GS` answer.
pub fn pi18_updates(gs: &str, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let p: Vec<f64> = gs
        .split(',')
        .map(|x| x.trim().parse().unwrap_or(f64::NAN))
        .collect();
    let get = |i: usize| p.get(i).copied().filter(|x| x.is_finite());
    let mut out = Vec::new();
    if let (Some(v), Some(dis), Some(ch)) = (get(7), get(10), get(11)) {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(v / 10.0 * (ch - dis))),
            now,
        ));
    }
    if let Some(s) = get(12) {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Soc,
            Value::Soc(Soc::percent(s)),
            now,
        ));
    }
    if let (Some(a), Some(b)) = (get(16), get(17)) {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-(a + b).abs())),
            now,
        ));
    }
    if let Some(w) = get(5) {
        out.push(ChannelUpdate::new(
            "output",
            Channel::Power,
            Value::Power(Power::watts(w)),
            now,
        ));
    }
    out
}

/// Channel updates from a QPIGS answer.
pub fn updates(qpigs: &str, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let p: Vec<f64> = qpigs
        .split_whitespace()
        .map(|x| x.parse().unwrap_or(f64::NAN))
        .collect();
    let get = |i: usize| p.get(i).copied().filter(|x| x.is_finite());
    let mut out = Vec::new();
    if let (Some(v), Some(ci), Some(co)) = (get(8), get(9), get(15)) {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(v * (ci - co))),
            now,
        ));
    }
    if let Some(s) = get(10) {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Soc,
            Value::Soc(Soc::percent(s)),
            now,
        ));
    }
    let pv = get(19).or_else(|| Some(get(12)? * get(13)?));
    if let Some(w) = pv {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-w.abs())),
            now,
        ));
    }
    if let Some(w) = get(5) {
        out.push(ChannelUpdate::new(
            "output",
            Channel::Power,
            Value::Power(Power::watts(w)),
            now,
        ));
    }
    out
}

#[cfg(target_os = "linux")]
fn hid_exchange(path: &str, cmd: &[u8]) -> Result<Vec<u8>> {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| Error::Connect(format!("{path}: {e}")))?;
    let io = |e: std::io::Error| Error::Device(e.to_string());
    // Drop reports left from an earlier exchange.
    let ready = |f: &std::fs::File, ms: i32| {
        let mut p = libc::pollfd {
            fd: f.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the duration of the call.
        unsafe { libc::poll(&mut p, 1, ms) > 0 }
    };
    let mut buf = [0u8; 64];
    while ready(&f, 0) {
        if f.read(&mut buf).map_err(io)? == 0 {
            break;
        }
    }
    for chunk in cmd.chunks(8) {
        let mut report = [0u8; 8];
        report[..chunk.len()].copy_from_slice(chunk);
        f.write_all(&report).map_err(io)?;
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut out = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && !out.contains(&b'\r') {
        if ready(&f, 200) {
            let n = f.read(&mut buf).map_err(io)?;
            out.extend_from_slice(&buf[..n]);
        }
    }
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn hid_exchange(_path: &str, _cmd: &[u8]) -> Result<Vec<u8>> {
    Err(Error::Unsupported("USB needs Linux; use the RS232 port".into()))
}

impl Voltronic {
    pub fn new(cfg: VoltronicConfig) -> Self {
        let collector = (cfg.device_path.trim().is_empty() && !cfg.collector.trim().is_empty()).then(|| {
            openhems_driver::eybond::Collector::new(&cfg.collector, cfg.collector_port.unwrap_or(8899), "")
        });
        Self {
            cfg,
            priority_before: None,
            collector,
        }
    }

    fn pi18(&self) -> bool {
        self.cfg.protocol.as_deref().map(str::trim) == Some("pi18")
    }

    async fn command(&mut self, cmd: &str) -> Result<String> {
        let f = if self.pi18() { pi18_frame(cmd) } else { frame(cmd) };
        let port = self.cfg.device_path.trim().to_string();
        let raw = if let Some(c) = self.collector.as_mut() {
            c.exchange(&f, openhems_driver::eybond::line_complete).await?
        } else if port.is_empty() {
            return Err(Error::Config(
                "enter a USB or serial device, or the Wi-Fi collector's address".into(),
            ));
        } else if port.contains("hidraw") {
            tokio::task::spawn_blocking(move || hid_exchange(&port, &f))
                .await
                .map_err(|e| Error::Device(e.to_string()))??
        } else {
            let io = |e: std::io::Error| Error::Connect(e.to_string());
            let mut s = tokio_serial::SerialStream::open(&tokio_serial::new(&port, 2400))
                .map_err(|e| Error::Connect(format!("{port}: {e}")))?;
            s.write_all(&f).await.map_err(io)?;
            let mut out = Vec::new();
            let mut b = [0u8; 64];
            while !out.contains(&b'\r') {
                let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut b))
                    .await
                    .map_err(|_| Error::Timeout)?
                    .map_err(io)?;
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&b[..n]);
            }
            out
        };
        if self.pi18() {
            pi18_answer(&raw)
        } else {
            answer(&raw)
        }
    }
}

#[async_trait]
impl Driver for Voltronic {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Voltronic".into(),
            model: "Off-grid / hybrid inverter".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::Soc),
                        Capability::Accepts(Control::Mode),
                    ],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "output".into(),
                    kind: AssetKind::Meter,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if self.pi18() {
            self.command("^P005GS").await?;
            return Ok(());
        }
        let r = self.command("QPIRI").await?;
        self.priority_before = r
            .split_whitespace()
            .nth(16)
            .filter(|p| p.len() == 1)
            .map(|p| format!("0{p}"));
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.pi18() {
            let r = self.command("^P005GS").await?;
            return Ok(pi18_updates(&r, cx.now()));
        }
        let r = self.command("QPIGS").await?;
        Ok(updates(&r, cx.now()))
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if self.pi18() {
            return Err(Error::Unsupported("modes over PI18".into()));
        }
        let (Control::Mode, Value::Text(m)) = (c, v) else {
            return Err(Error::Unsupported(format!("{c} {v:?}")));
        };
        let code = MODES
            .iter()
            .find(|(n, _)| *n == m.as_str())
            .map(|(_, c)| *c)
            .ok_or_else(|| Error::Unsupported(format!("mode {m}")))?;
        let r = self.command(&format!("POP{code}")).await?;
        if !r.starts_with("ACK") {
            return Err(Error::Device(format!("inverter answered {r}")));
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        if let Some(p) = self.priority_before.clone() {
            self.command(&format!("POP{p}")).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi18() {
        let body = "^D1062300,500,2300,500,0920,0870,018,516,000,000,004,012,055,035,031,000,0820,0410,3100,2900,2,1,1,1,1,2,0,0";
        let mut raw = pi18_frame(body);
        raw.extend_from_slice(&[0, 0]);
        let d = pi18_answer(&raw).unwrap();
        let u = pi18_updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(51.6 * 8.0)));
        assert_eq!(u[1].value, Value::Soc(Soc::percent(55.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(-1230.0)));
        assert_eq!(u[3].value, Value::Power(Power::watts(870.0)));
        assert!(pi18_answer(b"^D005NAK\x00\x00\r").is_err());
    }

    #[test]
    fn frames_and_answers() {
        // QPIGS with its well-known CRC 0xB7A9.
        assert_eq!(frame("QPIGS"), b"QPIGS\xb7\xa9\r".to_vec());
        let data = b"(000.0 00.0 230.0 50.0 0046 0002 000 371 53.20 001 080 0026 0001 089.9 53.13 00000 00110110 00 00 00056 010";
        let mut raw = data.to_vec();
        raw.extend_from_slice(&crc(data));
        raw.push(b'\r');
        raw.extend_from_slice(&[0, 0, 0]);
        let a = answer(&raw).unwrap();
        let u = updates(&a, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(53.2)));
        assert_eq!(u[1].value, Value::Soc(Soc::percent(80.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(-56.0)));
        assert_eq!(u[3].value, Value::Power(Power::watts(2.0)));
    }
}
