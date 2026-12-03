//! GoodWe Smart Energy Controller SEC1000 / SEC1000S over its TCP protocol (port 1234).
//!
//! A request is `00 <len> 01 01 <cmd> <sum>` with the 16-bit byte sum of everything after
//! the first two bytes, big endian. Telemetry is command `0x0B`; the answer's seventh byte
//! is the length of what follows. Counted from the answer's sixth byte: voltages L1..L3
//! at 5/9/13 (i32, 0.1 V), currents at 17/21/25 (i32, 0.01 A), power per phase at
//! 29/33/37 (i32, W), meter power at 41 (i32, W, + fed into the grid), inverter power
//! at 45 (i32, W).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const PORT: u16 = 1234;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GoodweSec1000Config {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    PORT
}

/// Telemetry request.
pub const TELEMETRY: [u8; 7] = [0x00, 0x05, 0x01, 0x01, 0x0B, 0x00, 0x0D];

/// Checks the byte sum at the end of an answer (from its sixth byte on).
pub fn checked(p: &[u8]) -> bool {
    if p.len() < 4 {
        return false;
    }
    let sum = p[2..p.len() - 2]
        .iter()
        .fold(0u16, |s, b| s.wrapping_add(u16::from(*b)));
    sum.to_be_bytes() == [p[p.len() - 2], p[p.len() - 1]]
}

fn i32_at(p: &[u8], at: usize) -> Option<f64> {
    Some(f64::from(i32::from_be_bytes(p.get(at..at + 4)?.try_into().ok()?)))
}

/// Channel updates from a telemetry answer (from its sixth byte on).
pub fn updates(p: &[u8], now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    for (i, ph) in Phase::ALL.iter().enumerate() {
        if let Some(v) = i32_at(p, 5 + 4 * i) {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::PhaseVoltage(*ph),
                Value::Number(v * 0.1),
                now,
            ));
        }
    }
    if let Some(w) = i32_at(p, 41) {
        out.push(ChannelUpdate::new(
            "grid",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        ));
    }
    if let Some(w) = i32_at(p, 45) {
        out.push(ChannelUpdate::new(
            "inverter",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        ));
    }
    out
}

pub struct GoodweSec1000 {
    cfg: GoodweSec1000Config,
}

impl GoodweSec1000 {
    pub fn new(cfg: GoodweSec1000Config) -> Self {
        Self { cfg }
    }

    async fn exchange(&self, req: &[u8]) -> Result<Vec<u8>> {
        let io = async {
            let mut s = TcpStream::connect((self.cfg.host.trim(), self.cfg.port)).await?;
            s.write_all(req).await?;
            let mut head = [0u8; 7];
            s.read_exact(&mut head).await?;
            let mut rest = vec![0u8; usize::from(head[6])];
            s.read_exact(&mut rest).await?;
            let mut p = head[5..].to_vec();
            p.extend_from_slice(&rest);
            Ok::<_, std::io::Error>(p)
        };
        let p = tokio::time::timeout(Duration::from_secs(10), io)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        if !checked(&p) {
            return Err(Error::Protocol("SEC1000: checksum mismatch".into()));
        }
        Ok(p)
    }
}

#[async_trait]
impl Driver for GoodweSec1000 {
    fn describe(&self) -> DeviceDescription {
        let mut grid = vec![Capability::Reads(Channel::Power)];
        for p in Phase::ALL {
            grid.push(Capability::Reads(Channel::PhaseVoltage(p)));
        }
        DeviceDescription {
            vendor: "GoodWe".into(),
            model: "SEC1000".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: grid,
                },
                AssetDescription {
                    key: "inverter".into(),
                    kind: AssetKind::Inverter,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.exchange(&TELEMETRY).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let p = self.exchange(&TELEMETRY).await?;
        Ok(updates(&p, cx.now()))
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry() {
        assert!(checked(&TELEMETRY));
        // Bytes 5.. of an answer: two header bytes, three more, then the values.
        let mut p = vec![0x0B, 49, 0, 0, 0];
        for v in [2300i32, 2310, 2290, 500, 510, 490, 1100, 1150, 1050, 3300, 5000] {
            p.extend_from_slice(&v.to_be_bytes());
        }
        let sum = p[2..].iter().fold(0u16, |s, b| s.wrapping_add(u16::from(*b)));
        p.extend_from_slice(&sum.to_be_bytes());
        assert!(checked(&p));
        let u = updates(&p, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Number(230.0));
        assert_eq!(u[3].value, Value::Power(Power::watts(-3300.0)));
        assert_eq!(u[4].value, Value::Power(Power::watts(-5000.0)));
    }
}
