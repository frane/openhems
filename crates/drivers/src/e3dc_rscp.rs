//! E3/DC wallboxes (Multi Connect II and others behind an E3/DC system) over RSCP, the
//! E3/DC remote storage control protocol on TCP port 5033.
//!
//! Frames: magic `E3 DC`, control (version 1, CRC flag), timestamp (seconds i64 and
//! nanoseconds i32), data length (u16), messages, CRC32; all little-endian. Each message:
//! tag (u32), data type (u8), length (u16), value; containers hold further messages.
//! The frame is padded with zeros to 32 bytes and encrypted with Rijndael (256-bit blocks
//! and key) in CBC mode. The key is the RSCP password set on the system, padded with 0xFF;
//! both directions start with an IV of 0xFF and chain on over the connection.
//!
//! After `RSCP_REQ_AUTHENTICATION` (portal user and password) the wallbox is read and set
//! inside `WB_REQ_DATA` containers that start with `WB_INDEX`.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::rijndael::{Cbc, Rijndael};

pub const REQ_AUTHENTICATION: u32 = 0x0000_0001;
pub const AUTHENTICATION_USER: u32 = 0x0000_0002;
pub const AUTHENTICATION_PASSWORD: u32 = 0x0000_0003;
pub const AUTHENTICATION: u32 = 0x0080_0001;
pub const WB_REQ_DATA: u32 = 0x0E04_0000;
pub const WB_INDEX: u32 = 0x0E04_0001;
pub const WB_REQ_ENERGY_ALL: u32 = 0x0E00_0001;
pub const WB_ENERGY_ALL: u32 = 0x0E80_0001;
pub const WB_REQ_PM_POWER: [u32; 3] = [0x0E00_000C, 0x0E00_000D, 0x0E00_000E];
pub const WB_PM_POWER: [u32; 3] = [0x0E80_000C, 0x0E80_000D, 0x0E80_000E];
pub const WB_REQ_EXTERN_DATA_ALG: u32 = 0x0E04_1014;
pub const WB_EXTERN_DATA_ALG: u32 = 0x0E84_1014;
pub const WB_REQ_SET_SUN_MODE_ACTIVE: u32 = 0x0E04_1039;
pub const WB_REQ_NUMBER_PHASES: u32 = 0x0E04_103B;
pub const WB_NUMBER_PHASES: u32 = 0x0E84_103B;
pub const WB_REQ_SET_NUMBER_PHASES: u32 = 0x0E04_103C;
pub const WB_REQ_SET_ABORT_CHARGING: u32 = 0x0E04_103E;
pub const WB_REQ_MAX_CHARGE_CURRENT: u32 = 0x0E04_1047;
pub const WB_MAX_CHARGE_CURRENT: u32 = 0x0E84_1047;
pub const WB_REQ_SET_MAX_CHARGE_CURRENT: u32 = 0x0E04_1049;
pub const WB_REQ_SET_AUTO_PHASE_SWITCH_ENABLED: u32 = 0x0E00_0038;

#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    None,
    Bool(bool),
    U8(u8),
    I32(i32),
    U32(u32),
    F64(f64),
    Str(String),
    Bytes(Vec<u8>),
    Container(Vec<Msg>),
    Other(u8, Vec<u8>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Msg {
    pub tag: u32,
    pub data: Data,
}

impl Msg {
    pub fn new(tag: u32, data: Data) -> Self {
        Self { tag, data }
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend(self.tag.to_le_bytes());
        let (ty, v): (u8, Vec<u8>) = match &self.data {
            Data::None => (0x00, Vec::new()),
            Data::Bool(b) => (0x01, vec![u8::from(*b)]),
            Data::U8(x) => (0x03, vec![*x]),
            Data::I32(x) => (0x06, x.to_le_bytes().to_vec()),
            Data::U32(x) => (0x07, x.to_le_bytes().to_vec()),
            Data::F64(x) => (0x0B, x.to_le_bytes().to_vec()),
            Data::Str(s) => (0x0D, s.as_bytes().to_vec()),
            Data::Bytes(b) => (0x10, b.clone()),
            Data::Container(m) => {
                let mut v = Vec::new();
                for x in m {
                    x.encode(&mut v);
                }
                (0x0E, v)
            }
            Data::Other(t, b) => (*t, b.clone()),
        };
        out.push(ty);
        out.extend((v.len() as u16).to_le_bytes());
        out.extend(v);
    }

    /// The value as a number (any numeric type).
    pub fn number(&self) -> Option<f64> {
        match &self.data {
            Data::U8(x) => Some(f64::from(*x)),
            Data::I32(x) => Some(f64::from(*x)),
            Data::U32(x) => Some(f64::from(*x)),
            Data::F64(x) => Some(*x),
            Data::Bool(b) => Some(f64::from(u8::from(*b))),
            Data::Other(t, b) => match (t, b.len()) {
                (0x02, 1) => Some(f64::from(b[0] as i8)),
                (0x04, 2) => Some(f64::from(i16::from_le_bytes([b[0], b[1]]))),
                (0x05, 2) => Some(f64::from(u16::from_le_bytes([b[0], b[1]]))),
                (0x08, 8) => Some(i64::from_le_bytes(b[..8].try_into().ok()?) as f64),
                (0x09, 8) => Some(u64::from_le_bytes(b[..8].try_into().ok()?) as f64),
                (0x0A, 4) => Some(f64::from(f32::from_le_bytes(b[..4].try_into().ok()?))),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn children(&self) -> &[Msg] {
        match &self.data {
            Data::Container(m) => m,
            _ => &[],
        }
    }

    /// First message with `tag` anywhere below this one.
    pub fn find(&self, tag: u32) -> Option<&Msg> {
        for c in self.children() {
            if c.tag == tag {
                return Some(c);
            }
            if let Some(x) = c.find(tag) {
                return Some(x);
            }
        }
        None
    }
}

pub fn decode(mut b: &[u8]) -> Result<Vec<Msg>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        if b.len() < 7 {
            return Err(Error::Protocol("RSCP: short message".into()));
        }
        let tag = u32::from_le_bytes(b[..4].try_into().expect("4"));
        let ty = b[4];
        let len = usize::from(u16::from_le_bytes([b[5], b[6]]));
        let v = b
            .get(7..7 + len)
            .ok_or_else(|| Error::Protocol("RSCP: message length".into()))?;
        let data = match (ty, len) {
            (0x00, _) => Data::None,
            (0x01, 1) => Data::Bool(v[0] != 0),
            (0x03, 1) => Data::U8(v[0]),
            (0x06, 4) => Data::I32(i32::from_le_bytes(v.try_into().expect("4"))),
            (0x07, 4) => Data::U32(u32::from_le_bytes(v.try_into().expect("4"))),
            (0x0B, 8) => Data::F64(f64::from_le_bytes(v.try_into().expect("8"))),
            (0x0D, _) => Data::Str(String::from_utf8_lossy(v).into_owned()),
            (0x10, _) => Data::Bytes(v.to_vec()),
            (0x0E, _) => Data::Container(decode(v)?),
            (t, _) => Data::Other(t, v.to_vec()),
        };
        out.push(Msg { tag, data });
        b = &b[7 + len..];
    }
    Ok(out)
}

/// Plain frame (before padding and encryption).
pub fn frame(msgs: &[Msg], now: jiff::Timestamp) -> Vec<u8> {
    let mut data = Vec::new();
    for m in msgs {
        m.encode(&mut data);
    }
    let mut f = Vec::with_capacity(18 + data.len() + 4);
    f.extend(0xDCE3u16.to_le_bytes());
    // Version 1, CRC on.
    f.extend((0x0100u16 | 0x1000).to_le_bytes());
    f.extend(now.as_second().to_le_bytes());
    f.extend((now.subsec_nanosecond()).to_le_bytes());
    f.extend((data.len() as u16).to_le_bytes());
    f.extend(data);
    let crc = crc32fast::hash(&f);
    f.extend(crc.to_le_bytes());
    f
}

/// Messages of a plain frame (padding after it is ignored).
pub fn unframe(f: &[u8]) -> Result<Vec<Msg>> {
    if f.len() < 18 || u16::from_le_bytes([f[0], f[1]]) != 0xDCE3 {
        return Err(Error::Protocol(
            "RSCP: not a frame (check the RSCP password)".into(),
        ));
    }
    let ctrl = u16::from_le_bytes([f[2], f[3]]);
    let len = usize::from(u16::from_le_bytes([f[16], f[17]]));
    let crc = ctrl & 0x1000 != 0;
    let end = 18 + len;
    let total = end + if crc { 4 } else { 0 };
    if f.len() < total {
        return Err(Error::Protocol("RSCP: frame length".into()));
    }
    if crc && crc32fast::hash(&f[..end]).to_le_bytes() != f[end..total] {
        return Err(Error::Protocol("RSCP: checksum".into()));
    }
    decode(&f[18..end])
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct E3dcConfig {
    pub host: String,
    /// E3/DC portal user (e-mail address).
    pub username: String,
    pub password: String,
    /// RSCP password set on the system (main menu, personalise, user profile).
    pub key: String,
    /// Wallbox index, 0 for the first.
    #[serde(default)]
    pub wallbox: u8,
}

struct Conn {
    s: TcpStream,
    enc: Cbc,
    dec: Cbc,
}

pub struct E3dcWallbox {
    cfg: E3dcConfig,
    conn: Option<Conn>,
    prepared: bool,
}

impl E3dcWallbox {
    pub fn new(cfg: E3dcConfig) -> Self {
        Self {
            cfg,
            conn: None,
            prepared: false,
        }
    }

    fn key(&self) -> [u8; 32] {
        let mut k = [0xFFu8; 32];
        for (d, s) in k.iter_mut().zip(self.cfg.key.bytes()) {
            *d = s;
        }
        k
    }

    async fn exchange_on(c: &mut Conn, msgs: &[Msg]) -> Result<Vec<Msg>> {
        let mut f = frame(msgs, jiff::Timestamp::now());
        let pad = (32 - f.len() % 32) % 32;
        f.extend(std::iter::repeat_n(0u8, pad));
        c.enc.encrypt(&mut f);
        c.s.write_all(&f)
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        // Read 32-byte blocks until the frame is complete.
        let mut plain = Vec::new();
        let mut need = 32usize;
        while plain.len() < need {
            let mut b = [0u8; 32];
            c.s.read_exact(&mut b)
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            c.dec.decrypt(&mut b);
            plain.extend_from_slice(&b);
            if plain.len() == 32 {
                if u16::from_le_bytes([plain[0], plain[1]]) != 0xDCE3 {
                    return Err(Error::Config(
                        "RSCP: the answer does not decrypt; check the RSCP password".into(),
                    ));
                }
                let ctrl = u16::from_le_bytes([plain[2], plain[3]]);
                let len = usize::from(u16::from_le_bytes([plain[16], plain[17]]));
                need = 18 + len + if ctrl & 0x1000 != 0 { 4 } else { 0 };
            }
        }
        unframe(&plain)
    }

    async fn exchange(&mut self, msgs: Vec<Msg>) -> Result<Vec<Msg>> {
        if self.conn.is_none() {
            self.open().await?;
        }
        let c = self.conn.as_mut().expect("open");
        match tokio::time::timeout(Duration::from_secs(10), Self::exchange_on(c, &msgs)).await {
            Ok(Ok(m)) => Ok(m),
            Ok(Err(e)) => {
                self.conn = None;
                Err(e)
            }
            Err(_) => {
                self.conn = None;
                Err(Error::Timeout)
            }
        }
    }

    async fn open(&mut self) -> Result<()> {
        let addr = if self.cfg.host.contains(':') {
            self.cfg.host.clone()
        } else {
            format!("{}:5033", self.cfg.host)
        };
        let s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        let k = self.key();
        let mut c = Conn {
            s,
            enc: Cbc::new(Rijndael::new(&k, 32), &[0xFF; 32]),
            dec: Cbc::new(Rijndael::new(&k, 32), &[0xFF; 32]),
        };
        let auth = Msg::new(
            REQ_AUTHENTICATION,
            Data::Container(vec![
                Msg::new(AUTHENTICATION_USER, Data::Str(self.cfg.username.clone())),
                Msg::new(AUTHENTICATION_PASSWORD, Data::Str(self.cfg.password.clone())),
            ]),
        );
        let r = tokio::time::timeout(Duration::from_secs(10), Self::exchange_on(&mut c, &[auth]))
            .await
            .map_err(|_| Error::Timeout)??;
        let level = r
            .iter()
            .find(|m| m.tag == AUTHENTICATION)
            .and_then(Msg::number)
            .unwrap_or(0.0);
        if level < 1.0 {
            return Err(Error::Config("E3/DC refused the portal user or password".into()));
        }
        self.conn = Some(c);
        Ok(())
    }

    fn wb(&self, items: Vec<Msg>) -> Vec<Msg> {
        let mut v = vec![Msg::new(WB_INDEX, Data::U8(self.cfg.wallbox))];
        v.extend(items);
        vec![Msg::new(WB_REQ_DATA, Data::Container(v))]
    }

    /// Hands control to OpenHEMS: sun mode and automatic phase switching off.
    async fn prepare(&mut self) -> Result<()> {
        if self.prepared {
            return Ok(());
        }
        let m = self.wb(vec![
            Msg::new(WB_REQ_SET_SUN_MODE_ACTIVE, Data::Bool(false)),
            Msg::new(WB_REQ_SET_AUTO_PHASE_SWITCH_ENABLED, Data::Bool(false)),
        ]);
        self.exchange(m).await?;
        self.prepared = true;
        Ok(())
    }
}

#[async_trait]
impl Driver for E3dcWallbox {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "E3/DC".into(),
            model: format!("Wallbox {} (RSCP)", self.cfg.wallbox),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::CurrentLimit),
                    Capability::Reads(Channel::PhasesInUse),
                    Capability::Accepts(Control::CurrentLimit),
                    Capability::Accepts(Control::Phases),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.open().await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut items = vec![
            Msg::new(WB_REQ_EXTERN_DATA_ALG, Data::None),
            Msg::new(WB_REQ_ENERGY_ALL, Data::None),
            Msg::new(WB_REQ_NUMBER_PHASES, Data::None),
            Msg::new(WB_REQ_MAX_CHARGE_CURRENT, Data::None),
        ];
        items.extend(WB_REQ_PM_POWER.iter().map(|t| Msg::new(*t, Data::None)));
        let r = self.exchange(self.wb(items)).await?;
        let Some(root) = r.first() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
        // Status bits in byte 2: bit 5 charging, bit 3 vehicle connected, bit 6 aborted.
        if let Some(Data::Bytes(b)) = root.find(WB_EXTERN_DATA_ALG).map(|m| {
            m.children()
                .iter()
                .find(|c| matches!(c.data, Data::Bytes(_)))
                .map_or(m.data.clone(), |c| c.data.clone())
        }) && b.len() >= 3
        {
            push(Channel::Active, Value::Bool(b[2] & 0b0010_0000 != 0));
            push(Channel::VehicleConnected, Value::Bool(b[2] & 0b0010_1000 != 0));
        }
        let mut total = 0.0;
        let mut any = false;
        for (i, t) in WB_PM_POWER.iter().enumerate() {
            if let Some(w) = root.find(*t).and_then(Msg::number) {
                push(Channel::PhasePower(Phase::ALL[i]), Value::Power(Power::watts(w)));
                total += w;
                any = true;
            }
        }
        if any {
            push(Channel::Power, Value::Power(Power::watts(total)));
        }
        if let Some(wh) = root.find(WB_ENERGY_ALL).and_then(Msg::number) {
            push(Channel::EnergyIn, Value::Energy(Energy::wh(wh)));
        }
        if let Some(p) = root.find(WB_NUMBER_PHASES).and_then(Msg::number) {
            push(Channel::PhasesInUse, Value::Number(p));
        }
        if let Some(a) = root.find(WB_MAX_CHARGE_CURRENT).and_then(Msg::number) {
            push(
                Channel::CurrentLimit,
                Value::Current(openhems_units::Current::amps(a)),
            );
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        self.prepare().await?;
        let items = match control {
            Control::CurrentLimit => {
                let a = value.as_current().map_or(0.0, |c| c.a());
                if a < 6.0 {
                    vec![Msg::new(WB_REQ_SET_ABORT_CHARGING, Data::Bool(true))]
                } else {
                    vec![
                        Msg::new(
                            WB_REQ_SET_MAX_CHARGE_CURRENT,
                            Data::U8(a.clamp(6.0, 32.0).floor() as u8),
                        ),
                        Msg::new(WB_REQ_SET_ABORT_CHARGING, Data::Bool(false)),
                    ]
                }
            }
            Control::Phases => {
                let p = if value.as_f64().unwrap_or(3.0) <= 1.0 {
                    1
                } else {
                    3
                };
                vec![Msg::new(WB_REQ_SET_NUMBER_PHASES, Data::U8(p))]
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.exchange(self.wb(items)).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        // Back to the system's own sun mode.
        let m = self.wb(vec![Msg::new(WB_REQ_SET_SUN_MODE_ACTIVE, Data::Bool(true))]);
        self.exchange(m).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let m = vec![Msg::new(
            WB_REQ_DATA,
            Data::Container(vec![
                Msg::new(WB_INDEX, Data::U8(0)),
                Msg::new(WB_REQ_SET_MAX_CHARGE_CURRENT, Data::U8(16)),
                Msg::new(WB_ENERGY_ALL, Data::F64(1234.5)),
            ]),
        )];
        let f = frame(&m, "2026-12-01T10:00:00Z".parse().unwrap());
        assert_eq!(&f[..2], &[0xE3, 0xDC]);
        let mut padded = f.clone();
        padded.extend([0u8; 7]);
        let back = unframe(&padded).unwrap();
        assert_eq!(back, m);
        assert_eq!(back[0].find(WB_ENERGY_ALL).and_then(Msg::number), Some(1234.5));
    }

    #[test]
    fn encrypted_exchange_decodes() {
        let key = [0x41u8; 32];
        let mut enc = Cbc::new(Rijndael::new(&key, 32), &[0xFF; 32]);
        let mut dec = Cbc::new(Rijndael::new(&key, 32), &[0xFF; 32]);
        let m = vec![Msg::new(AUTHENTICATION, Data::U8(10))];
        let mut f = frame(&m, jiff::Timestamp::UNIX_EPOCH);
        let pad = (32 - f.len() % 32) % 32;
        f.extend(std::iter::repeat_n(0u8, pad));
        enc.encrypt(&mut f);
        dec.decrypt(&mut f);
        assert_eq!(unframe(&f).unwrap(), m);
    }
}
