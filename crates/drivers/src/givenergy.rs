//! GivEnergy hybrid and AC-coupled inverters (single phase) through the WiFi or Ethernet
//! data adapter on TCP port 8899. The adapter speaks Modbus TCP with its own envelope:
//! transaction id `YY`, a length one byte longer than usual, function 2 ("transparent")
//! carrying adapter serial, padding, slave address, the Modbus function, the register range
//! and a Modbus CRC. It sends a heartbeat (function 1) every few minutes that must be
//! echoed.
//!
//! Input registers 0 to 59 of slave 0x31: PV power 18 and 20 (W), grid 30 (W, positive is
//! export), battery 52 (W, positive is discharge), state of charge 59 (%). Hold uses the
//! battery pause mode, holding register 318 (2 = no discharge, 0 = normal), written to
//! slave 0x11.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::modbus::crc16_modbus;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GivEnergyConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    8899
}

const READ_SLAVE: u8 = 0x31;
const WRITE_SLAVE: u8 = 0x11;
const PAUSE_MODE: u16 = 318;
/// Any ten characters: the adapter ignores the serial of a client.
const CLIENT_SERIAL: &[u8; 10] = b"AB1234G567";

pub struct GivEnergy {
    cfg: GivEnergyConfig,
}

/// A transparent request: read (`func` 3 or 4, `b` the count) or write (6, `b` the value).
pub fn request(slave: u8, func: u8, a: u16, b: u16) -> Vec<u8> {
    let mut inner = CLIENT_SERIAL.to_vec();
    inner.extend_from_slice(&8u64.to_be_bytes());
    let mut body = vec![slave, func];
    body.extend_from_slice(&a.to_be_bytes());
    body.extend_from_slice(&b.to_be_bytes());
    let crc = crc16_modbus(&body).to_le_bytes();
    inner.extend_from_slice(&body);
    inner.extend_from_slice(&crc);
    let mut f = vec![0x59, 0x59, 0x00, 0x01];
    f.extend_from_slice(&((inner.len() + 2) as u16).to_be_bytes());
    f.extend_from_slice(&[0x01, 0x02]);
    f.extend_from_slice(&inner);
    f
}

/// One frame from the start of `buf`: (function, payload after uid and function, length).
fn frame(buf: &[u8]) -> Option<(u8, &[u8], usize)> {
    if buf.len() < 8 || buf[..4] != [0x59, 0x59, 0x00, 0x01] {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([buf[4], buf[5]]));
    let total = 6 + len;
    (len >= 2 && buf.len() >= total).then(|| (buf[7], &buf[8..total], total))
}

/// The registers of a transparent response: (Modbus function, base, values).
pub fn response(p: &[u8]) -> Option<(u8, u16, Vec<u16>)> {
    // serial 10, padding 8, slave 1, function 1, inverter serial 10, base 2, count 2.
    if p.len() < 34 {
        return None;
    }
    let func = p[19];
    if func & 0x80 != 0 {
        return None;
    }
    let base = u16::from_be_bytes([p[30], p[31]]);
    if func == 6 {
        return Some((func, base, vec![u16::from_be_bytes([p[32], p[33]])]));
    }
    let n = usize::from(u16::from_be_bytes([p[32], p[33]]));
    let vals = p.get(34..34 + 2 * n)?;
    Some((
        func,
        base,
        vals.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect(),
    ))
}

/// The answer to a heartbeat: the adapter type echoed.
fn heartbeat_reply(p: &[u8]) -> Vec<u8> {
    let mut f = vec![0x59, 0x59, 0x00, 0x01, 0x00, 0x0d, 0x01, 0x01];
    f.extend_from_slice(CLIENT_SERIAL);
    f.push(p.get(10).copied().unwrap_or(0));
    f
}

/// Channel updates from input registers 0 to 59.
pub fn updates(r: &[u16], now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let s = |i: usize| f64::from(r[i] as i16);
    let u = |i: usize| f64::from(r[i]);
    if r.len() < 60 {
        return Vec::new();
    }
    vec![
        ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-(u(18) + u(20)))),
            now,
        ),
        ChannelUpdate::new("grid", Channel::Power, Value::Power(Power::watts(-s(30))), now),
        ChannelUpdate::new("battery", Channel::Power, Value::Power(Power::watts(-s(52))), now),
        ChannelUpdate::new("battery", Channel::Soc, Value::Soc(Soc::percent(u(59))), now),
    ]
}

impl GivEnergy {
    pub fn new(cfg: GivEnergyConfig) -> Self {
        Self { cfg }
    }

    /// Sends a request and waits for the response to the same function and register.
    async fn exchange(&self, req: Vec<u8>, func: u8, base: u16) -> Result<Vec<u16>> {
        let addr = format!("{}:{}", self.cfg.host, self.cfg.port);
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&addr))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(io)?;
        s.write_all(&req).await.map_err(io)?;
        let mut buf = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        let mut chunk = [0u8; 512];
        loop {
            // Skip anything before the next frame start.
            if let Some(i) = buf.windows(4).position(|w| w == [0x59, 0x59, 0x00, 0x01]) {
                buf.drain(..i);
            }
            while let Some((f, p, n)) = frame(&buf) {
                if f == 1 {
                    let reply = heartbeat_reply(p);
                    s.write_all(&reply).await.map_err(io)?;
                } else if let Some((rf, rb, v)) = response(p)
                    && rf == func
                    && rb == base
                {
                    return Ok(v);
                }
                buf.drain(..n);
            }
            let n = tokio::time::timeout_at(deadline, s.read(&mut chunk))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if n == 0 {
                return Err(Error::Connect("the data adapter closed the connection".into()));
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }
}

#[async_trait]
impl Driver for GivEnergy {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "GivEnergy".into(),
            model: "Inverter".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::Soc),
                        Capability::Accepts(Control::Mode),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = self.exchange(request(READ_SLAVE, 4, 0, 60), 4, 0).await?;
        Ok(updates(&r, cx.now()))
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let mode = match (control, value) {
            (Control::Mode, Value::Text(t)) if t == "hold" => 2,
            (Control::Mode, Value::Text(t)) if t == "normal" => 0,
            (c, v) => return Err(Error::Unsupported(format!("{c} {v:?}"))),
        };
        self.exchange(request(WRITE_SLAVE, 6, PAUSE_MODE, mode), 6, PAUSE_MODE)
            .await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.exchange(request(WRITE_SLAVE, 6, PAUSE_MODE, 0), 6, PAUSE_MODE)
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_known_frames() {
        // A request as GivTCP and the GivEnergy app send it: read holding 0..60 of 0x11.
        let r = request(0x11, 3, 0, 60);
        assert_eq!(&r[..18], b"YY\x00\x01\x00\x1c\x01\x02AB1234G567");
        assert_eq!(&r[26..], &[0x11, 0x03, 0x00, 0x00, 0x00, 0x3c, 0x47, 0x4b]);
        let mut hb = b"WF1234G567".to_vec();
        hb.push(0x20);
        let mut want = b"YY\x00\x01\x00\x0d\x01\x01AB1234G567".to_vec();
        want.push(0x20);
        assert_eq!(heartbeat_reply(&hb), want);
    }

    #[test]
    fn builds_a_read_request() {
        let r = request(0x31, 4, 0, 60);
        assert_eq!(&r[..8], &[0x59, 0x59, 0x00, 0x01, 0x00, 0x1c, 0x01, 0x02]);
        assert_eq!(r.len(), 34);
        assert_eq!(&r[26..32], &[0x31, 0x04, 0x00, 0x00, 0x00, 0x3c]);
        let crc = crc16_modbus(&r[26..32]).to_le_bytes();
        assert_eq!(&r[32..], &crc);
    }

    #[test]
    fn reads_a_response() {
        let mut regs = vec![0u16; 60];
        regs[18] = 117;
        regs[20] = 128;
        regs[30] = 21;
        regs[52] = 360;
        regs[59] = 74;
        let mut p = b"WF2222G111".to_vec();
        p.extend_from_slice(&0x8au64.to_be_bytes());
        p.extend_from_slice(&[0x31, 0x04]);
        p.extend_from_slice(b"SA2222G111");
        p.extend_from_slice(&0u16.to_be_bytes());
        p.extend_from_slice(&60u16.to_be_bytes());
        for v in &regs {
            p.extend_from_slice(&v.to_be_bytes());
        }
        p.extend_from_slice(&[0, 0]);
        let mut f = vec![0x59, 0x59, 0x00, 0x01];
        f.extend_from_slice(&((p.len() + 2) as u16).to_be_bytes());
        f.extend_from_slice(&[0x01, 0x02]);
        f.extend_from_slice(&p);
        let (func, payload, n) = frame(&f).unwrap();
        assert_eq!((func, n), (2, f.len()));
        let (rf, base, v) = response(payload).unwrap();
        assert_eq!((rf, base, v.len()), (4, 0, 60));
        let u = updates(&v, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-245.0)));
        assert_eq!(u[1].value, Value::Power(Power::watts(-21.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(-360.0)));
        assert_eq!(u[3].value, Value::Soc(Soc::percent(74.0)));
    }
}
