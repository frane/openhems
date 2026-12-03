//! OWL CM160 energy monitor through its USB receiver (serial, 250000 baud).
//!
//! The receiver sends 11-byte records. `0xA9` records carry text: `IDTCMV001` asks to start
//! (answered with `0x5A`), `IDTWAITPCR` waits during the history transfer (answered with
//! `0xA5`). `0x59` records are stored history, `0x51` live readings; in both the current
//! is bytes 8 and 9 (little endian) in steps of 0.07 A. The clamp measures current only,
//! so the power is the current times the configured voltage.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Power};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwlCm160Config {
    /// Serial device of the USB receiver, e.g. /dev/ttyUSB0.
    pub device_path: String,
    /// Voltage for the power estimate.
    #[serde(default = "volts")]
    pub voltage: f64,
}

fn volts() -> f64 {
    230.0
}

const LEN: usize = 11;

/// What a record asks for or says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Record {
    /// The receiver identified itself: send `0x5A`.
    Hello,
    /// History transfer waits: send `0xA5`.
    Wait,
    /// A live current reading (A).
    Live(f64),
    Other,
}

pub fn record(b: &[u8]) -> Record {
    if b.len() < LEN {
        return Record::Other;
    }
    let current = || f64::from(u16::from_le_bytes([b[8], b[9]])) * 0.07;
    match b[0] {
        0xA9 => {
            let text = String::from_utf8_lossy(&b[1..11]);
            if text.contains("IDTCMV001") {
                Record::Hello
            } else if text.contains("IDTWAITPCR") {
                Record::Wait
            } else {
                Record::Other
            }
        }
        0x51 => Record::Live(current()),
        _ => Record::Other,
    }
}

pub struct OwlCm160 {
    cfg: OwlCm160Config,
    port: Option<tokio_serial::SerialStream>,
    amps: Option<f64>,
}

impl OwlCm160 {
    pub fn new(cfg: OwlCm160Config) -> Self {
        Self {
            cfg,
            port: None,
            amps: None,
        }
    }

    fn open(&mut self) -> Result<()> {
        let s = tokio_serial::SerialStream::open(&tokio_serial::new(self.cfg.device_path.trim(), 250_000))
            .map_err(|e| Error::Connect(format!("{}: {e}", self.cfg.device_path)))?;
        self.port = Some(s);
        Ok(())
    }

    /// Reads records for up to `within`, answering the handshake, until a live reading.
    async fn read(&mut self, within: Duration) -> Result<Option<f64>> {
        if self.port.is_none() {
            self.open()?;
        }
        let port = self.port.as_mut().expect("opened");
        let deadline = tokio::time::Instant::now() + within;
        let mut buf = [0u8; LEN];
        loop {
            // Synchronise on a known record type.
            let mut first = [0u8; 1];
            match tokio::time::timeout_at(deadline, port.read_exact(&mut first)).await {
                Err(_) => return Ok(None),
                Ok(Err(e)) => {
                    self.port = None;
                    return Err(Error::Connect(e.to_string()));
                }
                Ok(Ok(_)) => {}
            }
            if ![0xA9, 0x59, 0x51].contains(&first[0]) {
                continue;
            }
            buf[0] = first[0];
            match tokio::time::timeout_at(deadline, port.read_exact(&mut buf[1..])).await {
                Err(_) => return Ok(None),
                Ok(Err(e)) => {
                    self.port = None;
                    return Err(Error::Connect(e.to_string()));
                }
                Ok(Ok(_)) => {}
            }
            let answer = match record(&buf) {
                Record::Hello => Some(0x5A),
                Record::Wait => Some(0xA5),
                Record::Live(a) if (0.0..=100.0).contains(&a) => return Ok(Some(a)),
                _ => None,
            };
            if let Some(a) = answer {
                port.write_all(&[a])
                    .await
                    .map_err(|e| Error::Connect(e.to_string()))?;
            }
        }
    }
}

#[async_trait]
impl Driver for OwlCm160 {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "OWL".into(),
            model: "CM160".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::PhaseCurrent(Phase::L1)),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.open()
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if let Some(a) = self.read(Duration::from_secs(20)).await? {
            self.amps = Some(a);
        }
        let now = cx.now();
        Ok(self
            .amps
            .map(|a| {
                vec![
                    ChannelUpdate::new(
                        "meter",
                        Channel::Power,
                        Value::Power(Power::watts(a * self.cfg.voltage)),
                        now,
                    ),
                    ChannelUpdate::new(
                        "meter",
                        Channel::PhaseCurrent(Phase::L1),
                        Value::Current(Current::amps(a)),
                        now,
                    ),
                ]
            })
            .unwrap_or_default())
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
    fn records() {
        let mut hello = vec![0xA9];
        hello.extend_from_slice(b"IDTCMV001\0");
        assert_eq!(record(&hello), Record::Hello);
        let mut wait = vec![0xA9];
        wait.extend_from_slice(b"IDTWAITPCR");
        assert_eq!(record(&wait), Record::Wait);
        let live = [0x51, 0, 0, 0, 0, 0, 0, 0, 100, 0, 0];
        match record(&live) {
            Record::Live(a) => assert!((a - 7.0).abs() < 1e-9),
            r => panic!("{r:?}"),
        }
    }
}
