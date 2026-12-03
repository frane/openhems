//! Bromic outdoor heaters through the Bromic Smart Heat Link (RS232, 19200 baud 8N1).
//!
//! A command is `T` (0x54), the ID location of the paired remote (1-50, 16 bit big endian),
//! the button (16 bit big endian) and the low byte of the sum of these bytes; the link
//! answers `54 06 5A`, or `E` and an error code. On/off controllers: button 1 on, 2 off.
//! Dimmer controllers: 1 = 100 %, 2 = 75 %, 3 = 50 %, 4 = 25 %, 8 off. The link reports no
//! state, so the driver keeps the last command.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BromicConfig {
    /// Serial device, e.g. /dev/ttyUSB0.
    pub device_path: String,
    /// ID location the remote control was paired to (1 to 50).
    pub id_location: u16,
    /// `onoff` or `dimmer`.
    #[serde(default = "onoff")]
    pub controller: String,
    /// Rated power of the heater (W), to report its power.
    #[serde(default)]
    pub rated_power: Option<f64>,
}

fn onoff() -> String {
    "onoff".into()
}

pub fn command(id: u16, button: u16) -> [u8; 6] {
    let i = id.to_be_bytes();
    let b = button.to_be_bytes();
    let sum = [0x54, i[0], i[1], b[0], b[1]]
        .iter()
        .fold(0u32, |s, x| s + u32::from(*x));
    [0x54, i[0], i[1], b[0], b[1], (sum & 0xFF) as u8]
}

pub struct Bromic {
    cfg: BromicConfig,
    /// Last level sent (0 to 1).
    level: f64,
}

impl Bromic {
    pub fn new(cfg: BromicConfig) -> Self {
        Self { cfg, level: 0.0 }
    }

    fn dimmer(&self) -> bool {
        self.cfg.controller.trim().eq_ignore_ascii_case("dimmer")
    }

    async fn send(&self, button: u16) -> Result<()> {
        let mut port =
            tokio_serial::SerialStream::open(&tokio_serial::new(self.cfg.device_path.trim(), 19_200))
                .map_err(|e| Error::Connect(format!("{}: {e}", self.cfg.device_path)))?;
        let c = command(self.cfg.id_location, button);
        for _ in 0..3 {
            port.write_all(&c)
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            let mut a = [0u8; 3];
            match tokio::time::timeout(Duration::from_millis(1500), port.read_exact(&mut a)).await {
                Ok(Ok(_)) if a == [0x54, 0x06, 0x5A] => return Ok(()),
                Ok(Ok(_)) if a[0] == 0x45 => {
                    return Err(Error::Device(format!("Bromic: error code {:02X}", a[1])));
                }
                _ => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
        Err(Error::Timeout)
    }
}

#[async_trait]
impl Driver for Bromic {
    fn describe(&self) -> DeviceDescription {
        let mut caps = vec![
            Capability::Reads(Channel::Active),
            Capability::Accepts(Control::Switch),
        ];
        if self.cfg.rated_power.is_some() {
            caps.push(Capability::Reads(Channel::Power));
        }
        DeviceDescription {
            vendor: "Bromic".into(),
            model: "Heater (Smart Heat Link)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heater".into(),
                kind: AssetKind::Load,
                capabilities: caps,
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if !(1..=50).contains(&self.cfg.id_location) {
            return Err(Error::Config("ID location 1 to 50".into()));
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = vec![ChannelUpdate::new(
            "heater",
            Channel::Active,
            Value::Bool(self.level > 0.0),
            now,
        )];
        if let Some(w) = self.cfg.rated_power {
            out.push(ChannelUpdate::new(
                "heater",
                Channel::Power,
                Value::Power(Power::watts(w * self.level)),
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
        let button = match (self.dimmer(), on) {
            (false, true) | (true, true) => 1,
            (false, false) => 2,
            (true, false) => 8,
        };
        self.send(button).await?;
        self.level = if on { 1.0 } else { 0.0 };
        Ok(ApplyOutcome::Applied {
            read_back: Some(Value::Bool(on)),
        })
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
        let c = command(3, 8);
        assert_eq!(c, [0x54, 0, 3, 0, 8, (0x54 + 3 + 8) as u8]);
    }
}
