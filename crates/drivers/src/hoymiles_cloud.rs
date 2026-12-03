//! Hoymiles installations through the S-Miles Home cloud.
//!
//! Sign-in: `POST https://euapi.hoymiles.com/iam/pub/0/c/region_c` with `{email}` answers
//! the account's data centre `dc` (0 `neapi`, 1 `euapi`, 4 `indapi`.hoymiles.com); there
//! `POST /iam/pub/3/auth/pre-insp` with `{u}` answers the protocol version `v`, a nonce `n`
//! and, for version 3, a salt `a` (hex). The challenge `ch` is Argon2id(password, salt,
//! t 3, m 32768 KiB, p 1, 32 bytes) as hex for version 3, otherwise MD5 hex + "." + Base64
//! of SHA-256 of the password. `POST /iam/pub/3/auth/login` with `{u, ch, n}` answers
//! `token` (about 90 minutes), sent as the `Authorization` header. Answers are `{status,
//! message, data}` (status "0" for success, "100" for an ended session). On
//! `https://neapi.hoymiles.com`: `/pvmc/api/0/station/select_by_page_c` lists
//! `list[].sid`; `/pvmc/api/0/station/get_sd_uri_c` with `{sid}` answers the live data
//! address `uri`; posting `{sid, m: 0}` there answers `power {pv, pv2, load, grid, bat}`
//! (W), `soc` (%) and `brs` (battery: 0 idle, 1 charging, 2 discharging).

use async_trait::async_trait;
use base64::Engine;
use md5::{Digest as _, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::Sha256;

const REGION: &str = "https://euapi.hoymiles.com";
const DATA: &str = "https://neapi.hoymiles.com";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HoymilesCloudConfig {
    pub username: String,
    pub password: String,
    /// Station ID; the first station of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn auth_base(dc: i64) -> Option<&'static str> {
    match dc {
        0 => Some("https://neapi.hoymiles.com"),
        1 => Some("https://euapi.hoymiles.com"),
        4 => Some("https://indapi.hoymiles.com"),
        _ => None,
    }
}

/// The login challenge for protocol version `v`.
pub fn challenge(password: &str, v: i64, salt_hex: Option<&str>) -> Result<String> {
    if v == 3 {
        let salt = salt_hex
            .filter(|s| s.len() % 2 == 0)
            .map(|s| {
                (0..s.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&s[i..i + 2], 16))
                    .collect::<core::result::Result<Vec<u8>, _>>()
            })
            .transpose()
            .map_err(|_| Error::Protocol("Hoymiles: bad salt".into()))?
            .ok_or_else(|| Error::Protocol("Hoymiles: no salt".into()))?;
        let params =
            argon2::Params::new(32768, 3, 1, Some(32)).map_err(|e| Error::Protocol(e.to_string()))?;
        let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
        let mut out = [0u8; 32];
        a.hash_password_into(password.as_bytes(), &salt, &mut out)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        return Ok(hex(&out));
    }
    let md5 = hex(&Md5::digest(password.as_bytes()));
    let sha = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(password.as_bytes()));
    Ok(format!("{md5}.{sha}"))
}

/// Signed battery power (W, positive while charging) from `bat` and `brs`.
pub fn battery_power(bat: f64, brs: Option<i64>) -> Option<f64> {
    match brs? {
        0 => Some(0.0),
        1 => Some(bat.abs()),
        2 => Some(-bat.abs()),
        _ => None,
    }
}

fn unwrap(v: Json) -> Result<Json> {
    match v
        .get("status")
        .map(|s| s.to_string().trim_matches('"').to_owned())
    {
        Some(s) if s == "0" => Ok(v.get("data").cloned().unwrap_or(Json::Null)),
        Some(s) if s == "100" => Err(Error::Device("session ended".into())),
        _ => Err(Error::Device(format!(
            "Hoymiles: {}",
            v.get("message")
                .and_then(Json::as_str)
                .unwrap_or("request refused")
        ))),
    }
}

pub struct HoymilesCloud {
    cfg: HoymilesCloudConfig,
    token: Option<(String, i64)>,
    dc: i64,
    sid: Option<i64>,
    uri: Option<String>,
    battery: bool,
}

impl HoymilesCloud {
    pub fn new(cfg: HoymilesCloudConfig) -> Self {
        Self {
            cfg,
            token: None,
            dc: 0,
            sid: None,
            uri: None,
            battery: false,
        }
    }

    fn req(&self, url: &str, body: &Json) -> Request {
        let mut r = Request::post(url)
            .header("Accept", "application/json")
            .header("language", "en_us")
            .header("User-Agent", format!("sma/ad/2.12.1/159/{}", self.dc))
            .json(body);
        if let Some((t, _)) = &self.token {
            r = r.header("Authorization", t.clone());
        }
        r
    }

    async fn post(&self, cx: &DriverCx, url: &str, body: Json) -> Result<Json> {
        let v: Json = cx.http.send(self.req(url, &body)).await?.json()?;
        Ok(v)
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        self.token = None;
        let u = self.cfg.username.trim().to_owned();
        let region = unwrap(
            self.post(cx, &format!("{REGION}/iam/pub/0/c/region_c"), json!({"email": u}))
                .await?,
        )?;
        self.dc = region.get("dc").and_then(Json::as_i64).unwrap_or(1);
        let base =
            auth_base(self.dc).ok_or_else(|| Error::Protocol("Hoymiles: unknown data centre".into()))?;
        let pre = unwrap(
            self.post(cx, &format!("{base}/iam/pub/3/auth/pre-insp"), json!({"u": u}))
                .await?,
        )?;
        let v = pre.get("v").and_then(Json::as_i64).unwrap_or(1);
        let ch = challenge(&self.cfg.password, v, pre.get("a").and_then(Json::as_str))?;
        let mut body = json!({"u": u, "ch": ch});
        if let Some(n) = pre.get("n").and_then(Json::as_str) {
            body["n"] = n.into();
        }
        let r = self
            .post(cx, &format!("{base}/iam/pub/3/auth/login"), body)
            .await?;
        let d = unwrap(r).map_err(|_| Error::Device("Hoymiles sign-in refused".into()))?;
        let t = d
            .get("token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("Hoymiles: no token".into()))?;
        self.token = Some((t.to_owned(), cx.now().as_second() + 80 * 60));
        self.uri = None;
        Ok(())
    }

    async fn call(&mut self, cx: &DriverCx, url: &str, body: Json) -> Result<Json> {
        for attempt in 0..2 {
            if self
                .token
                .as_ref()
                .is_none_or(|(_, exp)| *exp < cx.now().as_second())
            {
                self.login(cx).await?;
            }
            match unwrap(self.post(cx, url, body.clone()).await?) {
                Err(Error::Device(m)) if m == "session ended" && attempt == 0 => {
                    self.token = None;
                }
                r => return r,
            }
        }
        Err(Error::Device("Hoymiles session refused".into()))
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<i64> {
        if let Some(s) = self.sid {
            return Ok(s);
        }
        let s = match self.cfg.device_id.as_deref().and_then(|s| s.trim().parse().ok()) {
            Some(s) => s,
            None => self
                .call(
                    cx,
                    &format!("{DATA}/pvmc/api/0/station/select_by_page_c"),
                    json!({"page": 1, "page_size": 100}),
                )
                .await?
                .pointer("/list/0")
                .and_then(|r| r.get("sid").or_else(|| r.get("id")))
                .and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
                .ok_or_else(|| Error::Config("no station in the S-Miles Home account".into()))?,
        };
        self.sid = Some(s);
        Ok(s)
    }

    async fn live(&mut self, cx: &DriverCx) -> Result<Json> {
        let sid = self.find(cx).await?;
        if self.uri.is_none() {
            let d = self
                .call(
                    cx,
                    &format!("{DATA}/pvmc/api/0/station/get_sd_uri_c"),
                    json!({"sid": sid}),
                )
                .await?;
            let uri = d
                .get("uri")
                .and_then(Json::as_str)
                .filter(|u| {
                    u.starts_with("https://")
                        && u.split('/').nth(2).is_some_and(|h| h.ends_with(".hoymiles.com"))
                })
                .ok_or_else(|| Error::Protocol("Hoymiles: no live data address".into()))?;
            self.uri = Some(uri.to_owned());
        }
        let uri = self.uri.clone().unwrap_or_default();
        let v = self.post(cx, &uri, json!({"sid": sid, "m": 0})).await?;
        let d = if v.get("status").is_some() {
            unwrap(v)
        } else {
            Ok(v)
        };
        if d.is_err() {
            self.uri = None;
        }
        d
    }
}

#[async_trait]
impl Driver for HoymilesCloud {
    fn describe(&self) -> DeviceDescription {
        let mut assets = vec![AssetDescription {
            key: "pv".into(),
            kind: AssetKind::Pv,
            capabilities: vec![Capability::Reads(Channel::Power)],
        }];
        if self.battery {
            assets.push(AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            });
        }
        DeviceDescription {
            vendor: "Hoymiles".into(),
            model: "S-Miles Home (cloud)".into(),
            serial: self.sid.map(|s| s.to_string()),
            firmware: None,
            assets,
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let d = self.live(cx).await?;
        self.battery = d.get("soc").and_then(crate::vehicles::num).is_some();
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self.live(cx).await?;
        let p = d.get("power").cloned().unwrap_or(Json::Null);
        let n = |k: &str| p.get(k).and_then(crate::vehicles::num);
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(w) = n("pv2").or_else(|| n("pv")) {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-w.abs())),
                now,
            ));
        }
        if self.battery {
            let brs = d.get("brs").and_then(crate::vehicles::num).map(|b| b as i64);
            if let Some(w) = n("bat").and_then(|b| battery_power(b, brs)) {
                out.push(ChannelUpdate::new(
                    "battery",
                    Channel::Power,
                    Value::Power(Power::watts(w)),
                    now,
                ));
            }
            if let Some(s) = d.get("soc").and_then(crate::vehicles::num) {
                out.push(ChannelUpdate::new(
                    "battery",
                    Channel::Soc,
                    Value::Soc(Soc::percent(s)),
                    now,
                ));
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
    fn parts() {
        let c = challenge("pw", 1, None).unwrap();
        assert!(c.starts_with(&hex(&Md5::digest(b"pw"))));
        assert!(c.contains('.'));
        assert_eq!(
            challenge("pw", 3, Some("00112233445566778899aabbccddeeff"))
                .unwrap()
                .len(),
            64
        );
        assert_eq!(battery_power(300.0, Some(1)), Some(300.0));
        assert_eq!(battery_power(300.0, Some(2)), Some(-300.0));
        assert_eq!(battery_power(300.0, None), None);
        assert!(unwrap(json!({"status": "0", "data": {"x": 1}})).is_ok());
        assert!(unwrap(json!({"status": 100})).is_err());
    }
}
