//! TCL air-to-water heat pumps through the TCL Home cloud (AWS IoT device shadows).
//!
//! Sign-in: `POST https://pa.account.tcl.com/account/login?clientId=54148614` with
//! `{equipment: 2, password: MD5 hex, osType: 1, username, clientVersion, osVersion,
//! deviceModel, captchaRule: 2, channel: "app"}` (headers `th_platform: android`,
//! `th_version`, `th_appbulid`) answers `{status: 1, token, user: {username}}`. `POST
//! https://prod-center.aws.tcljd.com/v3/global/cloud_url_get` (`{ssoId, ssoToken}`)
//! answers `data.cloud_url`, `data.device_url` and `data.cloud_region`. `POST
//! <cloud_url>/v3/auth/refresh_tokens` (`{userId, ssoToken, appId: "wx6e1af3fa84fbe523"}`)
//! answers `data.saasToken`, `data.cognitoToken` and `data.mqttEndpoint`. Cognito
//! `GetCredentialsForIdentity` (`IdentityId` = `sub` of the Cognito token, `Logins` with
//! the token) answers temporary AWS credentials.
//!
//! `POST <device_url>/v3/user/get_things` (headers `accesstoken`, `timestamp` ms, `nonce`,
//! `sign` = MD5 hex of timestamp, nonce and token) lists `data[].deviceId`. The device
//! shadow (`GET /things/<id>/shadow` on the account's IoT endpoint, signature version 4,
//! service `iotdata`) holds in `state.reported` (overridden by `state.delta`):
//! `currentTempDomestic` (hot water), `lvHWtT` (hot water target), `currentTemp1`
//! (zone 1 water), `htWtTRr1` (zone 1 flow), `pwrSw1` (zone 1 on). Writes go to the same
//! path as `POST {state: {desired: {...}}}`.

use async_trait::async_trait;
use md5::{Digest, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::vehicles::fiat::sign_v4_in;

const APP_ID: &str = "wx6e1af3fa84fbe523";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TclHeatPumpConfig {
    pub username: String,
    pub password: String,
    /// Device ID; the first device of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

fn md5hex(s: &str) -> String {
    Md5::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The `sub` claim of a JWT.
pub fn jwt_sub(token: &str) -> Option<String> {
    use base64::Engine;
    let p = token.split('.').nth(1)?;
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(p.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice::<Json>(&b)
        .ok()?
        .get("sub")?
        .as_str()
        .map(str::to_owned)
}

/// A shadow value, the pending `delta` first.
pub fn shadow_value(shadow: &Json, key: &str) -> Option<f64> {
    ["/state/delta", "/state/reported"]
        .iter()
        .filter_map(|p| shadow.pointer(p)?.get(key))
        .find_map(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()))
}

#[derive(Default)]
struct Session {
    saas: String,
    region: String,
    device_url: String,
    endpoint: String,
    key: String,
    secret: String,
    token: String,
    until: i64,
}

pub struct TclHeatPump {
    cfg: TclHeatPumpConfig,
    s: Session,
    device: Option<String>,
}

impl TclHeatPump {
    pub fn new(cfg: TclHeatPumpConfig) -> Self {
        Self {
            cfg,
            s: Session::default(),
            device: None,
        }
    }

    async fn session(&mut self, cx: &DriverCx) -> Result<()> {
        let now = cx.now().as_second();
        if !self.s.key.is_empty() && now < self.s.until - 300 {
            return Ok(());
        }
        let http = &cx.http;
        let login: Json = http
            .send(
                Request::post("https://pa.account.tcl.com/account/login?clientId=54148614")
                    .header("th_platform", "android")
                    .header("th_version", "4.8.1")
                    .header("th_appbulid", "830")
                    .header("user-agent", "Android")
                    .json(&json!({
                        "equipment": 2, "password": md5hex(&self.cfg.password), "osType": 1,
                        "username": self.cfg.username.trim(), "clientVersion": "4.8.1", "osVersion": "6.0",
                        "deviceModel": "AndroidAndroid SDK built for x86", "captchaRule": 2, "channel": "app"
                    })),
            )
            .await?
            .json()?;
        if login.get("status").and_then(Json::as_i64) != Some(1) {
            return Err(Error::Config("TCL refused the sign-in".into()));
        }
        let token = login
            .get("token")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned();
        let user = login
            .pointer("/user/username")
            .and_then(Json::as_str)
            .unwrap_or(self.cfg.username.trim())
            .to_owned();
        let urls: Json = http
            .send(
                Request::post("https://prod-center.aws.tcljd.com/v3/global/cloud_url_get")
                    .header("user-agent", "Android")
                    .json(&json!({"ssoId": user, "ssoToken": token})),
            )
            .await?
            .json()?;
        let u = |k: &str| {
            urls.pointer(&format!("/data/{k}"))
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let tokens: Json = http
            .send(
                Request::post(format!(
                    "{}/v3/auth/refresh_tokens",
                    u("cloud_url").trim_end_matches('/')
                ))
                .header("user-agent", "Android")
                .json(&json!({"userId": user, "ssoToken": token, "appId": APP_ID})),
            )
            .await?
            .json()?;
        let t = |k: &str| {
            tokens
                .pointer(&format!("/data/{k}"))
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let cognito = t("cognitoToken");
        let region = u("cloud_region");
        let id = jwt_sub(&cognito).ok_or_else(|| Error::Protocol("TCL: no identity".into()))?;
        let mut req = Request::post(format!("https://cognito-identity.{region}.amazonaws.com/")).header(
            "X-Amz-Target",
            "AWSCognitoIdentityService.GetCredentialsForIdentity",
        );
        req.body = Some(
            json!({"IdentityId": id, "Logins": {"cognito-identity.amazonaws.com": cognito}})
                .to_string()
                .into_bytes(),
        );
        let req = req.header("content-type", "application/x-amz-json-1.1");
        let c: Json = http.send(req).await?.json()?;
        let g = |k: &str| {
            c.pointer(&format!("/Credentials/{k}"))
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let endpoint = Some(t("mqttEndpoint"))
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| format!("data-ats.iot.{region}.amazonaws.com"));
        self.s = Session {
            saas: t("saasToken"),
            region,
            device_url: u("device_url"),
            endpoint: endpoint
                .trim_start_matches("https://")
                .trim_end_matches('/')
                .to_owned(),
            key: g("AccessKeyId"),
            secret: g("SecretKey"),
            token: g("SessionToken"),
            until: c
                .pointer("/Credentials/Expiration")
                .and_then(Json::as_f64)
                .map(|e| e as i64)
                .unwrap_or(now + 3600),
        };
        if self.s.key.is_empty() {
            return Err(Error::Protocol("TCL: no cloud credentials".into()));
        }
        Ok(())
    }

    async fn device(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(d) = &self.device {
            return Ok(d.clone());
        }
        if let Some(d) = self.cfg.device_id.clone().filter(|d| !d.trim().is_empty()) {
            self.device = Some(d.trim().to_owned());
            return Ok(d.trim().to_owned());
        }
        self.session(cx).await?;
        let ts = cx.now().as_millisecond().to_string();
        let nonce: String = (0..16)
            .map(|_| b"abcdefghijklmnopqrstuvwxyz0123456789"[rand::random::<usize>() % 36] as char)
            .collect();
        let v: Json = cx
            .http
            .send(
                Request::post(format!(
                    "{}/v3/user/get_things",
                    self.s.device_url.trim_end_matches('/')
                ))
                .header("platform", "android")
                .header("appversion", "5.4.1")
                .header("thomeversion", "4.8.1")
                .header("accesstoken", &self.s.saas)
                .header("timestamp", &ts)
                .header("nonce", &nonce)
                .header("sign", md5hex(&format!("{ts}{nonce}{}", self.s.saas)))
                .header("user-agent", "Android")
                .json(&json!({})),
            )
            .await?
            .json()?;
        let d = v
            .get("data")
            .and_then(Json::as_array)
            .and_then(|a| {
                a.iter()
                    .find_map(|t| t.get("deviceId").or_else(|| t.get("device_id"))?.as_str())
            })
            .ok_or_else(|| Error::Config("no device in the TCL account".into()))?
            .to_owned();
        self.device = Some(d.clone());
        Ok(d)
    }

    async fn shadow(&mut self, cx: &DriverCx, update: Option<Json>) -> Result<Json> {
        self.session(cx).await?;
        let d = self.device(cx).await?;
        let url = format!("https://{}/things/{d}/shadow", self.s.endpoint);
        let mut req = match &update {
            Some(_) => Request::post(url),
            None => Request::get(url),
        };
        if let Some(u) = update {
            req.body = Some(u.to_string().into_bytes());
        }
        let amz = cx.now().strftime("%Y%m%dT%H%M%SZ").to_string();
        let req = sign_v4_in(
            req,
            &self.s.key,
            &self.s.secret,
            &self.s.token,
            &amz,
            &self.s.region,
            "iotdata",
        );
        let r = cx.http.send(req).await?;
        if r.status == 403 {
            self.s.key.clear();
        }
        r.check()?;
        Ok(r.json()?)
    }
}

#[async_trait]
impl Driver for TclHeatPump {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "TCL".into(),
            model: "Air-to-water heat pump (cloud)".into(),
            serial: self.device.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Reads(Channel::Temperature(TempRole::Flow)),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::HotWater)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.device(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.shadow(cx, None).await?;
        let now = cx.now();
        let mut out = Vec::new();
        let t = |x: f64| Value::Temperature(Temperature::celsius(x));
        if let Some(x) = shadow_value(&s, "currentTempDomestic") {
            out.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Temperature(TempRole::HotWater),
                t(x),
                now,
            ));
        }
        if let Some(x) = shadow_value(&s, "htWtTRr1") {
            out.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Temperature(TempRole::Flow),
                t(x),
                now,
            ));
        }
        if let Some(x) = shadow_value(&s, "pwrSw1") {
            out.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Active,
                Value::Bool(x == 1.0),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let Control::TemperatureSetpoint(TempRole::HotWater) = c else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        let t = v
            .as_temperature()
            .map(|t| t.c())
            .or_else(|| v.as_f64())
            .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
        let body = json!({
            "state": {"desired": {"lvHWtT": t.round() as i64}},
            "clientToken": format!("mobile_{}", cx.now().as_second()),
        });
        self.shadow(cx, Some(body)).await?;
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
    fn shadow_and_jwt() {
        let s = json!({"state": {"reported": {"currentTempDomestic": 48, "lvHWtT": 50}, "delta": {"lvHWtT": 55}}});
        assert_eq!(shadow_value(&s, "currentTempDomestic"), Some(48.0));
        assert_eq!(shadow_value(&s, "lvHWtT"), Some(55.0));
        use base64::Engine;
        let p = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"sub":"eu-central-1:abc"}"#);
        assert_eq!(jwt_sub(&format!("h.{p}.s")).as_deref(), Some("eu-central-1:abc"));
    }
}
