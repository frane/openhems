//! Pellet stoves with the Duepi EVO board, through a serial-to-network bridge (ESP-Link,
//! ser2net, ESPEasy; 115200 8N1, TCP port 23).
//!
//! Requests: ESC, `R`, a five-character command, the sum of the bytes of `R` and the
//! command (low byte, two hex digits) and `&`. Answers are ten characters; the value
//! follows the first character in hex. `D9000` state (8 hex digits: `0x01000000` ignition,
//! `0x02000000` flame on, `0x04000000` cleaning, `0x08000000` cooling down, `0x10000000`
//! eco idle, `0x00000020` off / acknowledged), `D1000` room temperature (4 digits,
//! 0.1 °C), `C6000` set point (°C), `D0000` flue gas temperature. `F2xx0` sets the room
//! temperature (xx in hex), `F00x0` the power level (0 off, 1 to 5).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DuepiEvoConfig {
    pub host: String,
    #[serde(default = "port23")]
    pub port: u16,
    /// Power level when switched on (1 to 5).
    #[serde(default = "one")]
    pub power_level: u8,
}

fn port23() -> u16 {
    23
}
fn one() -> u8 {
    1
}

pub fn request(cmd: &str) -> Vec<u8> {
    let body = format!("R{cmd}");
    let sum = body.bytes().fold(0u32, |a, b| a + u32::from(b)) & 0xFF;
    format!("\x1b{body}{sum:02X}&").into_bytes()
}

/// The hex value of an answer (`digits` after the first character).
pub fn value(answer: &str, digits: usize) -> Option<u32> {
    u32::from_str_radix(answer.get(1..1 + digits)?, 16).ok()
}

pub fn burning(state: u32) -> bool {
    state & (0x0100_0000 | 0x0200_0000 | 0x0400_0000 | 0x1000_0000) != 0
}

pub struct DuepiEvo {
    cfg: DuepiEvoConfig,
}

impl DuepiEvo {
    pub fn new(cfg: DuepiEvoConfig) -> Self {
        Self { cfg }
    }

    async fn ask(&self, cmds: &[&str]) -> Result<Vec<String>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect((self.cfg.host.trim(), self.cfg.port)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(io)?;
        let mut out = Vec::new();
        for c in cmds {
            s.write_all(&request(c)).await.map_err(io)?;
            let mut buf = Vec::new();
            let mut b = [0u8; 16];
            while buf.len() < 10 {
                let n = tokio::time::timeout(Duration::from_secs(3), s.read(&mut b))
                    .await
                    .map_err(|_| Error::Timeout)?
                    .map_err(io)?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&b[..n]);
            }
            if buf.len() < 9 {
                return Err(Error::Protocol("Duepi: short answer".into()));
            }
            out.push(String::from_utf8_lossy(&buf).into_owned());
        }
        Ok(out)
    }

    async fn command(&self, cmd: &str) -> Result<()> {
        let a = self.ask(&[cmd]).await?;
        match value(&a[0], 8) {
            Some(s) if s & 0x20 != 0 => Ok(()),
            _ => Err(Error::Device(format!("Duepi did not acknowledge {cmd}"))),
        }
    }
}

#[async_trait]
impl Driver for DuepiEvo {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Duepi".into(),
            model: "EVO pellet stove".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "stove".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::Device)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.ask(&["D9000"]).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let a = self.ask(&["D9000", "D1000", "D0000"]).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(s) = value(&a[0], 8) {
            out.push(ChannelUpdate::new(
                "stove",
                Channel::Active,
                Value::Bool(burning(s)),
                now,
            ));
        }
        if let Some(t) = value(&a[1], 4) {
            out.push(ChannelUpdate::new(
                "stove",
                Channel::Temperature(TempRole::Room),
                Value::Temperature(Temperature::celsius(f64::from(t) / 10.0)),
                now,
            ));
        }
        if let Some(t) = value(&a[2], 4) {
            out.push(ChannelUpdate::new(
                "stove",
                Channel::Temperature(TempRole::Device),
                Value::Temperature(Temperature::celsius(f64::from(t))),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        match c {
            Control::Switch => {
                let level = if v.as_bool().unwrap_or(false) {
                    self.cfg.power_level.clamp(1, 5)
                } else {
                    0
                };
                self.command(&format!("F00{level:X}0")).await?;
            }
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                self.command(&format!("F2{:02X}0", t.round().clamp(0.0, 255.0) as u8))
                    .await?;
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
        // "RD9000": 82+68+57+48+48+48 = 351 → 0x5F
        assert_eq!(request("D9000"), b"\x1bRD90005F&".to_vec());
        assert_eq!(value("S00D20033&", 4), Some(0xD2));
        assert!(burning(0x0200_0020));
        assert!(!burning(0x0000_0020));
    }
}
