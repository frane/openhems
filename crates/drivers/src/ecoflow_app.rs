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
//! Frames arrive in parts: the newest value of each field counts. By family:
//! - Delta 3 generation (Delta 3, Delta 3 Plus/Max, River 3, River 3 Plus): 254/21 floats
//!   `pow_in_sum_w` 3, `pow_out_sum_w` 4, `pow_get_pv` 361, `pow_get_pv2` 70,
//!   `cms_batt_soc` 262; the battery power is all inputs minus all outputs.
//! - Stream (BK series): 254/21 battery 518 (positive while charging), state of charge
//!   262, solar strings 361, 70, 996, 997, home 516.
//! - OCEAN Pro and Smart Panel 40: 254/21 grid 515 (positive while importing), home 516,
//!   solar 517, battery 518 (positive while charging), state of charge 262.
//! - STREAM AC 5000 / STREAM 5000: 254/39 node totals in 0.5 W (home 11.1, solar clamp
//!   11.8) and in W (solar 11.9), state of charge 11.5, meter 15.3 or 16.16 (positive while
//!   drawing), battery from the flows 12.x: into 7 (grid), 2, 9, 15 (solar), out 4 (home),
//!   5 (grid), 19 (socket).
//! - PowerPulse 2 wallbox: 2/33, charging power 8.4 (W), energy counter 44 (Wh).
//! - Ocean 2: 254/39, flow block 87 (else 7): home 1, grid 2 (positive while importing),
//!   solar 3, battery 4 (positive while charging); state of charge 65.17.

use aes::cipher::{BlockEncrypt, KeyInit};
use async_trait::async_trait;
use md5::{Digest, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power, Soc};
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

/// One value: (cmd_func, cmd_id) and the field path through nested messages.
pub type Path = (u64, u64, &'static [u64], f64);

pub type Flows = (&'static [Path], &'static [Path], &'static [Path], &'static [Path]);

/// Where a family keeps its values. Lists name alternatives, the first present counts;
/// `pv` paths are summed.
pub struct Fields {
    /// All inputs and all outputs (W); the battery is the difference.
    pub net: Option<(Path, Path)>,
    /// Flows into and out of the battery, each summed: (into, into if present, out, out if
    /// present).
    pub flows: Option<Flows>,
    /// Battery power (W, positive while charging).
    pub battery: &'static [Path],
    pub soc: &'static [Path],
    pub pv: &'static [Path],
    /// Grid power (W, positive while importing).
    pub grid: &'static [Path],
    pub home: &'static [Path],
    /// Wallbox charging power (W) and its energy counter (Wh).
    pub charger: &'static [Path],
    pub charger_energy: &'static [Path],
}

const NONE: Fields = Fields {
    net: None,
    flows: None,
    battery: &[],
    soc: &[],
    pv: &[],
    grid: &[],
    home: &[],
    charger: &[],
    charger_energy: &[],
};

pub fn fields_of(family: &str) -> Option<Fields> {
    Some(match family {
        // Delta 3, River 3
        "delta3" => Fields {
            net: Some(((254, 21, &[3], 1.0), (254, 21, &[4], 1.0))),
            soc: &[(254, 21, &[262], 1.0)],
            pv: &[(254, 21, &[361], 1.0), (254, 21, &[70], 1.0)],
            ..NONE
        },
        // Stream (BK series): battery and home as the app's flow shows them.
        "stream" => Fields {
            battery: &[(254, 21, &[518], 1.0)],
            soc: &[(254, 21, &[262], 1.0)],
            pv: &[
                (254, 21, &[361], 1.0),
                (254, 21, &[70], 1.0),
                (254, 21, &[996], 1.0),
                (254, 21, &[997], 1.0),
            ],
            home: &[(254, 21, &[516], 1.0)],
            ..NONE
        },
        // OCEAN Pro, Smart Panel 40: system totals.
        "cms" => Fields {
            grid: &[(254, 21, &[515], 1.0)],
            home: &[(254, 21, &[516], 1.0)],
            pv: &[(254, 21, &[517], 1.0)],
            battery: &[(254, 21, &[518], 1.0)],
            soc: &[(254, 21, &[262], 1.0)],
            ..NONE
        },
        // STREAM AC 5000 / STREAM 5000: node totals in 0.5 W, flows between the nodes.
        "stream5000" => Fields {
            flows: Some((
                &[(254, 39, &[12, 7], 1.0)],
                &[
                    (254, 39, &[12, 2], 1.0),
                    (254, 39, &[12, 9], 1.0),
                    (254, 39, &[12, 15], 1.0),
                ],
                &[(254, 39, &[12, 4], 1.0), (254, 39, &[12, 5], 1.0)],
                &[(254, 39, &[12, 19], 1.0)],
            )),
            soc: &[(254, 39, &[11, 5], 1.0)],
            pv: &[(254, 39, &[11, 9], 1.0), (254, 39, &[11, 8], 0.5)],
            grid: &[(254, 39, &[15, 3], 1.0), (254, 39, &[16, 16], 1.0)],
            home: &[(254, 39, &[11, 1], 0.5)],
            ..NONE
        },
        // PowerPulse 2 wallbox: heartbeat 2/33, charge readings in field 8, energy 44.
        "powerpulse" => Fields {
            charger: &[(2, 33, &[8, 4], 1.0)],
            charger_energy: &[(2, 33, &[44], 1.0)],
            ..NONE
        },
        // Ocean 2: flow block 87, else 7.
        "ocean2" => Fields {
            home: &[(254, 39, &[87, 1], 1.0), (254, 39, &[7, 1], 1.0)],
            grid: &[(254, 39, &[87, 2], 1.0), (254, 39, &[7, 2], 1.0)],
            pv: &[(254, 39, &[87, 3], 1.0)],
            battery: &[(254, 39, &[87, 4], 1.0), (254, 39, &[7, 4], 1.0)],
            soc: &[(254, 39, &[65, 17], 1.0)],
            ..NONE
        },
        _ => return None,
    })
}

impl Fields {
    fn paths(&self) -> Vec<Path> {
        let mut v: Vec<Path> = self.net.iter().flat_map(|(a, b)| [*a, *b]).collect();
        for (a, b, c, d) in self.flows.iter() {
            for l in [a, b, c, d] {
                v.extend_from_slice(l);
            }
        }
        for l in [
            self.battery,
            self.soc,
            self.pv,
            self.grid,
            self.home,
            self.charger,
            self.charger_energy,
        ] {
            v.extend_from_slice(l);
        }
        v
    }
}

fn scalar(b: &[u8], path: &[u64]) -> Option<f64> {
    let (first, rest) = path.split_first()?;
    let mut found = None;
    for (n, f) in fields(b) {
        if n != *first {
            continue;
        }
        found = match (f, rest.is_empty()) {
            (F::F32(x), true) => Some(f64::from(x)),
            (F::V(v), true) => Some(v as i64 as f64),
            (F::B(sub), false) => scalar(sub, rest),
            _ => None,
        }
        .or(found);
    }
    found
}

/// Puts the values of a frame into `state` (incremental frames: a missing field keeps
/// its last value).
pub fn absorb(f: &Fields, frame: &[u8], state: &mut BTreeMap<String, f64>) {
    let wanted = f.paths();
    for (func, id, p) in headers(frame) {
        for w in &wanted {
            if (func, id) == (w.0, w.1)
                && let Some(v) = scalar(&p, w.2)
            {
                state.insert(key(w), v * w.3);
            }
        }
    }
}

fn key(p: &Path) -> String {
    format!("{}/{}/{:?}/{}", p.0, p.1, p.2, p.3)
}

/// (battery, state of charge, PV, grid, home) from the collected values.
pub fn values(f: &Fields, s: &BTreeMap<String, f64>) -> [Option<f64>; 5] {
    let first = |l: &[Path]| l.iter().find_map(|p| s.get(&key(p)).copied());
    let sum = |l: &[Path]| -> Option<f64> { l.iter().map(|p| s.get(&key(p)).copied()).sum() };
    let battery = match (f.net, f.flows) {
        (Some((i, o)), _) => s.get(&key(&i)).zip(s.get(&key(&o))).map(|(i, o)| i - o),
        (None, Some((into, into_opt, out, out_opt))) => {
            let opt = |l: &[Path]| l.iter().filter_map(|p| s.get(&key(p))).sum::<f64>();
            sum(into)
                .zip(sum(out))
                .map(|(i, o)| i + opt(into_opt) - o - opt(out_opt))
        }
        _ => first(f.battery),
    };
    let pvs: Vec<f64> = f.pv.iter().filter_map(|p| s.get(&key(p)).copied()).collect();
    let pv = (!pvs.is_empty()).then(|| pvs.iter().sum());
    [battery, first(f.soc), pv, first(f.grid), first(f.home)]
}

// ---------------------------------------------------------------------------- driver

type State = Arc<Mutex<BTreeMap<String, f64>>>;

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
        let reads = |k: &str, kind, chans: Vec<Channel>| AssetDescription {
            key: k.into(),
            kind,
            capabilities: chans.into_iter().map(Capability::Reads).collect(),
        };
        let wallbox = fields_of(&self.cfg.family).is_some_and(|f| !f.charger.is_empty());
        let assets = if wallbox {
            vec![reads(
                "charger",
                AssetKind::Wallbox,
                vec![Channel::Power, Channel::EnergyIn],
            )]
        } else {
            vec![
                reads("battery", AssetKind::Battery, vec![Channel::Power, Channel::Soc]),
                reads("pv", AssetKind::Pv, vec![Channel::Power]),
                reads("grid", AssetKind::Grid, vec![Channel::Power]),
                reads("load", AssetKind::Load, vec![Channel::Power]),
            ]
        };
        DeviceDescription {
            vendor: "EcoFlow".into(),
            model: format!("{} (app connection)", self.cfg.family),
            serial: Some(self.cfg.serial.clone()),
            firmware: None,
            assets,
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
        let [battery, soc, pv, grid, home] = values(&f, &s);
        let now = cx.now();
        let w = |x: f64| Value::Power(Power::watts(x));
        let mut out = Vec::new();
        if let Some(x) = battery {
            out.push(ChannelUpdate::new("battery", Channel::Power, w(x), now));
        }
        if let Some(p) = soc {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(p)),
                now,
            ));
        }
        if let Some(x) = pv {
            out.push(ChannelUpdate::new("pv", Channel::Power, w(-x.abs()), now));
        }
        if let Some(x) = grid {
            out.push(ChannelUpdate::new("grid", Channel::Power, w(x), now));
        }
        if let Some(x) = home {
            out.push(ChannelUpdate::new("load", Channel::Power, w(x.abs()), now));
        }
        let first = |l: &[Path]| l.iter().find_map(|p| s.get(&key(p)).copied());
        if let Some(x) = first(f.charger) {
            out.push(ChannelUpdate::new("charger", Channel::Power, w(x.abs()), now));
        }
        if let Some(x) = first(f.charger_energy) {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(x)),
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
        let f = fields_of("delta3").unwrap();
        assert_eq!(values(&f, &s), [Some(380.0), Some(64.0), Some(300.0), None, None]);
        // Ocean 2: nested flow block.
        let flow = [f32f(1, 900.0), f32f(2, -200.0), f32f(3, 1500.0), f32f(4, 400.0)].concat();
        let p = [ld(87, &flow), ld(65, &f32f(17, 55.0))].concat();
        let header = [ld(1, &p), vec![8 << 3, 254, 1, 9 << 3, 39]].concat();
        let o = fields_of("ocean2").unwrap();
        let mut s = BTreeMap::new();
        absorb(&o, &ld(1, &header), &mut s);
        assert_eq!(
            values(&o, &s),
            [Some(400.0), Some(55.0), Some(1500.0), Some(-200.0), Some(900.0)]
        );
        // STREAM 5000: flows and half-watt node totals.
        let flows = [f32f(7, 100.0), f32f(4, 300.0), f32f(5, 0.0)].concat();
        let nodes = [f32f(1, 2000.0), vec![5 << 3, 50]].concat();
        let p = [ld(12, &flows), ld(11, &nodes)].concat();
        let header = [ld(1, &p), vec![8 << 3, 254, 1, 9 << 3, 39]].concat();
        let t = fields_of("stream5000").unwrap();
        let mut s = BTreeMap::new();
        absorb(&t, &ld(1, &header), &mut s);
        assert_eq!(
            values(&t, &s),
            [Some(-200.0), Some(50.0), None, None, Some(1000.0)]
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
