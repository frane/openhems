//! Inverters on the "Solar of Things" cloud (Siseli, `solar.siseli.com`).
//!
//! `POST https://solar.siseli.com/apis/login/account` with `{account, password}` (MD5 hex
//! of the password) answers `data.accessToken`, `accessTokenWillExpiredAt` and
//! `refreshToken`; code 7 or 20101 means wrong credentials. The request is signed with the
//! portal's app identity: headers `IOT-Open-AppID`, `IOT-Open-Body-Hash` (SHA-256 hex of the
//! body) and `IOT-Open-Nonce`; `IOT-Open-Sign` is the MD5 hex of HMAC-SHA256(app secret,
//! Base64 of the three as `key=value` sorted and joined with `&`). The app secret is
//! AES-128-CBC encrypted with key and IV from the MD5 hex of the app ID. `GET
//! /deviceState/simple/state/latest/v1?deviceId=<id>` with `IOT-Token` answers `code` 0
//! (71000 while the inverter is offline, 9 for an ended session) and `data {time, fields}`
//! where each field is `{value, unit}`: `pvPower`, `outputActivePower` (kW),
//! `batteryCapacity` (%), `batteryVoltage` (V), `batteryChargingCurrent` and
//! `batteryDischargeCurrent` (A). The mains power (`mainsPower`) carries no documented
//! direction and is not read.

use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::NoPadding};
use async_trait::async_trait;
use base64::Engine;
use hmac::{Hmac, Mac};
use md5::{Digest as _, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::Sha256;

const API: &str = "https://solar.siseli.com/apis";
const APP_ID: &str = "rBrTRfAPXz";
const APP_SECRET_ENC: &str = "I4D0KRr2339z3pQ/at91V9BpFAOe54DaTafwSm6suIQ=";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SiseliConfig {
    pub username: String,
    pub password: String,
    /// Device ID from the app (digits).
    pub device_id: String,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn app_secret() -> Vec<u8> {
    let d = hex(&Md5::digest(APP_ID.as_bytes()));
    let (k, iv) = d.as_bytes().split_at(16);
    let mut ct = base64::engine::general_purpose::STANDARD
        .decode(APP_SECRET_ENC)
        .unwrap_or_default();
    let key: [u8; 16] = k.try_into().unwrap_or_default();
    let iv: [u8; 16] = iv.try_into().unwrap_or_default();
    let n = cbc::Decryptor::<aes::Aes128>::new(&key.into(), &iv.into())
        .decrypt_padded_mut::<NoPadding>(&mut ct)
        .map(<[u8]>::len)
        .unwrap_or(0);
    ct.truncate(n);
    while ct.last() == Some(&0) {
        ct.pop();
    }
    ct
}

/// The signature headers of a body with a given nonce.
pub fn signed(body: &[u8], nonce: &str) -> Vec<(&'static str, String)> {
    let hash = hex(&Sha256::digest(body));
    let msg = format!("IOT-Open-AppID={APP_ID}&IOT-Open-Body-Hash={hash}&IOT-Open-Nonce={nonce}");
    let b64 = base64::engine::general_purpose::STANDARD.encode(msg);
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&app_secret()).expect("any key length");
    mac.update(b64.as_bytes());
    let sign = hex(&Md5::digest(mac.finalize().into_bytes()));
    vec![
        ("IOT-Open-AppID", APP_ID.into()),
        ("IOT-Open-Body-Hash", hash),
        ("IOT-Open-Nonce", nonce.into()),
        ("IOT-Open-Sign", sign),
    ]
}

/// A field in its unit: kW as W, others as given.
pub fn field(f: &Json, k: &str) -> Option<f64> {
    let x = f.get(k)?;
    if x.get("isHidden").and_then(Json::as_bool) == Some(true) {
        return None;
    }
    let v = x.get("value")?.as_f64()?;
    Some(if x.get("unit").and_then(Json::as_str) == Some("kW") {
        v * 1000.0
    } else {
        v
    })
}

pub struct Siseli {
    cfg: SiseliConfig,
    token: Option<String>,
}

impl Siseli {
    pub fn new(cfg: SiseliConfig) -> Self {
        Self { cfg, token: None }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let body = serde_json::to_vec(&json!({
            "account": self.cfg.username.trim(),
            "password": hex(&Md5::digest(self.cfg.password.as_bytes())),
        }))
        .unwrap_or_default();
        let nonce = hex(&rand::random::<[u8; 16]>());
        let mut r = Request::post(format!("{API}/login/account"))
            .header("Content-Type", "application/json")
            .header("IOT-Time-Zone", "UTC");
        for (k, v) in signed(&body, &nonce) {
            r = r.header(k, v);
        }
        r.body = Some(body);
        let v: Json = cx.http.send(r).await?.json()?;
        match v.get("code").and_then(Json::as_i64) {
            Some(0) => {}
            Some(7 | 20101) => return Err(Error::Device("Solar of Things refused the sign-in".into())),
            c => return Err(Error::Device(format!("Solar of Things sign-in failed ({c:?})"))),
        }
        let t = v
            .pointer("/data/accessToken")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("Solar of Things: no token".into()))?
            .to_owned();
        self.token = Some(t.clone());
        Ok(t)
    }

    async fn state(&mut self, cx: &DriverCx) -> Result<Option<Json>> {
        for attempt in 0..2 {
            let t = match self.token.clone() {
                Some(t) => t,
                None => self.login(cx).await?,
            };
            let r = cx
                .http
                .send(
                    Request::get(format!(
                        "{API}/deviceState/simple/state/latest/v1?deviceId={}",
                        self.cfg.device_id.trim()
                    ))
                    .header("IOT-Token", t)
                    .header("IOT-Time-Zone", "UTC"),
                )
                .await?;
            let v: Json = if matches!(r.status, 401 | 403) {
                json!({"code": 9})
            } else {
                r.json()?
            };
            match v.get("code").and_then(Json::as_i64) {
                Some(0) => return Ok(v.pointer("/data/fields").cloned()),
                Some(71000) => return Ok(None),
                Some(9) if attempt == 0 => self.token = None,
                c => return Err(Error::Device(format!("Solar of Things: code {c:?}"))),
            }
        }
        Err(Error::Device("Solar of Things session refused".into()))
    }
}

#[async_trait]
impl Driver for Siseli {
    fn describe(&self) -> DeviceDescription {
        let asset = |key: &str, kind, caps: Vec<Capability>| AssetDescription {
            key: key.into(),
            kind,
            capabilities: caps,
        };
        DeviceDescription {
            vendor: "Siseli".into(),
            model: "Solar of Things (cloud)".into(),
            serial: Some(self.cfg.device_id.clone()),
            firmware: None,
            assets: vec![
                asset("pv", AssetKind::Pv, vec![Capability::Reads(Channel::Power)]),
                asset(
                    "battery",
                    AssetKind::Battery,
                    vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                ),
            ],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.state(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let Some(f) = self.state(cx).await? else {
            return Ok(Vec::new());
        };
        let now = cx.now();
        let mut out = Vec::new();
        let mut push = |a: &str, c: Channel, x: Value| out.push(ChannelUpdate::new(a, c, x, now));
        if let Some(w) = field(&f, "pvPower") {
            push("pv", Channel::Power, Value::Power(Power::watts(-w.abs())));
        }
        if let (Some(v), Some(c), Some(d)) = (
            field(&f, "batteryVoltage"),
            field(&f, "batteryChargingCurrent"),
            field(&f, "batteryDischargeCurrent"),
        ) {
            push(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(v * (c.abs() - d.abs()))),
            );
        }
        if let Some(s) = field(&f, "batteryCapacity") {
            push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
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
    fn parts() {
        let s = app_secret();
        assert!(!s.is_empty() && s.iter().all(|b| b.is_ascii_graphic()));
        let h = signed(b"{}", "00");
        assert_eq!(h[1].1, hex(&Sha256::digest(b"{}")));
        assert_eq!(h[3].1.len(), 32);
        let f =
            json!({"pvPower": {"value": 1.25, "unit": "kW"}, "batteryCapacity": {"value": 80, "unit": "%"}});
        assert_eq!(field(&f, "pvPower"), Some(1250.0));
        assert_eq!(field(&f, "batteryCapacity"), Some(80.0));
    }
}
