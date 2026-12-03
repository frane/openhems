//! Tuya devices over the local protocol (TCP port 6668), versions 3.3, 3.4 and 3.5.
//!
//! Frames:
//! - 3.3 and 3.4: `00 00 55 AA`, sequence, command, length, payload, CRC32 (3.3) or
//!   HMAC-SHA256 (3.4), `00 00 AA 55`. The payload is AES-128-ECB with PKCS#7.
//! - 3.5: `00 00 66 99`, two reserved bytes, sequence, command, length, then a 12-byte
//!   nonce, AES-128-GCM ciphertext and tag (header as associated data), `00 00 99 66`.
//!
//! 3.4 and 3.5 first agree on a session key: the client sends a 16-byte nonce (command 3),
//! the device answers with its nonce and an HMAC of the client's (command 4), the client
//! confirms with an HMAC of the device's (command 5). The session key comes from the XOR
//! of both nonces, encrypted with the local key (ECB in 3.4, GCM in 3.5).
//!
//! Data points (`dps`) are read with command 0x0A (3.3) or 0x10 and written with 0x07
//! (3.3) or 0x0D. The local key and device id come from the Tuya developer platform.

use std::time::Duration;

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes_gcm::aead::{Aead, Payload};
use async_trait::async_trait;
use hmac::{Hmac, Mac};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SESS_START: u32 = 0x03;
const SESS_RESP: u32 = 0x04;
const SESS_FINISH: u32 = 0x05;
const CONTROL: u32 = 0x07;
const STATUS: u32 = 0x08;
const HEARTBEAT: u32 = 0x09;
const QUERY: u32 = 0x0a;
const CONTROL_NEW: u32 = 0x0d;
const QUERY_NEW: u32 = 0x10;

/// Commands sent without the "3.x" version header.
const NO_HEADER: [u32; 6] = [QUERY, QUERY_NEW, HEARTBEAT, SESS_START, SESS_RESP, SESS_FINISH];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TuyaKind {
    /// Smart plug: switch DP 1, current 18 (mA), power 19 (0.1 W), voltage 20 (0.1 V).
    #[default]
    Plug,
    /// dé wallboxes and mobile chargers.
    Depow,
    /// Feyree and relabelled wallboxes (Absina, Goodcell, Kolan and others).
    Feyree,
    /// Powerness M01 and EPP BES balcony batteries (DMEGC). Live data flows only after
    /// `AQEBAQE=` is written to DP 1. DP 10: base64, a version byte, then 29-byte records
    /// (22-byte serial, SoC %, voltage 0.1 V, signed current 0.1 A positive while
    /// charging), the first record the whole stack. DP 108 PV current (0.1 A, on the battery
    /// side), DP 107 lifetime PV energy (0.1 kWh), DP 101 charging allowed, DP 102
    /// discharging allowed.
    Powerness,
    /// Heat pumps (mostly pool heat pumps) with the data points set in the configuration:
    /// on/off, water and outdoor temperature, set temperature, power.
    HeatPump,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TuyaConfig {
    pub host: String,
    /// Device id from the Tuya developer platform.
    pub device_id: String,
    /// Local key (16 characters).
    pub local_key: String,
    #[serde(default)]
    pub kind: TuyaKind,
    /// 3.3, 3.4 or 3.5; found out by trying when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Heat pumps: data point numbers (they differ between models).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_dp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub water_dp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outdoor_dp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setpoint_dp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_dp: Option<String>,
    /// Factor of the temperature data points (1 or 0.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_scale: Option<f64>,
}

fn dp(o: &Option<String>) -> Option<&str> {
    o.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// Channel updates of a heat pump from its configured data points.
pub fn heat_pump_updates(
    cfg: &TuyaConfig,
    dps: &Map<String, Json>,
    now: jiff::Timestamp,
) -> Vec<ChannelUpdate> {
    let scale = cfg.temp_scale.unwrap_or(1.0);
    let num = |d: Option<&str>| d.and_then(|d| dps.get(d)).and_then(Json::as_f64);
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("heat_pump", c, v, now));
    if let Some(on) = dp(&cfg.switch_dp)
        .and_then(|d| dps.get(d))
        .and_then(Json::as_bool)
    {
        push(Channel::Active, Value::Bool(on));
    }
    for (d, role) in [
        (dp(&cfg.water_dp), openhems_model::TempRole::Flow),
        (dp(&cfg.outdoor_dp), openhems_model::TempRole::Outdoor),
    ] {
        if let Some(t) = num(d) {
            push(
                Channel::Temperature(role),
                Value::Temperature(openhems_units::Temperature::celsius(t * scale)),
            );
        }
    }
    if let Some(w) = num(dp(&cfg.power_dp)) {
        push(Channel::Power, Value::Power(Power::watts(w)));
    }
    out
}

fn hmac256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key");
    m.update(data);
    m.finalize().into_bytes().into()
}

fn ecb_encrypt(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let c = aes::Aes128::new(key.into());
    let n = 16 - data.len() % 16;
    let mut v = data.to_vec();
    v.extend(std::iter::repeat_n(n as u8, n));
    for b in v.chunks_mut(16) {
        c.encrypt_block(b.into());
    }
    v
}

fn ecb_decrypt(key: &[u8; 16], data: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    if !data.len().is_multiple_of(16) {
        return Err(Error::Protocol("Tuya: ciphertext not in whole blocks".into()));
    }
    let c = aes::Aes128::new(key.into());
    let mut v = data.to_vec();
    for b in v.chunks_mut(16) {
        c.decrypt_block(b.into());
    }
    let n = usize::from(*v.last().expect("non-empty"));
    if n == 0 || n > 16 || n > v.len() {
        return Err(Error::Protocol("Tuya: bad padding (check the local key)".into()));
    }
    v.truncate(v.len() - n);
    Ok(v)
}

fn gcm(key: &[u8; 16]) -> aes_gcm::Aes128Gcm {
    aes_gcm::Aes128Gcm::new(key.into())
}

#[derive(Clone, Debug)]
pub struct Codec {
    pub version: String,
    local_key: [u8; 16],
    session: Option<[u8; 16]>,
}

impl Codec {
    pub fn new(version: &str, local_key: &str) -> Result<Self> {
        let k: [u8; 16] = local_key
            .as_bytes()
            .try_into()
            .map_err(|_| Error::Config("the Tuya local key has 16 characters".into()))?;
        if !matches!(version, "3.3" | "3.4" | "3.5") {
            return Err(Error::Config(format!("Tuya protocol {version} is not supported")));
        }
        Ok(Self {
            version: version.into(),
            local_key: k,
            session: None,
        })
    }

    fn key(&self) -> [u8; 16] {
        self.session.unwrap_or(self.local_key)
    }

    fn header(&self) -> Vec<u8> {
        let mut h = self.version.as_bytes().to_vec();
        h.extend([0u8; 12]);
        h
    }

    fn strip_header<'a>(&self, b: &'a [u8]) -> &'a [u8] {
        if b.len() >= 15 && b.starts_with(self.version.as_bytes()) {
            &b[15..]
        } else {
            b
        }
    }

    pub fn encode(&self, seq: u32, cmd: u32, payload: &[u8]) -> Vec<u8> {
        let with_header = !NO_HEADER.contains(&cmd);
        match self.version.as_str() {
            "3.5" => {
                let mut p = if with_header { self.header() } else { Vec::new() };
                p.extend_from_slice(payload);
                let nonce: [u8; 12] = rand::random();
                let mut b = 0x6699u32.to_be_bytes().to_vec();
                b.extend(0u16.to_be_bytes());
                b.extend(seq.to_be_bytes());
                b.extend(cmd.to_be_bytes());
                b.extend(((12 + p.len() + 16) as u32).to_be_bytes());
                let aad = b[4..].to_vec();
                let ct = gcm(&self.key())
                    .encrypt((&nonce).into(), Payload { msg: &p, aad: &aad })
                    .expect("GCM encrypts");
                b.extend(nonce);
                b.extend(ct);
                b.extend(0x9966u32.to_be_bytes());
                b
            }
            "3.4" => {
                let mut p = if with_header { self.header() } else { Vec::new() };
                p.extend_from_slice(payload);
                let enc = ecb_encrypt(&self.key(), &p);
                pack55aa(Some(&self.key()), seq, cmd, &enc)
            }
            _ => {
                let mut enc = ecb_encrypt(&self.local_key, payload);
                if with_header {
                    let mut h = self.header();
                    h.extend(enc);
                    enc = h;
                }
                pack55aa(None, seq, cmd, &enc)
            }
        }
    }

    /// Command and plaintext payload of one frame.
    pub fn decode(&self, frame: &[u8]) -> Result<(u32, Vec<u8>)> {
        let (cmd, mut payload) = if self.version == "3.5" {
            unpack6699(&self.key(), frame)?
        } else {
            let mac = (self.version == "3.4").then(|| self.key());
            unpack55aa(mac.as_ref(), frame)?
        };
        // A leading 4-byte return code (0 or a small number).
        if payload.len() >= 4 && u32::from_be_bytes(payload[..4].try_into().expect("4")) & 0xFFFF_FF00 == 0 {
            payload.drain(..4);
        }
        let payload = match self.version.as_str() {
            "3.3" => ecb_decrypt(&self.local_key, self.strip_header(&payload))?,
            "3.4" => {
                let p = ecb_decrypt(&self.key(), &payload)?;
                self.strip_header(&p).to_vec()
            }
            _ => self.strip_header(&payload).to_vec(),
        };
        Ok((cmd, payload))
    }

    pub fn session_key(&self, local: &[u8; 16], remote: &[u8]) -> [u8; 16] {
        let mut x = [0u8; 16];
        for (i, b) in x.iter_mut().enumerate() {
            *b = local[i] ^ remote[i];
        }
        if self.version == "3.4" {
            let c = aes::Aes128::new((&self.local_key).into());
            c.encrypt_block((&mut x).into());
            x
        } else {
            let ct = gcm(&self.local_key)
                .encrypt(local[..12].into(), x.as_slice())
                .expect("GCM encrypts");
            ct[..16].try_into().expect("16")
        }
    }
}

fn pack55aa(mac: Option<&[u8; 16]>, seq: u32, cmd: u32, payload: &[u8]) -> Vec<u8> {
    let trailer = if mac.is_some() { 32 } else { 4 };
    let mut b = 0x55AAu32.to_be_bytes().to_vec();
    b.extend(seq.to_be_bytes());
    b.extend(cmd.to_be_bytes());
    b.extend(((payload.len() + trailer + 4) as u32).to_be_bytes());
    b.extend_from_slice(payload);
    match mac {
        Some(k) => {
            let h = hmac256(k, &b);
            b.extend(h);
        }
        None => {
            let c = crc32fast::hash(&b);
            b.extend(c.to_be_bytes());
        }
    }
    b.extend(0xAA55u32.to_be_bytes());
    b
}

fn unpack55aa(mac: Option<&[u8; 16]>, frame: &[u8]) -> Result<(u32, Vec<u8>)> {
    let trailer = if mac.is_some() { 32 } else { 4 };
    if frame.len() < 16 + trailer + 4 {
        return Err(Error::Protocol("Tuya: short frame".into()));
    }
    let len = u32::from_be_bytes(frame[12..16].try_into().expect("4")) as usize;
    if frame.len() != 16 + len || len < trailer + 4 {
        return Err(Error::Protocol("Tuya: frame length".into()));
    }
    let data = &frame[..frame.len() - trailer - 4];
    let sum = &frame[frame.len() - trailer - 4..frame.len() - 4];
    let ok = match mac {
        Some(k) => hmac256(k, data) == sum,
        None => crc32fast::hash(data).to_be_bytes() == sum,
    };
    if !ok {
        return Err(Error::Protocol("Tuya: checksum (check the local key)".into()));
    }
    Ok((
        u32::from_be_bytes(frame[8..12].try_into().expect("4")),
        data[16..].to_vec(),
    ))
}

fn unpack6699(key: &[u8; 16], frame: &[u8]) -> Result<(u32, Vec<u8>)> {
    if frame.len() < 18 + 12 + 16 + 4 {
        return Err(Error::Protocol("Tuya: short frame".into()));
    }
    let len = u32::from_be_bytes(frame[14..18].try_into().expect("4")) as usize;
    if frame.len() != 18 + len + 4 || len < 28 {
        return Err(Error::Protocol("Tuya: frame length".into()));
    }
    let body = &frame[18..18 + len];
    let p = gcm(key)
        .decrypt(
            body[..12].into(),
            Payload {
                msg: &body[12..],
                aad: &frame[4..18],
            },
        )
        .map_err(|_| Error::Protocol("Tuya: does not decrypt (check the local key)".into()))?;
    Ok((u32::from_be_bytes(frame[10..14].try_into().expect("4")), p))
}

async fn read_frame(s: &mut TcpStream) -> Result<Vec<u8>> {
    let io = |e: std::io::Error| Error::Connect(e.to_string());
    let mut prefix = 0u32;
    while prefix != 0x55AA && prefix != 0x6699 {
        prefix = prefix << 8 | u32::from(s.read_u8().await.map_err(io)?);
    }
    let (head_len, len_at, extra) = if prefix == 0x55AA {
        (16, 12, 0)
    } else {
        (18, 14, 4)
    };
    let mut frame = prefix.to_be_bytes().to_vec();
    frame.resize(head_len, 0);
    s.read_exact(&mut frame[4..]).await.map_err(io)?;
    let len = u32::from_be_bytes(frame[len_at..len_at + 4].try_into().expect("4")) as usize;
    if len > 4096 {
        return Err(Error::Protocol("Tuya: frame too large".into()));
    }
    let start = frame.len();
    frame.resize(start + len + extra, 0);
    s.read_exact(&mut frame[start..]).await.map_err(io)?;
    Ok(frame)
}

pub struct Tuya {
    cfg: TuyaConfig,
    conn: Option<(TcpStream, Codec, u32)>,
    dps: Map<String, Json>,
    last_refresh: Option<jiff::Timestamp>,
    /// Discharge switch (DP 102) as found, restored on release.
    discharge_before: Option<bool>,
}

impl Tuya {
    pub fn new(cfg: TuyaConfig) -> Self {
        Self {
            cfg,
            conn: None,
            dps: Map::new(),
            last_refresh: None,
            discharge_before: None,
        }
    }

    fn addr(&self) -> String {
        if self.cfg.host.contains(':') {
            self.cfg.host.clone()
        } else {
            format!("{}:6668", self.cfg.host)
        }
    }

    fn query_msg(&self, version: &str) -> (u32, Json) {
        let id = &self.cfg.device_id;
        if version == "3.3" {
            let t = jiff::Timestamp::now().as_second().to_string();
            (QUERY, json!({ "gwId": id, "devId": id, "uid": id, "t": t }))
        } else {
            (QUERY_NEW, json!({}))
        }
    }

    fn control_msg(&self, version: &str, dps: &Json) -> (u32, Json) {
        let id = &self.cfg.device_id;
        let t = jiff::Timestamp::now().as_second();
        if version == "3.3" {
            (
                CONTROL,
                json!({ "devId": id, "uid": id, "t": t.to_string(), "dps": dps }),
            )
        } else {
            (
                CONTROL_NEW,
                json!({ "protocol": 5, "t": t, "data": { "dps": dps } }),
            )
        }
    }

    async fn open_version(&self, version: &str) -> Result<(TcpStream, Codec, u32)> {
        let mut codec = Codec::new(version, &self.cfg.local_key)?;
        let mut s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(self.addr()))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut seq = 1u32;
        let hs = async {
            if version == "3.3" {
                let (cmd, q) = self.query_msg(version);
                s.write_all(&codec.encode(seq, cmd, q.to_string().as_bytes()))
                    .await
                    .map_err(|e| Error::Connect(e.to_string()))?;
                seq += 1;
                let (_, p) = codec.decode(&read_frame(&mut s).await?)?;
                serde_json::from_slice::<Json>(&p)
                    .map_err(|_| Error::Protocol("Tuya: no answer to the query".into()))?;
            } else {
                let local: [u8; 16] = rand::random();
                s.write_all(&codec.encode(seq, SESS_START, &local))
                    .await
                    .map_err(|e| Error::Connect(e.to_string()))?;
                seq += 1;
                let (cmd, p) = codec.decode(&read_frame(&mut s).await?)?;
                if cmd != SESS_RESP || p.len() < 48 {
                    return Err(Error::Protocol("Tuya: unexpected session answer".into()));
                }
                let (remote, check) = (&p[..16], &p[16..48]);
                if hmac256(&codec.local_key, &local) != check {
                    return Err(Error::Config("Tuya: the local key does not match".into()));
                }
                s.write_all(&codec.encode(seq, SESS_FINISH, &hmac256(&codec.local_key, remote)))
                    .await
                    .map_err(|e| Error::Connect(e.to_string()))?;
                seq += 1;
                codec.session = Some(codec.session_key(&local, remote));
            }
            Ok::<_, Error>(())
        };
        tokio::time::timeout(Duration::from_secs(5), hs)
            .await
            .map_err(|_| Error::Timeout)??;
        Ok((s, codec, seq))
    }

    async fn ensure(&mut self) -> Result<()> {
        if self.conn.is_some() {
            return Ok(());
        }
        let versions: Vec<String> = match &self.cfg.version {
            Some(v) => vec![v.clone()],
            None => vec!["3.5".into(), "3.4".into(), "3.3".into()],
        };
        let mut last = Error::Connect("no protocol version answered".into());
        for v in versions {
            match self.open_version(&v).await {
                Ok(c) => {
                    self.cfg.version = Some(v);
                    self.conn = Some(c);
                    return Ok(());
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Sends one message and takes in the data points of the answers.
    async fn exchange(&mut self, cmd: u32, payload: Json) -> Result<()> {
        self.ensure().await?;
        let (s, codec, seq) = self.conn.as_mut().expect("open");
        let frame = codec.encode(*seq, cmd, payload.to_string().as_bytes());
        *seq += 1;
        let r = async {
            s.write_all(&frame)
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            let mut got = Vec::new();
            // The answer, then any status pushes that follow right away.
            let mut wait = Duration::from_secs(5);
            loop {
                match tokio::time::timeout(wait, read_frame(s)).await {
                    Err(_) => break,
                    Ok(Err(e)) => return Err(e),
                    Ok(Ok(f)) => {
                        let (c, p) = codec.decode(&f)?;
                        if matches!(c, QUERY | QUERY_NEW | CONTROL | CONTROL_NEW | STATUS)
                            && let Ok(v) = serde_json::from_slice::<Json>(&p)
                        {
                            got.push(v);
                        }
                    }
                }
                wait = Duration::from_millis(300);
            }
            Ok(got)
        };
        match r.await {
            Ok(msgs) => {
                for v in msgs {
                    let dps = v
                        .get("dps")
                        .or_else(|| v.get("data").and_then(|d| d.get("dps")))
                        .and_then(Json::as_object);
                    for (k, x) in dps.into_iter().flatten() {
                        self.dps.insert(k.clone(), x.clone());
                    }
                }
                Ok(())
            }
            Err(e) => {
                self.conn = None;
                Err(e)
            }
        }
    }

    async fn set(&mut self, dps: Json) -> Result<()> {
        let v = self.cfg.version.clone().unwrap_or_default();
        let (cmd, m) = self.control_msg(&v, &dps);
        self.exchange(cmd, m).await
    }

    fn num(&self, dp: &str) -> Option<f64> {
        self.dps.get(dp).and_then(Json::as_f64)
    }
}

/// Stack state of charge (%), voltage (V) and current (A, positive while charging) from
/// the Powerness DP 10.
pub fn powerness_stack(dp10: &str) -> Option<(f64, f64, f64)> {
    use base64::Engine;
    let d = base64::engine::general_purpose::STANDARD.decode(dp10).ok()?;
    let r = d.get(1..30)?;
    Some((
        f64::from(r[22]),
        f64::from(u16::from_be_bytes([r[23], r[24]])) / 10.0,
        f64::from(i16::from_be_bytes([r[25], r[26]])) / 10.0,
    ))
}

/// Channel updates from the data points of one device kind.
pub fn updates(kind: TuyaKind, dps: &Map<String, Json>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let num = |dp: &str| dps.get(dp).and_then(Json::as_f64);
    let mut out = Vec::new();
    match kind {
        TuyaKind::HeatPump => {}
        TuyaKind::Powerness => {
            let stack = dps.get("10").and_then(Json::as_str).and_then(powerness_stack);
            if let Some((soc, v, a)) = stack {
                out.push(ChannelUpdate::new(
                    "battery",
                    Channel::Soc,
                    Value::Soc(Soc::percent(soc)),
                    now,
                ));
                out.push(ChannelUpdate::new(
                    "battery",
                    Channel::Power,
                    Value::Power(Power::watts(v * a)),
                    now,
                ));
                if let Some(pa) = num("108") {
                    out.push(ChannelUpdate::new(
                        "pv",
                        Channel::Power,
                        Value::Power(Power::watts(-(pa / 10.0 * v))),
                        now,
                    ));
                }
            }
            if let Some(e) = num("107") {
                out.push(ChannelUpdate::new(
                    "pv",
                    Channel::EnergyOut,
                    Value::Energy(Energy::wh(e * 100.0)),
                    now,
                ));
            }
        }
        TuyaKind::Plug => {
            let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("plug", c, v, now));
            if let Some(on) = dps.get("1").and_then(Json::as_bool) {
                push(Channel::SwitchState, Value::Bool(on));
            }
            if let Some(p) = num("19") {
                push(Channel::Power, Value::Power(Power::watts(p / 10.0)));
            }
            if let Some(a) = num("18") {
                push(
                    Channel::PhaseCurrent(Phase::L1),
                    Value::Current(Current::amps(a / 1000.0)),
                );
            }
            if let Some(u) = num("20") {
                push(Channel::PhaseVoltage(Phase::L1), Value::Number(u / 10.0));
            }
        }
        TuyaKind::Depow => {
            let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
            // Work state: 1xx not connected, 2xx connected, 3xx charging.
            if let Some(s) = num("101") {
                let s = s as i64 / 100;
                push(Channel::VehicleConnected, Value::Bool(s >= 2));
                push(Channel::Active, Value::Bool(s == 3));
            }
            if let Some(a) = num("150") {
                push(Channel::CurrentLimit, Value::Current(Current::amps(a)));
            }
            // Metrics: {"L1":[V,A,…],…,"p":0.1 kW,"e":0.1 kWh}, values in tenths.
            if let Some(m) = dps
                .get("102")
                .and_then(Json::as_str)
                .and_then(|s| serde_json::from_str::<Json>(s).ok())
            {
                if let Some(p) = m.get("p").and_then(Json::as_f64) {
                    push(Channel::Power, Value::Power(Power::watts(p * 100.0)));
                }
                for (i, ph) in Phase::ALL.iter().enumerate() {
                    let l = m.get(format!("L{}", i + 1));
                    if let Some(u) = l.and_then(|l| l.get(0)).and_then(Json::as_f64) {
                        push(Channel::PhaseVoltage(*ph), Value::Number(u / 10.0));
                    }
                    if let Some(a) = l.and_then(|l| l.get(1)).and_then(Json::as_f64) {
                        push(
                            Channel::PhaseCurrent(*ph),
                            Value::Current(Current::amps(a / 10.0)),
                        );
                    }
                }
            }
        }
        TuyaKind::Feyree => {
            let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
            if let Some(s) = dps.get("101").and_then(Json::as_str) {
                push(Channel::Status, Value::Text(s.to_owned()));
                push(Channel::VehicleConnected, Value::Bool(s != "no_connet"));
                push(Channel::Active, Value::Bool(s == "charing"));
            }
            if let Some(p) = num("109") {
                push(Channel::Power, Value::Power(Power::watts(p * 100.0)));
            }
            if let Some(e) = num("112") {
                push(Channel::EnergyIn, Value::Energy(Energy::wh(e * 100.0)));
            }
            for (i, ph) in Phase::ALL.iter().enumerate() {
                if let Some(u) = num(["102", "103", "104"][i]) {
                    push(
                        Channel::PhaseVoltage(*ph),
                        Value::Number(if u > 500.0 { u / 10.0 } else { u }),
                    );
                }
                if let Some(a) = num(["105", "106", "107"][i]) {
                    push(
                        Channel::PhaseCurrent(*ph),
                        Value::Current(Current::amps(a / 10.0)),
                    );
                }
            }
        }
    }
    out
}

/// The current data point of a Feyree charger and its range, from its maximum setting.
fn feyree_current(dps: &Map<String, Json>) -> (&'static str, f64, f64) {
    const OPTS: [(&str, &str, f64, f64); 4] = [
        ("Max16A", "114", 6.0, 16.0),
        ("Max32A", "115", 6.0, 32.0),
        ("Max40A", "116", 8.0, 40.0),
        ("Max50A", "117", 8.0, 50.0),
    ];
    if let Some(s) = dps.get("113").and_then(Json::as_str)
        && let Some(o) = OPTS.iter().find(|o| o.0 == s)
    {
        return (o.1, o.2, o.3);
    }
    OPTS.iter()
        .find(|o| dps.contains_key(o.1))
        .map_or(("115", 6.0, 32.0), |o| (o.1, o.2, o.3))
}

/// Supported currents of a dé charger: the steps it reports, capped by its configured
/// maximum.
fn depow_steps(dps: &Map<String, Json>) -> Vec<f64> {
    let mut steps: Vec<f64> = dps
        .get("107")
        .and_then(Json::as_str)
        .and_then(|s| serde_json::from_str::<Vec<f64>>(s).ok())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec![6.0, 8.0, 10.0, 13.0, 16.0]);
    steps.sort_by(f64::total_cmp);
    if let Some(m) = dps.get("152").and_then(Json::as_f64).filter(|m| *m > 0.0) {
        let first = steps[0];
        steps.retain(|s| *s <= m.max(first));
    }
    steps
}

#[async_trait]
impl Driver for Tuya {
    fn describe(&self) -> DeviceDescription {
        if self.cfg.kind == TuyaKind::Powerness {
            return DeviceDescription {
                vendor: "Powerness".into(),
                model: "M01 / EPP BES battery".into(),
                serial: Some(self.cfg.device_id.clone()),
                firmware: self.cfg.version.as_ref().map(|v| format!("protocol {v}")),
                assets: vec![
                    AssetDescription {
                        key: "battery".into(),
                        kind: AssetKind::Battery,
                        capabilities: vec![
                            Capability::Reads(Channel::Power),
                            Capability::Reads(Channel::Soc),
                            Capability::Accepts(Control::Mode),
                        ],
                    },
                    AssetDescription {
                        key: "pv".into(),
                        kind: AssetKind::Pv,
                        capabilities: vec![
                            Capability::Reads(Channel::Power),
                            Capability::Reads(Channel::EnergyOut),
                        ],
                    },
                ],
            };
        }
        let (key, kind, model, caps) = match self.cfg.kind {
            TuyaKind::HeatPump => {
                let mut caps = Vec::new();
                if dp(&self.cfg.switch_dp).is_some() {
                    caps.push(Capability::Reads(Channel::Active));
                    caps.push(Capability::Accepts(Control::Switch));
                }
                if dp(&self.cfg.water_dp).is_some() {
                    caps.push(Capability::Reads(Channel::Temperature(
                        openhems_model::TempRole::Flow,
                    )));
                }
                if dp(&self.cfg.outdoor_dp).is_some() {
                    caps.push(Capability::Reads(Channel::Temperature(
                        openhems_model::TempRole::Outdoor,
                    )));
                }
                if dp(&self.cfg.power_dp).is_some() {
                    caps.push(Capability::Reads(Channel::Power));
                }
                if dp(&self.cfg.setpoint_dp).is_some() {
                    caps.push(Capability::Accepts(Control::TemperatureSetpoint(
                        openhems_model::TempRole::Flow,
                    )));
                }
                ("heat_pump", AssetKind::HeatPump, "Heat pump", caps)
            }
            TuyaKind::Plug => (
                "plug",
                AssetKind::Load,
                "Smart plug",
                vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::SwitchState),
                    Capability::Accepts(Control::Switch),
                ],
            ),
            k => (
                "charger",
                AssetKind::Wallbox,
                if k == TuyaKind::Depow {
                    "dé charger"
                } else {
                    "Feyree charger"
                },
                vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::CurrentLimit),
                ],
            ),
        };
        DeviceDescription {
            vendor: "Tuya".into(),
            model: model.into(),
            serial: Some(self.cfg.device_id.clone()),
            firmware: self.cfg.version.as_ref().map(|v| format!("protocol {v}")),
            assets: vec![AssetDescription {
                key: key.into(),
                kind,
                capabilities: caps,
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.ensure().await?;
        let v = self.cfg.version.clone().unwrap_or_default();
        let (cmd, q) = self.query_msg(&v);
        self.exchange(cmd, q).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        // dé chargers send their metrics only after a refresh request (every 25 s).
        if self.cfg.kind == TuyaKind::Depow
            && self
                .last_refresh
                .is_none_or(|t| now.as_second() - t.as_second() >= 25)
        {
            self.set(json!({ "188": true })).await?;
            self.last_refresh = Some(now);
        }
        // Powerness batteries stream live data for a while after the wake-up write.
        if self.cfg.kind == TuyaKind::Powerness
            && self
                .last_refresh
                .is_none_or(|t| now.as_second() - t.as_second() >= 20)
        {
            self.set(json!({ "1": "AQEBAQE=" })).await?;
            self.last_refresh = Some(now);
        }
        self.ensure().await?;
        let v = self.cfg.version.clone().unwrap_or_default();
        let (cmd, q) = self.query_msg(&v);
        self.exchange(cmd, q).await?;
        if self.cfg.kind == TuyaKind::HeatPump {
            return Ok(heat_pump_updates(&self.cfg, &self.dps, now));
        }
        Ok(updates(self.cfg.kind, &self.dps, now))
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match (self.cfg.kind, control) {
            (TuyaKind::HeatPump, Control::Switch) => {
                let d = dp(&self.cfg.switch_dp)
                    .ok_or_else(|| Error::Unsupported("switch".into()))?
                    .to_owned();
                self.set(json!({ d: value.as_bool().unwrap_or(false) })).await?;
            }
            (TuyaKind::HeatPump, Control::TemperatureSetpoint(_)) => {
                let d = dp(&self.cfg.setpoint_dp)
                    .ok_or_else(|| Error::Unsupported("set temperature".into()))?
                    .to_owned();
                let t = value
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| value.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {value}")))?;
                let raw = (t / self.cfg.temp_scale.unwrap_or(1.0)).round() as i64;
                self.set(json!({ d: raw })).await?;
            }
            (TuyaKind::Plug, Control::Switch) => {
                self.set(json!({ "1": value.as_bool().unwrap_or(false) })).await?;
            }
            (TuyaKind::Depow, Control::CurrentLimit) => {
                let a = value.as_current().map_or(0.0, |c| c.a());
                let steps = depow_steps(&self.dps);
                if a < steps[0] {
                    self.set(json!({ "140": false })).await?;
                } else {
                    let a = steps.iter().copied().filter(|s| *s <= a).fold(steps[0], f64::max);
                    let mut m = json!({ "140": true });
                    if self.num("150") != Some(a) {
                        m["150"] = json!(a as i64);
                    }
                    self.set(m).await?;
                }
            }
            (TuyaKind::Feyree, Control::CurrentLimit) => {
                let a = value.as_current().map_or(0.0, |c| c.a());
                let (dp, lo, hi) = feyree_current(&self.dps);
                if a < lo {
                    self.set(json!({ "124": "CloseCharging" })).await?;
                } else {
                    let a = a.clamp(lo, hi).floor();
                    let mut m = json!({ "124": "OpenCharging" });
                    if self.num(dp) != Some(a) {
                        m[dp] = json!(a as i64);
                    }
                    self.set(m).await?;
                }
            }
            (TuyaKind::Powerness, Control::Mode) => {
                let discharge = match value {
                    Value::Text(m) if m == "normal" => true,
                    Value::Text(m) if m == "hold" => false,
                    v => return Err(Error::Unsupported(format!("mode {v:?}"))),
                };
                if self.discharge_before.is_none() {
                    self.discharge_before = Some(self.dps.get("102").and_then(Json::as_bool).unwrap_or(true));
                }
                self.set(json!({ "102": discharge })).await?;
            }
            (_, c) => return Err(Error::Unsupported(format!("{c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        if let Some(d) = self.discharge_before.take() {
            self.set(json!({ "102": d })).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "0123456789abcdef";

    #[test]
    fn frames_round_trip_in_all_versions() {
        for v in ["3.3", "3.4", "3.5"] {
            let mut c = Codec::new(v, KEY).unwrap();
            if v != "3.3" {
                c.session = Some(c.session_key(&[7; 16], &[9; 16]));
            }
            let f = c.encode(3, CONTROL_NEW, br#"{"dps":{"1":true}}"#);
            let (cmd, p) = c.decode(&f).unwrap();
            assert_eq!(cmd, CONTROL_NEW, "{v}");
            assert_eq!(p, br#"{"dps":{"1":true}}"#, "{v}");
        }
    }

    #[test]
    fn wrong_key_is_noticed() {
        let a = Codec::new("3.4", KEY).unwrap();
        let b = Codec::new("3.4", "fedcba9876543210").unwrap();
        assert!(b.decode(&a.encode(1, QUERY_NEW, b"{}")).is_err());
    }

    #[test]
    fn plug_and_charger_values() {
        let now: jiff::Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
        let dps: Map<String, Json> =
            serde_json::from_str(r#"{"1":true,"18":2500,"19":5750,"20":2301}"#).unwrap();
        let u = updates(TuyaKind::Plug, &dps, now);
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(575.0)))
        );
        let dps: Map<String, Json> =
            serde_json::from_str(r#"{"101":301,"102":"{\"L1\":[2300,160,0],\"L2\":[2310,161,0],\"L3\":[2290,159,0],\"p\":110,\"e\":52}"}"#)
                .unwrap();
        let u = updates(TuyaKind::Depow, &dps, now);
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(11000.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Active && x.value == Value::Bool(true))
        );
        let steps = depow_steps(&serde_json::from_str(r#"{"107":"[16,6,10]","152":10}"#).unwrap());
        assert_eq!(steps, [6.0, 10.0]);
    }

    #[test]
    fn powerness_stack_record() {
        use base64::Engine;
        let mut d = vec![1u8];
        d.extend_from_slice(b"0000000000000000000000");
        d.extend_from_slice(&[57, 0x02, 0x0b, 0xff, 0xdc, 0, 0]);
        let s = base64::engine::general_purpose::STANDARD.encode(&d);
        assert_eq!(powerness_stack(&s), Some((57.0, 52.3, -3.6)));
        let mut dps = Map::new();
        dps.insert("10".into(), json!(s));
        dps.insert("108".into(), json!(20));
        let u = updates(TuyaKind::Powerness, &dps, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Soc(Soc::percent(57.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(-104.6)));
    }
}
