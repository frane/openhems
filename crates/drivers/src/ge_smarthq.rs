//! GE Appliances whole home water heaters and air conditioners on SmartHQ, through
//! `https://api.brillion.geappliances.com`.
//!
//! Sign-in at `https://accounts.brillion.geappliances.com` with the app's OAuth client:
//! `GET /oauth2/auth?client_id&response_type=code&access_type=offline&redirect_uri` (cookie
//! `abgea_region` us-east-1 or eu-west-1) shows the form `frmsignin`; its fields with
//! `username` and `password` go to `POST /oauth2/g_authenticate`, which redirects to the
//! app's redirect URI with `code`. A page with the form `addMfaForm` (the offer to set up
//! two-factor sign-in) is passed with `POST /account/active/redirect`, and a `frmsignin`
//! form with the field `authorized` (the app's access request) with `authorized=yes` to
//! `POST /oauth2/code`. Accounts that ask for a verification code or for accepting new
//! terms are refused with a message. `POST /oauth2/token` (basic authentication with the
//! client) exchanges and renews the tokens.
//!
//! `GET /v1/websocket` answers `userId`; `GET /v1/appliance` lists `items[].applianceId`;
//! `GET /v1/appliance/<id>/erd` answers `items[] {erd, value}` with hex values;
//! `POST /v1/appliance/<id>/erd/<erd>` with `{kind: "appliance#erdListEntry", userId,
//! applianceId, erd, value, ackTimeout: 10, delay: 0}` writes one. Water heaters:
//! 0x4060 upper tank temperature and 0x4024 target temperature (°F × 10, two bytes).
//! Air conditioners: 0x7a02 room temperature and 0x7003 target temperature (°F), 0x7a0f
//! power (`01` on, `00` off).

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use url::Url;

use crate::vehicles::web::{self, Session};

const LOGIN: &str = "https://accounts.brillion.geappliances.com";
const API: &str = "https://api.brillion.geappliances.com";
const CLIENT_ID: &str = "564c31616c4f7474434b307435412b4d2f6e7672";
const CLIENT_SECRET: &str = "6476512b5246446d452f697154444941387052645938466e5671746e5847593d";
const REDIRECT: &str = "brillion.4e617a766474657344444e562b5935566e51324a://oauth/redirect";

const WH_TANK_UPPER: &str = "0x4060";
const WH_TARGET: &str = "0x4024";
const AC_ROOM: &str = "0x7a02";
const AC_TARGET: &str = "0x7003";
const AC_POWER: &str = "0x7a0f";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GeSmartHqConfig {
    pub username: String,
    pub password: String,
    /// `US` or `EU` (where the account was created).
    #[serde(default = "us")]
    pub region: String,
    /// Appliance ID (MAC); the first water heater or air conditioner when empty.
    #[serde(default)]
    pub appliance: Option<String>,
}

fn us() -> String {
    "US".into()
}

fn f_to_c(f: f64) -> f64 {
    (f - 32.0) / 1.8
}

fn hex(v: &str) -> Option<i64> {
    i64::from_str_radix(v.trim(), 16).ok()
}

/// ERD values by lower-case code.
pub fn erds(v: &Json) -> Vec<(String, String)> {
    v.get("items")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|i| {
            Some((
                i.get("erd")?.as_str()?.to_ascii_lowercase(),
                i.get("value")?.as_str()?.to_owned(),
            ))
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    WaterHeater,
    AirConditioner,
}

pub fn kind(e: &[(String, String)]) -> Option<Kind> {
    let has = |c: &str| e.iter().any(|(k, _)| k == c);
    if has(WH_TARGET) {
        Some(Kind::WaterHeater)
    } else if has(AC_TARGET) || has(AC_ROOM) {
        Some(Kind::AirConditioner)
    } else {
        None
    }
}

pub struct GeSmartHq {
    cfg: GeSmartHqConfig,
    token: Option<(String, String, Instant, u64)>,
    user: Option<String>,
    appliance: Option<(String, Kind)>,
}

impl GeSmartHq {
    pub fn new(cfg: GeSmartHqConfig) -> Self {
        Self {
            cfg,
            token: None,
            user: None,
            appliance: None,
        }
    }

    fn region_cookie(&self) -> String {
        let r = if self.cfg.region.trim().eq_ignore_ascii_case("EU") {
            "eu-west-1"
        } else {
            "us-east-1"
        };
        format!("abgea_region={r}")
    }

    async fn sign_in(&self, cx: &DriverCx) -> Result<Json> {
        let http: Arc<dyn openhems_http::Http> = cx.http.clone();
        let mut s = Session::new(http);
        let cookie = self.region_cookie();
        let mut auth = Url::parse(&format!("{LOGIN}/oauth2/auth")).expect("url");
        auth.query_pairs_mut()
            .append_pair("client_id", CLIENT_ID)
            .append_pair("response_type", "code")
            .append_pair("access_type", "offline")
            .append_pair("redirect_uri", REDIRECT);
        let stop = |u: &Url| u.as_str().starts_with(REDIRECT);
        let page = s
            .follow(
                Request::get(auth.to_string()).header("Cookie", cookie.clone()),
                stop,
            )
            .await?;
        let mut form = web::form(&page.response.text(), "frmsignin")
            .ok_or_else(|| Error::Protocol("SmartHQ: no sign-in form".into()))?;
        form.set("username", self.cfg.username.trim());
        form.set("password", &self.cfg.password);
        let pairs: Vec<(&str, &str)> = form
            .fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut req = Request::post(format!("{LOGIN}/oauth2/g_authenticate"))
            .form(&pairs)
            .header("Cookie", cookie.clone());
        for _ in 0..8 {
            let r = s.send(req.clone()).await?;
            if (300..400).contains(&r.status) {
                let loc = r.header("location").unwrap_or_default().to_owned();
                let next = Url::parse(LOGIN)
                    .expect("url")
                    .join(&loc)
                    .map_err(|e| Error::Protocol(format!("SmartHQ redirect: {e}")))?;
                if let Some(code) = web::param(&next, "code") {
                    return self
                        .token_request(
                            cx,
                            &[
                                ("code", code.as_str()),
                                ("client_id", CLIENT_ID),
                                ("client_secret", CLIENT_SECRET),
                                ("redirect_uri", REDIRECT),
                                ("grant_type", "authorization_code"),
                            ],
                        )
                        .await?
                        .ok_or_else(|| Error::Device("SmartHQ: the token was refused".into()));
                }
                req = Request::get(next.to_string()).header("Cookie", cookie.clone());
                continue;
            }
            if r.status != 200 {
                return Err(Error::Config(format!(
                    "SmartHQ refused the sign-in ({})",
                    r.status
                )));
            }
            let html = r.text();
            if html.contains("/account/active/security/verify/options") || html.contains("verifyOptionForm") {
                return Err(Error::Config(
                    "SmartHQ asks for a verification code; sign-in with two-factor codes is not supported"
                        .into(),
                ));
            }
            if html.contains("/oauth2/terms/accept") {
                return Err(Error::Config(
                    "SmartHQ asks to accept new terms: accept them in the SmartHQ app first".into(),
                ));
            }
            if let Some(f) = web::form(&html, "addMfaForm") {
                let p: Vec<(&str, &str)> = f.fields.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                req = Request::post(format!("{LOGIN}/account/active/redirect"))
                    .form(&p)
                    .header("Cookie", cookie.clone());
                continue;
            }
            if let Some(mut f) = web::form(&html, "frmsignin").filter(|f| f.get("authorized").is_some()) {
                f.set("authorized", "yes");
                let p: Vec<(&str, &str)> = f.fields.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                req = Request::post(format!("{LOGIN}/oauth2/code"))
                    .form(&p)
                    .header("Cookie", cookie.clone());
                continue;
            }
            return Err(Error::Config("SmartHQ refused the sign-in".into()));
        }
        Err(Error::Protocol("SmartHQ: too many sign-in steps".into()))
    }

    async fn token_request(&self, cx: &DriverCx, pairs: &[(&str, &str)]) -> Result<Option<Json>> {
        let r = cx
            .http
            .send(
                Request::post(format!("{LOGIN}/oauth2/token"))
                    .basic(CLIENT_ID, CLIENT_SECRET)
                    .form(pairs),
            )
            .await?;
        if r.status != 200 {
            return Ok(None);
        }
        let v: Json = r.json()?;
        Ok(v.get("access_token").is_some().then_some(v))
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some((t, _, at, ttl)) = &self.token
            && at.elapsed() < Duration::from_secs(ttl.saturating_sub(60))
        {
            return Ok(t.clone());
        }
        let mut v = None;
        if let Some((_, rt, _, _)) = self.token.clone().filter(|t| !t.1.is_empty()) {
            v = self
                .token_request(
                    cx,
                    &[
                        ("redirect_uri", REDIRECT),
                        ("client_id", CLIENT_ID),
                        ("client_secret", CLIENT_SECRET),
                        ("grant_type", "refresh_token"),
                        ("refresh_token", rt.as_str()),
                    ],
                )
                .await?;
        }
        let v = match v {
            Some(v) => v,
            None => self.sign_in(cx).await?,
        };
        let t = v["access_token"].as_str().unwrap_or_default().to_owned();
        let old = self.token.as_ref().map(|t| t.1.clone()).unwrap_or_default();
        let rt = v
            .get("refresh_token")
            .and_then(Json::as_str)
            .map_or(old, str::to_owned);
        let ttl = v.get("expires_in").and_then(Json::as_u64).unwrap_or(3600);
        self.token = Some((t.clone(), rt, Instant::now(), ttl));
        Ok(t)
    }

    async fn call(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<Json> {
        for attempt in 0..2 {
            let t = self.token(cx).await?;
            let r = cx.http.send(make().bearer(&t)).await?;
            if r.status == 401 && attempt == 0 {
                if let Some(tok) = self.token.as_mut() {
                    tok.3 = 0;
                }
                continue;
            }
            r.check()?;
            return Ok(r.json().unwrap_or(Json::Null));
        }
        Err(Error::Config("SmartHQ refused the session".into()))
    }

    async fn erd_list(&mut self, cx: &DriverCx, id: &str) -> Result<Vec<(String, String)>> {
        let v = self
            .call(cx, || Request::get(format!("{API}/v1/appliance/{id}/erd")))
            .await?;
        Ok(erds(&v))
    }

    async fn appliance(&mut self, cx: &DriverCx) -> Result<(String, Kind)> {
        if let Some(a) = &self.appliance {
            return Ok(a.clone());
        }
        if self.user.is_none() {
            let v = self
                .call(cx, || Request::get(format!("{API}/v1/websocket")))
                .await?;
            self.user = v.get("userId").and_then(Json::as_str).map(str::to_owned);
        }
        let v = self
            .call(cx, || Request::get(format!("{API}/v1/appliance")))
            .await?;
        let want = self.cfg.appliance.clone().unwrap_or_default();
        let ids: Vec<String> = v
            .get("items")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(|i| i.get("applianceId")?.as_str().map(str::to_owned))
            .filter(|id| want.trim().is_empty() || id.eq_ignore_ascii_case(want.trim()))
            .collect();
        for id in ids {
            let e = self.erd_list(cx, &id).await?;
            if let Some(k) = kind(&e) {
                self.appliance = Some((id.clone(), k));
                return Ok((id, k));
            }
        }
        Err(Error::Config(
            "no water heater or air conditioner in the SmartHQ account".into(),
        ))
    }

    async fn write(&mut self, cx: &DriverCx, erd: &str, value: String) -> Result<()> {
        let (id, _) = self.appliance(cx).await?;
        let body = json!({"kind": "appliance#erdListEntry", "userId": self.user, "applianceId": id,
            "erd": erd, "value": value, "ackTimeout": 10, "delay": 0});
        self.call(cx, || {
            Request::post(format!("{API}/v1/appliance/{id}/erd/{erd}")).json(&body)
        })
        .await?;
        Ok(())
    }
}

#[async_trait]
impl Driver for GeSmartHq {
    fn describe(&self) -> DeviceDescription {
        let k = self.appliance.as_ref().map(|a| a.1);
        let mut capabilities = Vec::new();
        match k {
            Some(Kind::AirConditioner) => capabilities.extend([
                Capability::Reads(Channel::SwitchState),
                Capability::Reads(Channel::Temperature(TempRole::Room)),
                Capability::Accepts(Control::Switch),
                Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
            ]),
            _ => capabilities.extend([
                Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                Capability::Accepts(Control::TemperatureSetpoint(TempRole::HotWater)),
            ]),
        }
        DeviceDescription {
            vendor: "GE Appliances".into(),
            model: match k {
                Some(Kind::AirConditioner) => "Air conditioner (SmartHQ)",
                _ => "Water heater (SmartHQ)",
            }
            .into(),
            serial: self.appliance.as_ref().map(|a| a.0.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "unit".into(),
                kind: AssetKind::HeatPump,
                capabilities,
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.appliance(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (id, k) = self.appliance(cx).await?;
        let e = self.erd_list(cx, &id).await?;
        let get = |c: &str| e.iter().find(|(k, _)| k == c).and_then(|(_, v)| hex(v));
        let now = cx.now();
        let mut out = Vec::new();
        let temp = |role, c: f64| {
            ChannelUpdate::new(
                "unit",
                Channel::Temperature(role),
                Value::Temperature(Temperature::celsius(c)),
                now,
            )
        };
        match k {
            Kind::WaterHeater => {
                if let Some(t) = get(WH_TANK_UPPER).filter(|t| *t > 0) {
                    out.push(temp(TempRole::HotWater, f_to_c(t as f64 / 10.0)));
                }
            }
            Kind::AirConditioner => {
                if let Some(t) = get(AC_ROOM).filter(|t| *t > 0) {
                    out.push(temp(TempRole::Room, f_to_c(t as f64)));
                }
                if let Some(p) = get(AC_POWER).filter(|p| *p <= 1) {
                    out.push(ChannelUpdate::new(
                        "unit",
                        Channel::SwitchState,
                        Value::Bool(p == 1),
                        now,
                    ));
                }
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (_, k) = self.appliance(cx).await?;
        let degrees = || {
            v.as_temperature()
                .map(|t| t.c())
                .or_else(|| v.as_f64())
                .ok_or_else(|| Error::Unsupported(format!("value {v}")))
        };
        match (k, c) {
            (Kind::WaterHeater, Control::TemperatureSetpoint(TempRole::HotWater)) => {
                let f = (degrees()? * 1.8 + 32.0).round() as i64;
                self.write(cx, WH_TARGET, format!("{:04x}", f * 10)).await?;
            }
            (Kind::AirConditioner, Control::TemperatureSetpoint(TempRole::Room)) => {
                let f = (degrees()? * 1.8 + 32.0).round() as i64;
                self.write(cx, AC_TARGET, format!("{f:04x}")).await?;
            }
            (Kind::AirConditioner, Control::Switch) => {
                let on = v.as_bool().unwrap_or(false);
                self.write(cx, AC_POWER, if on { "01" } else { "00" }.into())
                    .await?;
            }
            (_, c) => return Err(Error::Unsupported(format!("{c}"))),
        }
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
    fn erd_values() {
        let v = json!({"kind": "appliance#erdList", "applianceId": "D828C9000000", "items": [
            {"erd": "0x4024", "value": "04B0"}, {"erd": "0x4060", "value": "0488"}]});
        let e = erds(&v);
        assert_eq!(kind(&e), Some(Kind::WaterHeater));
        assert_eq!(hex(&e[0].1), Some(1200));
        assert!((f_to_c(0x488 as f64 / 10.0) - 46.67).abs() < 0.01);
        let ac = json!({"items": [{"erd": "0x7A02", "value": "48"}]});
        assert_eq!(kind(&erds(&ac)), Some(Kind::AirConditioner));
    }
}
