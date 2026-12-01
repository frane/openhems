//! SMA inverters over Speedwire (UDP 9522) without Modbus: sign in with the password of
//! the user group, then ask for spot AC power, DC power and total yield.
//!
//! Packet: `SMA\0`, `00 04 02 A0`, `00 00 00 01`, data length (u16 BE, from 0x6065 to
//! the end of the data), `00 10`, `60 65`, data words / 4, `A0`, destination (susy id
//! and serial, broadcast `FF…`), `00 01` (sign-in) or `00 00`, source susy id 0x0078 and
//! serial, `00 01`/`00 00`, error code and fragment (u16 LE each), packet id | 0x8000
//! (u16 LE), command (u32 LE), then the command's arguments and `00 00 00 00`.
//!
//! Sign-in: command 0xFFFD040C with group 7 (user), timeout 900 s, a time stamp and the
//! password, each character added to 0x88 over twelve bytes. Queries: command 0x51000200
//! (spot AC, LRI 0x263F), 0x53800200 (spot DC, 0x251E), 0x54000200 (yield, 0x2601) with
//! the first and last LRI. Answers carry the code at 42 and records from 54: code, time
//! stamp, values (u32 LE; 0x80000000 = no value; yield as u64 Wh).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};

const PORT: u16 = 9522;
const SRC_SUSY: u16 = 0x0078;
const SRC_SERIAL: u32 = 0x3A28_5A3F;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SmaSpeedwireConfig {
    pub host: String,
    /// Password of the user group (default 0000).
    #[serde(default = "pw")]
    pub password: String,
    /// Report DC power (hybrid inverters, where AC includes the battery).
    #[serde(default)]
    pub dc: bool,
}

fn pw() -> String {
    "0000".into()
}

pub struct SmaSpeedwire {
    cfg: SmaSpeedwireConfig,
    sock: Option<tokio::net::UdpSocket>,
    packet: u16,
}

/// The common header up to the command; `data` is everything from the command on.
pub fn packet(login: bool, packet_id: u16, data: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(0xA0);
    body.extend([0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    body.extend(if login { [0x00, 0x01] } else { [0x00, 0x00] });
    body.extend(SRC_SUSY.to_le_bytes());
    body.extend(SRC_SERIAL.to_le_bytes());
    body.extend(if login { [0x00, 0x01] } else { [0x00, 0x00] });
    body.extend([0, 0, 0, 0]);
    body.extend((packet_id | 0x8000).to_le_bytes());
    body.extend_from_slice(data);
    // Words of the data block, counted from the length byte itself.
    let words = (body.len() + 1) / 4;
    let mut p = b"SMA\0".to_vec();
    p.extend([0x00, 0x04, 0x02, 0xA0, 0x00, 0x00, 0x00, 0x01]);
    p.extend(((body.len() + 1 + 2) as u16).to_be_bytes());
    p.extend([0x00, 0x10, 0x60, 0x65]);
    p.push(words as u8);
    p.extend(body);
    p.extend([0, 0, 0, 0]);
    p
}

pub fn login_data(password: &str, now: u32) -> Vec<u8> {
    let mut d = Vec::new();
    d.extend(0xFFFD_040Cu32.to_le_bytes());
    d.extend(7u32.to_le_bytes());
    d.extend(900u32.to_le_bytes());
    d.extend(now.to_le_bytes());
    d.extend([0, 0, 0, 0]);
    let mut pw = [0x88u8; 12];
    for (i, c) in password.bytes().take(12).enumerate() {
        pw[i] = 0x88u8.wrapping_add(c);
    }
    d.extend(pw);
    d
}

pub fn query_data(command: u32, first: u32, last: u32) -> Vec<u8> {
    let mut d = command.to_le_bytes().to_vec();
    d.extend(first.to_le_bytes());
    d.extend(last.to_le_bytes());
    d
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// Records of an answer as (LRI without the type byte, first value as u32, as u64).
pub fn records(b: &[u8], size: usize) -> Vec<(u32, Option<u32>, Option<u64>)> {
    let mut out = Vec::new();
    let mut i = 54;
    while i + size <= b.len().saturating_sub(4) {
        let code = u32_at(b, i).unwrap_or(0) & 0x00FF_FF00;
        let v = u32_at(b, i + 8).filter(|v| *v != 0x8000_0000 && *v != 0xFFFF_FFFF);
        let v64 = b
            .get(i + 8..i + 16)
            .and_then(|s| s.try_into().ok())
            .map(u64::from_le_bytes)
            .filter(|v| *v != 0x8000_0000_0000_0000 && *v != u64::MAX);
        out.push((code, v, v64));
        i += size;
    }
    out
}

impl SmaSpeedwire {
    pub fn new(cfg: SmaSpeedwireConfig) -> Self {
        Self {
            cfg,
            sock: None,
            packet: 0,
        }
    }

    async fn exchange(&mut self, login: bool, data: &[u8]) -> Result<Vec<u8>> {
        if self.sock.is_none() {
            let s = tokio::net::UdpSocket::bind("0.0.0.0:0")
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            s.connect((self.cfg.host.as_str(), PORT))
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            self.sock = Some(s);
        }
        self.packet = (self.packet + 1) & 0x7FFF;
        let p = packet(login, self.packet, data);
        let sock = self.sock.as_ref().expect("set");
        sock.send(&p).await.map_err(|e| Error::Connect(e.to_string()))?;
        let mut buf = vec![0u8; 2048];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let n = tokio::time::timeout_at(deadline, sock.recv(&mut buf))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?;
            let b = &buf[..n];
            // Our packet id comes back; other traffic (energy meter multicast) is ignored.
            if b.len() >= 46
                && b.starts_with(b"SMA\0")
                && u16::from_le_bytes([b[40], b[41]]) & 0x7FFF == self.packet
            {
                let err = u16::from_le_bytes([b[36], b[37]]);
                if err != 0 {
                    return Err(Error::Device(format!("Speedwire error {err:#x}")));
                }
                return Ok(b.to_vec());
            }
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        let now = cx.now().as_second() as u32;
        let pw = self.cfg.password.clone();
        self.exchange(true, &login_data(&pw, now))
            .await
            .map_err(|e| match e {
                Error::Device(_) => Error::Config("SMA refused the user password".into()),
                e => e,
            })
            .map(|_| ())
    }
}

#[async_trait]
impl Driver for SmaSpeedwire {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "SMA".into(),
            model: "Inverter (Speedwire)".into(),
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

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.login(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        let power = if self.cfg.dc {
            let b = match self
                .exchange(false, &query_data(0x5380_0200, 0x0025_1E00, 0x0025_1EFF))
                .await
            {
                Ok(b) => b,
                Err(_) => {
                    self.login(cx).await?;
                    self.exchange(false, &query_data(0x5380_0200, 0x0025_1E00, 0x0025_1EFF))
                        .await?
                }
            };
            // One record per string.
            let rs = records(&b, 28);
            (!rs.is_empty()).then(|| rs.iter().filter_map(|r| r.1).map(f64::from).sum::<f64>())
        } else {
            let b = match self
                .exchange(false, &query_data(0x5100_0200, 0x0026_3F00, 0x0026_3FFF))
                .await
            {
                Ok(b) => b,
                Err(_) => {
                    self.login(cx).await?;
                    self.exchange(false, &query_data(0x5100_0200, 0x0026_3F00, 0x0026_3FFF))
                        .await?
                }
            };
            records(&b, 28).first().map(|r| r.1.map_or(0.0, f64::from))
        };
        if let Some(w) = power {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-w)),
                now,
            ));
        }
        if let Ok(b) = self
            .exchange(false, &query_data(0x5400_0200, 0x0026_0100, 0x0026_22FF))
            .await
            && let Some(wh) = records(&b, 16)
                .iter()
                .find(|r| r.0 == 0x0026_0100)
                .and_then(|r| r.2)
        {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::EnergyOut,
                Value::Energy(Energy::wh(wh as f64)),
                now,
            ));
        }
        Ok(out)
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
        // Sign out (command 0xFFFD010E).
        let _ = self
            .exchange(true, &[0x0E, 0x01, 0xFD, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF])
            .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_and_query_layout() {
        let p = packet(true, 4, &login_data("0000", 0x51CB_204C));
        assert_eq!(p.len(), 78);
        assert_eq!(&p[12..20], &[0x00, 0x3A, 0x00, 0x10, 0x60, 0x65, 0x0E, 0xA0]);
        assert_eq!(&p[40..46], &[0x04, 0x80, 0x0C, 0x04, 0xFD, 0xFF]);
        assert_eq!(&p[62..66], &[0xB8, 0xB8, 0xB8, 0xB8]);
        let q = packet(false, 1, &query_data(0x5100_0200, 0x0026_3F00, 0x0026_3FFF));
        assert_eq!(q.len(), 58);
        assert_eq!(&q[12..14], &[0x00, 0x26]);
        assert_eq!(q[18], 0x09);
        let mut ans = q.clone();
        ans.truncate(54);
        ans.extend([0x01, 0x3F, 0x26, 0x40, 0, 0, 0, 0]);
        ans.extend(1234u32.to_le_bytes());
        ans.extend([0u8; 16]);
        ans.extend([0, 0, 0, 0]);
        assert_eq!(records(&ans, 28)[0].1, Some(1234));
    }
}
