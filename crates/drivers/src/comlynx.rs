//! Danfoss TripleLynx (TLX) inverters over ComLynx on RS485 (directly or through a TCP
//! serial bridge).
//!
//! Frames are PPP-style HDLC (RFC 1662): `7E`, body, FCS-16 (little endian), `7E`, with
//! `7E`/`7D` escaped as `7D x^20`. Body: `FF 03`, source and destination address (network
//! and subnet in one byte, node in the next), data length, message type, data. A ping
//! (type 0x15) to the broadcast address `F-F-FF` finds the inverter; parameters are read
//! with a CAN request (type 0x01, data `C8 08 D0 <id hi> <id lo> 80 00 00 00 00`), the
//! reply (0x81) carries the value as i32 little endian in data bytes 6–9.
//!
//! Parameters: 0x0246 grid power (W), 0x0242–0x0244 per phase (W), 0x023C–0x023E
//! voltages (0.1 V), 0x023F–0x0241 currents (mA), 0x0102 total production (Wh).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const SOURCE: [u8; 2] = [0x00, 0x02];
const BROADCAST: [u8; 2] = [0xFF, 0xFF];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComLynxConfig {
    /// Serial device of the RS485 adapter (or use `host` for a TCP bridge).
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default = "baud")]
    pub baud: u32,
    /// Node address `N-S-NN` in hex (e.g. `c-6-b1`); found by a ping when empty.
    #[serde(default)]
    pub node: Option<String>,
}

fn baud() -> u32 {
    19_200
}

pub fn fcs16(data: &[u8]) -> u16 {
    let mut f: u16 = 0xFFFF;
    for b in data {
        f ^= u16::from(*b);
        for _ in 0..8 {
            f = if f & 1 != 0 { (f >> 1) ^ 0x8408 } else { f >> 1 };
        }
    }
    f ^ 0xFFFF
}

pub fn frame(src: [u8; 2], dst: [u8; 2], ty: u8, data: &[u8]) -> Vec<u8> {
    let mut body = vec![0xFF, 0x03, src[0], src[1], dst[0], dst[1], data.len() as u8, ty];
    body.extend_from_slice(data);
    let f = fcs16(&body);
    body.extend(f.to_le_bytes());
    let mut out = vec![0x7E];
    for b in body {
        if b == 0x7E || b == 0x7D {
            out.extend([0x7D, b ^ 0x20]);
        } else {
            out.push(b);
        }
    }
    out.push(0x7E);
    out
}

/// The body of a frame between flags (unescaped, FCS checked).
pub fn unframe(f: &[u8]) -> Option<Vec<u8>> {
    let mut raw = Vec::new();
    let mut esc = false;
    for b in f.iter().copied() {
        if b == 0x7E && !esc {
            continue;
        }
        if esc {
            raw.push(b ^ 0x20);
            esc = false;
        } else if b == 0x7D {
            esc = true;
        } else {
            raw.push(b);
        }
    }
    if raw.len() < 10 {
        return None;
    }
    let (body, fcs) = raw.split_at(raw.len() - 2);
    (fcs16(body) == u16::from_le_bytes([fcs[0], fcs[1]])).then(|| body.to_vec())
}

pub fn can_request(id: u16) -> [u8; 10] {
    [0xC8, 0x08, 0xD0, (id >> 8) as u8, id as u8, 0x80, 0, 0, 0, 0]
}

pub fn can_value(id: u16, body: &[u8]) -> Option<i32> {
    if body.get(7)? & 0x60 != 0 || body.get(7)? & 0x1F != 0x01 {
        return None;
    }
    let d = body.get(8..18)?;
    (d[3] == (id >> 8) as u8 && d[4] == id as u8).then(|| i32::from_le_bytes([d[6], d[7], d[8], d[9]]))
}

pub fn parse_node(s: &str) -> Option<[u8; 2]> {
    let p: Vec<&str> = s.trim().split('-').collect();
    if p.len() != 3 {
        return None;
    }
    let n = u8::from_str_radix(p[0], 16).ok().filter(|x| *x <= 0x0F)?;
    let sn = u8::from_str_radix(p[1], 16).ok().filter(|x| *x <= 0x0F)?;
    let node = u8::from_str_radix(p[2], 16).ok()?;
    Some([(n << 4) | sn, node])
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub struct ComLynx {
    cfg: ComLynxConfig,
    io: Option<Box<dyn Io>>,
    node: Option<[u8; 2]>,
    buf: Vec<u8>,
}

impl ComLynx {
    pub fn new(cfg: ComLynxConfig) -> Self {
        let node = cfg.node.as_deref().and_then(parse_node);
        Self {
            cfg,
            io: None,
            node,
            buf: Vec::new(),
        }
    }

    async fn open(&mut self) -> Result<()> {
        let io: Box<dyn Io> = match (&self.cfg.device, &self.cfg.host) {
            (Some(d), _) if !d.is_empty() => Box::new(
                tokio_serial::SerialStream::open(&tokio_serial::new(d, self.cfg.baud))
                    .map_err(|e| Error::Connect(e.to_string()))?,
            ),
            (_, Some(h)) => Box::new(
                tokio::time::timeout(
                    Duration::from_secs(5),
                    tokio::net::TcpStream::connect((h.as_str(), self.cfg.port.unwrap_or(502))),
                )
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?,
            ),
            _ => {
                return Err(Error::Config(
                    "ComLynx needs a serial device or a bridge address".into(),
                ));
            }
        };
        self.io = Some(io);
        self.buf.clear();
        Ok(())
    }

    async fn read_frame(&mut self, wait: Duration) -> Result<Vec<u8>> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            // A frame: a flag, at least one byte, a flag.
            if let Some(s) = self.buf.iter().position(|b| *b == 0x7E)
                && let Some(e) = self.buf[s + 1..].iter().position(|b| *b == 0x7E)
            {
                let f: Vec<u8> = self.buf.drain(..=s + 1 + e).skip(s).collect();
                if f.len() > 2 {
                    return Ok(f);
                }
                // Two flags in a row: the second starts the next frame.
                self.buf.insert(0, 0x7E);
                continue;
            }
            let io = self.io.as_mut().ok_or(Error::Timeout)?;
            let mut chunk = [0u8; 128];
            let n = tokio::time::timeout_at(deadline, io.read(&mut chunk))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?;
            if n == 0 {
                self.io = None;
                return Err(Error::Connect("closed".into()));
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    async fn send(&mut self, f: &[u8]) -> Result<()> {
        if self.io.is_none() {
            self.open().await?;
        }
        tracing::trace!(target: "openhems::comlynx", tx = ?f);
        self.io
            .as_mut()
            .ok_or(Error::Timeout)?
            .write_all(f)
            .await
            .map_err(|e| Error::Connect(e.to_string()))
    }

    async fn discover(&mut self) -> Result<[u8; 2]> {
        self.send(&frame(SOURCE, BROADCAST, 0x15, &[])).await?;
        loop {
            let f = self.read_frame(Duration::from_secs(3)).await?;
            if let Some(b) = unframe(&f)
                && b.get(7) == Some(&0x95)
            {
                return Ok([b[2], b[3]]);
            }
        }
    }

    async fn read(&mut self, id: u16) -> Result<i32> {
        let node = match self.node {
            Some(n) => n,
            None => {
                let n = self.discover().await?;
                self.node = Some(n);
                n
            }
        };
        for _ in 0..2 {
            self.send(&frame(SOURCE, node, 0x01, &can_request(id))).await?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while tokio::time::Instant::now() < deadline {
                let Ok(f) = self.read_frame(Duration::from_secs(2)).await else {
                    break;
                };
                tracing::trace!(target: "openhems::comlynx", rx = ?f);
                if let Some(v) = unframe(&f).and_then(|b| can_value(id, &b)) {
                    return Ok(v);
                }
            }
        }
        Err(Error::Timeout)
    }
}

#[async_trait]
impl Driver for ComLynx {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Danfoss".into(),
            model: "TripleLynx (ComLynx)".into(),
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
        self.open().await?;
        if self.node.is_none() {
            self.node = Some(self.discover().await?);
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        let mut phases = [None; 3];
        for (i, ph) in Phase::ALL.iter().enumerate() {
            if let Ok(w) = self.read(0x0242 + i as u16).await {
                phases[i] = Some(f64::from(w));
                out.push(ChannelUpdate::new(
                    "pv",
                    Channel::PhasePower(*ph),
                    Value::Power(Power::watts(-f64::from(w))),
                    now,
                ));
            }
            if let Ok(v) = self.read(0x023C + i as u16).await {
                out.push(ChannelUpdate::new(
                    "pv",
                    Channel::PhaseVoltage(*ph),
                    Value::Number(f64::from(v) / 10.0),
                    now,
                ));
            }
            if let Ok(a) = self.read(0x023F + i as u16).await {
                out.push(ChannelUpdate::new(
                    "pv",
                    Channel::PhaseCurrent(*ph),
                    Value::Current(Current::amps(f64::from(a) / 1000.0)),
                    now,
                ));
            }
        }
        let total = match self.read(0x0246).await {
            Ok(w) => Some(f64::from(w)),
            // Some variants report only the phases.
            Err(_) => phases
                .iter()
                .all(Option::is_some)
                .then(|| phases.iter().flatten().sum()),
        };
        let Some(w) = total else {
            return Err(Error::Timeout);
        };
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        ));
        if let Ok(wh) = self.read(0x0102).await {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::EnergyOut,
                Value::Energy(Energy::wh(f64::from(wh))),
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_values() {
        let f = frame(SOURCE, [0xC6, 0xB1], 0x01, &can_request(0x0246));
        assert_eq!(f[0], 0x7E);
        let body = unframe(&f).unwrap();
        assert_eq!(&body[..8], &[0xFF, 0x03, 0x00, 0x02, 0xC6, 0xB1, 10, 0x01]);
        let mut reply = vec![0xFF, 0x03, 0xC6, 0xB1, 0x00, 0x02, 10, 0x81];
        reply.extend([0xC8, 0x08, 0xD0, 0x02, 0x46, 0x80]);
        reply.extend(5321i32.to_le_bytes());
        assert_eq!(can_value(0x0246, &reply), Some(5321));
        assert_eq!(parse_node("c-6-b1"), Some([0xC6, 0xB1]));
        // Escaping keeps flags out of the payload.
        let e = frame([0x7E, 0x7D], BROADCAST, 0x15, &[]);
        assert!(!e[1..e.len() - 1].contains(&0x7E));
        assert_eq!(unframe(&e).unwrap()[2..4], [0x7E, 0x7D]);
    }
}
