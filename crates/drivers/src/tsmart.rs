//! T-Smart immersion heater thermostats over their local UDP protocol (port 1337).
//!
//! A request is a command byte, two sub bytes, the arguments and a checksum: the XOR of
//! all bytes before it, XOR 0x55. Status (0xF1) answers, little endian: power (1 byte),
//! set temperature (u16, 0.1 °C), mode, upper temperature (u16, 0.1 °C), relay, smart
//! state, lower temperature (u16, 0.1 °C), 16 bytes of error flags, checksum. 0xF2 with
//! power, set temperature (u16, 0.1 °C) and mode sets them. Requests go from and to port
//! 1337.

use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;

pub const PORT: u16 = 1337;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TSmartConfig {
    pub host: String,
}

/// Fills in the checksum (last byte).
pub fn seal(mut m: Vec<u8>) -> Vec<u8> {
    let n = m.len() - 1;
    m[n] = m[..n].iter().fold(0u8, |s, b| s ^ b) ^ 0x55;
    m
}

pub fn valid(a: &[u8]) -> bool {
    a.len() >= 2 && a[..a.len() - 1].iter().fold(0u8, |s, b| s ^ b) ^ 0x55 == a[a.len() - 1]
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Status {
    pub power: bool,
    pub setpoint: f64,
    pub mode: u8,
    pub upper: f64,
    pub relay: bool,
    pub lower: f64,
}

pub fn status(a: &[u8]) -> Option<Status> {
    if a.len() != 30 || a[0] != 0xF1 || !valid(a) {
        return None;
    }
    let u = |i: usize| f64::from(u16::from_le_bytes([a[i], a[i + 1]])) / 10.0;
    Some(Status {
        power: a[3] != 0,
        setpoint: u(4),
        mode: a[6],
        upper: u(7),
        relay: a[9] != 0,
        lower: u(11),
    })
}

pub struct TSmart {
    cfg: TSmartConfig,
    last: Option<Status>,
}

impl TSmart {
    pub fn new(cfg: TSmartConfig) -> Self {
        Self { cfg, last: None }
    }

    async fn request(&self, m: Vec<u8>, len: usize) -> Result<Vec<u8>> {
        let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)
            .map_err(|e| Error::Connect(e.to_string()))?;
        s.set_reuse_address(true).ok();
        s.set_nonblocking(true)
            .map_err(|e| Error::Connect(e.to_string()))?;
        let local: SocketAddr = ([0, 0, 0, 0], PORT).into();
        s.bind(&local.into())
            .map_err(|e| Error::Connect(format!("UDP port {PORT}: {e}")))?;
        let sock = UdpSocket::from_std(s.into()).map_err(|e| Error::Connect(e.to_string()))?;
        sock.connect((self.cfg.host.trim(), PORT))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let m = seal(m);
        let mut buf = [0u8; 512];
        for _ in 0..2 {
            sock.send(&m).await.map_err(|e| Error::Connect(e.to_string()))?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while let Ok(Ok(n)) = tokio::time::timeout_at(deadline, sock.recv(&mut buf)).await {
                let a = &buf[..n];
                if n == len && a[..3] == m[..3] && valid(a) {
                    return Ok(a.to_vec());
                }
            }
        }
        Err(Error::Timeout)
    }

    async fn status(&mut self) -> Result<Status> {
        let a = self.request(vec![0xF1, 0, 0, 0], 30).await?;
        let s = status(&a).ok_or_else(|| Error::Protocol("T-Smart: unexpected status".into()))?;
        self.last = Some(s);
        Ok(s)
    }

    async fn set(&mut self, power: bool, setpoint: f64, mode: u8) -> Result<()> {
        let sp = ((setpoint * 10.0).round() as u16).to_le_bytes();
        self.request(vec![0xF2, 0, 0, u8::from(power), sp[0], sp[1], mode, 0], 4)
            .await
            .map(|_| ())
    }
}

#[async_trait]
impl Driver for TSmart {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "T-Smart".into(),
            model: "Immersion heater thermostat".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heater".into(),
                kind: AssetKind::HeatingRod,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::HotWater)),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.status().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.status().await?;
        let now = cx.now();
        Ok(vec![
            ChannelUpdate::new("heater", Channel::Active, Value::Bool(s.relay), now),
            ChannelUpdate::new(
                "heater",
                Channel::Temperature(TempRole::HotWater),
                Value::Temperature(Temperature::celsius((s.upper + s.lower) / 2.0)),
                now,
            ),
        ])
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let s = match self.last {
            Some(s) => s,
            None => self.status().await?,
        };
        match c {
            Control::Switch => self.set(v.as_bool().unwrap_or(false), s.setpoint, s.mode).await?,
            Control::TemperatureSetpoint(_) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                self.set(s.power, t, s.mode).await?;
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
        self.last = None;
        Ok(ApplyOutcome::Applied { read_back: None })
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
        let r = seal(vec![0xF1, 0, 0, 0]);
        assert_eq!(r, vec![0xF1, 0, 0, 0xF1 ^ 0x55]);
        let mut a = vec![0xF1, 0, 0, 1, 0x58, 0x02, 0, 0x2C, 0x02, 1, 1, 0x22, 0x02];
        a.extend([0u8; 16]);
        a.push(0);
        let a = seal(a);
        let s = status(&a).unwrap();
        assert_eq!(s.setpoint, 60.0);
        assert_eq!(s.upper, 55.6);
        assert_eq!(s.lower, 54.6);
        assert!(s.relay);
    }
}
