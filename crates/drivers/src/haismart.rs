//! Haier air conditioners on the Haier / Haismart (SE-Asia) app, controlled over the local
//! network with the unit's key (TCP port 56800).
//!
//! Messages carry a 16-byte header (`0xEA60 + info type` BE32, payload length + 10 BE16,
//! protocol version, flag, serial BE32, 0 BE16, session BE16). The client sends HELLO (type 0,
//! the device ID padded to 32 bytes), the unit answers with a session (type 1, status and key
//! version), the client sends HELLO_DONE (type 2) and the unit answers type 3 with the op
//! sequence base, then pushes its status (type 0x64). Payloads are AES-128-CBC (zero IV,
//! key MD5 of the 32-character local key): length BE16, serial BE32, MD5 over the nonce and
//! the data, 16 bytes, a 4-digit nonce and the data; outgoing ones end with the 5-digit nonce.
//! A 0xFF inside a frame travels as `FF 55`.
//!
//! Status reports (`27 15` at bytes 2..4) hold the control words from byte 92: byte 92 the
//! set point − 16, byte 97 bit 0 the power; the room temperature (/2) follows the control
//! words. Reports of 127 and 125 bytes (6 and 5 control words) are confirmed; for them a
//! group set (`60 01` with all control words) changes power and set point.
//!
//! The key comes from the Haier SE-Asia cloud: a signed sign-in at `uhome-sea.haieriot.net`
//! (the password AES-encrypted under a random 16-digit key that is RSA-wrapped into
//! `sesame`), the device list at `/uplussea/devices/v2/user/devices`, and a `devLocalkey`
//! request over the MQTT gateway on port 58702. Or it is entered directly.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use cbc::cipher::{
    BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::NoPadding, block_padding::Pkcs7,
};
use md5::Digest;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PORT: u16 = 56800;
const APP_ID: &str = "MB-SHEYJDNYB-0001";
const APP_KEY: &str = "5ff4067f62705b9f205ed5277648de3a";
const PACKAGE: &str = "com.haier.uhome.uplus.seasia";
const LOGIN_PUBKEY: &str = "MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCpBUQQP/sCtV6UK4mDD6Qr3OKMuWhVuc7OXj+YHNyTGip0jXR1PSMPshC6fql/GPMUMhZ2Ler/Yf5UihrgNkQsPK1ePu2lBntZp9B5tJza58fCKDtLeSvU6Z+VgFQsjJ9dcv0sw7P8EH5HhvXTCcckpqCGMmIBiur59U06GJIQMQIDAQAB";
const ATTRS: usize = 92;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HaismartConfig {
    pub host: String,
    /// Device ID of the unit (its Wi-Fi MAC); the first device of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
    /// The unit's 32-character local key; fetched from the account when empty.
    #[serde(default)]
    pub local_key: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    /// Country calling code the account is registered under (e.g. 66).
    #[serde(default)]
    pub dial_code: Option<String>,
}

// ------------------------------------------------------------------ crypto and framing

fn md5(b: &[u8]) -> [u8; 16] {
    md5::Md5::digest(b).into()
}

fn aes_key(local_key: &str) -> [u8; 16] {
    md5(local_key.trim().as_bytes())
}

pub fn destuff(blob: &[u8]) -> Vec<u8> {
    let Some(at) = blob.windows(2).position(|w| w == [0xFF, 0xFF]) else {
        return blob.to_vec();
    };
    let mut out = blob[..at + 2].to_vec();
    let body = &blob[at + 2..];
    let mut i = 0;
    while i < body.len() {
        out.push(body[i]);
        if body[i] == 0xFF && body.get(i + 1) == Some(&0x55) {
            i += 1;
        }
        i += 1;
    }
    out
}

pub fn stuff(frame: &[u8]) -> Vec<u8> {
    if !frame.starts_with(&[0xFF, 0xFF]) {
        return frame.to_vec();
    }
    let mut out = vec![0xFF, 0xFF];
    for b in &frame[2..] {
        out.push(*b);
        if *b == 0xFF {
            out.push(0x55);
        }
    }
    out
}

/// (serial, data) of an encrypted payload; `None` when the key does not fit.
pub fn biz_decrypt(ct: &[u8], local_key: &str) -> Option<(u32, Vec<u8>)> {
    let n = ct.len() / 16 * 16;
    if n < 48 {
        return None;
    }
    let pt = cbc::Decryptor::<aes::Aes128>::new(&aes_key(local_key).into(), &[0u8; 16].into())
        .decrypt_padded_vec_mut::<NoPadding>(&ct[..n])
        .ok()?;
    let rawlen = usize::from(u16::from_be_bytes([pt[0], pt[1]]));
    let sn = u32::from_be_bytes([pt[2], pt[3], pt[4], pt[5]]);
    let datalen = rawlen.checked_sub(0x28)?;
    if rawlen <= 0x28 || rawlen > (ct.len() - 2).min(0xE028) || 0x2A + datalen > pt.len() {
        return None;
    }
    if md5(&pt[0x26..0x26 + datalen + 4]) != pt[6..22] {
        return None;
    }
    Some((sn, destuff(&pt[0x2A..0x2A + datalen])))
}

pub fn biz_encrypt(sn: u32, data: &[u8], local_key: &str, nonce5: &[u8; 5]) -> Vec<u8> {
    let pre4 = &nonce5[..4];
    let mut sum = pre4.to_vec();
    sum.extend_from_slice(data);
    let mut pt = ((0x28 + data.len()) as u16).to_be_bytes().to_vec();
    pt.extend(sn.to_be_bytes());
    pt.extend(md5(&sum));
    pt.extend([0u8; 16]);
    pt.extend_from_slice(pre4);
    pt.extend_from_slice(data);
    pt.resize(pt.len().div_ceil(16) * 16, 0);
    let mut out = cbc::Encryptor::<aes::Aes128>::new(&aes_key(local_key).into(), &[0u8; 16].into())
        .encrypt_padded_vec_mut::<NoPadding>(&pt);
    out.extend_from_slice(nonce5);
    out
}

pub fn message(info_type: u32, sn: u32, payload: &[u8], type_byte: u8, flag: u8, session: u16) -> Vec<u8> {
    let mut m = (0xEA60 + info_type).to_be_bytes().to_vec();
    m.extend(((payload.len() + 0x0A) as u16).to_be_bytes());
    m.push(type_byte);
    m.push(flag);
    m.extend(sn.to_be_bytes());
    m.extend([0, 0]);
    m.extend(session.to_be_bytes());
    m.extend_from_slice(payload);
    m
}

/// A received message: (info type, type byte, session, payload).
pub type Msg = (u32, u8, u16, Vec<u8>);

/// Complete messages at the front of `buf`, and how many bytes they took.
pub fn split(buf: &[u8]) -> (Vec<Msg>, usize) {
    let (mut out, mut off) = (Vec::new(), 0);
    while off + 16 <= buf.len() {
        let len = usize::from(u16::from_be_bytes([buf[off + 4], buf[off + 5]]));
        if len < 0x0A {
            return (out, buf.len());
        }
        let total = 6 + len;
        if off + total > buf.len() {
            break;
        }
        let m = &buf[off..off + total];
        let code = u32::from_be_bytes([m[0], m[1], m[2], m[3]]);
        out.push((
            code.wrapping_sub(0xEA60),
            m[6],
            u16::from_be_bytes([m[14], m[15]]),
            m[16..].to_vec(),
        ));
        off += total;
    }
    (out, off)
}

/// An EPP frame `FF FF len 00*6 type cmd data sum`.
pub fn epp_frame(frame_type: u8, cmd: [u8; 2], data: &[u8]) -> Vec<u8> {
    let mut body = vec![(6 + 1 + 2 + data.len() + 1) as u8, 0, 0, 0, 0, 0, 0, frame_type];
    body.extend(cmd);
    body.extend_from_slice(data);
    let sum = body
        .iter()
        .fold(0u32, |a, b| a + u32::from(*b) + if *b == 0xFF { 0x55 } else { 0 });
    let mut f = vec![0xFF, 0xFF];
    f.extend(body);
    f.push((sum & 0xFF) as u8);
    f
}

/// The outbound op envelope around an EPP frame.
pub fn op_request(frame: &[u8], device_id: &str, counter: u32) -> Vec<u8> {
    let wire = stuff(frame);
    let mut e = 0x2714u32.to_be_bytes().to_vec();
    e.extend([0u8; 36]);
    let mut id = device_id.as_bytes().to_vec();
    id.resize(32, 0);
    e.extend(id);
    e.extend(counter.to_be_bytes());
    e.extend((wire.len() as u32).to_be_bytes());
    e.extend(wire);
    e
}

/// Control words of a status report and whether its layout is confirmed for writing.
pub fn layout(blob: &[u8]) -> Option<(usize, bool)> {
    if blob.len() < 4 || blob[2..4] != [0x27, 0x15] {
        return None;
    }
    match blob.len() {
        127 => Some((6, true)),
        125 => Some((5, true)),
        n => {
            let span = n.checked_sub(115)?;
            let words = span / 2;
            if span % 2 != 0 || !(1..=12).contains(&words) {
                return None;
            }
            let raw = *blob.get(ATTRS + 2 * words)?;
            let t = f64::from(raw) / 2.0;
            (raw != 0 && raw != 0xFF && (1.0..=55.0).contains(&t)).then_some((words, false))
        }
    }
}

/// (power, set point, room temperature) of a status report.
pub fn status(blob: &[u8]) -> Option<(bool, f64, Option<f64>)> {
    let (words, _) = layout(blob)?;
    let on = blob.get(97)? & 1 != 0;
    let set = f64::from(*blob.get(ATTRS)?) + 16.0;
    let room = blob
        .get(ATTRS + 2 * words)
        .filter(|r| **r != 0 && **r != 0xFF)
        .map(|r| f64::from(*r) / 2.0);
    Some((on, set, room))
}

/// The group-set frame for a confirmed report after the change.
pub fn group_set(blob: &[u8], power: Option<bool>, setpoint: Option<f64>) -> Option<Vec<u8>> {
    let (words, confirmed) = layout(blob)?;
    if !confirmed {
        return None;
    }
    let mut w = blob[ATTRS..ATTRS + 2 * words].to_vec();
    if let Some(t) = setpoint {
        w[0] = (t.round().clamp(16.0, 30.0) - 16.0) as u8;
    }
    if let Some(p) = power {
        w[5] = (w[5] & !1) | u8::from(p);
    }
    Some(epp_frame(0x01, [0x60, 0x01], &w))
}

// ------------------------------------------------------------------ cloud

fn sign(path: &str, body: &str, ts: &str) -> String {
    use sha2::Digest as _;
    let stripped: String = body
        .chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '\r' | '\n'))
        .collect();
    let h = sha2::Sha256::digest(format!("{path}{stripped}{APP_ID}{APP_KEY}{ts}").as_bytes());
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// The sign-in password field and the RSA-wrapped key (`sesame`).
pub fn login_password(password: &str, key: &[u8; 16]) -> Result<(String, String)> {
    use rsa::pkcs8::DecodePublicKey;
    let b64 = base64::engine::general_purpose::STANDARD;
    let ct = cbc::Encryptor::<aes::Aes128>::new(key.into(), key.into())
        .encrypt_padded_vec_mut::<Pkcs7>(password.as_bytes());
    let der = b64
        .decode(LOGIN_PUBKEY)
        .map_err(|e| Error::Protocol(e.to_string()))?;
    let pk = rsa::RsaPublicKey::from_public_key_der(&der).map_err(|e| Error::Protocol(e.to_string()))?;
    let sesame = pk
        .encrypt(&mut rand::thread_rng(), rsa::Pkcs1v15Encrypt, key)
        .map_err(|e| Error::Protocol(e.to_string()))?;
    Ok((b64.encode(ct), b64.encode(sesame)))
}

/// MQTT user name and password of the key gateway.
pub fn gateway_auth(body: &str) -> (String, String) {
    let salt = b"haier_sdk";
    let mut block = (salt.len() as u16).to_be_bytes().to_vec();
    block.extend_from_slice(salt);
    block.resize(16, 0);
    let ct = cbc::Encryptor::<aes::Aes128>::new(&md5(body.as_bytes()).into(), &[0u8; 16].into())
        .encrypt_padded_vec_mut::<NoPadding>(&block);
    (
        format!("01{body}"),
        ct.iter().map(|b| format!("{b:02x}")).collect(),
    )
}

pub struct Haismart {
    cfg: HaismartConfig,
    state_file: PathBuf,
    key: Option<String>,
    device: Option<String>,
    last: Option<Vec<u8>>,
}

impl Haismart {
    pub fn new(cfg: HaismartConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = cfg.host.chars().filter(char::is_ascii_alphanumeric).collect();
        Self {
            state_file: state_dir
                .unwrap_or_else(|| PathBuf::from("."))
                .join(format!("haismart-{tag}.json")),
            cfg,
            key: None,
            device: None,
            last: None,
        }
    }

    fn dial(&self) -> String {
        self.cfg
            .dial_code
            .as_deref()
            .map(|d| d.trim().trim_start_matches('+').to_owned())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "0".into())
    }

    async fn signed(
        &self,
        cx: &DriverCx,
        host: &str,
        path: &str,
        body: Option<&Json>,
        token: &str,
        client: &str,
    ) -> Result<Json> {
        let ts = cx.now().as_millisecond().to_string();
        let text = body.map(Json::to_string).unwrap_or_default();
        let url = format!("https://{host}{path}");
        let mut req = if body.is_some() {
            Request::post(url)
        } else {
            Request::get(url)
        };
        if body.is_some() {
            req.body = Some(text.clone().into_bytes());
        }
        let req = req
            .header("appId", APP_ID)
            .header("appVersion", "5.5.0")
            .header("apiVersion", "v1")
            .header("clientId", client)
            .header("sequenceId", format!("{ts}000010"))
            .header("accessToken", token)
            .header("sign", sign(path, &text, &ts))
            .header("timestamp", &ts)
            .header("language", "en-us")
            .header("timezone", "8")
            .header("zoneInfo", self.dial())
            .header("Content-Type", "application/json;charset=UTF-8");
        let r = cx.http.send(req).await?;
        r.check()?;
        Ok(r.json().unwrap_or(Json::Null))
    }

    /// Signs in, finds the unit and fetches its key over the MQTT gateway.
    async fn fetch_key(&mut self, cx: &DriverCx) -> Result<(String, String)> {
        let (Some(user), Some(pass)) = (
            self.cfg
                .username
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty()),
            self.cfg.password.as_deref().filter(|p| !p.is_empty()),
        ) else {
            return Err(Error::Config(
                "enter the unit's local key or the Haier account".into(),
            ));
        };
        let india = self.dial() == "91";
        let (uhome, gw) = if india {
            ("uhome-sea.haieriot.net", "gw-sea.haieriot.net")
        } else {
            ("uhome-sgp.haieriot.net", "gw-sgp.haieriot.net")
        };
        let client = format!("{:032X}", rand::random::<u128>());
        let k: String = (0..16)
            .map(|_| char::from(b'0' + rand::random::<u8>() % 10))
            .collect();
        let kb: [u8; 16] = k.as_bytes().try_into().expect("16 digits");
        let (pw, sesame) = login_password(pass, &kb)?;
        let r = self
            .signed(
                cx,
                "uhome-sea.haieriot.net",
                "/uplussea/accounts/v2/login",
                Some(&json!({"username": user, "password": pw, "sesame": sesame})),
                "",
                &client,
            )
            .await?;
        let ret = r.get("retCode").and_then(Json::as_str).unwrap_or("00000");
        if ret != "00000" {
            return Err(Error::Config(format!(
                "Haier refused the sign-in ({ret}); check the account and its country calling code"
            )));
        }
        let t = r
            .pointer("/data/tokenInfo")
            .or_else(|| r.get("data"))
            .unwrap_or(&Json::Null);
        let token = ["uhomeAccessToken", "accountToken", "access_token"]
            .iter()
            .find_map(|k| t.get(*k).and_then(Json::as_str).filter(|s| !s.is_empty()))
            .ok_or_else(|| Error::Protocol("Haier: no access token".into()))?
            .to_owned();
        let devices = self
            .signed(
                cx,
                uhome,
                "/uplussea/devices/v2/user/devices",
                None,
                &token,
                &client,
            )
            .await?;
        let want = self.cfg.device_id.clone().unwrap_or_default();
        let dev = devices
            .pointer("/data/deviceInfos")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(|d| d.pointer("/baseInfo/deviceId").and_then(Json::as_str))
            .find(|d| want.trim().is_empty() || d.eq_ignore_ascii_case(want.trim()))
            .ok_or_else(|| Error::Config("no such device in the Haier account".into()))?
            .to_owned();
        let body: String = (0..8)
            .map(|_| char::from(b'0' + rand::random::<u8>() % 10))
            .collect();
        let (mu, mp) = gateway_auth(&body);
        let cid: String = md5(format!("{client}_{PACKAGE}").as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut m = crate::mqtt31::Client::connect_311(gw, 58702, &cid, &mu, &mp).await?;
        m.subscribe(&[&format!("Client/{cid}/Business/Down")]).await?;
        let sn = (cx.now().as_millisecond() % 1_000_000_000).to_string();
        let inner = json!({"sn": sn, "dev": dev, "flag": 0}).to_string();
        let data = base64::engine::general_purpose::STANDARD.encode(inner);
        m.publish(
            &format!("Client/{cid}/Business/Up"),
            json!({"type": "devLocalkey", "data": data, "tokens": [token]})
                .to_string()
                .as_bytes(),
        )
        .await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let result = loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let (t, flags, b) = match m.read(left).await {
                Ok(p) => p,
                Err(e) => break Err(e),
            };
            if t != 3 {
                continue;
            }
            let Some((_, payload)) = crate::mqtt31::publish_parts(flags, &b) else {
                continue;
            };
            let Ok(v) = serde_json::from_slice::<Json>(&payload) else {
                continue;
            };
            if v.get("type").and_then(Json::as_str) != Some("devLocalkey") {
                continue;
            }
            let Some(inner) = v
                .get("data")
                .and_then(Json::as_str)
                .and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok())
                .and_then(|d| serde_json::from_slice::<Json>(&d).ok())
            else {
                continue;
            };
            if inner
                .get("sn")
                .map(|s| s.to_string().trim_matches('"').to_owned())
                != Some(sn.clone())
            {
                continue;
            }
            match inner.get("key").and_then(Json::as_str) {
                Some(k) if !k.is_empty() => break Ok(k.to_owned()),
                _ => {
                    break Err(Error::Protocol(format!(
                        "the Haier gateway gave no key (errNo {})",
                        inner.get("errNo").unwrap_or(&Json::Null)
                    )));
                }
            }
        };
        m.close().await;
        Ok((result?, dev))
    }

    /// The local key and device ID: entered, kept from an earlier fetch, or fetched now.
    async fn credentials(&mut self, cx: &DriverCx, refetch: bool) -> Result<(String, String)> {
        if let Some(k) = self
            .cfg
            .local_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            let dev = self
                .cfg
                .device_id
                .clone()
                .filter(|d| !d.trim().is_empty())
                .ok_or_else(|| Error::Config("enter the device ID with the local key".into()))?;
            return Ok((k.to_owned(), dev.trim().to_owned()));
        }
        if !refetch && let (Some(k), Some(d)) = (&self.key, &self.device) {
            return Ok((k.clone(), d.clone()));
        }
        if !refetch
            && let Some((k, d)) = std::fs::read(&self.state_file)
                .ok()
                .and_then(|b| serde_json::from_slice::<Json>(&b).ok())
                .and_then(|v| {
                    Some((
                        v.get("key")?.as_str()?.to_owned(),
                        v.get("device")?.as_str()?.to_owned(),
                    ))
                })
        {
            self.key = Some(k.clone());
            self.device = Some(d.clone());
            return Ok((k, d));
        }
        let (k, d) = self.fetch_key(cx).await?;
        if let Some(dir) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(&self.state_file, json!({"key": k, "device": d}).to_string()).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.state_file, std::fs::Permissions::from_mode(0o600));
            }
        }
        self.key = Some(k.clone());
        self.device = Some(d.clone());
        Ok((k, d))
    }

    /// One session: handshake, optional group set, collected status reports.
    async fn session(
        &self,
        key: &str,
        dev: &str,
        change: Option<(Option<bool>, Option<f64>)>,
    ) -> Result<Vec<Vec<u8>>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect((self.cfg.host.trim(), PORT)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(io)?;
        let mut id = dev.as_bytes().to_vec();
        id.resize(32, 0);
        s.write_all(&message(0, 1, &id, 0x01, 0, 0)).await.map_err(io)?;
        let mut buf: Vec<u8> = Vec::new();
        let mut msgs: Vec<Msg> = Vec::new();
        let mut chunk = [0u8; 4096];
        // Reads until `want` holds or the time runs out.
        macro_rules! read_until {
            ($within:expr, $idle:expr, $want:expr) => {{
                let deadline = tokio::time::Instant::now() + $within;
                let mut got_any = false;
                loop {
                    if ($want)(&msgs) {
                        break;
                    }
                    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                    let wait = if got_any { left.min($idle) } else { left };
                    if wait.is_zero() {
                        break;
                    }
                    match tokio::time::timeout(wait, s.read(&mut chunk)).await {
                        Ok(Ok(n)) if n > 0 => {
                            buf.extend_from_slice(&chunk[..n]);
                            let (m, used) = split(&buf);
                            buf.drain(..used);
                            msgs.extend(m);
                            got_any = true;
                        }
                        _ => break,
                    }
                }
            }};
        }
        let long = Duration::from_secs(4);
        read_until!(long, long, |m: &Vec<Msg>| m.iter().any(|x| x.0 == 1));
        let Some((_, tb, session, p)) = msgs.iter().find(|x| x.0 == 1).cloned() else {
            return Err(Error::Timeout);
        };
        if p.len() < 8 || u32::from_be_bytes([p[0], p[1], p[2], p[3]]) != 1 {
            return Err(Error::Protocol(
                "the unit refused the session; check the device ID".into(),
            ));
        }
        let speak = if tb == 0 { 0x01 } else { tb };
        s.write_all(&message(2, 2, &[], speak, 0, session))
            .await
            .map_err(io)?;
        read_until!(long, long, |m: &Vec<Msg>| m.iter().any(|x| x.0 == 3));
        let blobs = |msgs: &[Msg]| -> Vec<Vec<u8>> {
            msgs.iter()
                .filter(|m| m.0 != 3 && m.3.len() >= 48)
                .filter_map(|m| biz_decrypt(&m.3, key).map(|x| x.1))
                .collect()
        };
        let Some((power, setpoint)) = change else {
            let idle = Duration::from_millis(600);
            read_until!(long, idle, |m: &Vec<Msg>| blobs(m)
                .iter()
                .any(|b| status(b).is_some()));
            let _ = s.shutdown().await;
            return Ok(blobs(&msgs));
        };
        let done = msgs
            .iter()
            .find(|x| x.0 == 3)
            .cloned()
            .ok_or_else(|| Error::Protocol("the unit did not finish the handshake".into()))?;
        let base = biz_decrypt(&done.3, key)
            .filter(|(_, b)| b.len() >= 4)
            .map(|(_, b)| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| Error::Config("the unit's key does not fit (it may have changed)".into()))?;
        let idle = Duration::from_millis(600);
        read_until!(long, idle, |m: &Vec<Msg>| blobs(m)
            .iter()
            .any(|b| layout(b).is_some_and(|l| l.1)));
        let baseline = blobs(&msgs)
            .into_iter()
            .rev()
            .find(|b| layout(b).is_some_and(|l| l.1))
            .or_else(|| self.last.clone())
            .ok_or_else(|| Error::Protocol("no status from the unit to change".into()))?;
        let frame = group_set(&baseline, power, setpoint).ok_or_else(|| {
            Error::Unsupported("control of this model's report layout is not confirmed".into())
        })?;
        let r: u32 = 10000 + rand::random::<u32>() % 90000;
        let nonce: [u8; 5] = r.to_string().into_bytes().try_into().expect("5 digits");
        let op = biz_encrypt(base, &op_request(&frame, dev, 1), key, &nonce);
        s.write_all(&message(0x64, 0, &op, speak, 1, session))
            .await
            .map_err(io)?;
        let before = msgs.len();
        read_until!(long, idle, |m: &Vec<Msg>| m.len() > before + 1);
        let _ = s.shutdown().await;
        Ok(blobs(&msgs[before..]))
    }

    async fn run(
        &mut self,
        cx: &DriverCx,
        change: Option<(Option<bool>, Option<f64>)>,
    ) -> Result<Vec<Vec<u8>>> {
        let (k, d) = self.credentials(cx, false).await?;
        match self.session(&k, &d, change).await {
            Err(Error::Config(m)) if m.contains("does not fit") && self.cfg.local_key.is_none() => {
                let (k, d) = self.credentials(cx, true).await?;
                self.session(&k, &d, change).await
            }
            r => r,
        }
    }
}

#[async_trait]
impl Driver for Haismart {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Haier".into(),
            model: "Air conditioner (Haismart)".into(),
            serial: self.device.clone().or_else(|| self.cfg.device_id.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "aircon".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(30)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.credentials(cx, false).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let blobs = self.run(cx, None).await?;
        let b = blobs
            .into_iter()
            .rev()
            .find(|b| status(b).is_some())
            .ok_or_else(|| Error::Protocol("Haier: no readable status".into()))?;
        let (on, _, room) = status(&b).expect("checked");
        self.last = Some(b);
        let now = cx.now();
        let mut out = vec![ChannelUpdate::new(
            "aircon",
            Channel::SwitchState,
            Value::Bool(on),
            now,
        )];
        if let Some(t) = room {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::Temperature(TempRole::Room),
                Value::Temperature(Temperature::celsius(t)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let change = match c {
            Control::Switch => (Some(v.as_bool().unwrap_or(false)), None),
            Control::TemperatureSetpoint(TempRole::Room) => (
                None,
                Some(
                    v.as_temperature()
                        .map(|t| t.c())
                        .or_else(|| v.as_f64())
                        .ok_or_else(|| Error::Unsupported(format!("value {v}")))?,
                ),
            ),
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.run(cx, Some(change)).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypto_and_frames() {
        let key = "0123456789abcdef0123456789abcdef";
        let data = b"\x00\x00\x27\x15hello";
        let ct = biz_encrypt(7, data, key, b"12345");
        assert_eq!(ct.len() % 16, 5);
        assert_eq!(biz_decrypt(&ct, key), Some((7, data.to_vec())));
        assert!(biz_decrypt(&ct, "ffffffffffffffffffffffffffffffff").is_none());
        assert_eq!(
            epp_frame(0x01, [0x4D, 0x01], &[]),
            vec![0xFF, 0xFF, 0x0A, 0, 0, 0, 0, 0, 0, 0x01, 0x4D, 0x01, 0x59]
        );
        assert_eq!(
            stuff(&[0xFF, 0xFF, 1, 0xFF, 2]),
            vec![0xFF, 0xFF, 1, 0xFF, 0x55, 2]
        );
        assert_eq!(
            destuff(&[9, 0xFF, 0xFF, 1, 0xFF, 0x55, 2]),
            vec![9, 0xFF, 0xFF, 1, 0xFF, 2]
        );
        let m = message(0, 1, &[1, 2, 3], 0x01, 0, 0);
        let (msgs, used) = split(&m);
        assert_eq!(used, m.len());
        assert_eq!(msgs[0].3, vec![1, 2, 3]);
        let (u, p) = gateway_auth("12345678");
        assert_eq!(u, "0112345678");
        assert_eq!(p.len(), 32);
    }

    #[test]
    fn reports() {
        let mut b = vec![0u8; 127];
        b[2] = 0x27;
        b[3] = 0x15;
        b[92] = 8; // 24 °C
        b[97] = 0x03; // on, health
        b[104] = 45; // 22.5 °C
        assert_eq!(status(&b), Some((true, 24.0, Some(22.5))));
        let f = group_set(&b, Some(false), Some(21.0)).unwrap();
        assert_eq!(f[10..12], [0x60, 0x01]);
        let words = &f[12..24];
        assert_eq!(words[0], 5);
        assert_eq!(words[5], 0x02);
        let mut c = b.clone();
        c.truncate(119); // 2 words: derived, read only
        c[96] = 44;
        assert_eq!(layout(&c), Some((2, false)));
        assert!(group_set(&c, Some(true), None).is_none());
    }
}
