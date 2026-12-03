//! APsystems ECU gateways (ECU-R, ECU-B, ECU-C) for APsystems micro inverters: a query
//! over TCP port 8899 (`APS1100160001END`) returns a binary record with the ECU id, the
//! lifetime energy (0.1 kWh) and the present power (W) of all inverters together.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApsystemsEcuConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    8899
}

const QUERY: &[u8] = b"APS1100160001END\n";

pub struct ApsystemsEcu {
    cfg: ApsystemsEcuConfig,
}

/// Power (W) and lifetime energy (Wh) from an ECU answer.
pub fn parse(d: &[u8]) -> Option<(f64, f64)> {
    // "APS" header, then the command echo "0001" at 9.
    if d.len() < 35 || &d[..3] != b"APS" || &d[9..13] != b"0001" {
        return None;
    }
    let be = |i: usize| u32::from_be_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
    let lifetime_kwh = f64::from(be(27)) / 10.0;
    let power_w = f64::from(be(31));
    Some((power_w, lifetime_kwh * 1000.0))
}

impl ApsystemsEcu {
    pub fn new(cfg: ApsystemsEcuConfig) -> Self {
        Self { cfg }
    }

    async fn query(&self) -> Result<Vec<u8>> {
        let addr = format!("{}:{}", self.cfg.host, self.cfg.port);
        let mut s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&addr))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        s.write_all(QUERY)
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut buf = vec![0u8; 1024];
        let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        buf.truncate(n);
        Ok(buf)
    }
}

#[async_trait]
impl Driver for ApsystemsEcu {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "APsystems".into(),
            model: "ECU".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyOut),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self.query().await?;
        let (w, wh) = parse(&d).ok_or_else(|| Error::Protocol("unexpected ECU answer".into()))?;
        let now = cx.now();
        Ok(vec![
            ChannelUpdate::new("pv", Channel::Power, Value::Power(Power::watts(-w)), now),
            ChannelUpdate::new("pv", Channel::EnergyOut, Value::Energy(Energy::wh(wh)), now),
        ])
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        _value: &Value,
    ) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{control}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_power_and_energy() {
        let mut d = b"APS110124000121600010203040".to_vec();
        d.extend_from_slice(&123_456u32.to_be_bytes()); // 12345.6 kWh at 27
        d.extend_from_slice(&1_850u32.to_be_bytes()); // 1850 W at 31
        d.extend_from_slice(&[0; 20]);
        let (w, wh) = super::parse(&d).unwrap();
        assert_eq!(w, 1850.0);
        assert_eq!(wh, 12_345_600.0);
        assert!(super::parse(b"nonsense").is_none());
    }
}
