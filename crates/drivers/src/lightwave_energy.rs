//! LightwaveRF energy monitor through the Lightwave Link hub's UDP broadcasts.
//!
//! The hub broadcasts to port 9761; meter readings are `*!` followed by JSON with
//! `"fn": "meterData"`, `cUse` (current use, W) and `todUse` (today, Wh).

use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio::net::UdpSocket;

pub const PORT: u16 = 9761;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LightwaveEnergyConfig {
    /// Only packets from this hub (optional).
    #[serde(default)]
    pub host: Option<String>,
}

/// Current use (W) of a meter packet.
pub fn current_use(packet: &[u8]) -> Option<f64> {
    let v: Json = serde_json::from_slice(packet.get(2..)?).ok()?;
    if v.get("fn").and_then(Json::as_str) != Some("meterData") {
        return None;
    }
    let u = v.get("cUse")?;
    u.as_f64().or_else(|| u.as_str()?.trim().parse().ok())
}

pub struct LightwaveEnergy {
    cfg: LightwaveEnergyConfig,
    sock: Option<UdpSocket>,
    watts: Option<f64>,
}

impl LightwaveEnergy {
    pub fn new(cfg: LightwaveEnergyConfig) -> Self {
        Self {
            cfg,
            sock: None,
            watts: None,
        }
    }

    fn bind(&mut self) -> Result<()> {
        if self.sock.is_some() {
            return Ok(());
        }
        // Other listeners (the Lightwave app, other integrations) share the port.
        let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)
            .map_err(|e| Error::Connect(e.to_string()))?;
        s.set_reuse_address(true).ok();
        #[cfg(unix)]
        s.set_reuse_port(true).ok();
        s.set_broadcast(true).ok();
        s.set_nonblocking(true)
            .map_err(|e| Error::Connect(e.to_string()))?;
        let addr: SocketAddr = ([0, 0, 0, 0], PORT).into();
        s.bind(&addr.into())
            .map_err(|e| Error::Connect(format!("UDP port {PORT}: {e}")))?;
        let std: std::net::UdpSocket = s.into();
        self.sock = Some(UdpSocket::from_std(std).map_err(|e| Error::Connect(e.to_string()))?);
        Ok(())
    }
}

#[async_trait]
impl Driver for LightwaveEnergy {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "LightwaveRF".into(),
            model: "Energy monitor (Link hub)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.bind()
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.bind()?;
        let sock = self.sock.as_ref().expect("bound");
        let mut buf = [0u8; 1024];
        // Take everything queued, keep the newest reading.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while let Ok(Ok((n, from))) = tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
            if let Some(h) = &self.cfg.host
                && from.ip().to_string() != h.trim()
            {
                continue;
            }
            if let Some(w) = current_use(&buf[..n]) {
                self.watts = Some(w);
            }
        }
        Ok(self
            .watts
            .map(|w| {
                vec![ChannelUpdate::new(
                    "meter",
                    Channel::Power,
                    Value::Power(Power::watts(w)),
                    cx.now(),
                )]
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
        Duration::from_secs(10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets() {
        let p = br#"*!{"trans":1,"mac":"20:3B:85","time":1764590400,"prod":"pwrMtr","serial":"9EDA","router":"4F0500","type":"energy","cUse":512,"todUse":7134,"fn":"meterData"}"#;
        assert_eq!(current_use(p), Some(512.0));
        assert_eq!(current_use(br#"*!{"fn":"statusPush"}"#), None);
    }
}
