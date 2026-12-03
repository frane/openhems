//! DJI Power stations (Power 1000, 1000 V2, 1000 Mini, 2000, Auro 2000 Elite) over
//! Bluetooth LE through BlueZ on Linux.
//!
//! GATT: write `c304`, notify `c305` (service `a002`); some units use `fff5` / `fff4`.
//! Frames are DUML v1: `55`, total length (10 bits: low byte, then the two low bits of
//! the next byte under the version in bits 7–2), CRC-8 of the first three bytes
//! (reflected polynomial `0x8C`, start `0x77`), sender, receiver, sequence (u16 LE),
//! attributes (bit 7 answer, low nibble encryption), command set `0x5A`, command,
//! payload, CRC-16 (reflected polynomial `0x8408`, start `0x3692`, LE) over the rest.
//! Requests go from `0x02` to `0xAB` with attributes `0x20`; the first Power 1000 uses
//! `0x26` and AES-256-CBC (PKCS#7) payloads under a fixed key and IV.
//!
//! Every connection signs in: command `0x6A` with `00` answers `00` and a 4-byte
//! challenge; `0x6A` with `01`, the challenge, the 32-character pair key and `00`
//! answers `00` when accepted. The station then pushes command `0x61`: a 16-byte header
//! (`00 00 10 00`, ...), then records `tag u16, length u16, value`: `0x3020` battery
//! (charge u16 in 0.01 %), `0x3030` power (output u16 W, input u16 W).
//!
//! The pair key comes from the DJI account (`https://account.dji.com/apis/apprest/v1`,
//! requests signed with the `*-Mc` headers: HMAC-SHA1, Base64): `vcode?srandom=` answers
//! a picture the user reads, `validate_captcha` turns its characters into a
//! `captchaTicket`, `user_login` answers the member token, and
//! `https://home-api.djigate.com/app/api/v1/users/devices/list` (header `x-member-token`)
//! lists `data.dy_devices[].pair_info.pair_key`.

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use async_trait::async_trait;
use hmac::{Hmac, Mac};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

pub const WRITE: &str = "0000c304-0000-1000-8000-00805f9b34fb";
pub const NOTIFY: &str = "0000c305-0000-1000-8000-00805f9b34fb";
pub const WRITE_ALT: &str = "0000fff5-0000-1000-8000-00805f9b34fb";
pub const NOTIFY_ALT: &str = "0000fff4-0000-1000-8000-00805f9b34fb";

const KEY_P1000: [u8; 32] = [
    0xc2, 0xff, 0xbc, 0x72, 0x90, 0x9d, 0x78, 0xa1, 0x60, 0x08, 0x2c, 0x3c, 0x25, 0x6e, 0x28, 0x36, 0x58,
    0x99, 0xc3, 0xd3, 0x74, 0xfc, 0x3e, 0x60, 0x78, 0xea, 0x7f, 0xbf, 0x53, 0x3f, 0xdf, 0x29,
];
const IV_P1000: [u8; 16] = [
    0xbf, 0x85, 0xb3, 0x7e, 0x2b, 0x37, 0x0a, 0x4a, 0xb7, 0x54, 0x76, 0x8d, 0x04, 0xe6, 0xe3, 0xd6,
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DjiPowerBleConfig {
    pub mac: String,
    /// The station's 32-character pair key (or from the DJI account sign-in).
    #[serde(default)]
    pub pair_key: String,
    /// DJI account e-mail, to fetch the pair key.
    #[serde(default)]
    pub username: String,
    /// `{"pair_key"}` from the sign-in.
    #[serde(default)]
    pub credentials: String,
    /// "power1000" for the first Power 1000 (encrypted transport).
    #[serde(default)]
    pub model: String,
    /// Use the `fff4`/`fff5` characteristics.
    #[serde(default)]
    pub alt_gatt: bool,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn hci0() -> String {
    "hci0".into()
}

pub fn crc8(data: &[u8]) -> u8 {
    let mut v = 0x77u8;
    for &b in data {
        v ^= b;
        for _ in 0..8 {
            v = if v & 1 != 0 { (v >> 1) ^ 0x8C } else { v >> 1 };
        }
    }
    v
}

pub fn crc16(data: &[u8]) -> u16 {
    let mut v = 0x3692u16;
    for &b in data {
        v ^= u16::from(b);
        for _ in 0..8 {
            v = if v & 1 != 0 { (v >> 1) ^ 0x8408 } else { v >> 1 };
        }
    }
    v
}

#[derive(Clone, Debug, PartialEq)]
pub struct Packet {
    pub seq: u16,
    pub flags: u8,
    pub cmd: u8,
    pub payload: Vec<u8>,
}

pub fn encode(seq: u16, flags: u8, cmd: u8, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![0x02, 0xAB];
    body.extend_from_slice(&seq.to_le_bytes());
    body.extend_from_slice(&[flags, 0x5A, cmd]);
    body.extend_from_slice(payload);
    let len = body.len() + 6;
    let prefix = [0x55, (len & 0xFF) as u8, (1 << 2) | (len >> 8) as u8];
    let mut p = prefix.to_vec();
    p.push(crc8(&prefix));
    p.extend_from_slice(&body);
    let c = crc16(&p);
    p.extend_from_slice(&c.to_le_bytes());
    p
}

/// Complete valid frames in a buffer.
pub fn packets(buf: &[u8]) -> Vec<Packet> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= buf.len() {
        if buf[i] != 0x55 {
            i += 1;
            continue;
        }
        let len = usize::from(buf[i + 1]) | (usize::from(buf[i + 2] & 0x03) << 8);
        if len < 13 || i + len > buf.len() {
            i += 1;
            continue;
        }
        let f = &buf[i..i + len];
        if f[3] == crc8(&f[..3]) && f[len - 2..] == crc16(&f[..len - 2]).to_le_bytes() {
            out.push(Packet {
                seq: u16::from_le_bytes([f[6], f[7]]),
                flags: f[8],
                cmd: f[10],
                payload: f[11..len - 2].to_vec(),
            });
            i += len;
        } else {
            i += 1;
        }
    }
    out
}

fn encrypt(p: &[u8]) -> Vec<u8> {
    cbc::Encryptor::<aes::Aes256>::new(&KEY_P1000.into(), &IV_P1000.into()).encrypt_padded_vec_mut::<Pkcs7>(p)
}

fn decrypt(p: &[u8]) -> Option<Vec<u8>> {
    cbc::Decryptor::<aes::Aes256>::new(&KEY_P1000.into(), &IV_P1000.into())
        .decrypt_padded_vec_mut::<Pkcs7>(p)
        .ok()
}

/// The plain payload of a packet.
pub fn plain(p: &Packet) -> Option<Vec<u8>> {
    match p.flags & 0x0F {
        0 => Some(p.payload.clone()),
        6 => decrypt(&p.payload),
        _ => None,
    }
}

fn records(b: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= b.len() {
        let tag = u16::from_le_bytes([b[i], b[i + 1]]);
        let n = usize::from(u16::from_le_bytes([b[i + 2], b[i + 3]]));
        let Some(v) = b.get(i + 4..i + 4 + n) else { break };
        out.push((tag, v));
        i += 4 + n;
    }
    out
}

/// (state of charge %, output W, input W) from a `0x61` report.
pub fn report(payload: &[u8]) -> (Option<f64>, Option<(f64, f64)>) {
    let body = if payload.len() >= 20 && payload[2..4] == [0x10, 0x00] {
        &payload[16..]
    } else {
        payload
    };
    let mut soc = None;
    let mut power = None;
    for (tag, v) in records(body) {
        match tag {
            0x3020 if v.len() >= 2 => soc = Some(f64::from(u16::from_le_bytes([v[0], v[1]])) / 100.0),
            0x3030 if v.len() >= 4 => {
                power = Some((
                    f64::from(u16::from_le_bytes([v[0], v[1]])),
                    f64::from(u16::from_le_bytes([v[2], v[3]])),
                ));
            }
            _ => {}
        }
    }
    (soc, power)
}

// ---------------------------------------------------------------------------- account

const ACCOUNT: &str = "https://account.dji.com/apis/apprest/v1";
const SIGN_KEY: &str = "43421d0a-c0bf-4467-9542-3159cc6000cb";
const UA: &str = "DJIHome/1.5.16 (Android)";
const CLIENT: &str = "android-1.5.16";

fn hex(n: usize) -> String {
    (0..n)
        .map(|_| format!("{:x}", rand::random::<u8>() & 0x0F))
        .collect()
}

fn signed(r: Request, device: &str, now: i64) -> Request {
    let ts = now.to_string();
    let invoke = format!("DeviceId-Mc{ts}{}", hex(6));
    let material =
        format!("AppId-Mccr-appClientName-Mc{CLIENT}DeviceId-Mc{device}InvokeId-Mc{invoke}Timestamp-Mc{ts}");
    let mut m = <Hmac<sha1::Sha1> as Mac>::new_from_slice(SIGN_KEY.as_bytes()).expect("any key length");
    m.update(material.as_bytes());
    use base64::Engine;
    let sign = base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes());
    r.header("ClientName-Mc", CLIENT)
        .header("DeviceId-Mc", device)
        .header("AppId-Mc", "cr-app")
        .header("Timestamp-Mc", ts)
        .header("InvokeId-Mc", invoke)
        .header("Sign-Mc", sign)
        .header("X-Risk-Version", "1.0")
        .header("X-DJI-SDK-Version", "1.0.0")
        .header("User-Agent", UA)
        .header("Accept", "application/json")
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// First step: the picture as a data URI, and the state for the second step.
pub async fn sign_in_start(http: &dyn Http) -> Result<(String, String)> {
    let device = format!("dji-home-{}", hex(16));
    let srandom = hex(32);
    let r = http
        .send(signed(
            Request::get(format!("{ACCOUNT}/vcode?srandom={srandom}")),
            &device,
            now(),
        ))
        .await?;
    r.check()?;
    use base64::Engine;
    let ty = r
        .header("content-type")
        .filter(|t| t.starts_with("image/"))
        .unwrap_or("image/png")
        .to_owned();
    let uri = format!(
        "data:{ty};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&r.body)
    );
    Ok((uri, json!({"device": device, "srandom": srandom}).to_string()))
}

async fn account(http: &dyn Http, device: &str, action: &str, form: &[(&str, &str)]) -> Result<Json> {
    let v: Json = http
        .send(signed(Request::post(format!("{ACCOUNT}/{action}")), device, now()).form(form))
        .await?
        .json()?;
    match v.get("code").and_then(Json::as_i64) {
        Some(0) => Ok(v.get("data").cloned().unwrap_or(Json::Null)),
        Some(553 | 556) => Err(Error::Device(
            "DJI asks for a verification code: enter the pair key by hand".into(),
        )),
        c => Err(Error::Device(format!(
            "DJI refused the sign-in ({}): {}",
            c.unwrap_or(-1),
            v.get("message").and_then(Json::as_str).unwrap_or("?")
        ))),
    }
}

/// Second step with the characters of the picture: returns `{"pair_key"}`.
pub async fn sign_in_finish(
    http: &dyn Http,
    username: &str,
    password: &str,
    code: &str,
    state: &str,
    mac: &str,
) -> Result<String> {
    let s: Json = serde_json::from_str(state).map_err(|_| Error::Config("start the sign-in again".into()))?;
    let device = s.get("device").and_then(Json::as_str).unwrap_or_default();
    let srandom = s.get("srandom").and_then(Json::as_str).unwrap_or_default();
    let d = account(
        http,
        device,
        "validate_captcha",
        &[
            ("captchaType", "imageCaptcha"),
            ("captchaModule", "AppLogin"),
            ("verificationCode", code.trim()),
            ("srandom", srandom),
        ],
    )
    .await?;
    let ticket = d
        .get("captchaTicket")
        .and_then(Json::as_str)
        .ok_or_else(|| Error::Protocol("DJI: no captcha ticket".into()))?
        .to_owned();
    let d = account(
        http,
        device,
        "user_login",
        &[
            ("userName", username.trim()),
            ("password", password),
            ("captchaTicket", &ticket),
        ],
    )
    .await?;
    let token = d
        .get("token")
        .and_then(Json::as_str)
        .ok_or_else(|| Error::Protocol("DJI: no member token".into()))?
        .to_owned();
    for host in [
        "https://home-api.djigate.com",
        "https://home-api-vg.djigate.com",
        "https://home-api-hz.djigate.com",
    ] {
        let Ok(r) = http
            .send(
                Request::get(format!("{host}/app/api/v1/users/devices/list"))
                    .header("x-member-token", &token)
                    .header("User-Agent", UA)
                    .header("Accept", "application/json"),
            )
            .await
        else {
            continue;
        };
        let Ok(v) = r.json::<Json>() else { continue };
        if let Some(k) = pair_key(&v, mac) {
            return Ok(json!({ "pair_key": k }).to_string());
        }
    }
    Err(Error::Config(
        "no DJI Power station with a pair key in this account".into(),
    ))
}

/// The pair key of the station (by Bluetooth address when the list carries it, else the
/// first one).
pub fn pair_key(v: &Json, mac: &str) -> Option<String> {
    let mac = mac.replace(':', "").to_ascii_lowercase();
    let mut first = None;
    for k in ["dy_devices", "cr_devices"] {
        for d in v
            .pointer(&format!("/data/{k}"))
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
        {
            let Some(p) = d.pointer("/pair_info/pair_key").and_then(Json::as_str) else {
                continue;
            };
            let text = d.to_string().to_ascii_lowercase().replace(':', "");
            if !mac.is_empty() && text.contains(&mac) {
                return Some(p.to_owned());
            }
            first.get_or_insert_with(|| p.to_owned());
        }
    }
    first
}

// ---------------------------------------------------------------------------- driver

pub struct DjiPowerBle {
    cfg: DjiPowerBleConfig,
    seq: u16,
    #[cfg(target_os = "linux")]
    link: Option<crate::nrgkick_ble::bluez::Link>,
}

impl DjiPowerBle {
    pub fn new(cfg: DjiPowerBleConfig) -> Self {
        Self {
            cfg,
            seq: 0,
            #[cfg(target_os = "linux")]
            link: None,
        }
    }

    fn key(&self) -> Result<String> {
        let k = if self.cfg.pair_key.trim().is_empty() {
            serde_json::from_str::<Json>(self.cfg.credentials.trim())
                .ok()
                .and_then(|v| v.get("pair_key").and_then(Json::as_str).map(str::to_owned))
                .unwrap_or_default()
        } else {
            self.cfg.pair_key.trim().to_owned()
        };
        if k.len() != 32 || !k.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::Config("the pair key has 32 hex characters".into()));
        }
        Ok(k.to_ascii_lowercase())
    }

    fn uuids(&self) -> (&'static str, &'static str) {
        if self.cfg.alt_gatt {
            (WRITE_ALT, NOTIFY_ALT)
        } else {
            (WRITE, NOTIFY)
        }
    }

    fn request(&mut self, cmd: u8, payload: &[u8]) -> (u16, Vec<u8>) {
        self.seq = self.seq.wrapping_add(1);
        let (flags, p) = if self.cfg.model == "power1000" {
            (0x26, encrypt(payload))
        } else {
            (0x20, payload.to_vec())
        };
        (self.seq, encode(self.seq, flags, cmd, &p))
    }

    #[cfg(target_os = "linux")]
    async fn ask(&mut self, cmd: u8, payload: &[u8]) -> Result<Vec<u8>> {
        let (seq, frame) = self.request(cmd, payload);
        let (w, n) = self.uuids();
        let link = self.link.as_ref().ok_or(Error::Timeout)?;
        let done = move |b: &[u8]| {
            packets(b)
                .iter()
                .any(|p| p.seq == seq && p.flags & 0x80 != 0 && p.cmd == cmd)
        };
        let b = link.exchange_as(w, n, frame, true, done).await?;
        packets(&b)
            .into_iter()
            .find(|p| p.seq == seq && p.flags & 0x80 != 0 && p.cmd == cmd)
            .as_ref()
            .and_then(plain)
            .ok_or_else(|| Error::Protocol("DJI: answer not readable".into()))
    }

    #[cfg(target_os = "linux")]
    async fn open(&mut self) -> Result<()> {
        if self.link.is_some() {
            return Ok(());
        }
        let key = self.key()?;
        self.link = Some(crate::nrgkick_ble::bluez::Link::open(&self.cfg.adapter, &self.cfg.mac).await?);
        let r = async {
            for _ in 0..2 {
                let c = self.ask(0x6A, &[0x00]).await?;
                if c.first() != Some(&0) || c.len() < 5 {
                    return Err(Error::Device("DJI: no sign-in challenge".into()));
                }
                let mut m = vec![0x01];
                m.extend_from_slice(&c[1..5]);
                m.extend_from_slice(key.as_bytes());
                m.push(0);
                let a = self.ask(0x6A, &m).await?;
                match a.first() {
                    Some(0) => return Ok(()),
                    Some(3) => continue,
                    s => {
                        return Err(Error::Config(format!(
                            "the station refused the pair key (status {:?})",
                            s
                        )));
                    }
                }
            }
            Err(Error::Config("the station refused the pair key".into()))
        }
        .await;
        if r.is_err() {
            self.link = None;
        }
        r
    }

    #[cfg(target_os = "linux")]
    async fn listen(&mut self) -> Result<(Option<f64>, Option<(f64, f64)>)> {
        self.open().await?;
        let (_, n) = self.uuids();
        let link = self.link.as_ref().expect("opened");
        let done = |b: &[u8]| {
            packets(b)
                .iter()
                .filter(|p| p.cmd == 0x61)
                .filter_map(plain)
                .any(|x| report(&x).1.is_some())
        };
        let r = link.exchange("", n, Vec::new(), done).await;
        let b = match r {
            Ok(b) => b,
            Err(e) => {
                self.link = None;
                return Err(e);
            }
        };
        let mut soc = None;
        let mut power = None;
        for p in packets(&b).iter().filter(|p| p.cmd == 0x61) {
            if let Some(x) = plain(p) {
                let (s, w) = report(&x);
                soc = s.or(soc);
                power = w.or(power);
            }
        }
        Ok((soc, power))
    }

    #[cfg(not(target_os = "linux"))]
    async fn listen(&mut self) -> Result<(Option<f64>, Option<(f64, f64)>)> {
        let _ = (self.key()?, self.uuids(), self.request(0, &[]));
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }
}

#[async_trait]
impl Driver for DjiPowerBle {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "DJI".into(),
            model: "Power station".into(),
            serial: Some(self.cfg.mac.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.key()?;
        self.listen().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (soc, power) = self.listen().await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some((output, input)) = power {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(input - output)),
                now,
            ));
        }
        if let Some(p) = soc {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(p)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_report() {
        let f = encode(7, 0x20, 0x6A, &[0x00]);
        assert_eq!(f[0], 0x55);
        assert_eq!(usize::from(f[1]), f.len());
        let p = packets(&[vec![1, 2], f.clone(), vec![0x55]].concat());
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].seq, p[0].cmd, p[0].payload.clone()), (7, 0x6A, vec![0]));
        let e = encrypt(&[1, 2, 3]);
        assert_eq!(e.len(), 16);
        assert_eq!(decrypt(&e), Some(vec![1, 2, 3]));
        let mut r = vec![0, 0, 0x10, 0x00];
        r.resize(16, 0);
        r.extend_from_slice(&[0x20, 0x30, 9, 0, 0x60, 0x22, 5, 0, 1, 0, 0, 0, 0]);
        r.extend_from_slice(&[0x30, 0x30, 4, 0, 0x2C, 0x01, 0xF4, 0x01]);
        assert_eq!(report(&r), (Some(88.0), Some((300.0, 500.0))));
        let v = json!({"data": {"dy_devices": [{"base_info": {"mac": "AA:BB:CC:DD:EE:01"}, "pair_info": {"pair_key": "k1"}}]}});
        assert_eq!(pair_key(&v, "aa:bb:cc:dd:ee:01").as_deref(), Some("k1"));
    }
}
