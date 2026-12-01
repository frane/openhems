//! Mazda 6e and CX-6e through the backend of the Mazda app in Europe.
//!
//! The app encrypts e-mail and password with the server's RSA key and registers a key of
//! its own. A device the account does not know yet has to be confirmed with a code that
//! Mazda sends by e-mail: the first sign-in asks for it, and the household enters it in
//! the vehicle's settings. The access token has no expiry; when the service rejects it,
//! the refresh token renews it.

use async_trait::async_trait;
use base64::Engine;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use rsa::pkcs8::{DecodePublicKey, EncodePublicKey};
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey};

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const API: &str = "https://cma-m.iov.changanauto.com.de/cma-app-gw";
const SERVER_KEY: &str = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAkyhr43cBPTJ3jLiYsmbUwUp74cMJIOju5vqVzgtuK63Q99qV6iVT8wN5cXlyMtWI2mfOmhIao/fUN821im69MfOHsWXdqQEo5e9v654GPw+bju0pCphEPtD1I0VcyS34QkAu04urSun2U1q3Dr2OICLVWSnLa+01ioKxkaB0D209zXcls2eFQpvRAWm7xxVsoqzSwqp+neu5quOpn+eO/bW0TxcSQ8VZcDEUvadRTLSR0eOWgRuHIBiD2RGqPIPzKCm5A14q1qhxUZ8U0pmYe0Sx7eMy4RVe2iW7fnjc6pxTUMBkercSL26mevYouuCKqyie+LVQAtGa29RMl/lyiwIDAQAB";
const DEVICE_NAME: &str = "openHEMS";
/// The service's answer to an expired access token.
const TOKEN_EXPIRED: &str = "APP_1_1_02_004";
/// Signed in elsewhere: the tokens are gone.
const SIGNED_OUT: &str = "APP_1_1_02_005";
/// How long a code sent by e-mail is waited for before signing in anew.
const CODE_VALID_S: i64 = 10 * 60;

const CODE_HINT: &str =
    "Mazda sent a verification code by e-mail: enter it as the verification code when editing this device";

/// Base64 in lines of 76 characters with a final line break, as the app sends keys.
fn wrapped(b: &[u8]) -> String {
    let enc = base64::engine::general_purpose::STANDARD.encode(b);
    let mut out = String::with_capacity(enc.len() + enc.len() / 76 + 1);
    for (i, c) in enc.chars().enumerate() {
        if i > 0 && i % 76 == 0 {
            out.push('\n');
        }
        out.push(c);
    }
    out.push('\n');
    out
}

fn server_key() -> Result<RsaPublicKey> {
    let der = base64::engine::general_purpose::STANDARD
        .decode(SERVER_KEY)
        .map_err(|e| Error::Protocol(e.to_string()))?;
    RsaPublicKey::from_public_key_der(&der).map_err(|e| Error::Protocol(e.to_string()))
}

/// E-mail or password encrypted for the service (PKCS#1 v1.5 in blocks).
pub fn encrypt(value: &str) -> Result<String> {
    let key = server_key()?;
    let mut rng = rand::thread_rng();
    let mut out = Vec::new();
    for chunk in value.as_bytes().chunks(245) {
        let c = key
            .encrypt(&mut rng, Pkcs1v15Encrypt, chunk)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        out.extend_from_slice(&c);
    }
    Ok(wrapped(&out))
}

/// The public half of a fresh key pair the app registers at sign-in.
fn control_key() -> Result<String> {
    let mut rng = rand::thread_rng();
    let k = RsaPrivateKey::new(&mut rng, 2048).map_err(|e| Error::Protocol(e.to_string()))?;
    let der = k
        .to_public_key()
        .to_public_key_der()
        .map_err(|e| Error::Protocol(e.to_string()))?;
    Ok(wrapped(der.as_bytes()))
}

fn device_id() -> String {
    let h = super::web::random_string(32).to_ascii_lowercase();
    let h: String = h
        .chars()
        .map(|c| if c.is_ascii_hexdigit() { c } else { 'a' })
        .collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
    .to_ascii_uppercase()
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let con = num(at(v, "charge/chargeConStatus"));
    VehicleStatus {
        soc: num(at(v, "vehicleStatus/soc")),
        range_km: num(at(v, "vehicleStatus/drvMileage")),
        plugged: con.map(|c| c != 0.0),
        charging: num(at(v, "charge/chargeStatus")).map(|s| s == 6.0),
        climate: num(at(v, "hvac/acStatus")).map(|a| a != 0.0),
        ..Default::default()
    }
}

/// An answer of the service: its own success flag, a code and the data.
enum Answer {
    Data(serde_json::Value),
    Refused { code: String, msg: String },
}

#[derive(Default)]
pub struct Mazda {
    vehicle: Option<String>,
}

impl Mazda {
    async fn post(
        &mut self,
        cx: &mut Cx<'_>,
        path: &str,
        body: serde_json::Value,
        token: Option<&str>,
    ) -> Result<Answer> {
        let dev = match cx.state.str("device_id") {
            Some(d) => d.to_owned(),
            None => {
                let d = device_id();
                cx.state.set("device_id", d.clone());
                cx.state.save();
                d
            }
        };
        let mut r = Request::post(format!("{API}{path}"))
            .json(&body)
            .header("Accept", "*/*")
            .header("devicetype", "iPhone")
            .header("apptype", "IOS")
            .header("appid", "cma")
            .header("appversion", "V1.2.3")
            .header("accept-language", "en-US;q=1.0")
            .header("language", "en_US")
            .header(
                "user-agent",
                "overseas/1.2.3 (com.mazda.mazda6e; build:1; iOS 27.0.0) Alamofire/5.5.0",
            )
            .header("deviceid", dev);
        if let Some(t) = token.filter(|t| !t.is_empty()) {
            r = r.header("authorization", t.to_owned());
        }
        let v = cx.json(r).await?;
        if at(&v, "success").as_bool() == Some(true) {
            return Ok(Answer::Data(at(&v, "data").clone()));
        }
        Ok(Answer::Refused {
            code: at(&v, "code").as_str().unwrap_or("").to_owned(),
            msg: at(&v, "msg").as_str().unwrap_or("").to_owned(),
        })
    }

    fn data(a: Answer, what: &str) -> Result<serde_json::Value> {
        match a {
            Answer::Data(d) => Ok(d),
            Answer::Refused { code, msg } => Err(Error::Device(format!("{what}: {code} {msg}"))),
        }
    }

    fn store(cx: &mut Cx<'_>, d: &serde_json::Value) -> Result<String> {
        let (Some(t), Some(r)) = (at(d, "token").as_str(), at(d, "refreshToken").as_str()) else {
            return Err(Error::Protocol("sign-in answer without tokens".into()));
        };
        cx.state.set("mz_token", t.to_owned());
        cx.state.set("mz_refresh", r.to_owned());
        cx.state.save();
        Ok(t.to_owned())
    }

    fn forget(cx: &mut Cx<'_>) {
        for k in ["mz_token", "mz_refresh"] {
            cx.state.remove(k);
        }
        cx.state.save();
    }

    /// A usable access token, signing in or confirming the device as far as possible.
    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.str("mz_token") {
            return Ok(t.to_owned());
        }
        let now = cx.now;
        let pending = cx.state.i64("code_since").is_some_and(|s| now - s < CODE_VALID_S);
        let code = cx.cfg.code.trim().to_owned();
        if pending {
            if code.is_empty() || cx.state.str("code_used") == Some(code.as_str()) {
                return Err(Error::Config(CODE_HINT.into()));
            }
            cx.state.set("code_used", code.clone());
            let token = cx.state.str("code_token").unwrap_or("").to_owned();
            let email = cx.state.str("code_email").unwrap_or("").to_owned();
            let body = serde_json::json!({
                "authCode": code,
                "email": email,
                "deviceName": DEVICE_NAME,
                "lastLoginTime": now.to_string(),
                "type": "3",
                "deviceModel": DEVICE_NAME,
            });
            let a = self
                .post(
                    cx,
                    "/cma-app-user/api/login-device/email-verify",
                    body,
                    Some(&token),
                )
                .await?;
            let ok = Self::data(a, "verification code")?;
            if ok.as_bool() != Some(true) {
                return Err(Error::Config("Mazda did not accept the verification code".into()));
            }
            let refresh = cx.state.str("code_refresh").unwrap_or("").to_owned();
            for k in ["code_since", "code_token", "code_refresh", "code_email"] {
                cx.state.remove(k);
            }
            tracing::info!("mazda: device confirmed");
            return Self::store(cx, &serde_json::json!({"token": token, "refreshToken": refresh}));
        }
        let email = encrypt(&cx.cfg.user)?;
        let password = encrypt(&cx.cfg.password)?;
        let key = control_key()?;
        let body = serde_json::json!({
            "loginTime": now.to_string(),
            "email": email,
            "password": password,
            "pubKey": key,
        });
        let a = self
            .post(cx, "/cma-app-auth/api/login/email-pass-in/v2", body, None)
            .await?;
        let d = Self::data(a, "sign-in")?;
        if at(&d, "emailVerify").as_bool() != Some(true) {
            return Self::store(cx, &d);
        }
        let (Some(t), Some(r)) = (at(&d, "token").as_str(), at(&d, "refreshToken").as_str()) else {
            return Err(Error::Protocol("sign-in answer without tokens".into()));
        };
        let (t, r) = (t.to_owned(), r.to_owned());
        let body = serde_json::json!({
            "email": email,
            "deviceName": DEVICE_NAME,
            "loginTime": now.to_string(),
            "type": "1",
        });
        let a = self
            .post(
                cx,
                "/cma-app-user/api/send-email/device-login/send",
                body,
                Some(&t),
            )
            .await?;
        Self::data(a, "verification e-mail")?;
        cx.state.set("code_since", now);
        cx.state.set("code_token", t);
        cx.state.set("code_refresh", r);
        cx.state.set("code_email", email);
        cx.state.save();
        tracing::info!("mazda: verification code sent by e-mail");
        Err(Error::Config(CODE_HINT.into()))
    }

    async fn refresh(&mut self, cx: &mut Cx<'_>, old: &str) -> Result<String> {
        let refresh = cx.state.str("mz_refresh").unwrap_or("").to_owned();
        let a = self
            .post(
                cx,
                "/cma-app-auth/api/auth/refresh-token",
                serde_json::json!({ "refreshToken": refresh }),
                Some(old),
            )
            .await?;
        match a {
            Answer::Data(d) => Self::store(cx, &d),
            Answer::Refused { code, msg } => {
                Self::forget(cx);
                Err(Error::Device(format!("token renewal refused: {code} {msg}")))
            }
        }
    }

    /// A data request, renewing the token once when it expired.
    async fn call(
        &mut self,
        cx: &mut Cx<'_>,
        path: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let mut t = self.token(cx).await?;
        for attempt in 0..2 {
            match self.post(cx, path, body.clone(), Some(&t)).await? {
                Answer::Data(d) => return Ok(d),
                Answer::Refused { code, .. } if code == TOKEN_EXPIRED && attempt == 0 => {
                    t = self.refresh(cx, &t).await?;
                }
                Answer::Refused { code, msg } => {
                    if code == SIGNED_OUT {
                        Self::forget(cx);
                    }
                    return Err(Error::Device(format!("{code} {msg}")));
                }
            }
        }
        Err(Error::Device("token renewal did not help".into()))
    }

    async fn vehicle(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(v) = &self.vehicle {
            return Ok(v.clone());
        }
        let want = cx.cfg.vin.trim().to_ascii_uppercase();
        for path in [
            "/cma-app-user/api/vehicle/vehicles",
            "/cma-app-user/api/car/vehicles",
        ] {
            let Ok(list) = self.call(cx, path, serde_json::json!({})).await else {
                continue;
            };
            let car = list.as_array().into_iter().flatten().find(|c| {
                want.is_empty()
                    || at(c, "vin")
                        .as_str()
                        .is_some_and(|v| v.eq_ignore_ascii_case(&want))
            });
            let id = car.and_then(|c| {
                [at(c, "carId"), at(c, "vehicleId")]
                    .into_iter()
                    .find_map(|x| match x {
                        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
                        serde_json::Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
            });
            if let Some(id) = id {
                self.vehicle = Some(id.clone());
                return Ok(id);
            }
        }
        Err(Error::Config("vehicle not found in the account".into()))
    }
}

#[async_trait]
impl CloudVehicle for Mazda {
    fn vendor(&self) -> String {
        "Mazda".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let id = self.vehicle(cx).await?;
        let body = serde_json::json!({
            "vechileCriteria": {"charge": "1", "vehicleStatus": "1", "hvac": "1"},
            "vehicleId": id,
        });
        let v = self
            .call(cx, "/cma-app-car-condition/api/vehicle/condition/v2", body)
            .await?;
        Ok(parse(&v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn condition_and_credentials() {
        let v = serde_json::json!({
            "vehicleStatus": {"soc": 64.0, "drvMileage": 301, "totalMileage": 12000},
            "charge": {"chargeConStatus": 1, "chargeStatus": 6},
            "hvac": {"acStatus": 0}});
        let s = parse(&v);
        assert_eq!(
            (s.soc, s.range_km, s.plugged, s.charging, s.climate),
            (Some(64.0), Some(301.0), Some(true), Some(true), Some(false))
        );
        let e = encrypt("someone@example.com").unwrap();
        let raw = base64::engine::general_purpose::STANDARD
            .decode(e.replace('\n', ""))
            .unwrap();
        assert_eq!(raw.len(), 256);
        assert!(e.ends_with('\n'));
        assert!(e.lines().all(|l| l.len() <= 76));
        let d = device_id();
        assert_eq!(d.len(), 36);
        assert_eq!(d.matches('-').count(), 4);
    }
}
