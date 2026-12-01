//! TP-Link Tapo smart plugs (P100, P110, P115 and others) over the local KLAP protocol.
//!
//! Handshake (`/app/handshake1`, `/app/handshake2`) with a 16-byte seed from each side and
//! `auth = sha256(sha1(user) ‖ sha1(password))`; then requests to `/app/request?seq=n`
//! encrypted with AES-128-CBC under keys derived from both seeds and signed with SHA-256.
//! The user is the e-mail address of the Tapo account.

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TapoConfig {
    pub host: String,
    /// E-mail address of the Tapo account.
    pub username: String,
    pub password: String,
}

pub fn auth_hash(user: &str, password: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(Sha1::digest(user.as_bytes()));
    h.update(Sha1::digest(password.as_bytes()));
    h.finalize().into()
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

/// Keys of one KLAP session.
#[derive(Clone, Debug)]
pub struct Session {
    key: [u8; 16],
    iv: [u8; 12],
    sig: [u8; 28],
    pub seq: i32,
}

impl Session {
    pub fn new(local: &[u8], remote: &[u8], auth: &[u8]) -> Self {
        let k = sha256(&[b"lsk", local, remote, auth]);
        let iv = sha256(&[b"iv", local, remote, auth]);
        let sig = sha256(&[b"ldk", local, remote, auth]);
        Self {
            key: k[..16].try_into().expect("16"),
            iv: iv[..12].try_into().expect("12"),
            sig: sig[..28].try_into().expect("28"),
            seq: i32::from_be_bytes(iv[28..32].try_into().expect("4")),
        }
    }

    fn iv_seq(&self, seq: i32) -> [u8; 16] {
        let mut iv = [0u8; 16];
        iv[..12].copy_from_slice(&self.iv);
        iv[12..].copy_from_slice(&seq.to_be_bytes());
        iv
    }

    /// Next sequence number and the signed, encrypted body.
    pub fn encrypt(&mut self, plain: &[u8]) -> (i32, Vec<u8>) {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let ct = cbc::Encryptor::<aes::Aes128>::new(&self.key.into(), &self.iv_seq(seq).into())
            .encrypt_padded_vec_mut::<Pkcs7>(plain);
        let signature = sha256(&[&self.sig, &seq.to_be_bytes(), &ct]);
        let mut body = signature.to_vec();
        body.extend_from_slice(&ct);
        (seq, body)
    }

    pub fn decrypt(&self, seq: i32, body: &[u8]) -> Result<Vec<u8>> {
        let ct = body
            .get(32..)
            .ok_or_else(|| Error::Protocol("short KLAP answer".into()))?;
        cbc::Decryptor::<aes::Aes128>::new(&self.key.into(), &self.iv_seq(seq).into())
            .decrypt_padded_vec_mut::<Pkcs7>(ct)
            .map_err(|_| Error::Protocol("KLAP answer does not decrypt".into()))
    }
}

pub struct Tapo {
    cfg: TapoConfig,
    session: Option<(Session, String)>,
    model: String,
}

impl Tapo {
    pub fn new(cfg: TapoConfig) -> Self {
        Self {
            cfg,
            session: None,
            model: "P110".into(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!(
            "http://{}/app/{path}",
            self.cfg.host.trim_start_matches("http://").trim_end_matches('/')
        )
    }

    async fn handshake(&mut self, cx: &DriverCx) -> Result<()> {
        let local: [u8; 16] = rand::random();
        let mut r = Request::post(self.url("handshake1"));
        r.body = Some(local.to_vec());
        let resp = cx.http.send(r).await?;
        resp.check()?;
        let cookie = resp
            .header("set-cookie")
            .and_then(|c| c.split(';').next())
            .unwrap_or_default()
            .to_owned();
        if resp.body.len() < 48 {
            return Err(Error::Protocol("short KLAP handshake".into()));
        }
        let (remote, server) = resp.body.split_at(16);
        let auth = auth_hash(&self.cfg.username, &self.cfg.password);
        if sha256(&[&local, remote, &auth]) != server[..32] {
            return Err(Error::Config(
                "Tapo refused the account (check e-mail and password)".into(),
            ));
        }
        let mut r = Request::post(self.url("handshake2")).header("Cookie", cookie.clone());
        r.body = Some(sha256(&[remote, &local, &auth]).to_vec());
        cx.http.send(r).await?.check()?;
        self.session = Some((Session::new(&local, remote, &auth), cookie));
        Ok(())
    }

    async fn call(&mut self, cx: &DriverCx, req: Json) -> Result<Json> {
        for attempt in 0..2 {
            if self.session.is_none() {
                self.handshake(cx).await?;
            }
            let url = self.url("request");
            let (s, cookie) = self.session.as_mut().expect("session");
            let (seq, body) = s.encrypt(req.to_string().as_bytes());
            let mut r = Request::post(format!("{url}?seq={seq}")).header("Cookie", cookie.clone());
            r.body = Some(body);
            let session = s.clone();
            let resp = cx.http.send(r).await?;
            if resp.status == 403 || resp.status == 401 {
                self.session = None;
                if attempt == 0 {
                    continue;
                }
            }
            resp.check()?;
            let plain = session.decrypt(seq, &resp.body)?;
            let v: Json = serde_json::from_slice(&plain).map_err(|e| Error::Protocol(e.to_string()))?;
            return match v.get("error_code").and_then(Json::as_i64) {
                Some(0) | None => Ok(v.get("result").cloned().unwrap_or(Json::Null)),
                Some(c) => Err(Error::Device(format!("Tapo error {c}"))),
            };
        }
        Err(Error::Protocol("Tapo session refused".into()))
    }
}

#[async_trait]
impl Driver for Tapo {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "TP-Link".into(),
            model: format!("Tapo {}", self.model),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "plug".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let info = self.call(cx, json!({ "method": "get_device_info" })).await?;
        if let Some(m) = info.get("model").and_then(Json::as_str) {
            self.model = m.to_owned();
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        let info = self.call(cx, json!({ "method": "get_device_info" })).await?;
        if let Some(on) = info.get("device_on").and_then(Json::as_bool) {
            out.push(ChannelUpdate::new(
                "plug",
                Channel::SwitchState,
                Value::Bool(on),
                now,
            ));
        }
        // Plugs without metering (P100, P105) answer -1001; they only switch.
        if let Ok(e) = self.call(cx, json!({ "method": "get_energy_usage" })).await {
            if let Some(mw) = e.get("current_power").and_then(Json::as_f64) {
                out.push(ChannelUpdate::new(
                    "plug",
                    Channel::Power,
                    Value::Power(Power::watts(mw / 1000.0)),
                    now,
                ));
            }
            // Today's energy in Wh; the counter restarts at midnight.
            if let Some(wh) = e.get("today_energy").and_then(Json::as_f64) {
                out.push(ChannelUpdate::new(
                    "plug",
                    Channel::EnergyIn,
                    Value::Energy(Energy::wh(wh)),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if control != Control::Switch {
            return Err(Error::Unsupported(format!("{control}")));
        }
        let on = value.as_bool().unwrap_or(false);
        self.call(
            cx,
            json!({ "method": "set_device_info", "params": { "device_on": on } }),
        )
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
    fn session_round_trip_and_sequence() {
        let auth = auth_hash("user@example.com", "secret");
        let mut a = Session::new(&[1; 16], &[2; 16], &auth);
        let start = a.seq;
        let (seq, body) = a.encrypt(br#"{"method":"get_device_info"}"#);
        assert_eq!(seq, start.wrapping_add(1));
        // The device answers in the same format: signature, then ciphertext.
        let plain = a.decrypt(seq, &body).unwrap();
        assert_eq!(plain, br#"{"method":"get_device_info"}"#);
        assert_eq!(body.len(), 32 + 32);
    }

    #[test]
    fn auth_hash_is_sha256_of_both_sha1() {
        let h = auth_hash("a", "b");
        let mut x = Sha256::new();
        x.update(Sha1::digest(b"a"));
        x.update(Sha1::digest(b"b"));
        assert_eq!(h.to_vec(), x.finalize().to_vec());
    }
}
