//! Anker SOLIX through the Anker cloud (`https://ankerpower-api-eu.anker.com`, or
//! `https://ankerpower-api.anker.com` for accounts outside Europe): Solarbank 1, 2 and 3,
//! Solarbank AC, Smart Meter, Smart Plug and the systems they form.
//!
//! Sign-in: `POST passport/login` with `{ab: <country>, client_secret_info: {public_key:
//! <own P-256 public key, uncompressed, hex>}, enc: 0, email, password, time_zone: <offset
//! ms>, transaction: <ms>}`; the password is AES-256-CBC (PKCS#7) under the ECDH secret of
//! the own key and Anker's public key, IV the first 16 bytes of the secret, Base64. The
//! answer holds `auth_token`, `token_expires_at` and `user_id`. Requests carry
//! `x-auth-token`, `gtoken` (MD5 hex of the user ID), `country`, `timezone`, `model-type:
//! DESKTOP`, `app-name: anker_power`, `os-type: android`. Answers are `{code, msg,
//! data}`; 401, 403 and 26084 mean the session has ended.
//!
//! `POST power_service/v1/site/get_site_list` lists `data.site_list[].site_id`; `POST
//! power_service/v1/site/get_scen_info` (`{site_id}`) answers the site: `solarbank_info`
//! (or `solarbank_pps_info`) with `total_charging_power` (into the batteries),
//! `battery_discharge_power` (out of them), `total_photovoltaic_power`,
//! `total_output_power`, `grid_to_battery_power`, `total_battery_power` (state of charge
//! as a fraction of 1); `grid_info` with `grid_to_home_power` and
//! `photovoltaic_to_grid_power`; `home_load_power`. Values are strings in W.

use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use async_trait::async_trait;
use md5::{Digest, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const SERVER_KEY: &str = "04c5c00c4f8d1197cc7c3167c52bf7acb054d722f0ef08dcd7e0883236e0d72a3868d9750cb47fa4619248f3d83f0f662671dadc6e2d31c2f41db0161651c7c076";

/// Countries served by `ankerpower-api.anker.com`; all others use the EU server.
const COM: &[&str] = &[
    "DZ", "LB", "SY", "EG", "LY", "TN", "MA", "JO", "PS", "AR", "AU", "BR", "HK", "IN", "MX", "NG", "NZ",
    "RU", "ZA", "KR", "TW", "US", "CA",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnkerSolixConfig {
    pub username: String,
    pub password: String,
    /// Country of the account (ISO code, e.g. DE).
    #[serde(default = "de")]
    pub country: String,
    #[serde(default)]
    pub site_id: Option<String>,
}

fn de() -> String {
    "DE".into()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// The own public key (hex) and the password encrypted for the login.
pub fn encrypt_password(password: &str) -> Result<(String, String)> {
    use p256::elliptic_curve::sec1::ToEncodedPoint;
    let secret = p256::ecdh::EphemeralSecret::random(&mut rand::thread_rng());
    let own = hex(secret.public_key().to_encoded_point(false).as_bytes());
    let server = p256::PublicKey::from_sec1_bytes(&unhex(SERVER_KEY))
        .map_err(|_| Error::Protocol("Anker: server key".into()))?;
    let shared = secret.diffie_hellman(&server);
    let key: [u8; 32] = (*shared.raw_secret_bytes()).into();
    let iv: [u8; 16] = key[..16].try_into().expect("16 bytes");
    let enc = cbc::Encryptor::<aes::Aes256>::new(&key.into(), &iv.into())
        .encrypt_padded_vec_mut::<Pkcs7>(password.as_bytes());
    use base64::Engine;
    Ok((own, base64::engine::general_purpose::STANDARD.encode(enc)))
}

fn num(v: Option<&Json>) -> Option<f64> {
    let v = v?;
    v.as_f64()
        .or_else(|| v.as_str()?.trim().trim_end_matches('W').parse().ok())
}

/// Values of a site: (battery W, state of charge %, PV W, grid W, home W).
#[derive(Debug, Default, PartialEq)]
pub struct Site {
    pub battery: Option<f64>,
    pub soc: Option<f64>,
    pub pv: Option<f64>,
    pub grid: Option<f64>,
    pub home: Option<f64>,
}

pub fn site(d: &Json) -> Site {
    let mut s = Site::default();
    let sb = ["solarbank_info", "solarbank_pps_info"]
        .iter()
        .filter_map(|k| d.get(*k))
        .find(|x| num(x.get("total_battery_power")).is_some());
    if let Some(sb) = sb {
        let g = |k: &str| num(sb.get(k));
        s.soc = g("total_battery_power").map(|f| f * 100.0);
        s.pv = g("total_photovoltaic_power").or_else(|| g("total_pv_input_power"));
        let charge = g("total_charging_power").unwrap_or(0.0);
        let discharge = g("battery_discharge_power").unwrap_or(0.0);
        s.battery = if charge > 0.0 || discharge > 0.0 {
            Some(charge - discharge)
        } else {
            match (s.pv, g("total_output_power")) {
                (Some(pv), Some(out)) => Some(pv + g("grid_to_battery_power").unwrap_or(0.0) - out),
                _ => sb.get("total_charging_power").is_some().then_some(0.0),
            }
        };
    }
    if let Some(g) = d.get("grid_info").filter(|g| !g.is_null())
        && let (Some(i), Some(e)) = (
            num(g.get("grid_to_home_power")),
            num(g.get("photovoltaic_to_grid_power")),
        )
    {
        s.grid = Some(i - e);
    }
    s.home = num(d.get("home_load_power"));
    s
}

pub struct AnkerSolix {
    cfg: AnkerSolixConfig,
    token: String,
    gtoken: String,
    until: i64,
    site: Option<String>,
}

impl AnkerSolix {
    pub fn new(cfg: AnkerSolixConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
            gtoken: String::new(),
            until: 0,
            site: None,
        }
    }

    fn base(&self) -> &'static str {
        if COM.contains(&self.cfg.country.trim().to_ascii_uppercase().as_str()) {
            "https://ankerpower-api.anker.com"
        } else {
            "https://ankerpower-api-eu.anker.com"
        }
    }

    fn request(&self, cx: &DriverCx, path: &str, body: &Json) -> Request {
        let off = jiff::tz::TimeZone::system().to_offset(cx.now()).seconds();
        let tz = format!(
            "GMT{}{:02}:{:02}",
            if off < 0 { '-' } else { '+' },
            off.abs() / 3600,
            off.abs() % 3600 / 60
        );
        let mut r = Request::post(format!("{}/{path}", self.base()))
            .header("model-type", "DESKTOP")
            .header("app-name", "anker_power")
            .header("os-type", "android")
            .header("country", self.cfg.country.trim().to_ascii_uppercase())
            .header("timezone", tz)
            .json(body);
        if !self.token.is_empty() {
            r = r
                .header("x-auth-token", &self.token)
                .header("gtoken", &self.gtoken);
        }
        r
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        let (public, password) = encrypt_password(&self.cfg.password)?;
        let now = cx.now();
        let off = jiff::tz::TimeZone::system().to_offset(now).seconds();
        self.token.clear();
        let body = json!({
            "ab": self.cfg.country.trim().to_ascii_uppercase(),
            "client_secret_info": {"public_key": public},
            "enc": 0,
            "email": self.cfg.username.trim(),
            "password": password,
            "time_zone": i64::from(off) * 1000,
            "transaction": now.as_millisecond().to_string(),
        });
        let v: Json = cx
            .http
            .send(self.request(cx, "passport/login", &body))
            .await?
            .json()?;
        if v.get("code").and_then(Json::as_i64) != Some(0) {
            return Err(Error::Config(format!(
                "Anker refused the sign-in: {}",
                v.get("msg").and_then(Json::as_str).unwrap_or("?")
            )));
        }
        let d = v.get("data").cloned().unwrap_or(Json::Null);
        self.token = d
            .get("auth_token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("Anker: no token".into()))?
            .to_owned();
        let user = d.get("user_id").and_then(Json::as_str).unwrap_or_default();
        self.gtoken = hex(&Md5::digest(user.as_bytes()));
        self.until = d
            .get("token_expires_at")
            .and_then(Json::as_i64)
            .unwrap_or(now.as_second() + 3600);
        Ok(())
    }

    async fn call(&mut self, cx: &DriverCx, path: &str, body: Json) -> Result<Json> {
        for attempt in 0..2 {
            if self.token.is_empty() || cx.now().as_second() > self.until - 300 {
                self.login(cx).await?;
            }
            let r = cx.http.send(self.request(cx, path, &body)).await?;
            let status = r.status;
            let v: Json = r.json().unwrap_or(Json::Null);
            let code = v.get("code").and_then(Json::as_i64).unwrap_or(i64::from(status));
            match code {
                0 => return Ok(v.get("data").cloned().unwrap_or(Json::Null)),
                401 | 403 | 26084 if attempt == 0 => self.token.clear(),
                c => {
                    return Err(Error::Device(format!(
                        "Anker {c}: {}",
                        v.get("msg").and_then(Json::as_str).unwrap_or("")
                    )));
                }
            }
        }
        Err(Error::Config("Anker refused the session".into()))
    }

    async fn site_id(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(s) = &self.site {
            return Ok(s.clone());
        }
        let s = match self.cfg.site_id.clone().filter(|s| !s.trim().is_empty()) {
            Some(s) => s.trim().to_owned(),
            None => self
                .call(cx, "power_service/v1/site/get_site_list", json!({}))
                .await?
                .pointer("/site_list/0/site_id")
                .and_then(Json::as_str)
                .ok_or_else(|| Error::Config("no system in the Anker account".into()))?
                .to_owned(),
        };
        self.site = Some(s.clone());
        Ok(s)
    }
}

#[async_trait]
impl Driver for AnkerSolix {
    fn describe(&self) -> DeviceDescription {
        let reads = |k: &str, kind, soc: bool| AssetDescription {
            key: k.into(),
            kind,
            capabilities: if soc {
                vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)]
            } else {
                vec![Capability::Reads(Channel::Power)]
            },
        };
        DeviceDescription {
            vendor: "Anker".into(),
            model: "SOLIX system (cloud)".into(),
            serial: self.site.clone(),
            firmware: None,
            assets: vec![
                reads("battery", AssetKind::Battery, true),
                reads("pv", AssetKind::Pv, false),
                reads("grid", AssetKind::Grid, false),
                reads("load", AssetKind::Load, false),
            ],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.site_id(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let id = self.site_id(cx).await?;
        let d = self
            .call(
                cx,
                "power_service/v1/site/get_scen_info",
                json!({ "site_id": id }),
            )
            .await?;
        let s = site(&d);
        let now = cx.now();
        let w = |x: f64| Value::Power(Power::watts(x));
        let mut out = Vec::new();
        if let Some(x) = s.battery {
            out.push(ChannelUpdate::new("battery", Channel::Power, w(x), now));
        }
        if let Some(p) = s.soc {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(p)),
                now,
            ));
        }
        if let Some(x) = s.pv {
            out.push(ChannelUpdate::new("pv", Channel::Power, w(-x.abs()), now));
        }
        if let Some(x) = s.grid {
            out.push(ChannelUpdate::new("grid", Channel::Power, w(x), now));
        }
        if let Some(x) = s.home {
            out.push(ChannelUpdate::new("load", Channel::Power, w(x.abs()), now));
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
    fn scene() {
        let d = json!({
            "solarbank_info": {"total_charging_power": "0", "battery_discharge_power": "0", "total_battery_power": "0.15",
                "total_photovoltaic_power": "534", "total_output_power": "534.00", "grid_to_battery_power": "0"},
            "grid_info": {"photovoltaic_to_grid_power": "0", "grid_to_home_power": "816"},
            "home_load_power": "1350"});
        assert_eq!(
            site(&d),
            Site {
                battery: Some(0.0),
                soc: Some(15.0),
                pv: Some(534.0),
                grid: Some(816.0),
                home: Some(1350.0)
            }
        );
        let d = json!({"solarbank_info": {"total_charging_power": "0", "battery_discharge_power": "420", "total_battery_power": "0.80"}});
        assert_eq!(site(&d).battery, Some(-420.0));
        let (k, p) = encrypt_password("secret").unwrap();
        assert_eq!(k.len(), 130);
        assert!(k.starts_with("04"));
        assert_eq!(p.len(), 24);
    }
}
