//! The ESPHome native API (TCP 6053), plain or encrypted with Noise, and devices built on
//! it.
//!
//! Plain frames: `0x00`, varint length, varint message type, protobuf payload. Encrypted
//! frames: `0x01`, big-endian 16-bit length, data. The encrypted connection starts with an
//! empty client hello frame and the handshake `Noise_NNpsk0_25519_ChaChaPoly_SHA256` with
//! the device's 32-byte key as pre-shared key; the prologue is `NoiseAPIInit`, the
//! big-endian length of the client hello and the client hello. The client's handshake frame
//! is `0x00` and its message; the device answers a hello frame (`0x01`, name, 0, MAC, 0)
//! and a handshake frame whose first byte is 0 (else a refusal with a reason). Afterwards
//! each frame carries, encrypted, the message type and the payload length (both 16-bit big
//! endian) and the payload.
//!
//! Messages: hello 1/2, authentication 3/4, disconnect 5/6, ping 7/8, list entities 11 with
//! the entity descriptions (binary sensor 12, sensor 16, switch 17, text sensor 18, number
//! 49, select 52, button 61; each `object_id` 1, `key` fixed32 2, `name` 3) until 19,
//! subscribe states 20, states (binary sensor 21, sensor 25, switch 26, text sensor 27,
//! number 50, select 53; `key` 1, `state` 2), commands (switch 33, number 51, select 54,
//! button 62; `key` 1, `state` 2).

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hmac::Mac;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Current, Power, Soc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const PORT: u16 = 6053;

// ---------------------------------------------------------------------------- protobuf

pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let x = *b.get(*i)?;
        *i += 1;
        v |= u64::from(x & 0x7F) << shift;
        if x & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

pub fn field_varint(out: &mut Vec<u8>, field: u32, v: u64) {
    put_varint(out, u64::from(field << 3));
    put_varint(out, v);
}

pub fn field_bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
    put_varint(out, u64::from(field << 3 | 2));
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

pub fn field_fixed32(out: &mut Vec<u8>, field: u32, v: u32) {
    put_varint(out, u64::from(field << 3 | 5));
    out.extend_from_slice(&v.to_le_bytes());
}

#[derive(Clone, Debug, PartialEq)]
pub enum Wire {
    Varint(u64),
    Fixed32(u32),
    Fixed64(u64),
    Bytes(Vec<u8>),
}

/// The fields of a message (field number, value).
pub fn fields(b: &[u8]) -> Vec<(u32, Wire)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(tag) = varint(b, &mut i) else { break };
        let (f, w) = ((tag >> 3) as u32, tag & 7);
        let v = match w {
            0 => match varint(b, &mut i) {
                Some(v) => Wire::Varint(v),
                None => break,
            },
            1 => match b.get(i..i + 8) {
                Some(x) => {
                    i += 8;
                    Wire::Fixed64(u64::from_le_bytes(x.try_into().expect("8")))
                }
                None => break,
            },
            2 => {
                let Some(n) = varint(b, &mut i) else { break };
                let Some(x) = b.get(i..i + n as usize) else { break };
                i += n as usize;
                Wire::Bytes(x.to_vec())
            }
            5 => match b.get(i..i + 4) {
                Some(x) => {
                    i += 4;
                    Wire::Fixed32(u32::from_le_bytes(x.try_into().expect("4")))
                }
                None => break,
            },
            _ => break,
        };
        out.push((f, v));
    }
    out
}

pub fn get(fs: &[(u32, Wire)], f: u32) -> Option<&Wire> {
    fs.iter().find(|(n, _)| *n == f).map(|(_, w)| w)
}

pub fn get_u32(fs: &[(u32, Wire)], f: u32) -> Option<u32> {
    match get(fs, f)? {
        Wire::Fixed32(v) => Some(*v),
        Wire::Varint(v) => Some(*v as u32),
        _ => None,
    }
}

pub fn get_bool(fs: &[(u32, Wire)], f: u32) -> bool {
    matches!(get(fs, f), Some(Wire::Varint(v)) if *v != 0)
}

pub fn get_str(fs: &[(u32, Wire)], f: u32) -> Option<String> {
    match get(fs, f)? {
        Wire::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    }
}

// ------------------------------------------------------------------------------- Noise

type HmacSha256 = hmac::Hmac<Sha256>;

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <HmacSha256 as Mac>::new_from_slice(key).expect("hmac key");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// The three outputs of the Noise HKDF.
pub fn hkdf(ck: &[u8; 32], ikm: &[u8]) -> ([u8; 32], [u8; 32], [u8; 32]) {
    let t = hmac(ck, &[ikm]);
    let o1 = hmac(&t, &[&[1]]);
    let o2 = hmac(&t, &[&o1, &[2]]);
    let o3 = hmac(&t, &[&o2, &[3]]);
    (o1, o2, o3)
}

/// One direction of transport encryption.
pub struct Cipher {
    key: [u8; 32],
    n: u64,
}

impl Cipher {
    fn nonce(&self) -> Nonce {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&self.n.to_le_bytes());
        n.into()
    }

    pub fn encrypt(&mut self, ad: &[u8], plain: &[u8]) -> Vec<u8> {
        let c = ChaCha20Poly1305::new(Key::from_slice(&self.key));
        let out = c
            .encrypt(&self.nonce(), Payload { msg: plain, aad: ad })
            .expect("encrypt");
        self.n += 1;
        out
    }

    pub fn decrypt(&mut self, ad: &[u8], data: &[u8]) -> Option<Vec<u8>> {
        let c = ChaCha20Poly1305::new(Key::from_slice(&self.key));
        let out = c.decrypt(&self.nonce(), Payload { msg: data, aad: ad }).ok()?;
        self.n += 1;
        Some(out)
    }
}

/// The initiator's side of `Noise_NNpsk0_25519_ChaChaPoly_SHA256`.
pub struct Handshake {
    ck: [u8; 32],
    h: [u8; 32],
    k: Option<Cipher>,
    e: x25519_dalek::StaticSecret,
}

impl Handshake {
    pub fn new(prologue: &[u8], psk: &[u8; 32], e: x25519_dalek::StaticSecret) -> Self {
        let h: [u8; 32] = Sha256::digest(b"Noise_NNpsk0_25519_ChaChaPoly_SHA256").into();
        let mut s = Self { ck: h, h, k: None, e };
        s.mix_hash(prologue);
        // psk
        let (ck, th, tk) = hkdf(&s.ck, psk);
        s.ck = ck;
        s.mix_hash(&th);
        s.k = Some(Cipher { key: tk, n: 0 });
        s
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut d = Sha256::new();
        d.update(self.h);
        d.update(data);
        self.h = d.finalize().into();
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (ck, tk, _) = hkdf(&self.ck, ikm);
        self.ck = ck;
        self.k = Some(Cipher { key: tk, n: 0 });
    }

    fn encrypt_and_hash(&mut self, plain: &[u8]) -> Vec<u8> {
        let h = self.h;
        let c = match &mut self.k {
            Some(k) => k.encrypt(&h, plain),
            None => plain.to_vec(),
        };
        self.mix_hash(&c);
        c
    }

    fn decrypt_and_hash(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        let h = self.h;
        let p = match &mut self.k {
            Some(k) => k.decrypt(&h, data)?,
            None => data.to_vec(),
        };
        self.mix_hash(data);
        Some(p)
    }

    /// The first message: `e` and an empty payload.
    pub fn write(&mut self) -> Vec<u8> {
        self.write_payload(&[])
    }

    pub fn write_payload(&mut self, payload: &[u8]) -> Vec<u8> {
        let e_pub = x25519_dalek::PublicKey::from(&self.e);
        self.mix_hash(e_pub.as_bytes());
        self.mix_key(e_pub.as_bytes());
        let mut out = e_pub.as_bytes().to_vec();
        out.extend(self.encrypt_and_hash(payload));
        out
    }

    /// Reads the answer (`e`, `ee`) and returns the ciphers (send, receive).
    pub fn read(self, msg: &[u8]) -> Option<(Cipher, Cipher)> {
        self.read_payload(msg).map(|(_, tx, rx)| (tx, rx))
    }

    pub fn read_payload(mut self, msg: &[u8]) -> Option<(Vec<u8>, Cipher, Cipher)> {
        let re: [u8; 32] = msg.get(..32)?.try_into().ok()?;
        self.mix_hash(&re);
        self.mix_key(&re);
        let dh = self.e.diffie_hellman(&x25519_dalek::PublicKey::from(re));
        self.mix_key(dh.as_bytes());
        let p = self.decrypt_and_hash(&msg[32..])?;
        let (k1, k2, _) = hkdf(&self.ck, &[]);
        Some((p, Cipher { key: k1, n: 0 }, Cipher { key: k2, n: 0 }))
    }
}

// -------------------------------------------------------------------------- connection

pub struct Api {
    stream: TcpStream,
    noise: Option<(Cipher, Cipher)>,
}

const TIMEOUT: Duration = Duration::from_secs(10);

fn io(e: impl std::fmt::Display) -> Error {
    Error::Connect(e.to_string())
}

impl Api {
    pub async fn connect(host: &str, port: u16, key: Option<&str>) -> Result<Self> {
        let stream = tokio::time::timeout(TIMEOUT, TcpStream::connect((host, port)))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(io)?;
        let mut api = Self { stream, noise: None };
        if let Some(k) = key.map(str::trim).filter(|k| !k.is_empty()) {
            use base64::Engine;
            let psk: [u8; 32] = base64::engine::general_purpose::STANDARD
                .decode(k)
                .ok()
                .and_then(|b| b.try_into().ok())
                .ok_or_else(|| Error::Config("encryption key: 32 bytes in Base64".into()))?;
            let mut prologue = b"NoiseAPIInit".to_vec();
            prologue.extend_from_slice(&0u16.to_be_bytes());
            let mut hs = Handshake::new(
                &prologue,
                &psk,
                x25519_dalek::StaticSecret::random_from_rng(rand::rngs::OsRng),
            );
            api.write_noise_frame(&[]).await?;
            let mut m = vec![0u8];
            m.extend(hs.write());
            api.write_noise_frame(&m).await?;
            let hello = api.read_noise_frame().await?;
            if hello.first() != Some(&1) {
                return Err(Error::Protocol("ESPHome: unexpected server hello".into()));
            }
            let reply = api.read_noise_frame().await?;
            match reply.split_first() {
                Some((0, msg)) => {
                    api.noise =
                        Some(hs.read(msg).ok_or_else(|| {
                            Error::Device("ESPHome: handshake failed, check the key".into())
                        })?);
                }
                Some((_, reason)) => {
                    return Err(Error::Device(format!(
                        "ESPHome refused the handshake: {}",
                        String::from_utf8_lossy(reason)
                    )));
                }
                None => return Err(Error::Protocol("ESPHome: empty handshake answer".into())),
            }
        }
        Ok(api)
    }

    async fn write_noise_frame(&mut self, data: &[u8]) -> Result<()> {
        let mut f = vec![1u8];
        f.extend_from_slice(&(data.len() as u16).to_be_bytes());
        f.extend_from_slice(data);
        self.stream.write_all(&f).await.map_err(io)
    }

    async fn read_noise_frame(&mut self) -> Result<Vec<u8>> {
        let mut h = [0u8; 3];
        tokio::time::timeout(TIMEOUT, self.stream.read_exact(&mut h))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(io)?;
        if h[0] != 1 {
            return Err(Error::Config(
                "ESPHome: the device does not use encryption, leave the key empty".into(),
            ));
        }
        let mut b = vec![0u8; usize::from(u16::from_be_bytes([h[1], h[2]]))];
        tokio::time::timeout(TIMEOUT, self.stream.read_exact(&mut b))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(io)?;
        Ok(b)
    }

    pub async fn send(&mut self, ty: u16, payload: &[u8]) -> Result<()> {
        match &mut self.noise {
            Some((tx, _)) => {
                let mut p = ty.to_be_bytes().to_vec();
                p.extend_from_slice(&(payload.len() as u16).to_be_bytes());
                p.extend_from_slice(payload);
                let c = tx.encrypt(&[], &p);
                self.write_noise_frame(&c).await
            }
            None => {
                let mut f = vec![0u8];
                put_varint(&mut f, payload.len() as u64);
                put_varint(&mut f, u64::from(ty));
                f.extend_from_slice(payload);
                self.stream.write_all(&f).await.map_err(io)
            }
        }
    }

    async fn byte(&mut self) -> Result<u8> {
        self.stream.read_u8().await.map_err(io)
    }

    async fn read_varint(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte().await?;
            v |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(Error::Protocol("ESPHome: bad varint".into()))
    }

    /// The next message (type, payload).
    pub async fn recv(&mut self) -> Result<(u16, Vec<u8>)> {
        if self.noise.is_some() {
            let f = self.read_noise_frame().await?;
            let (_, rx) = self.noise.as_mut().expect("noise");
            let p = rx
                .decrypt(&[], &f)
                .ok_or_else(|| Error::Protocol("ESPHome: decryption failed".into()))?;
            if p.len() < 4 {
                return Err(Error::Protocol("ESPHome: short message".into()));
            }
            let ty = u16::from_be_bytes([p[0], p[1]]);
            let n = usize::from(u16::from_be_bytes([p[2], p[3]])).min(p.len() - 4);
            return Ok((ty, p[4..4 + n].to_vec()));
        }
        let first = self.byte().await?;
        if first == 1 {
            return Err(Error::Config(
                "ESPHome: the device needs the encryption key".into(),
            ));
        }
        if first != 0 {
            return Err(Error::Protocol("ESPHome: bad frame".into()));
        }
        let n = self.read_varint().await? as usize;
        let ty = self.read_varint().await? as u16;
        let mut b = vec![0u8; n];
        self.stream.read_exact(&mut b).await.map_err(io)?;
        Ok((ty, b))
    }
}

// ------------------------------------------------------------------------------ device

/// Entity kinds by their list message type.
pub const BINARY_SENSOR: u16 = 12;
pub const SENSOR: u16 = 16;
pub const SWITCH: u16 = 17;
pub const TEXT_SENSOR: u16 = 18;
pub const NUMBER: u16 = 49;
pub const SELECT: u16 = 52;
pub const BUTTON: u16 = 61;

#[derive(Clone, Debug, PartialEq)]
pub struct Entity {
    pub kind: u16,
    pub key: u32,
    pub object_id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Number(f32),
    Bool(bool),
    Text(String),
}

/// An ESPHome device with its entities and their latest states.
pub struct Device {
    api: Api,
    pub entities: Vec<Entity>,
    pub states: HashMap<u32, State>,
}

/// Applies a state message; false for other messages.
pub fn apply_state(states: &mut HashMap<u32, State>, ty: u16, payload: &[u8]) -> bool {
    let fs = fields(payload);
    let Some(key) = get_u32(&fs, 1) else { return false };
    let missing = |f: u32| get_bool(&fs, f);
    let st = match ty {
        21 if !missing(3) => State::Bool(get_bool(&fs, 2)),
        26 if !missing(4) => State::Bool(get_bool(&fs, 2)),
        25 | 50 if !missing(3) => match get(&fs, 2) {
            Some(Wire::Fixed32(v)) => State::Number(f32::from_bits(*v)),
            _ => State::Number(0.0),
        },
        27 | 53 if !missing(3) => State::Text(get_str(&fs, 2).unwrap_or_default()),
        21 | 25 | 26 | 27 | 50 | 53 => {
            states.remove(&key);
            return true;
        }
        _ => return false,
    };
    states.insert(key, st);
    true
}

impl Device {
    pub async fn open(host: &str, port: u16, key: Option<&str>, password: Option<&str>) -> Result<Self> {
        let mut api = Api::connect(host, port, key).await?;
        let mut hello = Vec::new();
        field_bytes(&mut hello, 1, b"openhems");
        field_varint(&mut hello, 2, 1);
        field_varint(&mut hello, 3, 10);
        api.send(1, &hello).await?;
        let mut d = Self {
            api,
            entities: Vec::new(),
            states: HashMap::new(),
        };
        d.wait_for(2).await?;
        if let Some(p) = password.filter(|p| !p.is_empty()) {
            let mut a = Vec::new();
            field_bytes(&mut a, 1, p.as_bytes());
            d.api.send(3, &a).await?;
            let r = d.wait_for(4).await?;
            if get_bool(&fields(&r), 1) {
                return Err(Error::Config("ESPHome: wrong password".into()));
            }
        }
        d.api.send(11, &[]).await?;
        loop {
            let (ty, p) = d.next().await?;
            match ty {
                19 => break,
                BINARY_SENSOR | SENSOR | SWITCH | TEXT_SENSOR | NUMBER | SELECT | BUTTON => {
                    let fs = fields(&p);
                    if let Some(key) = get_u32(&fs, 2) {
                        d.entities.push(Entity {
                            kind: ty,
                            key,
                            object_id: get_str(&fs, 1).unwrap_or_default(),
                            name: get_str(&fs, 3).unwrap_or_default(),
                        });
                    }
                }
                _ => {}
            }
        }
        d.api.send(20, &[]).await?;
        Ok(d)
    }

    /// The next message, answering pings and disconnects on the way.
    async fn next(&mut self) -> Result<(u16, Vec<u8>)> {
        loop {
            let (ty, p) = tokio::time::timeout(TIMEOUT, self.api.recv())
                .await
                .map_err(|_| Error::Timeout)??;
            match ty {
                7 => self.api.send(8, &[]).await?,
                5 => {
                    let _ = self.api.send(6, &[]).await;
                    return Err(Error::Connect("ESPHome device closed the connection".into()));
                }
                _ => {
                    if !apply_state(&mut self.states, ty, &p) {
                        return Ok((ty, p));
                    }
                }
            }
        }
    }

    async fn wait_for(&mut self, want: u16) -> Result<Vec<u8>> {
        loop {
            let (ty, p) = self.next().await?;
            if ty == want {
                return Ok(p);
            }
        }
    }

    /// Takes the messages that arrive within `within` (states update on the way).
    pub async fn pump(&mut self, within: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            match tokio::time::timeout_at(deadline, self.api.recv()).await {
                Err(_) => return Ok(()),
                Ok(Err(e)) => return Err(e),
                Ok(Ok((7, _))) => self.api.send(8, &[]).await?,
                Ok(Ok((5, _))) => {
                    let _ = self.api.send(6, &[]).await;
                    return Err(Error::Connect("ESPHome device closed the connection".into()));
                }
                Ok(Ok((ty, p))) => {
                    apply_state(&mut self.states, ty, &p);
                }
            }
        }
    }

    /// The entity of a kind by its name or object id.
    pub fn find(&self, kind: u16, name: &str) -> Option<&Entity> {
        self.entities.iter().find(|e| {
            e.kind == kind && (e.name.eq_ignore_ascii_case(name) || e.object_id.eq_ignore_ascii_case(name))
        })
    }

    pub fn state(&self, kind: u16, name: &str) -> Option<&State> {
        self.states.get(&self.find(kind, name)?.key)
    }

    pub fn number(&self, kind: u16, name: &str) -> Option<f64> {
        match self.state(kind, name)? {
            State::Number(v) if v.is_finite() => Some(f64::from(*v)),
            _ => None,
        }
    }

    pub fn boolean(&self, kind: u16, name: &str) -> Option<bool> {
        match self.state(kind, name)? {
            State::Bool(v) => Some(*v),
            _ => None,
        }
    }

    pub async fn set_switch(&mut self, name: &str, on: bool) -> Result<()> {
        let key = self
            .find(SWITCH, name)
            .ok_or_else(|| Error::Unsupported(format!("switch {name}")))?
            .key;
        let mut m = Vec::new();
        field_fixed32(&mut m, 1, key);
        field_varint(&mut m, 2, u64::from(on));
        self.api.send(33, &m).await
    }

    pub async fn set_number(&mut self, name: &str, v: f32) -> Result<()> {
        let key = self
            .find(NUMBER, name)
            .ok_or_else(|| Error::Unsupported(format!("number {name}")))?
            .key;
        let mut m = Vec::new();
        field_fixed32(&mut m, 1, key);
        field_fixed32(&mut m, 2, v.to_bits());
        self.api.send(51, &m).await
    }
}

// ----------------------------------------------------------------- Tesla over Bluetooth

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EsphomeTeslaConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    /// Encryption key of the ESPHome API (Base64), empty without encryption.
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

fn port() -> u16 {
    PORT
}

/// A Tesla through an ESP32 with the ESPHome Tesla BLE firmware, as the charger: sensors
/// `Battery` (%) and `Charger Power` (kW), binary sensor `Charger` (plugged in), switch
/// `Charger` (charging) and number `Charging Amps`.
pub struct EsphomeTesla {
    cfg: EsphomeTeslaConfig,
    dev: Option<Device>,
}

impl EsphomeTesla {
    pub fn new(cfg: EsphomeTeslaConfig) -> Self {
        Self { cfg, dev: None }
    }

    async fn dev(&mut self) -> Result<&mut Device> {
        if self.dev.is_none() {
            let d = Device::open(
                self.cfg.host.trim(),
                self.cfg.port,
                self.cfg.api_key.as_deref(),
                self.cfg.password.as_deref(),
            )
            .await?;
            self.dev = Some(d);
        }
        Ok(self.dev.as_mut().expect("opened"))
    }
}

pub fn tesla_updates(d: &Device, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
    if let Some(kw) = d.number(SENSOR, "Charger Power") {
        push(Channel::Power, Value::Power(Power::watts(kw * 1000.0)));
    }
    if let Some(s) = d.number(SENSOR, "Battery").filter(|s| (0.0..=100.0).contains(s)) {
        push(Channel::Soc, Value::Soc(Soc::percent(s)));
    }
    if let Some(p) = d.boolean(BINARY_SENSOR, "Charger") {
        push(Channel::VehicleConnected, Value::Bool(p));
    }
    if let Some(c) = d.boolean(SWITCH, "Charger") {
        push(Channel::Active, Value::Bool(c));
    }
    out
}

#[async_trait]
impl Driver for EsphomeTesla {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Tesla".into(),
            model: "Vehicle over Bluetooth (ESPHome)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::Soc),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::CurrentLimit),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.dev().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = self.dev().await?.pump(Duration::from_secs(2)).await;
        if let Err(e) = r {
            self.dev = None;
            return Err(e);
        }
        Ok(tesla_updates(self.dev.as_ref().expect("open"), cx.now()))
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let d = self.dev().await?;
        let r = match c {
            Control::Switch => d
                .set_switch("Charger", v.as_bool().unwrap_or(false))
                .await
                .map(|_| None),
            Control::CurrentLimit => {
                let a = v.as_current().map(|a| a.a().round()).unwrap_or(0.0).max(0.0);
                if a < 1.0 {
                    d.set_switch("Charger", false).await.map(|_| None)
                } else {
                    let r = d.set_number("Charging Amps", a as f32).await;
                    if r.is_ok() && d.boolean(SWITCH, "Charger") == Some(false) {
                        d.set_switch("Charger", true).await?;
                    }
                    r.map(|_| Some(Value::Current(Current::amps(a))))
                }
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        match r {
            Ok(read_back) => Ok(ApplyOutcome::Applied { read_back }),
            Err(e) => {
                self.dev = None;
                Err(e)
            }
        }
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.dev = None;
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(10)
    }
}

// ---------------------------------------------------------------------- any ESPHome device

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EsphomeDeviceConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    /// What the device measures: grid, pv, battery or consumer.
    #[serde(default = "grid")]
    pub asset_kind: String,
    /// Sensor with the power (name or object id).
    #[serde(default)]
    pub power_entity: Option<String>,
    /// Unit of the power sensor: W or kW.
    #[serde(default = "watts")]
    pub power_unit: String,
    /// The sensor counts the other way (e.g. production or discharge positive).
    #[serde(default)]
    pub negate: bool,
    #[serde(default)]
    pub soc_entity: Option<String>,
    /// Energy counters in kWh.
    #[serde(default)]
    pub energy_in_entity: Option<String>,
    #[serde(default)]
    pub energy_out_entity: Option<String>,
    /// Switch the household lets the HEMS turn on and off.
    #[serde(default)]
    pub switch_entity: Option<String>,
}

fn grid() -> String {
    "grid".into()
}

fn watts() -> String {
    "W".into()
}

fn some(o: &Option<String>) -> Option<&str> {
    o.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

pub struct EsphomeDevice {
    cfg: EsphomeDeviceConfig,
    dev: Option<Device>,
}

impl EsphomeDevice {
    pub fn new(cfg: EsphomeDeviceConfig) -> Self {
        Self { cfg, dev: None }
    }

    fn kind(&self) -> AssetKind {
        match self.cfg.asset_kind.trim().to_ascii_lowercase().as_str() {
            "pv" => AssetKind::Pv,
            "battery" => AssetKind::Battery,
            "consumer" | "load" => AssetKind::Load,
            _ => AssetKind::Grid,
        }
    }

    async fn dev(&mut self) -> Result<&mut Device> {
        if self.dev.is_none() {
            self.dev = Some(
                Device::open(
                    self.cfg.host.trim(),
                    self.cfg.port,
                    self.cfg.api_key.as_deref(),
                    self.cfg.password.as_deref(),
                )
                .await?,
            );
        }
        Ok(self.dev.as_mut().expect("opened"))
    }
}

/// Channel updates of a configured device. Production (pv) counts negative.
pub fn device_updates(
    cfg: &EsphomeDeviceConfig,
    pv: bool,
    d: &Device,
    now: jiff::Timestamp,
) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("device", c, v, now));
    if let Some(w) = some(&cfg.power_entity).and_then(|e| d.number(SENSOR, e)) {
        let mut w = if cfg.power_unit.trim().eq_ignore_ascii_case("kw") {
            w * 1000.0
        } else {
            w
        };
        if cfg.negate {
            w = -w;
        }
        if pv {
            w = -w.abs();
        }
        push(Channel::Power, Value::Power(Power::watts(w)));
    }
    if let Some(s) = some(&cfg.soc_entity)
        .and_then(|e| d.number(SENSOR, e))
        .filter(|s| (0.0..=100.0).contains(s))
    {
        push(Channel::Soc, Value::Soc(Soc::percent(s)));
    }
    for (e, c) in [
        (&cfg.energy_in_entity, Channel::EnergyIn),
        (&cfg.energy_out_entity, Channel::EnergyOut),
    ] {
        if let Some(kwh) = some(e).and_then(|e| d.number(SENSOR, e)) {
            push(c, Value::Energy(openhems_units::Energy::wh(kwh * 1000.0)));
        }
    }
    if let Some(on) = some(&cfg.switch_entity).and_then(|e| d.boolean(SWITCH, e)) {
        push(Channel::Active, Value::Bool(on));
    }
    out
}

#[async_trait]
impl Driver for EsphomeDevice {
    fn describe(&self) -> DeviceDescription {
        let mut caps = Vec::new();
        if some(&self.cfg.power_entity).is_some() {
            caps.push(Capability::Reads(Channel::Power));
        }
        if some(&self.cfg.soc_entity).is_some() {
            caps.push(Capability::Reads(Channel::Soc));
        }
        if some(&self.cfg.energy_in_entity).is_some() {
            caps.push(Capability::Reads(Channel::EnergyIn));
        }
        if some(&self.cfg.energy_out_entity).is_some() {
            caps.push(Capability::Reads(Channel::EnergyOut));
        }
        if some(&self.cfg.switch_entity).is_some() {
            caps.push(Capability::Reads(Channel::Active));
            caps.push(Capability::Accepts(Control::Switch));
        }
        DeviceDescription {
            vendor: "ESPHome".into(),
            model: "Device (native API)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "device".into(),
                kind: self.kind(),
                capabilities: caps,
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.dev().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = self.dev().await?.pump(Duration::from_secs(2)).await;
        if let Err(e) = r {
            self.dev = None;
            return Err(e);
        }
        let pv = self.kind() == AssetKind::Pv;
        Ok(device_updates(
            &self.cfg,
            pv,
            self.dev.as_ref().expect("open"),
            cx.now(),
        ))
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (Control::Switch, Some(name)) = (c, some(&self.cfg.switch_entity).map(str::to_owned)) else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        let on = v.as_bool().unwrap_or(false);
        if let Err(e) = self.dev().await?.set_switch(&name, on).await {
            self.dev = None;
            return Err(e);
        }
        Ok(ApplyOutcome::Applied {
            read_back: Some(Value::Bool(on)),
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.dev = None;
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protobuf() {
        let mut m = Vec::new();
        field_fixed32(&mut m, 1, 0xDEAD_BEEF);
        field_fixed32(&mut m, 2, 7.5f32.to_bits());
        field_bytes(&mut m, 3, b"Battery");
        field_varint(&mut m, 4, 300);
        let fs = fields(&m);
        assert_eq!(get_u32(&fs, 1), Some(0xDEAD_BEEF));
        assert_eq!(get(&fs, 2), Some(&Wire::Fixed32(7.5f32.to_bits())));
        assert_eq!(get_str(&fs, 3).as_deref(), Some("Battery"));
        assert_eq!(get(&fs, 4), Some(&Wire::Varint(300)));

        let mut states = HashMap::new();
        let mut s = Vec::new();
        field_fixed32(&mut s, 1, 9);
        field_fixed32(&mut s, 2, 63.0f32.to_bits());
        assert!(apply_state(&mut states, 25, &s));
        assert_eq!(states.get(&9), Some(&State::Number(63.0)));
        let mut sw = Vec::new();
        field_fixed32(&mut sw, 1, 10);
        field_varint(&mut sw, 2, 1);
        assert!(apply_state(&mut states, 26, &sw));
        assert_eq!(states.get(&10), Some(&State::Bool(true)));
        assert!(!apply_state(&mut states, 2, &sw));
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn noise_test_vector() {
        // Noise_NNpsk0_25519_ChaChaPoly_SHA256 from the public Noise test vectors.
        let psk: [u8; 32] = hex("54686973206973206d7920417573747269616e20706572737065637469766521")
            .try_into()
            .unwrap();
        let e: [u8; 32] = hex("893e28b9dc6ca8d611ab664754b8ceb7bac5117349a4439a6b0569da977c464a")
            .try_into()
            .unwrap();
        let mut i = Handshake::new(
            &hex("4a6f686e2047616c74"),
            &psk,
            x25519_dalek::StaticSecret::from(e),
        );
        let m1 = i.write_payload(&hex("4c756477696720766f6e204d69736573"));
        assert_eq!(
            m1,
            hex(
                "ca35def5ae56cec33dc2036731ab14896bc4c75dbb07a61f879f8e3afa4c794479b962b8aff8485742ac32f905ba45369e2465fb59e138a93d67a0d1266b6a54"
            )
        );
        let (p, mut tx, mut rx) = i
            .read_payload(&hex(
                "95ebc60d2b1fa672c1f46a8aa265ef51bfe38e7ccb39ec5be34069f144808843d6062704d5a9c422a8e834423f8c1feada7e8d0d910a1a2cd030fb584221e3",
            ))
            .unwrap();
        assert_eq!(p, hex("4d757272617920526f746862617264"));
        assert_eq!(
            tx.encrypt(&[], &hex("462e20412e20486179656b")),
            hex("e632c3763d7669067383433197a3baddf146e9e70ad4b4e9e59e0f")
        );
        assert_eq!(
            rx.decrypt(
                &[],
                &hex("64c6bee32ea91c8474bb4c21d7a700109ad45af77b29764ba5eb1e")
            )
            .unwrap(),
            hex("4361726c204d656e676572")
        );
    }

    #[test]
    fn noise_against_a_responder() {
        // A responder written from the Noise rules, to check the initiator end to end.
        let psk = [7u8; 32];
        let prologue = b"NoiseAPIInit\x00\x00";
        let mut i = Handshake::new(prologue, &psk, x25519_dalek::StaticSecret::from([1u8; 32]));
        let m1 = i.write();
        assert_eq!(m1.len(), 32 + 16);

        let mut r = Handshake::new(prologue, &psk, x25519_dalek::StaticSecret::from([2u8; 32]));
        // responder reads e
        let ie: [u8; 32] = m1[..32].try_into().unwrap();
        r.mix_hash(&ie);
        r.mix_key(&ie);
        r.decrypt_and_hash(&m1[32..]).unwrap();
        // responder writes e, ee
        let re = x25519_dalek::PublicKey::from(&r.e);
        r.mix_hash(re.as_bytes());
        r.mix_key(re.as_bytes());
        let dh = r.e.diffie_hellman(&x25519_dalek::PublicKey::from(ie));
        r.mix_key(dh.as_bytes());
        let mut m2 = re.as_bytes().to_vec();
        m2.extend(r.encrypt_and_hash(&[]));
        let (rk1, rk2, _) = hkdf(&r.ck, &[]);

        let (mut tx, mut rx) = i.read(&m2).unwrap();
        let mut r_rx = Cipher { key: rk1, n: 0 };
        let mut r_tx = Cipher { key: rk2, n: 0 };
        let c = tx.encrypt(&[], b"hello");
        assert_eq!(r_rx.decrypt(&[], &c).unwrap(), b"hello");
        let c = r_tx.encrypt(&[], b"world");
        assert_eq!(rx.decrypt(&[], &c).unwrap(), b"world");

        // A wrong key fails the handshake.
        let mut bad = Handshake::new(prologue, &[8u8; 32], x25519_dalek::StaticSecret::from([1u8; 32]));
        let _ = bad.write();
        assert!(bad.read(&m2).is_none());
    }
}
