//! Xiaomi / Chuangmi smart plugs and Xiaomi power strips over the local miIO protocol (UDP
//! port 54321).
//!
//! A packet is a 32-byte header (0x2131, total length, 4 zero bytes, device ID, stamp,
//! checksum) and the payload: JSON `{id, method, params}`, AES-128-CBC with PKCS#7 padding,
//! key = MD5(token), IV = MD5(key + token). The checksum is the MD5 of the first 16 header
//! bytes, the token and the payload. A hello (`21310020` followed by 28 bytes 0xff) answers
//! the device ID and stamp. Plugs (`chuangmi.plug.*`) answer `get_prop` with `on` or
//! `power` ("on"/"off"); `chuangmi.plug.v3` also answers `get_power` with the load in W.
//! Power strips (`qmi.powerstrip.v1`, `zimi.powerstrip.v2`) answer `power` and
//! `power_consume_rate` (W). `set_power ["on"|"off"]` switches.

use std::time::{Duration, Instant};

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use async_trait::async_trait;
use md5::{Digest, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio::net::UdpSocket;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MiioConfig {
    pub host: String,
    /// The device token (32 hex digits).
    pub token: String,
}

fn md5(b: &[u8]) -> [u8; 16] {
    Md5::digest(b).into()
}

/// Parses the token.
pub fn token(s: &str) -> Option<[u8; 16]> {
    let s = s.trim();
    if s.len() != 32 {
        return None;
    }
    let mut t = [0u8; 16];
    for (i, b) in t.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(t)
}

/// A request packet.
pub fn encode(token: &[u8; 16], did: [u8; 4], stamp: u32, payload: &[u8]) -> Vec<u8> {
    let key = md5(token);
    let mut kt = key.to_vec();
    kt.extend_from_slice(token);
    let iv = md5(&kt);
    let enc =
        cbc::Encryptor::<aes::Aes128>::new(&key.into(), &iv.into()).encrypt_padded_vec_mut::<Pkcs7>(payload);
    let mut p = vec![0x21, 0x31];
    p.extend_from_slice(&((32 + enc.len()) as u16).to_be_bytes());
    p.extend_from_slice(&[0, 0, 0, 0]);
    p.extend_from_slice(&did);
    p.extend_from_slice(&stamp.to_be_bytes());
    let mut sum = p.clone();
    sum.extend_from_slice(token);
    sum.extend_from_slice(&enc);
    p.extend_from_slice(&md5(&sum));
    p.extend_from_slice(&enc);
    p
}

/// The JSON payload of an answer packet.
pub fn decode(token: &[u8; 16], p: &[u8]) -> Option<Json> {
    if p.len() <= 32 || p[0..2] != [0x21, 0x31] {
        return None;
    }
    let key = md5(token);
    let mut kt = key.to_vec();
    kt.extend_from_slice(token);
    let iv = md5(&kt);
    let mut data = p[32..].to_vec();
    let plain = cbc::Decryptor::<aes::Aes128>::new(&key.into(), &iv.into())
        .decrypt_padded_mut::<Pkcs7>(&mut data)
        .ok()?;
    let text = String::from_utf8_lossy(plain);
    serde_json::from_str(text.trim_end_matches('\0')).ok()
}

pub struct Miio {
    cfg: MiioConfig,
    session: Option<([u8; 4], u32, Instant)>,
    id: u32,
    v3: Option<bool>,
    strip: Option<bool>,
}

impl Miio {
    pub fn new(cfg: MiioConfig) -> Self {
        Self {
            cfg,
            session: None,
            id: 1,
            v3: None,
            strip: None,
        }
    }

    async fn socket(&self) -> Result<UdpSocket> {
        let s = UdpSocket::bind(("0.0.0.0", 0))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        s.connect((self.cfg.host.trim(), 54321))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        Ok(s)
    }

    async fn hello(&mut self, s: &UdpSocket) -> Result<()> {
        let mut h = vec![0x21, 0x31, 0x00, 0x20];
        h.extend_from_slice(&[0xff; 28]);
        let mut buf = [0u8; 64];
        for _ in 0..3 {
            s.send(&h).await.map_err(|e| Error::Connect(e.to_string()))?;
            if let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(2), s.recv(&mut buf)).await
                && n >= 32
            {
                let did = [buf[8], buf[9], buf[10], buf[11]];
                let stamp = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
                self.session = Some((did, stamp, Instant::now()));
                return Ok(());
            }
        }
        Err(Error::Timeout)
    }

    async fn call(&mut self, method: &str, params: Json) -> Result<Json> {
        let tok = token(&self.cfg.token).ok_or_else(|| Error::Config("token: 32 hex digits".into()))?;
        let s = self.socket().await?;
        for attempt in 0..2 {
            if self.session.is_none() || attempt == 1 {
                self.hello(&s).await?;
            }
            let (did, stamp, at) = self.session.expect("after hello");
            self.id = if self.id >= 9999 { 1 } else { self.id + 1 };
            let payload = json!({"id": self.id, "method": method, "params": params}).to_string();
            let pkt = encode(
                &tok,
                did,
                stamp + at.elapsed().as_secs() as u32 + 1,
                payload.as_bytes(),
            );
            s.send(&pkt).await.map_err(|e| Error::Connect(e.to_string()))?;
            let mut buf = vec![0u8; 4096];
            if let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(3), s.recv(&mut buf)).await
                && let Some(v) = decode(&tok, &buf[..n])
            {
                if let Some(e) = v.get("error") {
                    return Err(Error::Device(format!("miIO: {e}")));
                }
                return Ok(v.get("result").cloned().unwrap_or(Json::Null));
            }
        }
        Err(Error::Timeout)
    }

    /// (on, power W) of the device.
    async fn read(&mut self) -> Result<(bool, Option<f64>)> {
        if self.strip != Some(false)
            && let Ok(r) = self
                .call("get_prop", json!(["power", "power_consume_rate"]))
                .await
            && let Some(p) = r.get(0).and_then(Json::as_str)
        {
            self.strip = Some(true);
            return Ok((p == "on", r.get(1).and_then(crate::vehicles::num)));
        }
        self.strip = Some(false);
        let r = self.call("get_prop", json!(["on", "power"])).await?;
        let on =
            r.get(0).and_then(Json::as_bool) == Some(true) || r.get(1).and_then(Json::as_str) == Some("on");
        let mut w = None;
        if self.v3 != Some(false) {
            match self.call("get_power", json!([])).await {
                Ok(p) => {
                    w = p.get(0).and_then(crate::vehicles::num);
                    self.v3 = Some(w.is_some());
                }
                Err(_) => self.v3 = Some(false),
            }
        }
        Ok((on, w))
    }
}

#[async_trait]
impl Driver for Miio {
    fn describe(&self) -> DeviceDescription {
        let mut caps = vec![
            Capability::Reads(Channel::SwitchState),
            Capability::Accepts(Control::Switch),
        ];
        if self.v3 == Some(true) || self.strip == Some(true) {
            caps.push(Capability::Reads(Channel::Power));
        }
        DeviceDescription {
            vendor: "Xiaomi".into(),
            model: "Smart plug / power strip (miIO)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "plug".into(),
                kind: AssetKind::Load,
                capabilities: caps,
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(15)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.read().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (on, w) = self.read().await?;
        let now = cx.now();
        let mut out = vec![ChannelUpdate::new(
            "plug",
            Channel::SwitchState,
            Value::Bool(on),
            now,
        )];
        if let Some(w) = w {
            out.push(ChannelUpdate::new(
                "plug",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let on = v.as_bool().unwrap_or(false);
        self.call("set_power", json!([if on { "on" } else { "off" }]))
            .await?;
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
    fn packets() {
        let t = token("00112233445566778899aabbccddeeff").unwrap();
        let p = encode(
            &t,
            [1, 2, 3, 4],
            100,
            br#"{"id":1,"method":"get_prop","params":["power"]}"#,
        );
        assert_eq!(&p[0..2], &[0x21, 0x31]);
        assert_eq!(usize::from(u16::from_be_bytes([p[2], p[3]])), p.len());
        let mut sum = p[..16].to_vec();
        sum.extend_from_slice(&t);
        sum.extend_from_slice(&p[32..]);
        assert_eq!(&p[16..32], &md5(&sum));
        assert_eq!(decode(&t, &p).unwrap()["method"], "get_prop");
        assert!(token("xyz").is_none());
    }
}
