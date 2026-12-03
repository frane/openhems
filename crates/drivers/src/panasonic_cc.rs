//! Panasonic air conditioners on Comfort Cloud (`https://accsmart.panasonic.com`).
//!
//! Sign-in in the browser at Panasonic's Auth0 tenant (`authglb.digital.panasonic.com`,
//! authorization code with PKCE, the app's client and redirect
//! `panasonic-iot-cfc://…/callback`); the address the browser ends at (or its `code`) is
//! pasted back, which also covers two-factor sign-in. `POST /oauth/token` exchanges the code
//! and renews the rotating refresh token, kept in a 0600 state file.
//!
//! API requests carry `x-app-name: Comfort Cloud`, `x-app-type: 1`, `x-app-version`,
//! `x-app-timestamp` (local "%Y-%m-%d %H:%M:%S"), `x-user-authorization-v2: Bearer <token>`,
//! `x-client-id` (from `POST /auth/v2/login`) and `x-cfc-api-key`: SHA-256 hex of
//! "Comfort Cloud" + salt + the timestamp in ms (read as UTC) + "Bearer " + token, with the
//! insert string placed after the 9th character. Salt and insert come from
//! `/resources/Initialize/V_5_0_0/initialize_android.json` (`appNameHash`,
//! `keyInsertString`; RSA-OAEP-SHA256 blobs opened with the app's public key; the salt is
//! the hash with its 0-10, 10-20 and 20- parts each reversed); built-in values otherwise.
//! A 401 with 4106 asks for a newer app version.
//!
//! `GET /device/group` lists `groupList[].deviceList[].deviceGuid`; `GET /deviceStatus/<guid>`
//! answers `parameters` (`operate` 1 on, `temperatureSet`, `insideTemperature`,
//! `outTemperature`; 126 = no value); `POST /deviceStatus/control` with `{deviceGuid,
//! parameters}` changes them.

use std::path::PathBuf;

use async_trait::async_trait;
use base64::Engine;
use num_bigint::BigUint;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};

const AUTH: &str = "https://authglb.digital.panasonic.com";
const ACC: &str = "https://accsmart.panasonic.com";
const CLIENT_ID: &str = "Xmy6xIYIitMxngjB2rHvlm6HSDNnaMJx";
const AUTH0_CLIENT: &str =
    "eyJuYW1lIjoiQXV0aDAuQW5kcm9pZCIsImVudiI6eyJhbmRyb2lkIjoiMzAifSwidmVyc2lvbiI6IjIuOS4zIn0=";
const REDIRECT: &str =
    "panasonic-iot-cfc://authglb.digital.panasonic.com/android/com.panasonic.ACCsmart/callback";
const PUBLIC_KEY: &str = "MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDaZEmYUsl3PON0oD+3O5rlL1RBVtKXyVxDv2eN1JP+A0jWmuWmrgtaws/7OQokkcYIX4G9BRz8s6T2UMjaGrAk+5ImUxaS9q9IEVhdhVAckHrBAR980j/IubC+y3Xa0Rd0EwN79MommayrXg9SrmJGHIEqkku7UAz5k2Nu5V/OuQIDAQAB";
const APP_NAME_HASH: &str = "d2bf5231251384fb684dacf71344674b";
const INSERT: &str = "cfc";
const NO_VALUE: f64 = 126.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PanasonicCcConfig {
    /// Refresh token from the browser sign-in.
    #[serde(default)]
    pub credentials: String,
    /// Version of the Comfort Cloud app the API expects.
    #[serde(default = "version")]
    pub app_version: String,
    /// Device GUID; the first air conditioner of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

fn version() -> String {
    "1.21.0".into()
}

fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// The address to sign in at and the PKCE verifier.
pub fn sign_in_start() -> (String, String) {
    let verifier: String = (0..43)
        .map(|_| {
            let c = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
            c[rand::random::<usize>() % c.len()] as char
        })
        .collect();
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    let state = format!("{:020x}", rand::random::<u128>());
    let mut u = url::Url::parse(&format!("{AUTH}/authorize")).expect("url");
    u.query_pairs_mut()
        .append_pair("scope", "openid offline_access comfortcloud.control a2w.control")
        .append_pair(
            "audience",
            &format!("https://digital.panasonic.com/{CLIENT_ID}/api/v1/"),
        )
        .append_pair("protocol", "oauth2")
        .append_pair("response_type", "code")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("auth0Client", AUTH0_CLIENT)
        .append_pair("client_id", CLIENT_ID)
        .append_pair("redirect_uri", REDIRECT)
        .append_pair("state", &state);
    (u.to_string(), verifier)
}

async fn token_request(http: &dyn Http, body: Json) -> Result<Json> {
    let r = http
        .send(
            Request::post(format!("{AUTH}/oauth/token"))
                .header("Auth0-Client", AUTH0_CLIENT)
                .header("user-agent", "okhttp/4.10.0")
                .json(&body),
        )
        .await?;
    if r.status != 200 {
        return Err(Error::Config("Panasonic refused the sign-in".into()));
    }
    Ok(r.json()?)
}

/// Exchanges the pasted address or code; answers the refresh token to keep.
pub async fn sign_in_finish(http: &dyn Http, returned: &str, verifier: &str) -> Result<String> {
    let code = url::Url::parse(returned.trim())
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "code")
                .map(|(_, v)| v.into_owned())
        })
        .unwrap_or_else(|| returned.trim().to_owned());
    let v = token_request(
        http,
        json!({"scope": "openid", "client_id": CLIENT_ID, "grant_type": "authorization_code", "code": code,
            "redirect_uri": REDIRECT, "code_verifier": verifier}),
    )
    .await?;
    v.get("refresh_token")
        .and_then(Json::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Error::Protocol("Panasonic: no refresh token".into()))
}

fn der_len(d: &[u8], pos: &mut usize) -> Option<usize> {
    let l = *d.get(*pos)?;
    *pos += 1;
    if l & 0x80 == 0 {
        return Some(usize::from(l));
    }
    let n = usize::from(l & 0x7F);
    let v = d
        .get(*pos..*pos + n)?
        .iter()
        .fold(0usize, |a, b| (a << 8) | usize::from(*b));
    *pos += n;
    Some(v)
}

fn der_expect(d: &[u8], pos: &mut usize, tag: u8) -> Option<usize> {
    if *d.get(*pos)? != tag {
        return None;
    }
    *pos += 1;
    der_len(d, pos)
}

/// Modulus and exponent of a DER SubjectPublicKeyInfo.
fn public_key(b64: &str) -> Option<(BigUint, BigUint)> {
    let d = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let mut p = 0;
    der_expect(&d, &mut p, 0x30)?;
    let alg = der_expect(&d, &mut p, 0x30)?;
    p += alg;
    der_expect(&d, &mut p, 0x03)?;
    p += 1;
    der_expect(&d, &mut p, 0x30)?;
    let ml = der_expect(&d, &mut p, 0x02)?;
    let m = BigUint::from_bytes_be(d.get(p..p + ml)?);
    p += ml;
    let el = der_expect(&d, &mut p, 0x02)?;
    let e = BigUint::from_bytes_be(d.get(p..p + el)?);
    Some((m, e))
}

fn mgf1(seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut c: u32 = 0;
    while out.len() < len {
        let mut h = Sha256::new();
        h.update(seed);
        h.update(c.to_be_bytes());
        out.extend(h.finalize());
        c += 1;
    }
    out.truncate(len);
    out
}

/// Opens an `initialize_android.json` value (RSA public operation and OAEP-SHA256 unpad).
pub fn open_value(b64: &str) -> Option<String> {
    let (m, e) = public_key(PUBLIC_KEY)?;
    let k = m.bits().div_ceil(8) as usize;
    let c = BigUint::from_bytes_be(
        &base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .ok()?,
    );
    let mut em = c.modpow(&e, &m).to_bytes_be();
    while em.len() < k {
        em.insert(0, 0);
    }
    if em[0] != 0 {
        return None;
    }
    let (ms, mdb) = em[1..].split_at(32);
    let seed: Vec<u8> = ms.iter().zip(mgf1(mdb, 32)).map(|(a, b)| a ^ b).collect();
    let db: Vec<u8> = mdb
        .iter()
        .zip(mgf1(&seed, mdb.len()))
        .map(|(a, b)| a ^ b)
        .collect();
    if db[..32] != Sha256::digest(b"")[..] {
        return None;
    }
    let rest = &db[32..];
    let i = rest.iter().position(|b| *b != 0)?;
    if rest[i] != 1 {
        return None;
    }
    String::from_utf8(rest[i + 1..].to_vec()).ok()
}

pub fn salt(hash: &str) -> String {
    let rev = |s: &str| s.chars().rev().collect::<String>();
    let (a, rest) = hash.split_at(10.min(hash.len()));
    let (b, c) = rest.split_at(10.min(rest.len()));
    rev(a) + &rev(b) + &rev(c)
}

/// The `x-cfc-api-key` of a request.
pub fn api_key(timestamp_ms: i64, token: &str, salt: &str, insert: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"Comfort Cloud");
    h.update(salt.as_bytes());
    h.update(timestamp_ms.to_string().as_bytes());
    h.update(b"Bearer ");
    h.update(token.as_bytes());
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("{}{insert}{}", &hex[..9], &hex[9..])
}

pub struct PanasonicCc {
    cfg: PanasonicCcConfig,
    state_file: PathBuf,
    access: String,
    refresh: String,
    until: i64,
    client_id: Option<String>,
    keys: Option<(String, String)>,
    guid: Option<String>,
}

impl PanasonicCc {
    pub fn new(cfg: PanasonicCcConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = Sha256::digest(cfg.credentials.as_bytes())[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Self {
            state_file: state_dir
                .unwrap_or_else(|| PathBuf::from("."))
                .join(format!("panasonic-cc-{tag}.json")),
            cfg,
            access: String::new(),
            refresh: String::new(),
            until: 0,
            client_id: None,
            keys: None,
            guid: None,
        }
    }

    fn keep(&self) {
        if let Some(d) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if std::fs::write(
            &self.state_file,
            json!({"refresh_token": self.refresh}).to_string(),
        )
        .is_ok()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.state_file, std::fs::Permissions::from_mode(0o600));
            }
        }
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        let now = cx.now().as_second();
        if !self.access.is_empty() && now < self.until - 120 {
            return Ok(self.access.clone());
        }
        if self.refresh.is_empty() {
            self.refresh = std::fs::read(&self.state_file)
                .ok()
                .and_then(|b| serde_json::from_slice::<Json>(&b).ok())
                .and_then(|v| v.get("refresh_token")?.as_str().map(str::to_owned))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| self.cfg.credentials.trim().to_owned());
        }
        if self.refresh.is_empty() {
            return Err(Error::Config("sign in to Panasonic in the app first".into()));
        }
        let v = token_request(
            cx.http.as_ref(),
            json!({"scope": "openid offline_access comfortcloud.control a2w.control", "client_id": CLIENT_ID,
                "refresh_token": self.refresh, "grant_type": "refresh_token"}),
        )
        .await
        .map_err(|_| Error::Config("Panasonic sign-in expired: sign in again".into()))?;
        self.access = v
            .get("access_token")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned();
        if let Some(rt) = v.get("refresh_token").and_then(Json::as_str) {
            self.refresh = rt.to_owned();
            self.keep();
        }
        self.until = now + v.get("expires_in").and_then(Json::as_i64).unwrap_or(3600);
        self.client_id = None;
        Ok(self.access.clone())
    }

    async fn keys(&mut self, cx: &DriverCx) -> (String, String) {
        if let Some(k) = &self.keys {
            return k.clone();
        }
        let fetched = async {
            let r = cx
                .http
                .send(Request::get(format!(
                    "{ACC}/resources/Initialize/V_5_0_0/initialize_android.json"
                )))
                .await
                .ok()?;
            let v: Json = r.json().ok()?;
            Some((
                salt(&open_value(v.get("appNameHash")?.as_str()?)?),
                open_value(v.get("keyInsertString")?.as_str()?)?,
            ))
        }
        .await;
        let k = fetched.unwrap_or_else(|| (salt(APP_NAME_HASH), INSERT.to_owned()));
        self.keys = Some(k.clone());
        k
    }

    async fn headers(&mut self, cx: &DriverCx, r: Request, with_client: bool) -> Result<Request> {
        let token = self.token(cx).await?;
        let (salt, insert) = self.keys(cx).await;
        // The local wall-clock time, also read as UTC for the key (as the app does).
        let now = jiff::Timestamp::now();
        let local = now.as_second() + i64::from(jiff::tz::TimeZone::system().to_offset(now).seconds());
        let wall = jiff::Timestamp::from_second(local).unwrap_or(now);
        let ts = wall.strftime("%Y-%m-%d %H:%M:%S").to_string();
        let ms = local * 1000;
        let mut r = r
            .header("accept", "application/json; charset=utf-8")
            .header("user-agent", "G-RAC")
            .header("x-app-name", "Comfort Cloud")
            .header("x-app-timestamp", ts)
            .header("x-app-type", "1")
            .header("x-app-version", self.cfg.app_version.trim().to_owned())
            .header("x-cfc-api-key", api_key(ms, &token, &salt, &insert))
            .header("x-user-authorization-v2", format!("Bearer {token}"));
        if with_client && let Some(c) = &self.client_id {
            r = r.header("x-client-id", c.clone());
        }
        Ok(r)
    }

    async fn call(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<Json> {
        for attempt in 0..2 {
            if self.client_id.is_none() {
                let req = self
                    .headers(
                        cx,
                        Request::post(format!("{ACC}/auth/v2/login")).json(&json!({"language": 0})),
                        false,
                    )
                    .await?;
                let r = cx.http.send(req).await?;
                if r.status == 401 && r.text().contains("4106") {
                    return Err(Error::Config("Panasonic expects a newer app version".into()));
                }
                r.check()?;
                let v: Json = r.json()?;
                self.client_id = v.get("clientId").and_then(Json::as_str).map(str::to_owned);
            }
            let req = self.headers(cx, make(), true).await?;
            let r = cx.http.send(req).await?;
            if r.status == 401 && attempt == 0 {
                self.until = 0;
                continue;
            }
            r.check()?;
            return Ok(r.json().unwrap_or(Json::Null));
        }
        Err(Error::Config("Panasonic refused the session".into()))
    }

    async fn guid(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(g) = &self.guid {
            return Ok(g.clone());
        }
        let v = self
            .call(cx, || Request::get(format!("{ACC}/device/group")))
            .await?;
        let want = self.cfg.device_id.clone().unwrap_or_default();
        let g = v
            .get("groupList")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .flat_map(|g| {
                g.get("deviceList")
                    .and_then(Json::as_array)
                    .cloned()
                    .unwrap_or_default()
            })
            .filter_map(|d| d.get("deviceGuid").and_then(Json::as_str).map(str::to_owned))
            .find(|g| want.trim().is_empty() || g == want.trim())
            .ok_or_else(|| Error::Config("no air conditioner in the Comfort Cloud account".into()))?;
        self.guid = Some(g.clone());
        Ok(g)
    }
}

fn path_guid(g: &str) -> String {
    url::form_urlencoded::byte_serialize(g.replace('/', "f").as_bytes()).collect()
}

#[async_trait]
impl Driver for PanasonicCc {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Panasonic".into(),
            model: "Air conditioner (Comfort Cloud)".into(),
            serial: self.guid.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "aircon".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.guid(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let g = path_guid(&self.guid(cx).await?);
        let v = self
            .call(cx, || Request::get(format!("{ACC}/deviceStatus/{g}")))
            .await?;
        let p = v.get("parameters").cloned().unwrap_or(Json::Null);
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(o) = p.get("operate").and_then(Json::as_i64) {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::SwitchState,
                Value::Bool(o == 1),
                now,
            ));
        }
        for (k, role) in [
            ("insideTemperature", TempRole::Room),
            ("outTemperature", TempRole::Outdoor),
        ] {
            if let Some(t) = p.get(k).and_then(Json::as_f64).filter(|t| *t != NO_VALUE) {
                out.push(ChannelUpdate::new(
                    "aircon",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let params = match c {
            Control::Switch => json!({"operate": u8::from(v.as_bool().unwrap_or(false))}),
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                json!({"temperatureSet": (t * 2.0).round() / 2.0})
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        let g = self.guid(cx).await?;
        let body = json!({"deviceGuid": g, "parameters": params});
        self.call(cx, || {
            Request::post(format!("{ACC}/deviceStatus/control")).json(&body)
        })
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
    fn key_parts() {
        assert_eq!(salt("0123456789abcdefghijKLMN"), "9876543210jihgfedcbaNMLK");
        let k = api_key(1_700_000_000_000, "tok", "s", "cfc");
        assert_eq!(k.len(), 64 + 3);
        assert_eq!(&k[9..12], "cfc");
        assert!(public_key(PUBLIC_KEY).is_some_and(|(m, _)| m.bits() == 1024));
        assert_eq!(path_guid("CS-Z25/XKEW+123"), "CS-Z25fXKEW%2B123");
    }
}
