//! Heat pumps with a Rego 6xx controller (Rego 600 to 637) on its serial interface,
//! 19200 baud, directly or through a serial-to-network converter.
//!
//! A request is `0x81`, the source (`0x00` front panel, `0x02` system values, `0x03`
//! writing system values), the address and a data word, each word as three 7-bit bytes
//! (bits 15-14, 13-7, 6-0), and the XOR of those six bytes. A word answer is `0x01`, the
//! value as three 7-bit bytes and their XOR. System values: 0x020B radiator return,
//! 0x020C outdoor, 0x020D hot water, 0x020E radiator forward, 0x020F indoor (0.1 °C,
//! −483 when absent), 0x0200 compressor (on when not 0).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegoConfig {
    /// Serial-to-network converter (host); empty for a serial port.
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default = "port")]
    pub port: u16,
    /// Serial device when connected directly, e.g. /dev/ttyUSB0.
    #[serde(default)]
    pub device_path: Option<String>,
}

fn port() -> u16 {
    9500
}

fn seven(v: u16) -> [u8; 3] {
    [
        ((v >> 14) & 0x03) as u8,
        ((v >> 7) & 0x7F) as u8,
        (v & 0x7F) as u8,
    ]
}

/// A read request for a system value.
pub fn request(source: u8, address: u16, data: u16) -> [u8; 9] {
    let a = seven(address);
    let d = seven(data);
    let x = a.iter().chain(d.iter()).fold(0u8, |s, b| s ^ b);
    [0x81, source, a[0], a[1], a[2], d[0], d[1], d[2], x]
}

/// The signed value of a word answer.
pub fn word(answer: &[u8]) -> Option<i16> {
    if answer.len() != 5 || answer[0] != 0x01 || answer[1] ^ answer[2] ^ answer[3] != answer[4] {
        return None;
    }
    let v = u16::from(answer[1]) << 14 | u16::from(answer[2]) << 7 | u16::from(answer[3]);
    Some(v as i16)
}

const TEMPS: [(u16, TempRole); 5] = [
    (0x020B, TempRole::Return),
    (0x020C, TempRole::Outdoor),
    (0x020D, TempRole::HotWater),
    (0x020E, TempRole::Flow),
    (0x020F, TempRole::Room),
];
const COMPRESSOR: u16 = 0x0200;

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub struct Rego {
    cfg: RegoConfig,
    io: Option<Box<dyn Io>>,
}

impl Rego {
    pub fn new(cfg: RegoConfig) -> Self {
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
                tokio_serial::SerialStream::open(&tokio_serial::new(d.trim(), 19_200))
                    .map_err(|e| Error::Connect(format!("{d}: {e}")))?,
            ),
            _ => return Err(Error::Config("host or serial device needed".into())),
        };
        self.io = Some(io);
        Ok(())
    }

    async fn read(&mut self, address: u16) -> Result<Option<i16>> {
        if self.io.is_none() {
            self.open().await?;
        }
        let io = self.io.as_mut().expect("opened");
        let r = async {
            io.write_all(&request(0x02, address, 0)).await?;
            let mut b = [0u8; 5];
            io.read_exact(&mut b).await?;
            Ok::<_, std::io::Error>(b)
        };
        match tokio::time::timeout(Duration::from_secs(2), r).await {
            Ok(Ok(b)) => Ok(word(&b)),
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
impl Driver for Rego {
    fn describe(&self) -> DeviceDescription {
        let mut caps: Vec<Capability> = TEMPS
            .iter()
            .map(|(_, r)| Capability::Reads(Channel::Temperature(*r)))
            .collect();
        caps.push(Capability::Reads(Channel::Active));
        DeviceDescription {
            vendor: "Rego".into(),
            model: "Rego 6xx heat pump controller".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: caps,
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.open().await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        for (a, role) in TEMPS {
            if let Some(v) = self.read(a).await?.filter(|v| *v != -483) {
                out.push(ChannelUpdate::new(
                    "heat_pump",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(f64::from(v) / 10.0)),
                    now,
                ));
            }
        }
        if let Some(c) = self.read(COMPRESSOR).await? {
            out.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Active,
                Value::Bool(c != 0),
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
        Duration::from_secs(30)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames() {
        // 0x020C: 0b10_0000_0001_100 -> 0, 4, 12.
        let r = request(0x02, 0x020C, 0);
        assert_eq!(r, [0x81, 0x02, 0x00, 0x04, 0x0C, 0, 0, 0, 0x04 ^ 0x0C]);
        // -5.5 °C = -55 = 0xFFC9 -> 3, 0x7F, 0x49.
        let a = [0x01, 0x03, 0x7F, 0x49, 0x03 ^ 0x7F ^ 0x49];
        assert_eq!(word(&a), Some(-55));
        assert_eq!(word(&[0x01, 0, 1, 2, 0]), None);
    }
}
