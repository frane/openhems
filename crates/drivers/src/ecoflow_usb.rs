//! EcoFlow River 3 / River 3 Plus on USB: a CDC serial port (115200 8N1) and a HID
//! interface (USB 3746:FFFF).
//!
//! Serial request: `AA 03`, the message length (u16 LE, 0 for the metrics query), the query
//! `DE 2D`, a sequence number (u32 LE), `FF FF 22 02 01 01 66 02`, CRC-16/ARC (LE) over all
//! of it. Answer: `AA 03`, a length `n` (u16 LE), `n + 14` more bytes, CRC-16/ARC (over the
//! whole answer including the CRC it is 0). From byte 18 on the answer is XORed with the low
//! byte of the u32 at byte 6; from byte 22 on it is a list of segments (type u16 LE, length
//! u8, data): 7 output power, 8 input power, 9 AC input, 12 solar input (f32 LE, W),
//! 22 serial (ASCII).
//!
//! HID feature report 12 holds the state of charge (first byte, %).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EcoflowUsbConfig {
    /// Serial device, such as /dev/ttyACM0.
    pub device_path: String,
    /// HID device for the state of charge, such as /dev/hidraw0.
    #[serde(default)]
    pub hid_path: String,
}

/// CRC-16/ARC.
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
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

/// The metrics query with a sequence number.
pub fn query(seq: u32) -> Vec<u8> {
    let mut f = vec![0xAA, 0x03, 0x00, 0x00, 0xDE, 0x2D];
    f.extend_from_slice(&seq.to_le_bytes());
    f.extend_from_slice(&[0xFF, 0xFF, 0x22, 0x02, 0x01, 0x01, 0x66, 0x02]);
    let c = crc16(&f);
    f.extend_from_slice(&c.to_le_bytes());
    f
}

/// Bytes of a complete answer starting with its 4-byte header.
pub fn answer_len(header: &[u8]) -> usize {
    usize::from(u16::from_le_bytes([header[2], header[3]])) + 20
}

/// Metrics of an answer: (output, input, solar input) in W and the serial.
#[derive(Debug, Default, PartialEq)]
pub struct Metrics {
    pub output: Option<f64>,
    pub input: Option<f64>,
    pub solar: Option<f64>,
    pub serial: Option<String>,
}

pub fn parse(answer: &[u8]) -> Result<Metrics> {
    if answer.len() < 24 || answer[..2] != [0xAA, 0x03] || crc16(answer) != 0 {
        return Err(Error::Protocol("EcoFlow USB: bad answer".into()));
    }
    let body = &answer[..answer.len() - 2];
    let key = body[6];
    let plain: Vec<u8> = body
        .iter()
        .enumerate()
        .map(|(i, b)| if i >= 18 { b ^ key } else { *b })
        .collect();
    let mut m = Metrics::default();
    let mut i = 22;
    while i + 3 <= plain.len() {
        let ty = u16::from_le_bytes([plain[i], plain[i + 1]]);
        let n = usize::from(plain[i + 2]);
        i += 3;
        let Some(d) = plain.get(i..i + n) else {
            return Err(Error::Protocol("EcoFlow USB: bad segment".into()));
        };
        i += n;
        let f = || (n == 4).then(|| f64::from(f32::from_le_bytes([d[0], d[1], d[2], d[3]])));
        match ty {
            7 => m.output = f().map(f64::abs),
            8 => m.input = f().map(f64::abs),
            12 => m.solar = f().map(f64::abs),
            22 => {
                let s: String = d
                    .iter()
                    .take_while(|&&b| b != 0 && b != 0xFF)
                    .map(|&b| b as char)
                    .collect();
                m.serial = (!s.is_empty()).then_some(s);
            }
            _ => {}
        }
    }
    Ok(m)
}

#[cfg(target_os = "linux")]
fn feature_report(path: &str, id: u8) -> Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| Error::Connect(format!("{path}: {e}")))?;
    let mut buf = [0u8; 17];
    buf[0] = id;
    // HIDIOCGFEATURE(len) = _IOC(_IOC_READ | _IOC_WRITE, 'H', 0x07, len)
    let req = (3u64 << 30) | ((buf.len() as u64) << 16) | (u64::from(b'H') << 8) | 0x07;
    // SAFETY: buf outlives the call and its length is the one in the request.
    let n = unsafe { libc::ioctl(f.as_raw_fd(), req as _, buf.as_mut_ptr()) };
    if n < 2 {
        return Err(Error::Device(format!("{path}: no report {id}")));
    }
    Ok(buf[1..n as usize].to_vec())
}

#[cfg(not(target_os = "linux"))]
fn feature_report(_path: &str, _id: u8) -> Result<Vec<u8>> {
    Err(Error::Unsupported("the HID interface needs Linux".into()))
}

pub struct EcoflowUsb {
    cfg: EcoflowUsbConfig,
    seq: u32,
    serial: Option<String>,
}

impl EcoflowUsb {
    pub fn new(cfg: EcoflowUsbConfig) -> Self {
        Self {
            cfg,
            seq: 0,
            serial: None,
        }
    }

    async fn metrics(&mut self) -> Result<Metrics> {
        let port = self.cfg.device_path.trim();
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio_serial::SerialStream::open(&tokio_serial::new(port, 115_200))
            .map_err(|e| Error::Connect(format!("{port}: {e}")))?;
        s.write_all(&query(self.seq)).await.map_err(io)?;
        self.seq = self.seq.wrapping_add(1);
        let mut out = Vec::new();
        let mut b = [0u8; 256];
        while out.len() < 4 || out.len() < answer_len(&out) {
            let n = tokio::time::timeout(Duration::from_secs(3), s.read(&mut b))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&b[..n]);
        }
        if out.len() >= 4 {
            out.truncate(answer_len(&out));
        }
        parse(&out)
    }
}

#[async_trait]
impl Driver for EcoflowUsb {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "EcoFlow".into(),
            model: "River 3 (USB)".into(),
            serial: self.serial.clone(),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(10)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let m = self.metrics().await?;
        self.serial = m.serial;
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let m = self.metrics().await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let (Some(i), Some(o)) = (m.input, m.output) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(i - o)),
                now,
            ));
        }
        if let Some(w) = m.solar {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-w)),
                now,
            ));
        }
        let hid = self.cfg.hid_path.trim().to_owned();
        if !hid.is_empty() {
            let r = tokio::task::spawn_blocking(move || feature_report(&hid, 12))
                .await
                .map_err(|e| Error::Device(e.to_string()))??;
            if let Some(&p) = r.first() {
                out.push(ChannelUpdate::new(
                    "battery",
                    Channel::Soc,
                    Value::Soc(Soc::percent(f64::from(p))),
                    now,
                ));
            }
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

    #[test]
    fn frames() {
        let q = query(0);
        assert_eq!(q.len(), 20);
        assert_eq!(crc16(&q), 0);
        assert_eq!(crc16(b"123456789"), 0xBB3D);
        // An answer with segments 7 (120 W), 8 (500 W), 22 ("R631"), XORed with 0x05.
        let mut seg = Vec::new();
        for (t, d) in [
            (7u16, 120f32.to_le_bytes().to_vec()),
            (8, 500f32.to_le_bytes().to_vec()),
        ] {
            seg.extend_from_slice(&t.to_le_bytes());
            seg.push(d.len() as u8);
            seg.extend_from_slice(&d);
        }
        seg.extend_from_slice(&[22, 0, 4, b'R', b'6', b'3', b'1']);
        let mut a = vec![0xAA, 0x03, 0, 0, 0, 0, 5, 0, 0, 0];
        a.resize(22, 0);
        a.extend_from_slice(&seg);
        let n = (a.len() + 2 - 20) as u16;
        a[2..4].copy_from_slice(&n.to_le_bytes());
        for b in a.iter_mut().skip(18) {
            *b ^= 5;
        }
        let c = crc16(&a);
        a.extend_from_slice(&c.to_le_bytes());
        assert_eq!(answer_len(&a), a.len());
        let m = parse(&a).unwrap();
        assert_eq!((m.output, m.input), (Some(120.0), Some(500.0)));
        assert_eq!(m.serial.as_deref(), Some("R631"));
    }
}
