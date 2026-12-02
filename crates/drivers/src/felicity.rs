//! Felicity Solar batteries with the WiFi module on the local network: plain TCP on port
//! 53970, the ASCII command `wifilocalMonitor:get dev real infor`, the answer is one JSON
//! object (it never nests braces, so it ends at the first `}`), acknowledged with `.`.
//!
//! `BattList[0][0]` voltage (mV), `BattList[1][0]` current (0.1 A), `BatsocList[0][0]` state
//! of charge (0.01 %), `Bstate` bit 13 charging, bit 12 discharging.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FelicityConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    53970
}

pub struct Felicity {
    cfg: FelicityConfig,
}

fn cell(d: &Json, key: &str, row: usize, col: usize) -> Option<f64> {
    d.get(key)?.get(row)?.get(col)?.as_f64()
}

/// Channel updates from the battery's answer.
pub fn updates(d: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    if let (Some(mv), Some(da)) = (cell(d, "BattList", 0, 0), cell(d, "BattList", 1, 0)) {
        let w = (mv / 1000.0 * da / 10.0).abs();
        let state = d.get("Bstate").and_then(Json::as_i64).unwrap_or(0);
        let signed = if state & (1 << 13) != 0 {
            w
        } else if state & (1 << 12) != 0 {
            -w
        } else {
            0.0
        };
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(signed)),
            now,
        ));
    }
    if let Some(s) = cell(d, "BatsocList", 0, 0) {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Soc,
            Value::Soc(Soc::percent(s / 100.0)),
            now,
        ));
    }
    out
}

impl Felicity {
    pub fn new(cfg: FelicityConfig) -> Self {
        Self { cfg }
    }

    async fn query(&self) -> Result<Json> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let addr = format!("{}:{}", self.cfg.host, self.cfg.port);
        let mut s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&addr))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(io)?;
        s.write_all(b"wifilocalMonitor:get dev real infor")
            .await
            .map_err(io)?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while !buf.contains(&b'}') {
            let n = tokio::time::timeout_at(deadline, s.read(&mut chunk))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let _ = s.write_all(b".").await;
        let start = buf
            .iter()
            .position(|&b| b == b'{')
            .ok_or_else(|| Error::Protocol("no JSON".into()))?;
        let end = buf
            .iter()
            .position(|&b| b == b'}')
            .ok_or_else(|| Error::Protocol("no JSON".into()))?;
        serde_json::from_slice(&buf[start..=end]).map_err(|e| Error::Protocol(e.to_string()))
    }
}

#[async_trait]
impl Driver for Felicity {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Felicity Solar".into(),
            model: "Battery (WiFi module)".into(),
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
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self.query().await?;
        Ok(updates(&d, cx.now()))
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
    fn reads_the_battery() {
        let d = serde_json::json!({"BattList": [[52100], [-150]], "BatsocList": [[8650, 1000, 314000]], "Bstate": 4096});
        let u = updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-781.5)));
        assert_eq!(u[1].value, Value::Soc(Soc::percent(86.5)));
    }
}
