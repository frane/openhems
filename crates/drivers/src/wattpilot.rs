//! Fronius Wattpilot, local WebSocket API (`ws://<host>/ws`).
//!
//! The Wattpilot speaks the go-e keys (`car`, `amp`, `nrg`, `frc`, `psm`, `eto`) over a
//! WebSocket instead of HTTP:
//! - After `hello` (serial, `secured`) and `authRequired` (`token1`, `token2`) the client
//!   answers with `auth`: `token3` random, `hash = sha256(token3 + token2 + sha256(token1 +
//!   pw))`, where `pw` is the first 32 characters of base64(PBKDF2-HMAC-SHA512(password,
//!   serial, 100000 rounds, 256 bytes)).
//! - The charger then sends `fullStatus` (possibly in parts) and `deltaStatus` messages.
//! - Values are set with `setValue {requestId, key, value}`; on secured connections the
//!   message is wrapped in `securedMsg {data, requestId: "<n>sm", hmac}`, the HMAC-SHA256
//!   of `data` keyed with `pw`.

use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use futures::{SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde_json::{Map, Value as Json, json};
use sha2::{Digest, Sha256, Sha512};
use tokio_tungstenite::tungstenite::Message;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// PBKDF2 with HMAC-SHA512.
pub fn pbkdf2_sha512(password: &[u8], salt: &[u8], rounds: u32, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut block = 1u32;
    while out.len() < len {
        let mut mac = Hmac::<Sha512>::new_from_slice(password).expect("any key length");
        mac.update(salt);
        mac.update(&block.to_be_bytes());
        let mut u = mac.finalize().into_bytes();
        let mut t = u;
        for _ in 1..rounds {
            let mut mac = Hmac::<Sha512>::new_from_slice(password).expect("any key length");
            mac.update(&u);
            u = mac.finalize().into_bytes();
            for (a, b) in t.iter_mut().zip(u.iter()) {
                *a ^= b;
            }
        }
        out.extend_from_slice(&t);
        block += 1;
    }
    out.truncate(len);
    out
}

/// The password as the Wattpilot expects it in the handshake.
pub fn hashed_password(password: &str, serial: &str, rounds: u32) -> String {
    let k = pbkdf2_sha512(password.as_bytes(), serial.as_bytes(), rounds, 256);
    let b = base64::engine::general_purpose::STANDARD.encode(k);
    b[..32].to_owned()
}

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The `auth` answer to `authRequired`.
pub fn auth_message(token1: &str, token2: &str, token3: &str, pw: &str) -> Json {
    let hash1 = sha256_hex(&format!("{token1}{pw}"));
    let hash = sha256_hex(&format!("{token3}{token2}{hash1}"));
    json!({ "type": "auth", "token3": token3, "hash": hash })
}

/// A `setValue` request, wrapped when the connection is secured.
pub fn set_message(id: u64, key: &str, value: Json, secured: Option<&str>) -> Json {
    let inner = json!({ "type": "setValue", "requestId": id, "key": key, "value": value });
    match secured {
        None => inner,
        Some(pw) => {
            let data = inner.to_string();
            let mut mac = Hmac::<Sha256>::new_from_slice(pw.as_bytes()).expect("any key length");
            mac.update(data.as_bytes());
            let h: String = mac
                .finalize()
                .into_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            json!({ "type": "securedMsg", "data": data, "requestId": format!("{id}sm"), "hmac": h })
        }
    }
}

pub struct Wattpilot {
    host: String,
    password: String,
    ws: Option<Ws>,
    pw: String,
    secured: bool,
    serial: String,
    state: Map<String, Json>,
    next_id: u64,
}

impl Wattpilot {
    pub fn new(host: &str, password: &str) -> Self {
        Self {
            host: host
                .trim_start_matches("http://")
                .trim_end_matches('/')
                .to_owned(),
            password: password.to_owned(),
            ws: None,
            pw: String::new(),
            secured: false,
            serial: String::new(),
            state: Map::new(),
            next_id: 1,
        }
    }

    async fn open(&mut self) -> Result<()> {
        let url = format!("ws://{}/ws", self.host);
        let (mut ws, _) =
            tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(url))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let msg = tokio::time::timeout_at(deadline, ws.next())
                .await
                .map_err(|_| Error::Timeout)?
                .ok_or_else(|| Error::Connect("closed during sign-in".into()))?
                .map_err(|e| Error::Connect(e.to_string()))?;
            let Message::Text(t) = msg else { continue };
            let v: Json = serde_json::from_str(&t).map_err(|e| Error::Protocol(e.to_string()))?;
            match v.get("type").and_then(Json::as_str) {
                Some("hello") => {
                    self.serial = v
                        .get("serial")
                        .and_then(Json::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    self.secured = v.get("secured").and_then(Json::as_bool).unwrap_or(false);
                }
                Some("authRequired") => {
                    let pw = self.password.clone();
                    let serial = self.serial.clone();
                    // 100000 PBKDF2 rounds: keep them off the async workers.
                    self.pw = tokio::task::spawn_blocking(move || hashed_password(&pw, &serial, 100_000))
                        .await
                        .map_err(|e| Error::Protocol(e.to_string()))?;
                    let t1 = v.get("token1").and_then(Json::as_str).unwrap_or_default();
                    let t2 = v.get("token2").and_then(Json::as_str).unwrap_or_default();
                    let t3: String = (0..16).map(|_| format!("{:02x}", rand::random::<u8>())).collect();
                    let a = auth_message(t1, t2, &t3, &self.pw);
                    ws.send(Message::text(a.to_string()))
                        .await
                        .map_err(|e| Error::Connect(e.to_string()))?;
                }
                Some("authSuccess") => break,
                Some("authError") => return Err(Error::Config("Wattpilot refused the password".into())),
                Some("fullStatus" | "deltaStatus") => merge(&mut self.state, &v),
                _ => {}
            }
        }
        self.ws = Some(ws);
        Ok(())
    }

    /// Takes in what the charger has sent, waiting up to `wait` for the first message.
    async fn drain(&mut self, wait: Duration) -> Result<()> {
        let Some(ws) = self.ws.as_mut() else { return Ok(()) };
        let mut wait = wait;
        loop {
            match tokio::time::timeout(wait, ws.next()).await {
                Err(_) => return Ok(()),
                Ok(None) => {
                    self.ws = None;
                    return Err(Error::Connect("connection closed".into()));
                }
                Ok(Some(Err(e))) => {
                    self.ws = None;
                    return Err(Error::Connect(e.to_string()));
                }
                Ok(Some(Ok(Message::Text(t)))) => {
                    if let Ok(v) = serde_json::from_str::<Json>(&t) {
                        match v.get("type").and_then(Json::as_str) {
                            Some("fullStatus" | "deltaStatus") => merge(&mut self.state, &v),
                            Some("response") if v.get("success") == Some(&Json::Bool(false)) => {
                                let m = v.get("message").and_then(Json::as_str).unwrap_or("refused");
                                return Err(Error::Device(m.to_owned()));
                            }
                            _ => {}
                        }
                    }
                }
                Ok(Some(Ok(_))) => {}
            }
            wait = Duration::from_millis(50);
        }
    }

    async fn set(&mut self, key: &str, value: Json) -> Result<()> {
        if self.ws.is_none() {
            self.open().await?;
        }
        let id = self.next_id;
        self.next_id += 1;
        let m = set_message(id, key, value, self.secured.then_some(self.pw.as_str()));
        let ws = self.ws.as_mut().expect("open");
        if let Err(e) = ws.send(Message::text(m.to_string())).await {
            self.ws = None;
            return Err(Error::Connect(e.to_string()));
        }
        self.drain(Duration::from_millis(500)).await
    }
}

fn merge(state: &mut Map<String, Json>, v: &Json) {
    if let Some(s) = v.get("status").and_then(Json::as_object) {
        for (k, x) in s {
            state.insert(k.clone(), x.clone());
        }
    }
}

#[async_trait]
impl Driver for Wattpilot {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Fronius".into(),
            model: "Wattpilot".into(),
            serial: (!self.serial.is_empty()).then(|| self.serial.clone()),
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
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.open().await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.ws.is_none() {
            self.open().await?;
        }
        self.drain(Duration::from_millis(1500)).await?;
        Ok(crate::goe::updates(&Json::Object(self.state.clone()), cx.now()))
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match control {
            Control::CurrentLimit => {
                let a = value
                    .as_current()
                    .ok_or_else(|| Error::Unsupported(format!("{value}")))?
                    .a();
                if a < 6.0 {
                    // frc 1: off.
                    self.set("frc", json!(1)).await?;
                } else {
                    self.set("amp", json!(a.clamp(6.0, 32.0).floor() as i64)).await?;
                    self.set("frc", json!(0)).await?;
                }
            }
            Control::Phases => {
                // psm 1: one phase, 2: three phases.
                let p = value.as_f64().unwrap_or(3.0);
                self.set("psm", json!(if p <= 1.0 { 1 } else { 2 })).await?;
            }
            Control::Switch => {
                let on = value.as_bool().unwrap_or(false);
                self.set("frc", json!(if on { 0 } else { 1 })).await?;
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.set("frc", json!(0)).await?;
        self.set("psm", json!(0)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_matches_rfc_vector() {
        // RFC 7914 section 11 (PBKDF2-HMAC-SHA256 vectors exist there; this is the
        // widely published SHA-512 vector for "password"/"salt", 1 round).
        let k = pbkdf2_sha512(b"password", b"salt", 1, 64);
        let hex: String = k.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "867f70cf1ade02cff3752599a3a53dc4af34c7a669815ae5d513554e1c8cf252c02d470a285a0501bad999bfe943c08f050235d7d68b1da55e63f73b60a57fce"
        );
    }

    #[test]
    fn secured_messages_carry_an_hmac() {
        let m = set_message(7, "amp", json!(16), Some("abcdefghijklmnopqrstuvwxyz012345"));
        assert_eq!(m["type"], "securedMsg");
        assert_eq!(m["requestId"], "7sm");
        assert_eq!(m["hmac"].as_str().unwrap().len(), 64);
        let inner: Json = serde_json::from_str(m["data"].as_str().unwrap()).unwrap();
        assert_eq!(inner["key"], "amp");
        assert_eq!(set_message(1, "frc", json!(1), None)["type"], "setValue");
    }

    #[test]
    fn auth_hash_is_hex_sha256() {
        let a = auth_message("t1", "t2", "t3", "pw");
        assert_eq!(a["hash"].as_str().unwrap().len(), 64);
        assert_eq!(a["token3"], "t3");
    }
}
