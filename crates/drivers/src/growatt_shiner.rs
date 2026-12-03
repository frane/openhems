//! Growatt inverters on Growatt's "Shiner" cloud (`shiner-us.growatt.com`,
//! `shiner-cn.growatt.com`), which replaced the older server API for migrated accounts.
//!
//! Sign-in under `<host>/web`: `GET /v1/auth/login` answers `key` (salt); `POST
//! /v1/auth/captcha` answers a picture (`b64`, a data URI) and the cookie `Captcha`; `POST
//! /v1/auth/login` with `username`, `password` = SHA-1 hex of `key + SHA-1 hex(password)`,
//! `captcha` (the characters in the picture, typed by the user), `captchaKey`,
//! `us_authorize` = hex of AES-128-CTR(password) with the app's fixed key and IV, and
//! `expire_minutes` answers `accessToken` and the cookie `refresh-token` (valid up to 30
//! days). Requests send `Authorization: Bearer <access>` and `Cookie:
//! refresh-token=<refresh>`; the gateway answers a new access token in the
//! `Authorization` header when the old one has expired. Answers are `{code, msg, data}`
//! (code 0 for success). `GET /v1/inverters/1/100?username=<user>` lists `list[]
//! {inverter_sn}`; `GET /v1/inverter/<sn>/diagram` answers `pvPower`, `powerToGrid`,
//! `powerToUser`, `chargePower`, `dischargePower` (W, magnitudes) and `socBdc1` (%).

use aes::Aes128;
use async_trait::async_trait;
use ctr::cipher::{KeyIvInit, StreamCipher};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha1::{Digest, Sha1};

const AES_KEY: &[u8; 16] = b"VidaGrid&Growatt";
const AES_IV: &[u8; 16] = b"Growatt&Password";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GrowattShinerConfig {
    pub username: String,
    /// Refresh token from the sign-in.
    #[serde(default)]
    pub credentials: String,
    #[serde(default = "server")]
    pub server: String,
    /// Inverter serial number; the first inverter of the account when empty.
    #[serde(default)]
    pub serial: Option<String>,
}

fn server() -> String {
    "https://shiner-us.growatt.com".into()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The `password` field of the sign-in.
pub fn hash_password(password: &str, key: &str) -> String {
    let inner = hex(&Sha1::digest(password.as_bytes()));
    hex(&Sha1::digest(format!("{key}{inner}").as_bytes()))
}

/// The `us_authorize` field of the sign-in.
pub fn us_authorize(password: &str) -> String {
    let mut b = password.as_bytes().to_vec();
    ctr::Ctr128BE::<Aes128>::new(AES_KEY.into(), AES_IV.into()).apply_keystream(&mut b);
    hex(&b)
}

fn base(server: &str) -> String {
    format!("{}/web", server.trim().trim_end_matches('/'))
}

fn cookie(r: &Response, name: &str) -> Option<String> {
    r.headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .find_map(|(_, v)| {
            v.split(';')
                .next()?
                .trim()
                .strip_prefix(&format!("{name}="))
                .map(str::to_owned)
        })
}

fn data(r: &Response) -> Result<Json> {
    let v: Json = serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(e.to_string()))?;
    match v.get("code").and_then(Json::as_i64) {
        Some(0) => Ok(v.get("data").cloned().unwrap_or(Json::Null)),
        _ => Err(Error::Device(format!(
            "Shiner: {}",
            v.get("msg").and_then(Json::as_str).unwrap_or("request refused")
        ))),
    }
}

/// First sign-in step: the captcha picture (data URI) and what the second step needs.
pub async fn sign_in_start(http: &dyn Http, server: &str) -> Result<(String, String)> {
    let b = base(server);
    let r = http.send(Request::get(format!("{b}/v1/auth/login"))).await?;
    let key = data(&r)?
        .get("key")
        .and_then(Json::as_str)
        .ok_or_else(|| Error::Protocol("Shiner: no login key".into()))?
        .to_owned();
    let r = http
        .send(Request::post(format!("{b}/v1/auth/captcha")).json(&json!({})))
        .await?;
    let captcha = cookie(&r, "Captcha").ok_or_else(|| Error::Protocol("Shiner: no captcha".into()))?;
    let image = data(&r)?
        .get("b64")
        .and_then(Json::as_str)
        .ok_or_else(|| Error::Protocol("Shiner: no captcha picture".into()))?
        .to_owned();
    Ok((image, json!({"key": key, "captcha": captcha}).to_string()))
}

/// Second step with the characters of the picture; returns the refresh token.
pub async fn sign_in_finish(
    http: &dyn Http,
    server: &str,
    username: &str,
    password: &str,
    code: &str,
    state: &str,
) -> Result<String> {
    let s: Json = serde_json::from_str(state).map_err(|e| Error::Protocol(e.to_string()))?;
    let key = s["key"].as_str().unwrap_or_default();
    let captcha = s["captcha"].as_str().unwrap_or_default();
    let body = json!({
        "username": username.trim(),
        "password": hash_password(password, key),
        "captcha": code.trim(),
        "captchaKey": captcha,
        "us_authorize": us_authorize(password),
        "expire_minutes": 43200,
    });
    let r = http
        .send(
            Request::post(format!("{}/v1/auth/login", base(server)))
                .header("Cookie", format!("Captcha={captcha}"))
                .json(&body),
        )
        .await?;
    data(&r)?;
    cookie(&r, "refresh-token").ok_or_else(|| Error::Device("Shiner: sign-in gave no refresh token".into()))
}

pub struct GrowattShiner {
    cfg: GrowattShinerConfig,
    access: String,
    sn: Option<String>,
    battery: bool,
}

impl GrowattShiner {
    pub fn new(cfg: GrowattShinerConfig) -> Self {
        Self {
            cfg,
            access: "init".into(),
            sn: None,
            battery: false,
        }
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        let refresh = self.cfg.credentials.trim();
        if refresh.is_empty() {
            return Err(Error::Config("sign in to the Shiner account first".into()));
        }
        let r = cx
            .http
            .send(
                Request::get(format!("{}{path}", base(&self.cfg.server)))
                    .bearer(&self.access)
                    .header("Cookie", format!("refresh-token={refresh}"))
                    .header("Accept", "application/json"),
            )
            .await?;
        if let Some(t) = r
            .header("authorization")
            .and_then(|a| a.strip_prefix("Bearer ").or_else(|| a.strip_prefix("bearer ")))
        {
            self.access = t.trim().to_owned();
        }
        if r.status == 401 {
            return Err(Error::Config("the Shiner sign-in expired, sign in again".into()));
        }
        data(&r)
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(s) = &self.sn {
            return Ok(s.clone());
        }
        let sn = match self
            .cfg
            .serial
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => s.to_owned(),
            None => {
                let user: String =
                    url::form_urlencoded::byte_serialize(self.cfg.username.trim().as_bytes()).collect();
                self.get(cx, &format!("/v1/inverters/1/100?query=&filter=&username={user}"))
                    .await?
                    .pointer("/list/0/inverter_sn")
                    .and_then(Json::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| Error::Config("no inverter in the Shiner account".into()))?
            }
        };
        self.sn = Some(sn.clone());
        Ok(sn)
    }
}

#[async_trait]
impl Driver for GrowattShiner {
    fn describe(&self) -> DeviceDescription {
        let mut assets = vec![
            AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![Capability::Reads(Channel::Power)],
            },
            AssetDescription {
                key: "grid".into(),
                kind: AssetKind::Grid,
                capabilities: vec![Capability::Reads(Channel::Power)],
            },
        ];
        if self.battery {
            assets.push(AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            });
        }
        DeviceDescription {
            vendor: "Growatt".into(),
            model: "Shiner cloud".into(),
            serial: self.sn.clone(),
            firmware: None,
            assets,
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let sn = self.find(cx).await?;
        let d = self.get(cx, &format!("/v1/inverter/{sn}/diagram")).await?;
        self.battery = d.get("socBdc1").and_then(crate::vehicles::num).is_some();
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let sn = self.find(cx).await?;
        let d = self.get(cx, &format!("/v1/inverter/{sn}/diagram")).await?;
        let n = |k: &str| d.get(k).and_then(crate::vehicles::num);
        let now = cx.now();
        let mut out = Vec::new();
        let mut push = |a: &str, c: Channel, x: Value| out.push(ChannelUpdate::new(a, c, x, now));
        if let Some(w) = n("pvPower") {
            push("pv", Channel::Power, Value::Power(Power::watts(-w.abs())));
        }
        if let (Some(i), Some(e)) = (n("powerToUser"), n("powerToGrid")) {
            push(
                "grid",
                Channel::Power,
                Value::Power(Power::watts(i.abs() - e.abs())),
            );
        }
        if self.battery {
            if let (Some(c), Some(d)) = (n("chargePower"), n("dischargePower")) {
                push(
                    "battery",
                    Channel::Power,
                    Value::Power(Power::watts(c.abs() - d.abs())),
                );
            }
            if let Some(s) = n("socBdc1") {
                push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
            }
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
    fn hashes() {
        let inner = hex(&Sha1::digest(b"pw"));
        assert_eq!(
            hash_password("pw", "salt"),
            hex(&Sha1::digest(format!("salt{inner}").as_bytes()))
        );
        // CTR is its own inverse.
        let enc = us_authorize("secret");
        assert_eq!(enc.len(), 12);
        let mut b: Vec<u8> = (0..6)
            .map(|i| u8::from_str_radix(&enc[i * 2..i * 2 + 2], 16).unwrap())
            .collect();
        ctr::Ctr128BE::<Aes128>::new(AES_KEY.into(), AES_IV.into()).apply_keystream(&mut b);
        assert_eq!(b, b"secret");
    }
}
