//! Viessmann Vitotronic 100 (KC2, controller ID `20 91 00 01`) through an Optolink adapter
//! on a serial port (KW protocol, 4800 baud 8E2).
//!
//! The controller sends 0x05 about every two seconds; a request answers it with 0x01 and
//! `F7 <address high> <address low> <length>`, and the controller replies with the bytes
//! (little endian). Right after a reply the next request may follow without waiting for
//! 0x05 and without the 0x01. Addresses: `00F8` controller ID (4 bytes), `0802` boiler
//! temperature and `0804` cylinder temperature (2 bytes, signed, 0.1 °C), `5502` boiler
//! target (0.1 °C), `0842` burner, `0843` heating pump, `0845` cylinder pump (1 byte, 0/1),
//! `088A` burner starts and `08A7` burner seconds (4 bytes).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};

pub const IDENTITY: [u8; 4] = [0x20, 0x91, 0x00, 0x01];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OptolinkConfig {
    /// Serial port of the Optolink adapter, e.g. `/dev/serial/by-id/usb-...`.
    pub device_path: String,
}

pub struct Optolink {
    cfg: OptolinkConfig,
}

/// A KW read request.
pub fn request(address: u16, len: u8) -> [u8; 4] {
    [0xF7, (address >> 8) as u8, address as u8, len]
}

/// Signed little-endian 16-bit value in 0.1 °C.
pub fn tenths(b: &[u8]) -> Option<f64> {
    Some(f64::from(i16::from_le_bytes([*b.first()?, *b.get(1)?])) / 10.0)
}

impl Optolink {
    pub fn new(cfg: OptolinkConfig) -> Self {
        Self { cfg }
    }

    #[cfg(unix)]
    async fn read_all(&self) -> Result<Vec<Vec<u8>>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio_serial::SerialStream::open(
            &tokio_serial::new(self.cfg.device_path.trim(), 4800)
                .parity(tokio_serial::Parity::Even)
                .stop_bits(tokio_serial::StopBits::Two),
        )
        .map_err(|e| Error::Connect(e.to_string()))?;
        // Wait for the controller's 0x05.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        let mut b = [0u8; 1];
        loop {
            tokio::time::timeout_at(deadline, s.read_exact(&mut b))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if b[0] == 0x05 {
                break;
            }
        }
        let points: [(u16, u8); 7] = [
            (0x00F8, 4),
            (0x0802, 2),
            (0x0804, 2),
            (0x5502, 2),
            (0x0842, 1),
            (0x0843, 1),
            (0x0845, 1),
        ];
        let mut out = Vec::new();
        for (i, (addr, len)) in points.iter().enumerate() {
            let mut frame = Vec::new();
            if i == 0 {
                frame.push(0x01);
            }
            frame.extend_from_slice(&request(*addr, *len));
            s.write_all(&frame).await.map_err(io)?;
            let mut reply = vec![0u8; usize::from(*len)];
            tokio::time::timeout(Duration::from_secs(2), s.read_exact(&mut reply))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if i == 0 && reply[..] != IDENTITY {
                return Err(Error::Config(format!(
                    "Optolink: controller ID {reply:02x?} is not a Vitotronic 100 KC2"
                )));
            }
            out.push(reply);
        }
        Ok(out)
    }

    #[cfg(not(unix))]
    async fn read_all(&self) -> Result<Vec<Vec<u8>>> {
        Err(Error::Unsupported("serial ports need Linux or macOS".into()))
    }
}

/// Channel updates from the replies (in request order).
pub fn updates(r: &[Vec<u8>], now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("boiler", c, v, now));
    for (i, role) in [(1, TempRole::Device), (2, TempRole::HotWater)] {
        if let Some(t) = r
            .get(i)
            .and_then(|b| tenths(b))
            .filter(|t| (-40.0..=150.0).contains(t))
        {
            push(
                Channel::Temperature(role),
                Value::Temperature(Temperature::celsius(t)),
            );
        }
    }
    if let Some(on) = r.get(4).and_then(|b| b.first()) {
        push(Channel::Active, Value::Bool(*on == 1));
    }
    out
}

#[async_trait]
impl Driver for Optolink {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Viessmann".into(),
            model: "Vitotronic 100 KC2 (Optolink)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "boiler".into(),
                kind: AssetKind::Sensor,
                capabilities: vec![
                    Capability::Reads(Channel::Temperature(TempRole::Device)),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Reads(Channel::Active),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.read_all().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = self.read_all().await?;
        Ok(updates(&r, cx.now()))
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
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
    fn replies() {
        assert_eq!(request(0x0802, 2), [0xF7, 0x08, 0x02, 0x02]);
        let r = vec![
            IDENTITY.to_vec(),
            vec![0xC6, 0x01],
            vec![0xE3, 0x01],
            vec![0x58, 0x02],
            vec![1],
            vec![1],
            vec![0],
        ];
        let u = updates(&r, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Temperature(Temperature::celsius(45.4)));
        assert_eq!(u[1].value, Value::Temperature(Temperature::celsius(48.3)));
        assert_eq!(u[2].value, Value::Bool(true));
        assert_eq!(tenths(&[0xF6, 0xFF]), Some(-1.0));
    }
}
