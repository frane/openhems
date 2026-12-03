//! Haier air conditioners on the SmartAir2 app with a plain-text Wi-Fi module, over the
//! local network (TCP port 56800).
//!
//! Every message is an 80-byte envelope (bytes 2..4: 0x2714 out, 0x2715 in; 40..52 the
//! module's MAC in ASCII; 75 a sequence number; 79 the payload length) and a frame
//! `FF FF, length, flags, 5 × 0, type, sub-command, data, sum of the bytes after FF FF`.
//! `4D 01` asks for the status; the answer (type 0x02 or 0x06) carries the status block
//! from byte 12 (with flag 0x40 a 2-byte CRC follows it).
//!
//! Two generations: V2 blocks are 12 big-endian words (0 room temperature, 5 mode, 6 fan,
//! 8 bit 0 power, 11 set point − 16), set with `4D 5F` and a 24-byte block; V3 blocks are
//! bytes (0 set point − 16, 2 mode and fan nibbles, 5 bit 0 power, 10 room temperature × 2),
//! set with `60 01` and the first 10 bytes of the status block.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PORT: u16 = 56800;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HaierSmartAir2Config {
    pub host: String,
    /// MAC address of the Wi-Fi module.
    pub mac_address: String,
    /// `v2` (word layout) or `v3` (byte layout).
    #[serde(default = "v3")]
    pub generation: String,
}

fn v3() -> String {
    "v3".into()
}

pub fn frame(ftype: u8, sub: [u8; 2], data: &[u8]) -> Vec<u8> {
    let mut body = vec![(8 + 2 + data.len()) as u8, 0, 0, 0, 0, 0, 0, ftype];
    body.extend(sub);
    body.extend(data);
    let sum = body.iter().fold(0u8, |a, b| a.wrapping_add(*b));
    let mut f = vec![0xFF, 0xFF];
    f.extend(body);
    f.push(sum);
    f
}

/// The status block of a frame.
pub fn block(f: &[u8]) -> Option<&[u8]> {
    if f.len() < 12 || f[0] != 0xFF || f[1] != 0xFF {
        return None;
    }
    let crc = if f[3] & 0x40 != 0 { 2 } else { 0 };
    let end = (2 + f[2] as usize).checked_sub(crc)?;
    f.get(12..end)
}

fn envelope(payload: &[u8], mac: &str, seq: u8) -> Vec<u8> {
    let mut env = vec![0u8; 80];
    env[2..4].copy_from_slice(&0x2714u16.to_be_bytes());
    env[40..52].copy_from_slice(mac.as_bytes());
    env[75] = seq;
    env[79] = payload.len() as u8;
    env.extend(payload);
    env
}

/// (power, set point, room temperature) of a status block.
pub fn decode(v3: bool, d: &[u8]) -> Option<(bool, f64, Option<f64>)> {
    if v3 {
        if d.len() < 10 {
            return None;
        }
        let room = d.get(10).filter(|t| **t > 10).map(|t| f64::from(*t) / 2.0);
        Some((d[5] & 1 != 0, f64::from(d[0]) + 16.0, room))
    } else {
        let w: Vec<u16> = d
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        if w.len() < 12 {
            return None;
        }
        Some((w[8] & 1 != 0, f64::from(w[11]) + 16.0, Some(f64::from(w[0]))))
    }
}

/// The set frame after changing power and/or set point.
pub fn encode(v3: bool, d: &[u8], power: Option<bool>, setpoint: Option<f64>) -> Vec<u8> {
    if v3 {
        let mut b = [0u8; 10];
        for (i, x) in d.iter().take(10).enumerate() {
            b[i] = *x;
        }
        if let Some(t) = setpoint {
            b[0] = ((t.round() as i64 - 16) & 0xFF) as u8;
        }
        if let Some(p) = power {
            b[5] = if p { b[5] | 1 } else { b[5] & !1 };
        }
        return frame(0x01, [0x60, 0x01], &b);
    }
    let w = |i: usize| {
        d.get(i * 2..i * 2 + 2)
            .map_or(0, |c| u16::from_be_bytes([c[0], c[1]]))
    };
    let mut blk = [0u8; 24];
    let target = setpoint.unwrap_or(f64::from(w(11)) + 16.0);
    let on = power.unwrap_or(w(8) & 1 != 0);
    blk[10..12].copy_from_slice(&w(5).to_be_bytes());
    blk[12..14].copy_from_slice(&w(6).to_be_bytes());
    blk[14..16].copy_from_slice(&w(7).to_be_bytes());
    blk[16..18].copy_from_slice(&u16::from(on).to_be_bytes());
    blk[18..20].copy_from_slice(&w(9).to_be_bytes());
    blk[20..22].copy_from_slice(&w(10).to_be_bytes());
    blk[22..24].copy_from_slice(&((target.round() as i64 - 16).max(0) as u16).to_be_bytes());
    frame(0x01, [0x4D, 0x5F], &blk)
}

pub struct HaierSmartAir2 {
    cfg: HaierSmartAir2Config,
    seq: u8,
    last: Vec<u8>,
}

impl HaierSmartAir2 {
    pub fn new(cfg: HaierSmartAir2Config) -> Self {
        Self {
            cfg,
            seq: 0,
            last: Vec::new(),
        }
    }

    fn v3(&self) -> bool {
        !self.cfg.generation.trim().eq_ignore_ascii_case("v2")
    }

    fn mac(&self) -> Result<String> {
        let m: String = self
            .cfg
            .mac_address
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_uppercase();
        if m.len() != 12 {
            return Err(Error::Config("the MAC address needs 12 hex digits".into()));
        }
        Ok(m)
    }

    /// Sends a frame and waits for the next status block.
    async fn exchange(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        let mac = self.mac()?;
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::TcpStream::connect((self.cfg.host.trim(), PORT)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(io)?;
        self.seq = self.seq.wrapping_add(1);
        s.write_all(&envelope(payload, &mac, self.seq))
            .await
            .map_err(io)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let mut head = [0u8; 80];
            tokio::time::timeout_at(deadline, s.read_exact(&mut head))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            let mut p = vec![0u8; head[79] as usize];
            tokio::time::timeout_at(deadline, s.read_exact(&mut p))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if u16::from_be_bytes([head[2], head[3]]) == 0x2715
                && p.len() >= 12
                && (p[9] == 0x02 || p[9] == 0x06)
                && let Some(b) = block(&p)
            {
                self.last = b.to_vec();
                return Ok(self.last.clone());
            }
        }
    }
}

#[async_trait]
impl Driver for HaierSmartAir2 {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Haier".into(),
            model: "Air conditioner (SmartAir2)".into(),
            serial: Some(self.cfg.mac_address.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "aircon".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.exchange(&frame(0x01, [0x4D, 0x01], &[])).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let b = self.exchange(&frame(0x01, [0x4D, 0x01], &[])).await?;
        let (on, _, room) =
            decode(self.v3(), &b).ok_or_else(|| Error::Protocol("Haier: short status".into()))?;
        let now = cx.now();
        let mut out = vec![ChannelUpdate::new(
            "aircon",
            Channel::SwitchState,
            Value::Bool(on),
            now,
        )];
        if let Some(t) = room {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::Temperature(TempRole::Room),
                Value::Temperature(Temperature::celsius(t)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let b = self.exchange(&frame(0x01, [0x4D, 0x01], &[])).await?;
        let f = match c {
            Control::Switch => encode(self.v3(), &b, Some(v.as_bool().unwrap_or(false)), None),
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                encode(self.v3(), &b, None, Some(t.clamp(16.0, 30.0)))
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.exchange(&f).await?;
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
        let poll = frame(0x01, [0x4D, 0x01], &[]);
        assert_eq!(poll, vec![0xFF, 0xFF, 10, 0, 0, 0, 0, 0, 0, 1, 0x4D, 0x01, 0x59]);
        // V3 status: set point 24, cool/high, power on, room 22.5 °C.
        let data = [8, 0, 0x21, 0, 0, 1, 0, 0, 0, 0, 45];
        let f = frame(0x02, [0x6D, 0x01], &data);
        let b = block(&f[..f.len() - 1]).map(<[u8]>::to_vec);
        assert!(b.is_some());
        assert_eq!(decode(true, &data), Some((true, 24.0, Some(22.5))));
        let set = encode(true, &data, Some(false), Some(21.0));
        assert_eq!(&set[12..22], &[5, 0, 0x21, 0, 0, 0, 0, 0, 0, 0]);
    }
}
