//! MG and other SAIC vehicles through the iSMART app cloud (Europe, Australia).
//!
//! Request bodies and answers are AES encrypted and every request is signed; values are
//! fetched from the car on request, so an answer first carries an event id that is
//! asked for again until the car has replied.

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use async_trait::async_trait;
use hmac::Mac;
use md5::Digest;
use openhems_driver::{Error, Result};
use openhems_http::{Method, Request, Response};

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const EU: &str = "https://gateway-mg-eu.soimt.com/api.app/v1/";
const AU: &str = "https://gateway-mg-au.soimt.com/api.app/v1/";
const TENANT: &str = "459771";
const USER_TYPE: &str = "app";
const BASIC: &str = "Basic c3dvcmQ6c3dvcmRfc2VjcmV0";
const TARGETS: [f64; 8] = [0.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0, 100.0];

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn md5h(s: &str) -> String {
    hex(&md5::Md5::digest(s.as_bytes()))
}

fn sha1h(s: &str) -> String {
    hex(&sha1::Sha1::digest(s.as_bytes()))
}

pub fn sha256h(s: &str) -> String {
    hex(&sha2::Sha256::digest(s.as_bytes()))
}

pub fn encrypt(plain: &str, key_hex: &str, iv_hex: &str) -> String {
    let (Some(k), Some(iv)) = (unhex(key_hex), unhex(iv_hex)) else {
        return String::new();
    };
    let Ok(c) = cbc::Encryptor::<aes::Aes128>::new_from_slices(&k, &iv) else {
        return String::new();
    };
    hex(&c.encrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(plain.as_bytes()))
}

pub fn decrypt(cipher_hex: &str, key_hex: &str, iv_hex: &str) -> Option<String> {
    let (k, iv, data) = (unhex(key_hex)?, unhex(iv_hex)?, unhex(cipher_hex.trim())?);
    let c = cbc::Decryptor::<aes::Aes128>::new_from_slices(&k, &iv).ok()?;
    let out = c
        .decrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(&data)
        .ok()?;
    String::from_utf8(out).ok()
}

/// The verification header over path, token, time, content type and encrypted body.
pub fn verification(path: &str, date: &str, content_type: &str, body: &str, token: &str) -> String {
    let a2 = md5h(&format!("{path}{TENANT}{token}{USER_TYPE}"));
    let a3 = md5h(&format!("{a2}{date}1{content_type}"));
    let a5 = md5h(&format!("{a3}{date}"));
    let msg = format!("{path}{TENANT}{token}{USER_TYPE}{date}1{content_type}{body}");
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(a5.as_bytes()).expect("hmac");
    mac.update(msg.as_bytes());
    hex(&mac.finalize().into_bytes())
}

fn login_form(refresh: Option<&str>, user: &str, password: &str, device: &str) -> String {
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    match refresh {
        Some(r) => form
            .append_pair("refresh_token", r)
            .append_pair("grant_type", "refresh_token"),
        None => form
            .append_pair("username", user)
            .append_pair("password", &sha1h(password))
            .append_pair("grant_type", "password"),
    };
    form.append_pair("deviceId", device)
        .append_pair("response_type", "code")
        .append_pair("scope", "all")
        .append_pair("deviceType", "0")
        .append_pair("loginType", "2")
        .append_pair("language", "en")
        .finish()
}

pub struct Saic {
    base: &'static str,
    device: String,
}

impl Saic {
    pub fn new(australia: bool) -> Self {
        Self {
            base: if australia { AU } else { EU },
            device: format!("{}###com.saicmotor.europecar", super::web::random_string(64)),
        }
    }

    fn request(
        &self,
        now_ms: i64,
        method: Method,
        path: &str,
        body: &str,
        content_type: &str,
        token: &str,
        event: &str,
    ) -> Request {
        let date = now_ms.to_string();
        let resource = format!("/{path}");
        let enc = if body.is_empty() {
            String::new()
        } else {
            let key = md5h(&format!(
                "{}{date}1{content_type}",
                md5h(&format!("{resource}{TENANT}{token}{USER_TYPE}"))
            ));
            encrypt(body, &key, &md5h(&date))
        };
        let mut r = Request {
            method,
            ..Request::get(format!("{}{path}", self.base))
        };
        if !enc.is_empty() {
            r.body = Some(enc.clone().into_bytes());
        }
        r = r
            .header("tenant-id", TENANT)
            .header("user-type", USER_TYPE)
            .header("app-content-encrypted", "1")
            .header("Authorization", BASIC)
            .header("app-send-date", date.clone())
            .header("original-content-type", content_type)
            .header("Content-Type", content_type)
            .header(
                "app-verification-string",
                verification(&resource, &date, content_type, &enc, token),
            );
        if !token.is_empty() {
            r = r.header("blade-auth", token.to_owned());
        }
        if !event.is_empty() {
            r = r.header("event-id", event.to_owned());
        }
        r
    }

    fn decode(resp: &Response) -> Result<serde_json::Value> {
        let text = resp.text();
        let plain = if resp.header("app-content-encrypted") == Some("1") {
            let ts = resp.header("app-send-date").unwrap_or("");
            let ct = resp.header("original-content-type").unwrap_or("");
            decrypt(&text, &md5h(&format!("{ts}1{ct}")), &md5h(ts))
                .ok_or_else(|| Error::Protocol("answer could not be decrypted".into()))?
        } else {
            text
        };
        serde_json::from_str(&plain).map_err(|e| Error::Protocol(e.to_string()))
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let body = login_form(
            cx.state.str("refresh_token"),
            &cx.cfg.user,
            &cx.cfg.password,
            &self.device,
        );
        let req = self.request(
            cx.now * 1000,
            Method::Post,
            "oauth/token",
            &body,
            "application/x-www-form-urlencoded",
            "",
            "",
        );
        let v = Self::decode(&cx.session.send(req).await?)?;
        if num(&v["code"]).unwrap_or(0.0) != 0.0 {
            if cx.state.str("refresh_token").is_some() {
                cx.state.remove("refresh_token");
                return Box::pin(self.token(cx)).await;
            }
            return Err(Error::Device(format!(
                "sign-in refused: {}",
                v["message"].as_str().unwrap_or("")
            )));
        }
        cx.state.store_tokens(&v["data"], cx.now)
    }
}

pub fn parse(d: &serde_json::Value) -> VehicleStatus {
    let rvs = at(d, "rvsChargeStatus");
    let mgmt = at(d, "chrgMgmtData");
    let gun = num(at(rvs, "chargingGunState")).map(|g| g != 0.0);
    let sts = num(at(mgmt, "bmsChrgSts")).map(|s| (s as i64) & 1 == 1);
    VehicleStatus {
        soc: num(at(mgmt, "bmsPackSOCDsp"))
            .filter(|s| *s <= 1000.0)
            .map(|s| s / 10.0),
        range_km: num(at(rvs, "fuelRangeElec")).map(|r| r / 10.0),
        plugged: gun,
        charging: gun.map(|g| g && sts == Some(true)),
        limit_soc: num(at(mgmt, "bmsOnBdChrgTrgtSOCDspCmd"))
            .and_then(|i| TARGETS.get(i as usize).copied())
            .filter(|t| *t > 0.0),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Saic {
    fn vendor(&self) -> String {
        "MG".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if cx.cfg.vin.is_empty() {
            return Err(Error::Config("VIN missing".into()));
        }
        let path = format!("vehicle/charging/mgmtData?vin={}", sha256h(&cx.cfg.vin));
        let mut event = String::new();
        for _ in 0..12 {
            let t = self.token(cx).await?;
            let req = self.request(
                cx.now * 1000,
                Method::Get,
                &path,
                "",
                "application/json",
                &t,
                &event,
            );
            let resp = cx.session.send(req).await?;
            if resp.status == 401 || resp.status == 403 {
                cx.state.remove("access_token");
                continue;
            }
            if let Some(e) = resp.header("event-id").filter(|e| !e.is_empty()) {
                event = e.to_owned();
            }
            let v = Self::decode(&resp)?;
            match num(&v["code"]).unwrap_or(0.0) as i64 {
                0 if !v["data"].is_null() => return Ok(parse(&v["data"])),
                0 | 4 => tokio::time::sleep(std::time::Duration::from_secs(2)).await,
                401 | 403 => cx.state.remove("access_token"),
                c => {
                    return Err(Error::Device(format!(
                        "{c}: {}",
                        v["message"].as_str().unwrap_or("")
                    )));
                }
            }
        }
        Err(Error::Device("the car did not answer in time".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cipher_round_trip_and_status() {
        let k = md5h("k");
        let iv = md5h("1700000000000");
        let c = encrypt("{\"a\":1}", &k, &iv);
        assert_eq!(decrypt(&c, &k, &iv).as_deref(), Some("{\"a\":1}"));
        let d = serde_json::json!({"rvsChargeStatus": {"chargingGunState": 1, "fuelRangeElec": 2805},
            "chrgMgmtData": {"bmsPackSOCDsp": 655, "bmsChrgSts": 1, "bmsOnBdChrgTrgtSOCDspCmd": 5}});
        let s = parse(&d);
        assert_eq!(
            (s.soc, s.range_km, s.plugged, s.charging, s.limit_soc),
            (Some(65.5), Some(280.5), Some(true), Some(true), Some(80.0))
        );
    }
}
