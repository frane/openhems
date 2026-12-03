//! Battery packs with a Pace BMS (sold under many brands, e.g. Gobel Power) over their
//! RS232 port, directly or through a serial-to-network converter.
//!
//! ASCII frames: `~`, version `25`, address `00`, `46` (battery), command (`42` analog
//! values), a length field whose first hex digit is a checksum of the other three, the
//! info field (`FF`: every pack in parallel) and a 16-bit checksum (the two's complement of
//! the byte sum after `~`), then CR. The answer of the master lists per pack: number of
//! cells and their voltages, number of temperatures and the temperatures, current (signed,
//! 10 mA, + charging), pack voltage (mV), remaining capacity (10 mAh), a count byte and
//! full capacity (10 mAh), each value as hex digits.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaceBmsConfig {
    /// Serial-to-network converter (host); empty for a serial port.
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default = "port")]
    pub port: u16,
    /// Serial device when connected directly, e.g. /dev/ttyUSB0.
    #[serde(default)]
    pub device_path: Option<String>,
    #[serde(default = "baud")]
    pub baud: u32,
}

fn port() -> u16 {
    8899
}

fn baud() -> u32 {
    115_200
}

fn length_field(len: usize) -> String {
    let l = format!("{len:03X}");
    let sum: u32 = l.chars().filter_map(|c| c.to_digit(16)).sum();
    let check = ((!sum) + 1) & 0xF;
    format!("{check:X}{l}")
}

fn checksum(body: &[u8]) -> String {
    let sum = body.iter().fold(0u32, |s, b| s + u32::from(*b)) % 65536;
    format!("{:04X}", ((!sum) + 1) & 0xFFFF)
}

/// The request for analog values of all packs.
pub fn analog_request() -> Vec<u8> {
    let info = "FF";
    let mut body = format!("25004642{}{info}", length_field(info.len()));
    body.push_str(&checksum(body.as_bytes()));
    let mut f = b"~".to_vec();
    f.extend_from_slice(body.as_bytes());
    f.push(b'\r');
    f
}

/// One pack's power (W, + charging) and capacities (remaining, full; 10 mAh).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pack {
    pub watts: f64,
    pub remaining: f64,
    pub full: f64,
}

pub fn parse(answer: &str) -> Option<Vec<Pack>> {
    let a = answer.trim().strip_prefix('~')?;
    let b: Vec<u32> = (0..a.len() / 2)
        .map(|i| u32::from_str_radix(a.get(2 * i..2 * i + 2)?, 16).ok())
        .collect::<Option<_>>()?;
    if b.get(2) != Some(&0x46) || b.get(3) != Some(&0x00) {
        return None;
    }
    let word = |i: usize| -> Option<u32> { Some(b.get(i)? << 8 | b.get(i + 1)?) };
    let packs = *b.get(7)? as usize;
    // Eight header fields, two checksum fields; the packs share the rest equally (the
    // trailing per-pack fields differ between firmware versions).
    let data = b.len().checked_sub(10)?;
    if packs == 0 || data % packs != 0 {
        return None;
    }
    let size = data / packs;
    let mut out = Vec::new();
    for k in 0..packs {
        let mut i = 8 + k * size;
        let cells = *b.get(i)? as usize;
        i += 1 + 2 * cells;
        let temps = *b.get(i)? as usize;
        i += 1 + 2 * temps;
        let current = f64::from(word(i)? as u16 as i16) / 100.0;
        let volts = f64::from(word(i + 2)?) / 1000.0;
        out.push(Pack {
            watts: current * volts,
            remaining: f64::from(word(i + 4)?),
            full: f64::from(word(i + 7)?),
        });
    }
    Some(out)
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub struct PaceBms {
    cfg: PaceBmsConfig,
    io: Option<Box<dyn Io>>,
}

impl PaceBms {
    pub fn new(cfg: PaceBmsConfig) -> Self {
        Self { cfg, io: None }
    }

    async fn open(&mut self) -> Result<()> {
        let io: Box<dyn Io> = match (&self.cfg.host, &self.cfg.device_path) {
            (Some(h), _) if !h.trim().is_empty() => Box::new(
                tokio::time::timeout(
                    Duration::from_secs(5),
                    tokio::net::TcpStream::connect((h.trim(), self.cfg.port)),
                )
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?,
            ),
            (_, Some(d)) if !d.trim().is_empty() => Box::new(
                tokio_serial::SerialStream::open(&tokio_serial::new(d.trim(), self.cfg.baud))
                    .map_err(|e| Error::Connect(format!("{d}: {e}")))?,
            ),
            _ => return Err(Error::Config("host or serial device needed".into())),
        };
        self.io = Some(io);
        Ok(())
    }

    async fn ask(&mut self) -> Result<String> {
        if self.io.is_none() {
            self.open().await?;
        }
        let io = self.io.as_mut().expect("opened");
        let r = async {
            io.write_all(&analog_request()).await?;
            let mut buf = Vec::new();
            let mut b = [0u8; 1];
            loop {
                io.read_exact(&mut b).await?;
                if b[0] == b'\r' && buf.first() == Some(&b'~') {
                    break;
                }
                if b[0] == b'~' {
                    buf.clear();
                }
                buf.push(b[0]);
            }
            Ok::<_, std::io::Error>(String::from_utf8_lossy(&buf).into_owned())
        };
        match tokio::time::timeout(Duration::from_secs(5), r).await {
            Ok(Ok(s)) => Ok(s),
            Ok(Err(e)) => {
                self.io = None;
                Err(Error::Connect(e.to_string()))
            }
            Err(_) => {
                self.io = None;
                Err(Error::Timeout)
            }
        }
    }
}

#[async_trait]
impl Driver for PaceBms {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Pace".into(),
            model: "BMS (RS232)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.open().await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let a = self.ask().await?;
        let packs = parse(&a).ok_or_else(|| Error::Protocol("Pace BMS: unexpected answer".into()))?;
        let now = cx.now();
        let watts: f64 = packs.iter().map(|p| p.watts).sum();
        let (rem, full) = packs
            .iter()
            .fold((0.0, 0.0), |(r, f), p| (r + p.remaining, f + p.full));
        let mut out = vec![ChannelUpdate::new(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(watts)),
            now,
        )];
        if full > 0.0 {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent((rem / full * 100.0).clamp(0.0, 100.0))),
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

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames() {
        // Length 002: digit sum 2, checksum digit (16 - 2) & 15 = E.
        assert_eq!(length_field(2), "E002");
        let r = analog_request();
        assert!(r.starts_with(b"~25004642E002FF"));
        assert_eq!(*r.last().unwrap(), b'\r');
        let body = &r[1..r.len() - 5];
        assert_eq!(
            std::str::from_utf8(&r[r.len() - 5..r.len() - 1]).unwrap(),
            checksum(body)
        );
        // One pack, 2 cells, 1 temperature, -5.00 A at 52.000 V, 50.00 of 100.00 Ah.
        let ans = "~25004600F000\
            00\
            01\
            02 0CE4 0CE5\
            01 0BB8\
            FE0C CB20 1388 02 2710\
            0001 2710\
            ABCD"
            .replace(' ', "");
        let p = parse(&ans).unwrap();
        assert_eq!(p.len(), 1);
        assert!((p[0].watts - (-5.0 * 52.0)).abs() < 1e-6);
        assert_eq!(p[0].remaining, 5000.0);
        assert_eq!(p[0].full, 10000.0);
    }
}
