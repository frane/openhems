//! Aohai HiPower / HaiPower hybrid inverters (also sold as Sandisolar: AO, GSA, HSC, AH,
//! FSA, FSC, HSA, HUA, SD-PRO, SD-HYM) through the HaiPower cloud
//! (`https://eu.aohaidigitalpower.com`).
//!
//! Sign-in: `GET /auth/getCode` answers a picture with characters and the cookie
//! `cookie_check_code`; `POST /auth/doLogin` (form: `code` = the characters typed by the
//! user, `password` = MD5 hex of the password, `userName`) with that cookie answers
//! `{code: 200, data: {id}}` and the cookie `AUTH_USER_TOKEN`. Requests send the cookie
//! and the header `system_hid: <id>`; `code` 401 or 501 in an answer means the session has
//! ended and the sign-in has to be repeated in the app.
//!
//! `GET /view/device/list?id=0&offset=0&pageNum=1&pageSize=20&type=0` lists
//! `data.rows[] {dsn, csn}`; `GET /view/data/deviceInfo?dsn=<dsn>` answers `data` with
//! `pvPower` (or `ppvAll`), `pcharge` and `pdischarge` (battery, W, magnitudes), `soc` (%)
//! and `epsPower` (backup output, W). The grid power carries no documented direction and
//! is not read.

use async_trait::async_trait;
use md5::{Digest, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const BASE: &str = "https://eu.aohaidigitalpower.com";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HaipowerConfig {
    pub username: String,
    /// Session from the sign-in (`{"token", "id"}`).
    #[serde(default)]
    pub credentials: String,
    /// Inverter serial (DSN); the first inverter of the account when empty.
    #[serde(default)]
    pub serial: Option<String>,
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

fn b64(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// First step: the picture as a data URI, and the cookie to keep for the second step.
pub async fn sign_in_start(http: &dyn Http) -> Result<(String, String)> {
    let r = http.send(Request::get(format!("{BASE}/auth/getCode"))).await?;
    r.check()?;
    let check = cookie(&r, "cookie_check_code")
        .ok_or_else(|| Error::Protocol("HaiPower: no verification cookie".into()))?;
    let ty = r
        .header("content-type")
        .filter(|t| t.starts_with("image/"))
        .unwrap_or("image/jpeg")
        .to_owned();
    Ok((format!("data:{ty};base64,{}", b64(&r.body)), check))
}

/// Second step with the characters of the picture; returns the session.
pub async fn sign_in_finish(
    http: &dyn Http,
    username: &str,
    password: &str,
    code: &str,
    check: &str,
) -> Result<String> {
    let hash: String = Md5::digest(password.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let r = http
        .send(
            Request::post(format!("{BASE}/auth/doLogin"))
                .header("Cookie", format!("cookie_check_code={check}"))
                .form(&[
                    ("code", code.trim()),
                    ("password", &hash),
                    ("userName", username.trim()),
                ]),
        )
        .await?;
    let v: Json = r.json()?;
    if v.get("code").and_then(Json::as_i64) != Some(200) {
        return Err(Error::Device(format!(
            "HaiPower refused the sign-in: {}",
            v.get("msg").and_then(Json::as_str).unwrap_or("?")
        )));
    }
    let token =
        cookie(&r, "AUTH_USER_TOKEN").ok_or_else(|| Error::Protocol("HaiPower: no session".into()))?;
    let id = v.pointer("/data/id").cloned().unwrap_or(Json::Null);
    Ok(json!({"token": token, "id": id}).to_string())
}

/// (battery power, state of charge, PV power, backup output) from `deviceInfo`.
pub fn values(d: &Json) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
    let n = |k: &str| d.get(k).and_then(crate::vehicles::num);
    let bat = match (n("pcharge"), n("pdischarge")) {
        (Some(c), Some(dis)) => Some(c.abs() - dis.abs()),
        _ => None,
    };
    (bat, n("soc"), n("pvPower").or_else(|| n("ppvAll")), n("epsPower"))
}

pub struct Haipower {
    cfg: HaipowerConfig,
    dsn: Option<String>,
}

impl Haipower {
    pub fn new(cfg: HaipowerConfig) -> Self {
        Self { cfg, dsn: None }
    }

    async fn get(&self, cx: &DriverCx, path: &str) -> Result<Json> {
        let s: Json = serde_json::from_str(self.cfg.credentials.trim())
            .map_err(|_| Error::Config("sign in to HaiPower in the app first".into()))?;
        let token = s.get("token").and_then(Json::as_str).unwrap_or_default();
        let id = match s.get("id") {
            Some(Json::String(x)) => x.clone(),
            Some(Json::Number(x)) => x.to_string(),
            _ => String::new(),
        };
        let v: Json = cx
            .http
            .send(
                Request::get(format!("{BASE}{path}"))
                    .header("Cookie", format!("AUTH_USER_TOKEN={token}"))
                    .header("system_hid", id),
            )
            .await?
            .json()?;
        match v.get("code").and_then(Json::as_i64) {
            Some(401 | 501) => Err(Error::Config(
                "HaiPower session ended: sign in again in the app".into(),
            )),
            _ => Ok(v.get("data").cloned().unwrap_or(Json::Null)),
        }
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(d) = &self.dsn {
            return Ok(d.clone());
        }
        let want = self.cfg.serial.clone().filter(|s| !s.trim().is_empty());
        let d = match want {
            Some(s) => s.trim().to_owned(),
            None => self
                .get(cx, "/view/device/list?id=0&offset=0&pageNum=1&pageSize=20&type=0")
                .await?
                .get("rows")
                .and_then(Json::as_array)
                .and_then(|r| r.iter().find_map(|d| d.get("dsn").and_then(Json::as_str)))
                .ok_or_else(|| Error::Config("no inverter in the HaiPower account".into()))?
                .to_owned(),
        };
        self.dsn = Some(d.clone());
        Ok(d)
    }
}

#[async_trait]
impl Driver for Haipower {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Aohai".into(),
            model: "HaiPower hybrid inverter (cloud)".into(),
            serial: self.dsn.clone(),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                },
                AssetDescription {
                    key: "backup".into(),
                    kind: AssetKind::Load,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.find(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self.find(cx).await?;
        let v = self.get(cx, &format!("/view/data/deviceInfo?dsn={d}")).await?;
        let (bat, soc, pv, eps) = values(&v);
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(w) = pv {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-w.abs())),
                now,
            ));
        }
        if let Some(w) = bat {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(p) = soc {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(p)),
                now,
            ));
        }
        if let Some(w) = eps {
            out.push(ChannelUpdate::new(
                "backup",
                Channel::Power,
                Value::Power(Power::watts(w.abs())),
                now,
            ));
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
    fn fields() {
        let (b, s, p, e) =
            values(&json!({"pcharge": 0, "pdischarge": "820", "soc": 64, "ppvAll": 1500, "epsPower": 300}));
        assert_eq!(b, Some(-820.0));
        assert_eq!(s, Some(64.0));
        assert_eq!(p, Some(1500.0));
        assert_eq!(e, Some(300.0));
    }
}
