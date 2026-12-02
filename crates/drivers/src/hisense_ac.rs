//! Hisense air conditioners with the AEH-W4A1 Wi-Fi module on the local network (TCP 8888).
//! One packet per connection: the module answers a status request (type 102, sub type 0)
//! with a 16-byte header followed by data bits; bit 21 (counted from 1, most significant
//! bit first) is the run state, byte 5 of the data the indoor temperature (°C, or °F while
//! bit 87 is set). The
//! fixed on and off packets switch the unit.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const STATUS: [u8; 21] = [
    0xF4, 0xF5, 0x00, 0x40, 0x0C, 0x00, 0x00, 0x01, 0x01, 0xFE, 0x01, 0x00, 0x00, 0x66, 0x00, 0x00, 0x00,
    0x01, 0xB3, 0xF4, 0xFB,
];
const ON: [u8; 50] = [
    0xF4, 0xF5, 0x00, 0x40, 0x29, 0x00, 0x00, 0x01, 0x01, 0xFE, 0x01, 0x00, 0x00, 0x65, 0x00, 0x00, 0x00,
    0x00, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0xDF, 0xF4, 0xFB,
];
const OFF: [u8; 50] = [
    0xF4, 0xF5, 0x00, 0x40, 0x29, 0x00, 0x00, 0x01, 0x01, 0xFE, 0x01, 0x00, 0x00, 0x65, 0x00, 0x00, 0x00,
    0x01, 0x04, 0x00, 0x00, 0x00, 0x00, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x55,
    0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x31, 0xF4, 0xFB,
];
const STATUS_ANSWER: [u8; 16] = [
    0xF4, 0xF5, 0x01, 0x40, 0x49, 0x01, 0x00, 0xFE, 0x01, 0x01, 0x01, 0x01, 0x00, 0x66, 0x00, 0x01,
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HisenseAcConfig {
    pub host: String,
}

pub struct HisenseAc {
    cfg: HisenseAcConfig,
}

/// Run state and indoor temperature from a status answer.
pub fn status(b: &[u8]) -> Option<(bool, f64)> {
    let start = b.windows(16).position(|w| w == STATUS_ANSWER)? + 16;
    let d = b.get(start..)?;
    let raw = f64::from(*d.get(4)?);
    // Bit 87: the unit shows Fahrenheit, and so does the temperature.
    let c = if d.get(10).is_some_and(|x| x & 0x02 != 0) {
        (raw - 32.0) / 1.8
    } else {
        raw
    };
    Some((d.get(2)? & 0x08 != 0, c))
}

impl HisenseAc {
    pub fn new(cfg: HisenseAcConfig) -> Self {
        Self { cfg }
    }

    async fn exchange(&self, packet: &[u8]) -> Result<Vec<u8>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio::time::timeout(
            Duration::from_secs(3),
            TcpStream::connect((self.cfg.host.trim(), 8888)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(io)?;
        s.write_all(packet).await.map_err(io)?;
        let mut buf = vec![0u8; 128];
        let n = tokio::time::timeout(Duration::from_secs(3), s.read(&mut buf))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(io)?;
        buf.truncate(n);
        Ok(buf)
    }
}

#[async_trait]
impl Driver for HisenseAc {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Hisense".into(),
            model: "Air conditioner (AEH-W4A1)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "ac".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Temperature(openhems_model::TempRole::Room)),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.exchange(&STATUS).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let b = self.exchange(&STATUS).await?;
        let (on, t) = status(&b).ok_or_else(|| Error::Protocol("unexpected answer".into()))?;
        let now = cx.now();
        Ok(vec![
            ChannelUpdate::new("ac", Channel::SwitchState, Value::Bool(on), now),
            ChannelUpdate::new(
                "ac",
                Channel::Temperature(openhems_model::TempRole::Room),
                Value::Temperature(openhems_units::Temperature::celsius(t)),
                now,
            ),
        ])
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let p: &[u8] = if v.as_bool().unwrap_or(false) { &ON } else { &OFF };
        self.exchange(p).await?;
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
    fn reads_the_status() {
        let mut b = STATUS_ANSWER.to_vec();
        b.extend_from_slice(&[0x02, 0x00, 0x18, 0x00, 23, 0, 0, 0]);
        assert_eq!(status(&b), Some((true, 23.0)));
        b[18] = 0x10;
        assert_eq!(status(&b), Some((false, 23.0)));
    }
}
