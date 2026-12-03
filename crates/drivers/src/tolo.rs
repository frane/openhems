//! TOLO steam bath and sauna controllers (TOLO App Box) over UDP port 51500.
//!
//! Messages are `AA AA`, command, value, payload, `55 55` and the XOR of all bytes before.
//! Command 97 (value 0x11, payload FF) answers the status: byte 0 power, 1 temperature,
//! 3 bits 0..1 heating state (0 heating, 1 inactive, 3 keeping). Command 99 (value 0x08)
//! answers the settings: byte 0 the target temperature. Command 14 switches the power (value
//! 0/1), command 4 sets the target temperature (35..60 °C); the answer payload 00 confirms.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToloConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    51500
}

pub fn message(cmd: u8, value: u8, payload: &[u8]) -> Vec<u8> {
    let mut m = vec![0xAA, 0xAA, cmd, value];
    m.extend_from_slice(payload);
    m.extend([0x55, 0x55]);
    let x = m.iter().fold(0u8, |a, b| a ^ b);
    m.push(x);
    m
}

/// (command, payload) of a valid answer.
pub fn answer(b: &[u8]) -> Option<(u8, &[u8])> {
    if b.len() < 7 || b[..2] != [0xAA, 0xAA] || b[b.len() - 3..b.len() - 1] != [0x55, 0x55] {
        return None;
    }
    let x = b[..b.len() - 1].iter().fold(0u8, |a, c| a ^ c);
    (x == b[b.len() - 1]).then(|| (b[2], &b[4..b.len() - 3]))
}

pub struct Tolo {
    cfg: ToloConfig,
}

impl Tolo {
    pub fn new(cfg: ToloConfig) -> Self {
        Self { cfg }
    }

    async fn ask(&self, cmd: u8, value: u8) -> Result<Vec<u8>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let s = tokio::net::UdpSocket::bind(("0.0.0.0", 0)).await.map_err(io)?;
        s.connect((self.cfg.host.trim(), self.cfg.port))
            .await
            .map_err(io)?;
        let m = message(cmd, value, &[0xFF]);
        let mut buf = [0u8; 4096];
        for _ in 0..3 {
            s.send(&m).await.map_err(io)?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            while let Ok(r) = tokio::time::timeout_at(deadline, s.recv(&mut buf)).await {
                let n = r.map_err(io)?;
                if let Some((c, p)) = answer(&buf[..n])
                    && c == cmd
                {
                    return Ok(p.to_vec());
                }
            }
        }
        Err(Error::Timeout)
    }
}

#[async_trait]
impl Driver for Tolo {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "TOLO".into(),
            model: "Steam bath / sauna (App Box)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "sauna".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Device)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Device)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.ask(97, 0x11).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.ask(97, 0x11).await?;
        if s.len() < 4 {
            return Err(Error::Protocol("TOLO: short status".into()));
        }
        let now = cx.now();
        Ok(vec![
            ChannelUpdate::new("sauna", Channel::SwitchState, Value::Bool(s[0] != 0), now),
            ChannelUpdate::new(
                "sauna",
                Channel::Active,
                Value::Bool(s[0] != 0 && s[3] & 3 == 0),
                now,
            ),
            ChannelUpdate::new(
                "sauna",
                Channel::Temperature(TempRole::Device),
                Value::Temperature(Temperature::celsius(f64::from(s[1]))),
                now,
            ),
        ])
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (cmd, value) = match c {
            Control::Switch => (14, u8::from(v.as_bool().unwrap_or(false))),
            Control::TemperatureSetpoint(TempRole::Device) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                (4, t.round().clamp(35.0, 60.0) as u8)
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        let r = self.ask(cmd, value).await?;
        if r != [0] {
            return Err(Error::Protocol("TOLO refused the setting".into()));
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
        let m = message(97, 0x11, &[0xFF]);
        assert_eq!(&m[..7], &[0xAA, 0xAA, 97, 0x11, 0xFF, 0x55, 0x55]);
        let reply = message(97, 0x11, &[1, 42, 61, 0]);
        assert_eq!(answer(&reply), Some((97, &[1u8, 42, 61, 0][..])));
        let mut bad = reply.clone();
        bad[5] ^= 1;
        assert_eq!(answer(&bad), None);
    }
}
