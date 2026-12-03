//! EcoFlow devices that report only to the EcoFlow app (protobuf over MQTT), with the
//! EcoFlow account.
//!
//! Sign-in: `POST https://api-e.ecoflow.com/auth/login` (or `api.ecoflow.com`) with
//! `{email, password: Base64, scene: "IOT_APP", userType: "ECOFLOW"}` answers
//! `data.token` and `data.user.userId`. `GET /iot-auth/enterprise-development/user/
//! certification` (`Authorization: Bearer <token>`) answers the MQTT account as Base64,
//! AES-256-CFB128 under SHA-256 of the token with the IV `ojsajkqjwk1w2dfg`, PKCS#7:
//! `{certificateAccount, certificatePassword, url, port}`.
//!
//! MQTT over WebSocket (`wss://mqtt-e.ecoflow.com:8084/mqtt` unless the answer names
//! another broker); the client ID is `WEB_<uuid>_<userId>_<appKey>_<ms>_<MD5 of secret,
//! the part before the key and the time, upper case>`, new for every connection.
//! `/app/device/property/<serial>` carries `HeaderMessage {repeated Header header = 1}`;
//! `Header`: `pdata` 1, `enc_type` 6 (1: `pdata` XORed with the low byte of `seq`),
//! `cmd_func` 8, `cmd_id` 9, `seq` 14.
//!
//! Delta 3 generation (Delta 3, Delta 3 Plus/Max, River 3, River 3 Plus): `cmd_func` 254,
//! `cmd_id` 21 holds floats `pow_in_sum_w` 3, `pow_out_sum_w` 4, `pow_get_pv` 361,
//! `pow_get_pv2` 70, `cms_batt_soc` 262; it arrives in parts, so the newest value of each
//! field counts. The battery power is all inputs minus all outputs.

use aes::cipher::{BlockEncrypt, KeyInit};
use async_trait::async_trait;
use md5::{Digest, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS, Transport};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const IV: &[u8; 16] = b"ojsajkqjwk1w2dfg";
/// (app key, secret) pairs of the EcoFlow web portal.
const APP_KEYS: &[(&str, &str)] = &[
    (
        "e80b6010a485434a806e5e531479a37c",
        "aed8900fd005458cb41a762ffe375e1b",
    ),
    (
        "c36fba460766448f892fb1d10ec9a887",
        "2e44ccd5180941f69e305189210658fa",
    ),
    (
        "2bd767c721c04e9da13580e7865dba10",
        "64c51fefca384bd3af7a780cd1c19715",
    ),
    (
        "c71d7eaf92f54d978993b06749b23f8d",
        "7ae9e4834af54fbda072821b379162cc",
    ),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EcoflowAppConfig {
    pub username: String,
    pub password: String,
    pub serial: String,
    /// Device family (see [`fields`]).
    #[serde(default = "delta3")]
    pub family: String,
}

fn delta3() -> String {
    "delta3".into()
}

/// Decrypts the certification answer.
pub fn decrypt_certification(token: &str, data: &str) -> Option<Json> {
    use base64::Engine;
    let c = base64::engine::general_purpose::STANDARD
        .decode(data.trim())
        .ok()?;
    let key: [u8; 32] = sha2::Sha256::digest(token.as_bytes()).into();
    let aes = aes::Aes256::new(&key.into());
    let mut prev = *IV;
    let mut out = Vec::with_capacity(c.len());
    for chunk in c.chunks(16) {
        let mut ks = prev.into();
        aes.encrypt_block(&mut ks);
        for (i, b) in chunk.iter().enumerate() {
            out.push(b ^ ks[i]);
        }
        if chunk.len() == 16 {
            prev.copy_from_slice(chunk);
        }
    }
    if let Some(&p) = out.last()
        && (1..=16).contains(&p)
        && out.len() >= usize::from(p)
        && out[out.len() - usize::from(p)..].iter().all(|b| *b == p)
    {
        out.truncate(out.len() - usize::from(p));
    }
    serde_json::from_slice(&out).ok()
}

pub fn client_id(user: &str, now_ms: i64) -> String {
    let (key, secret) = APP_KEYS[rand::random::<usize>() % APP_KEYS.len()];
    let r: [u8; 16] = rand::random();
    let h: String = r.iter().map(|b| format!("{b:02x}")).collect();
    let u = format!(
        "{}-{}-4{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[13..16],
        &h[16..20],
        &h[20..]
    );
    let base = format!("WEB_{u}_{user}");
    let hash: String = Md5::digest(format!("{secret}{base}{now_ms}").as_bytes())
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    format!("{base}_{key}_{now_ms}_{hash}")
}

// ---------------------------------------------------------------------------- protobuf

enum F<'a> {
    V(u64),
    B(&'a [u8]),
    F32(f32),
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut r = 0u64;
    for shift in (0..64).step_by(7) {
        let x = *b.get(*i)?;
        *i += 1;
        r |= u64::from(x & 0x7F) << shift;
        if x & 0x80 == 0 {
            return Some(r);
        }
    }
    None
}

fn fields(b: &[u8]) -> Vec<(u64, F<'_>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(tag) = varint(b, &mut i) else { break };
        let f = match tag & 7 {
            0 => match varint(b, &mut i) {
                Some(v) => F::V(v),
                None => break,
            },
            1 => {
                if i + 8 > b.len() {
                    break;
                }
                i += 8;
                continue;
            }
            2 => {
                let Some(n) = varint(b, &mut i) else { break };
                let Some(x) = b.get(i..i + n as usize) else { break };
                i += n as usize;
                F::B(x)
            }
            5 => {
                let Some(x) = b.get(i..i + 4) else { break };
                i += 4;
                F::F32(f32::from_le_bytes([x[0], x[1], x[2], x[3]]))
            }
            _ => break,
        };
        out.push((tag >> 3, f));
    }
    out
}

/// (cmd_func, cmd_id, plain payload) of every header in a frame.
pub fn headers(frame: &[u8]) -> Vec<(u64, u64, Vec<u8>)> {
    let mut out = Vec::new();
    for (n, f) in fields(frame) {
        let (1, F::B(h)) = (n, f) else { continue };
        let (mut pdata, mut enc, mut func, mut id, mut seq) = (Vec::new(), 0, 0, 0, 0);
        for (m, g) in fields(h) {
            match (m, g) {
                (1, F::B(p)) => pdata = p.to_vec(),
                (6, F::V(v)) => enc = v,
                (8, F::V(v)) => func = v,
                (9, F::V(v)) => id = v,
                (14, F::V(v)) => seq = v,
                _ => {}
            }
        }
        if enc == 1 {
            let k = (seq & 0xFF) as u8;
            pdata.iter_mut().for_each(|b| *b ^= k);
        }
        out.push((func, id, pdata));
    }
    out
}

/// Fields of a family: (cmd_func, cmd_id) and the field numbers of input sum, output sum,
/// solar inputs and state of charge (floats).
pub struct Fields {
    pub cmd: (u64, u64),
    pub input: u64,
    pub output: u64,
    pub pv: &'static [u64],
    pub soc: u64,
}

pub fn fields_of(family: &str) -> Option<Fields> {
    match family {
        "delta3" => Some(Fields {
            cmd: (254, 21),
            input: 3,
            output: 4,
            pv: &[361, 70],
            soc: 262,
        }),
        _ => None,
    }
}

/// Puts the values of a frame into `state` (field number → value).
pub fn absorb(f: &Fields, frame: &[u8], state: &mut BTreeMap<u64, f64>) {
    for (func, id, p) in headers(frame) {
        if (func, id) != f.cmd {
            continue;
        }
        for (n, v) in fields(&p) {
            if let F::F32(x) = v {
                state.insert(n, f64::from(x));
            }
        }
    }
}

// ---------------------------------------------------------------------------- driver

type State = Arc<Mutex<BTreeMap<u64, f64>>>;

pub struct EcoflowApp {
    cfg: EcoflowAppConfig,
    state: State,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl EcoflowApp {
    pub fn new(cfg: EcoflowAppConfig) -> Self {
        Self {
            cfg,
            state: Arc::default(),
            task: None,
        }
    }

    /// Signs in; returns (user ID, MQTT account, password, host, port).
    async fn sign_in(&self, cx: &DriverCx) -> Result<(String, String, String, String, u16)> {
        use base64::Engine;
        let pw = base64::engine::general_purpose::STANDARD.encode(self.cfg.password.as_bytes());
        let body = json!({"email": self.cfg.username.trim(), "password": pw, "scene": "IOT_APP", "userType": "ECOFLOW"});
        let mut last = String::new();
        for base in ["https://api-e.ecoflow.com", "https://api.ecoflow.com"] {
            let Ok(r) = cx
                .http
                .send(Request::post(format!("{base}/auth/login")).json(&body))
                .await
            else {
                continue;
            };
            let v: Json = r.json().unwrap_or(Json::Null);
            let code = v.get("code").map(|c| c.to_string().trim_matches('"').to_owned());
            if code.as_deref() != Some("0") {
                last = v.get("message").and_then(Json::as_str).unwrap_or("?").to_owned();
                continue;
            }
            let token = v
                .pointer("/data/token")
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_owned();
            let user = v
                .pointer("/data/user/userId")
                .map(|u| u.to_string().trim_matches('"').to_owned())
                .unwrap_or_default();
            let c: Json = cx
                .http
                .send(
                    Request::get(format!(
                        "{base}/iot-auth/enterprise-development/user/certification"
                    ))
                    .bearer(&token),
                )
                .await?
                .json()?;
            let data = c.get("data").and_then(Json::as_str).unwrap_or_default();
            let cert = decrypt_certification(&token, data)
                .ok_or_else(|| Error::Protocol("EcoFlow: MQTT account not readable".into()))?;
            let s = |k: &str| {
                cert.get(k)
                    .map(|x| x.to_string().trim_matches('"').to_owned())
                    .unwrap_or_default()
            };
            let host = Some(s("url"))
                .filter(|h| !h.is_empty() && !h.contains('/'))
                .unwrap_or_else(|| "mqtt-e.ecoflow.com".into());
            return Ok((
                user,
                s("certificateAccount"),
                s("certificatePassword"),
                host,
                8084,
            ));
        }
        Err(Error::Config(format!("EcoFlow refused the sign-in: {last}")))
    }

    async fn start(&mut self, cx: &DriverCx) -> Result<()> {
        if self.task.as_ref().is_some_and(|t| !t.is_finished()) {
            return Ok(());
        }
        let f = fields_of(&self.cfg.family).ok_or_else(|| Error::Config("unknown EcoFlow family".into()))?;
        let (user, account, password, host, port) = self.sign_in(cx).await?;
        let topic = format!("/app/device/property/{}", self.cfg.serial.trim());
        let state = self.state.clone();
        self.task = Some(tokio::spawn(async move {
            loop {
                let id = client_id(&user, jiff::Timestamp::now().as_millisecond());
                let mut o = MqttOptions::new(id, format!("wss://{host}:{port}/mqtt"), port);
                o.set_credentials(&account, &password);
                o.set_keep_alive(std::time::Duration::from_secs(30));
                o.set_max_packet_size(1 << 20, 1 << 20);
                o.set_transport(Transport::wss_with_default_config());
                let (client, mut el) = AsyncClient::new(o, 16);
                loop {
                    match el.poll().await {
                        Ok(Event::Incoming(Packet::ConnAck(_))) => {
                            let _ = client.subscribe(topic.clone(), QoS::AtMostOnce).await;
                        }
                        Ok(Event::Incoming(Packet::Publish(p))) => {
                            if let Ok(mut s) = state.lock() {
                                absorb(&f, &p.payload, &mut s);
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            tracing::debug!("ecoflow mqtt: {e}");
                            break;
                        }
                    }
                }
                // The broker refuses a client ID after a disconnect: start over with a new one.
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        }));
        Ok(())
    }
}

#[async_trait]
impl Driver for EcoflowApp {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "EcoFlow".into(),
            model: format!("{} (app connection)", self.cfg.family),
            serial: Some(self.cfg.serial.clone()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(10)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.start(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.start(cx).await?;
        let f = fields_of(&self.cfg.family).expect("checked");
        let s = self.state.lock().map(|s| s.clone()).unwrap_or_default();
        let now = cx.now();
        let mut out = Vec::new();
        if let (Some(i), Some(o)) = (s.get(&f.input), s.get(&f.output)) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(i - o)),
                now,
            ));
        }
        if let Some(p) = s.get(&f.soc) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(*p)),
                now,
            ));
        }
        let pv: Vec<f64> = f.pv.iter().filter_map(|n| s.get(n).copied()).collect();
        if !pv.is_empty() {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-pv.iter().sum::<f64>().abs())),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ld(n: u64, b: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        let mut t = (n << 3) | 2;
        while t > 0x7F {
            o.push((t as u8 & 0x7F) | 0x80);
            t >>= 7;
        }
        o.push(t as u8);
        o.push(b.len() as u8);
        o.extend_from_slice(b);
        o
    }

    fn f32f(n: u64, v: f32) -> Vec<u8> {
        let mut o = Vec::new();
        let mut t = (n << 3) | 5;
        while t > 0x7F {
            o.push((t as u8 & 0x7F) | 0x80);
            t >>= 7;
        }
        o.push(t as u8);
        o.extend_from_slice(&v.to_le_bytes());
        o
    }

    #[test]
    fn frame() {
        let payload = [f32f(3, 500.0), f32f(4, 120.0), f32f(361, 300.0), f32f(262, 64.0)].concat();
        let masked: Vec<u8> = payload.iter().map(|b| b ^ 0x07).collect();
        let header = [
            ld(1, &masked),
            vec![6 << 3, 1, 8 << 3, 254, 1, 9 << 3, 21, 14 << 3, 7],
        ]
        .concat();
        let frame = ld(1, &header);
        let mut s = BTreeMap::new();
        absorb(&fields_of("delta3").unwrap(), &frame, &mut s);
        assert_eq!(
            (s.get(&3), s.get(&4), s.get(&361), s.get(&262)),
            (Some(&500.0), Some(&120.0), Some(&300.0), Some(&64.0))
        );
        let id = client_id("123", 1700000000000);
        assert!(id.starts_with("WEB_") && id.contains("_123_") && id.len() > 100);
    }

    #[test]
    fn certification() {
        // Encrypt a known answer the same way (CFB is symmetric in its keystream).
        let token = "jwt";
        let plain = br#"{"certificateAccount":"a","certificatePassword":"p"}"#;
        let mut padded = plain.to_vec();
        let pad = 16 - padded.len() % 16;
        padded.extend(std::iter::repeat_n(pad as u8, pad));
        let key: [u8; 32] = sha2::Sha256::digest(token.as_bytes()).into();
        let aes = aes::Aes256::new(&key.into());
        let mut prev = *IV;
        let mut c = Vec::new();
        for chunk in padded.chunks(16) {
            let mut ks = prev.into();
            aes.encrypt_block(&mut ks);
            let block: Vec<u8> = chunk.iter().zip(ks.iter()).map(|(a, b)| a ^ b).collect();
            prev.copy_from_slice(&block);
            c.extend(block);
        }
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(c);
        let v = decrypt_certification(token, &data).unwrap();
        assert_eq!(v["certificateAccount"], "a");
    }
}
