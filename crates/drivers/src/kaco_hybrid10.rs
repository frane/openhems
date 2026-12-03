//! KACO blueplanet hybrid 10.0 TL3 over its EDCOM protocol (TCP port 9760).
//!
//! Frames from the client start `55 AA`, frames from the inverter `ED DE`; then a unit
//! byte, the payload length (u16 little endian) and the byte sum of the payload (u32
//! little endian). Unit `0x30` is the communication processor: its answer carries the
//! firmware version (bytes 13 and 14 of the frame), the MAC address (19..25), a random
//! key (55..61) and, from version 8, an access bit field (61: bit 1 identification key
//! accepted, bit 2 user key accepted). The request answers that key with the MAC address,
//! the user key (the Java hash of the password) and the identification key, each mixed
//! with the random key. Unit `0x34` asks for variables by the lower 16 bits of the Java
//! hash of their name; the answer lists `[length u16][hash u16][data]`. Unit `0x33`
//! writes variables in the same layout.
//!
//! Variables: `g_sync.p_accu` battery power (W, + charging), `bms.SOEpercent_total`
//! state of charge, `g_sync.p_pv_lp` PV power, `rs.p_int` / `rs.p_ext` grid power per
//! phase at the hy-switch, internal or external sensor (W, + drawn), and the set point
//! `inv.p_ac_house_set_new`: the inverter's AC power (W, + fed in). 0 returns the
//! inverter to its own self-consumption control, so a set point of zero is sent as
//! 0.0001. A set point is renewed within 8 s.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const PORT: u16 = 9760;
const RENEW: Duration = Duration::from_secs(8);
const PIC_REFRESH: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KacoHybrid10Config {
    pub host: String,
    /// The inverter's user password (`user` when unchanged; firmware 8 accepts set
    /// points only with a changed one).
    #[serde(default = "default_password")]
    pub password: String,
    /// Identification key, 16 hex digits (firmware 8 and later).
    #[serde(default)]
    pub ident_key: Option<String>,
    /// Grid power from the external sensor of the hy-switch instead of its internal one.
    #[serde(default)]
    pub external_sensor: bool,
}

fn default_password() -> String {
    "user".into()
}

/// The lower 16 bits of Java's `String.hashCode`.
pub fn java_hash(s: &str) -> u16 {
    s.encode_utf16()
        .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c))) as u16
}

/// Java's `String.hashCode`.
pub fn java_hash32(s: &str) -> i32 {
    s.encode_utf16()
        .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c)))
}

/// Mixes `src` with `key` in `rounds` rounds.
pub fn mix(src: &[u8], key: &[u8], rounds: usize) -> Vec<u8> {
    let mut t = src.to_vec();
    let n = t.len();
    for (b, k) in t.iter_mut().zip(key) {
        *b = b.wrapping_add(*k);
    }
    for i in 0..rounds {
        t[i % n] = t[i % n].wrapping_add(1);
        t[i % n] = t[i % n].wrapping_add(t[(i + 10) % n]);
        t[(i + 3) % n] = t[(i + 3) % n].wrapping_mul(t[(i + 11) % n]);
        t[i % n] = t[i % n].wrapping_add(t[(i + 7) % n]);
    }
    t
}

/// A client frame for `unit` around `payload`.
pub fn frame(unit: u8, payload: &[u8]) -> Vec<u8> {
    let sum = payload.iter().fold(0u32, |s, b| s.wrapping_add(u32::from(*b)));
    let mut f = vec![0x55, 0xAA, unit];
    f.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    f.extend_from_slice(&sum.to_le_bytes());
    f.extend_from_slice(payload);
    f
}

/// What the communication processor told about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pic {
    pub version: (u8, u8),
    pub mac: [u8; 6],
    pub key: Option<[u8; 6]>,
    /// Access bits (firmware 8) or user type (older firmware).
    pub access: Option<u8>,
}

pub fn parse_pic(m: &[u8]) -> Pic {
    let mut p = Pic::default();
    if m.len() >= 15 {
        p.version = (m[13], m[14]);
    }
    if m.len() >= 25 {
        p.mac.copy_from_slice(&m[19..25]);
    }
    if m.len() >= 61 {
        let mut k = [0; 6];
        k.copy_from_slice(&m[55..61]);
        p.key = Some(k);
    }
    if m.len() >= 62 {
        p.access = Some(m[61]);
    }
    p
}

/// The payload of a request to the communication processor (bytes 9.. of the frame).
pub fn pic_request(pic: &Pic, password: &str, ident: Option<&[u8; 8]>, noise: [u8; 10]) -> Vec<u8> {
    // 0..6 MAC, 6..10 user key, 10 unused, 11..19 identification key.
    let mut p = vec![0u8; 19];
    p[..10].copy_from_slice(&noise);
    if let Some(key) = pic.key {
        p[..6].copy_from_slice(&mix(&pic.mac, &key, 99));
        p[6..10].copy_from_slice(&mix(&java_hash32(password).to_le_bytes(), &key, 2));
        p[11..].copy_from_slice(&mix(ident.unwrap_or(&[0; 8]), &key, 99));
    }
    p
}

/// Variables of a data answer: (hash, bytes).
pub fn entries(m: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 9;
    while i + 4 <= m.len() {
        let len = usize::from(u16::from_le_bytes([m[i], m[i + 1]]));
        let hash = u16::from_le_bytes([m[i + 2], m[i + 3]]);
        if i + 4 + len > m.len() {
            break;
        }
        out.push((hash, m[i + 4..i + 4 + len].to_vec()));
        i += 4 + len;
    }
    out
}

/// The first complete inverter frame in `buf`: its range and unit, or `Err` on a bad
/// checksum; `None` while it is incomplete.
pub type Found = std::result::Result<(core::ops::Range<usize>, u8), ()>;

pub fn complete(buf: &[u8]) -> Option<Found> {
    let start = buf.windows(2).position(|w| w == [0xED, 0xDE])?;
    let b = &buf[start..];
    if b.len() < 9 {
        return None;
    }
    let len = usize::from(u16::from_le_bytes([b[3], b[4]])) + 9;
    if b.len() < len {
        return None;
    }
    let sum = b[9..len].iter().fold(0u32, |s, x| s.wrapping_add(u32::from(*x)));
    if sum != u32::from_le_bytes([b[5], b[6], b[7], b[8]]) {
        return Some(Err(()));
    }
    Some(Ok((start..start + len, b[2])))
}

const P_ACCU: &str = "g_sync.p_accu";
const SOE: &str = "bms.SOEpercent_total";
const P_PV: &str = "g_sync.p_pv_lp";
const P_INT: &str = "rs.p_int";
const P_EXT: &str = "rs.p_ext";
const SETPOINT: &str = "inv.p_ac_house_set_new";

fn f32s(b: &[u8]) -> Vec<f64> {
    b.chunks_exact(4)
        .map(|c| f64::from(f32::from_le_bytes([c[0], c[1], c[2], c[3]])))
        .collect()
}

pub struct KacoHybrid10 {
    cfg: KacoHybrid10Config,
    conn: Option<TcpStream>,
    pic: Pic,
    pic_at: Option<Instant>,
    pv_w: Option<f64>,
    /// Set point (AC W) and when it was last sent.
    setpoint: Option<(f32, Instant)>,
}

impl KacoHybrid10 {
    pub fn new(cfg: KacoHybrid10Config) -> Self {
        Self {
            cfg,
            conn: None,
            pic: Pic::default(),
            pic_at: None,
            pv_w: None,
            setpoint: None,
        }
    }

    fn ident(&self) -> Result<Option<[u8; 8]>> {
        let Some(k) = self
            .cfg
            .ident_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        else {
            return Ok(None);
        };
        let k = k.trim_start_matches("0x");
        let bytes: Vec<u8> = (0..k.len())
            .step_by(2)
            .map(|i| k.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
            .collect::<Option<_>>()
            .ok_or_else(|| Error::Config("identification key: hex digits expected".into()))?;
        let mut out = [0u8; 8];
        if bytes.len() < 8 {
            return Err(Error::Config("identification key: 16 hex digits expected".into()));
        }
        out.copy_from_slice(&bytes[..8]);
        Ok(Some(out))
    }

    async fn exchange(&mut self, unit: u8, payload: &[u8]) -> Result<(u8, Vec<u8>)> {
        let s = self
            .conn
            .as_mut()
            .ok_or_else(|| Error::Connect("not connected".into()))?;
        s.write_all(&frame(unit, payload))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1500];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            match complete(&buf) {
                Some(Ok((range, unit))) => return Ok((unit, buf[range].to_vec())),
                Some(Err(())) => return Err(Error::Protocol("EDCOM: checksum mismatch".into())),
                None => {}
            }
            let n = tokio::time::timeout_at(deadline, s.read(&mut chunk))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?;
            if n == 0 {
                self.conn = None;
                return Err(Error::Connect("EDCOM: connection closed".into()));
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }

    async fn refresh_pic(&mut self) -> Result<()> {
        let ident = self.ident()?;
        let noise: [u8; 10] = rand::random();
        let req = pic_request(&self.pic, &self.cfg.password, ident.as_ref(), noise);
        let (unit, m) = self.exchange(0x30, &req).await?;
        if unit == 0x30 {
            self.pic = parse_pic(&m);
            self.pic_at = Some(Instant::now());
        }
        Ok(())
    }

    async fn write_setpoint(&mut self, pac: f32) -> Result<()> {
        let mut p = Vec::with_capacity(8);
        p.extend_from_slice(&4u16.to_le_bytes());
        p.extend_from_slice(&java_hash(SETPOINT).to_le_bytes());
        p.extend_from_slice(&pac.to_le_bytes());
        self.exchange(0x33, &p).await?;
        Ok(())
    }
}

#[async_trait]
impl Driver for KacoHybrid10 {
    fn describe(&self) -> DeviceDescription {
        let power = || Capability::Reads(Channel::Power);
        let mut grid = vec![power()];
        for p in Phase::ALL {
            grid.push(Capability::Reads(Channel::PhasePower(p)));
        }
        DeviceDescription {
            vendor: "KACO".into(),
            model: "blueplanet hybrid 10.0 TL3".into(),
            serial: None,
            firmware: (self.pic.version != (0, 0))
                .then(|| format!("{}.{}", self.pic.version.0, self.pic.version.1)),
            assets: vec![
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        power(),
                        Capability::Reads(Channel::Soc),
                        Capability::Accepts(Control::PowerSetpoint),
                    ],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![power()],
                },
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: grid,
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.ident()?;
        let s = tokio::time::timeout(
            Duration::from_secs(5),
            TcpStream::connect((self.cfg.host.trim(), PORT)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|e| Error::Connect(e.to_string()))?;
        self.conn = Some(s);
        self.pic = Pic::default();
        // The first answer brings the random key, the next ones the access result.
        for _ in 0..3 {
            self.refresh_pic().await?;
        }
        match (self.pic.version.0, self.pic.access) {
            (v, Some(a)) if v >= 8 || v == 0 => {
                if a & 1 != 0 {
                    return Err(Error::Connect("EDCOM: the inverter is in its boot loader".into()));
                }
                if a > 7 {
                    return Err(Error::Connect("EDCOM: another client is connected".into()));
                }
                if a & 0b10 == 0 {
                    return Err(Error::Device("EDCOM: identification key rejected".into()));
                }
                if a & 0b100 == 0 {
                    tracing::warn!("KACO hybrid: user password rejected; set points have no effect");
                }
            }
            (_, Some(0)) => return Err(Error::Device("EDCOM: password rejected".into())),
            _ => {}
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.pic_at.is_none_or(|t| t.elapsed() >= PIC_REFRESH) {
            self.refresh_pic().await?;
        }
        if let Some((pac, at)) = self.setpoint
            && at.elapsed() >= RENEW
        {
            self.write_setpoint(pac).await?;
            self.setpoint = Some((pac, Instant::now()));
        }
        let names = [
            P_ACCU,
            SOE,
            P_PV,
            if self.cfg.external_sensor { P_EXT } else { P_INT },
        ];
        let req: Vec<u8> = names.iter().flat_map(|n| java_hash(n).to_le_bytes()).collect();
        let (_, m) = self.exchange(0x34, &req).await?;
        let now = cx.now();
        let mut out = Vec::new();
        for (hash, data) in entries(&m) {
            let v = f32s(&data);
            let Some(first) = v.first().copied() else { continue };
            if hash == java_hash(P_ACCU) {
                out.push(ChannelUpdate::new(
                    "battery",
                    Channel::Power,
                    Value::Power(Power::watts(first)),
                    now,
                ));
            } else if hash == java_hash(SOE) && (0.0..=100.0).contains(&first) {
                out.push(ChannelUpdate::new(
                    "battery",
                    Channel::Soc,
                    Value::Soc(Soc::percent(first)),
                    now,
                ));
            } else if hash == java_hash(P_PV) {
                self.pv_w = Some(first);
                out.push(ChannelUpdate::new(
                    "pv",
                    Channel::Power,
                    Value::Power(Power::watts(-first)),
                    now,
                ));
            } else if (hash == java_hash(P_INT) || hash == java_hash(P_EXT)) && v.len() == 3 {
                for (p, w) in Phase::ALL.iter().zip(&v) {
                    out.push(ChannelUpdate::new(
                        "grid",
                        Channel::PhasePower(*p),
                        Value::Power(Power::watts(*w)),
                        now,
                    ));
                }
                out.push(ChannelUpdate::new(
                    "grid",
                    Channel::Power,
                    Value::Power(Power::watts(v.iter().sum())),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (Control::PowerSetpoint, Some(p)) = (c, v.as_power()) else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        // AC power of the inverter is PV minus what goes into the battery.
        let pac = self.pv_w.unwrap_or(0.0) - p.w();
        let pac = if pac == 0.0 { 0.0001 } else { pac as f32 };
        self.write_setpoint(pac).await?;
        self.setpoint = Some((pac, Instant::now()));
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.setpoint = None;
        if self.conn.is_some() {
            self.write_setpoint(0.0).await?;
        }
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_frames() {
        // Java: "user".hashCode() == 3599307
        assert_eq!(java_hash32("user"), 3_599_307);
        assert_eq!(java_hash("user"), (3_599_307u32 & 0xFFFF) as u16);
        let f = frame(0x34, &[1, 2, 3]);
        assert_eq!(f, vec![0x55, 0xAA, 0x34, 3, 0, 6, 0, 0, 0, 1, 2, 3]);
        // An inverter frame with two variables.
        let mut payload = Vec::new();
        payload.extend_from_slice(&4u16.to_le_bytes());
        payload.extend_from_slice(&java_hash(P_ACCU).to_le_bytes());
        payload.extend_from_slice(&1500f32.to_le_bytes());
        payload.extend_from_slice(&4u16.to_le_bytes());
        payload.extend_from_slice(&java_hash(SOE).to_le_bytes());
        payload.extend_from_slice(&55.5f32.to_le_bytes());
        let mut m = frame(0x34, &payload);
        m[0] = 0xED;
        m[1] = 0xDE;
        let mut buf = vec![0x00, 0x11];
        buf.extend_from_slice(&m);
        assert_eq!(complete(&buf), Some(Ok((2..buf.len(), 0x34))));
        assert_eq!(complete(&buf[..buf.len() - 1]), None);
        let e = entries(&m);
        assert_eq!(e.len(), 2);
        assert_eq!(f32s(&e[0].1), vec![1500.0]);
        assert_eq!(e[1].0, java_hash(SOE));
    }

    #[test]
    fn mixing() {
        // Wrapping byte arithmetic as in Java.
        let m = mix(&[0xFF, 1, 2, 3], &[1, 1, 1, 1, 9, 9], 2);
        assert_eq!(m.len(), 4);
        let mut t: Vec<u8> = vec![0, 2, 3, 4];
        for i in 0..2 {
            t[i % 4] = t[i % 4].wrapping_add(1);
            t[i % 4] = t[i % 4].wrapping_add(t[(i + 10) % 4]);
            t[(i + 3) % 4] = t[(i + 3) % 4].wrapping_mul(t[(i + 11) % 4]);
            t[i % 4] = t[i % 4].wrapping_add(t[(i + 7) % 4]);
        }
        assert_eq!(m, t);
        let mut pic = vec![0u8; 62];
        pic[13] = 8;
        pic[14] = 3;
        pic[19..25].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        pic[55..61].copy_from_slice(&[9, 8, 7, 6, 5, 4]);
        pic[61] = 0b110;
        let p = parse_pic(&pic);
        assert_eq!(p.version, (8, 3));
        assert_eq!(p.key, Some([9, 8, 7, 6, 5, 4]));
        assert_eq!(p.access, Some(6));
        let r = pic_request(&p, "user", Some(&[1; 8]), [0; 10]);
        assert_eq!(r.len(), 19);
        assert_eq!(&r[..6], &mix(&[1, 2, 3, 4, 5, 6], &[9, 8, 7, 6, 5, 4], 99)[..]);
        assert_eq!(&r[11..], &mix(&[1; 8], &[9, 8, 7, 6, 5, 4], 99)[..]);
        let first = pic_request(&Pic::default(), "user", None, [7; 10]);
        assert_eq!(&first[..10], &[7; 10]);
        assert_eq!(&first[10..], &[0; 9]);
    }
}
