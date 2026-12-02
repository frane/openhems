//! Thermia heat pumps through Thermia Online. Sign-in at Thermia's Azure AD B2C
//! (`thermialogin.b2clogin.com`, policy B2C_1A_SignUpOrSigninOnline) like the web app:
//! authorization code with PKCE, the login page's `SETTINGS` give `transId` and `csrf`,
//! the e-mail and password go to `SelfAsserted`, `CombinedSigninAndSignup/confirmed`
//! redirects to `online.thermia.se/login?code=…`. The API address comes from
//! `online.thermia.se/api/configuration` (`apiBaseUrl`).
//!
//! `GET /api/v1/installationsInfo` lists the heat pumps; register groups are read with
//! `GET /api/v1/Registers/Installations/<id>/Groups/<group>` (entries with
//! `registerName`, `registerId`, `registerValue`): REG_HOT_WATER_TEMPERATURE in
//! REG_GROUP_TEMPERATURES, REG__HOT_WATER_BOOST in REG_GROUP_HOT_WATER. A register is
//! written with `POST …/<id>/Registers` (`registerSpecificationId`, `registerValue`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, SgReady, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use url::Url;

use crate::vehicles::web::{self, Session};

const B2C: &str =
    "https://thermialogin.b2clogin.com/thermialogin.onmicrosoft.com/b2c_1a_signuporsigninonline";
const CLIENT: &str = "09ea4903-9e95-45fe-ae1f-e3b7d32fa385";
const REDIRECT: &str = "https://online.thermia.se/login";
const POLICY: &str = "B2C_1A_SignUpOrSigninOnline";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThermiaConfig {
    pub username: String,
    pub password: String,
}

pub struct Thermia {
    cfg: ThermiaConfig,
    token: Option<(String, String, Instant, u64)>,
    api: Option<String>,
    device: Option<String>,
    boost_register: Option<i64>,
}

/// The value and register id of a named register in a group.
pub fn register(group: &Json, name: &str) -> Option<(i64, f64)> {
    let r = group
        .as_array()?
        .iter()
        .find(|r| r.get("registerName").and_then(Json::as_str) == Some(name))?;
    Some((r.get("registerId")?.as_i64()?, r.get("registerValue")?.as_f64()?))
}

/// `transId` state and `csrf` token from the B2C login page.
pub fn settings(html: &str) -> Option<(String, String)> {
    let s = html.split("var SETTINGS = ").nth(1)?;
    let s = format!("{}}}", s.split("};").next()?);
    let v: Json = serde_json::from_str(&s).ok()?;
    let state = v.get("transId")?.as_str()?.split_once('=')?.1.to_owned();
    Some((state, v.get("csrf")?.as_str()?.to_owned()))
}

impl Thermia {
    pub fn new(cfg: ThermiaConfig) -> Self {
        Self {
            cfg,
            token: None,
            api: None,
            device: None,
            boost_register: None,
        }
    }

    async fn token_request(&self, cx: &DriverCx, pairs: &[(&str, &str)]) -> Result<Option<Json>> {
        let r = cx
            .http
            .send(Request::post(format!("{B2C}/oauth2/v2.0/token")).form(pairs))
            .await?;
        if r.status != 200 {
            return Ok(None);
        }
        Ok(Some(r.json()?))
    }

    async fn sign_in(&self, cx: &DriverCx) -> Result<Json> {
        let http: Arc<dyn openhems_http::Http> = cx.http.clone();
        let mut s = Session::new(http);
        let (verifier, challenge) = web::pkce();
        let mut auth = Url::parse(&format!("{B2C}/oauth2/v2.0/authorize")).expect("url");
        auth.query_pairs_mut()
            .append_pair("client_id", CLIENT)
            .append_pair("scope", CLIENT)
            .append_pair("redirect_uri", REDIRECT)
            .append_pair("response_type", "code")
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        let stop = |u: &Url| u.as_str().starts_with(REDIRECT);
        let page = s.follow(Request::get(auth.to_string()), stop).await?;
        let (state, csrf) = settings(&page.response.text())
            .ok_or_else(|| Error::Protocol("Thermia: no sign-in settings on the login page".into()))?;
        let tx = format!("StateProperties={state}");
        let mut sa = Url::parse(&format!("{B2C}/SelfAsserted")).expect("url");
        sa.query_pairs_mut()
            .append_pair("tx", &tx)
            .append_pair("p", POLICY);
        let r = s
            .send(
                Request::post(sa.to_string())
                    .form(&[
                        ("request_type", "RESPONSE"),
                        ("signInName", self.cfg.username.as_str()),
                        ("password", self.cfg.password.as_str()),
                    ])
                    .header("X-Csrf-Token", csrf.clone()),
            )
            .await?;
        if r.status != 200 || r.text().contains("\"status\":\"400\"") {
            return Err(Error::Device("Thermia: e-mail or password not accepted".into()));
        }
        let mut conf = Url::parse(&format!("{B2C}/api/CombinedSigninAndSignup/confirmed")).expect("url");
        conf.query_pairs_mut()
            .append_pair("csrf_token", &csrf)
            .append_pair("tx", &tx)
            .append_pair("p", POLICY);
        let land = s.follow(Request::get(conf.to_string()), stop).await?;
        let code = web::param(&land.url, "code")
            .ok_or_else(|| Error::Protocol("Thermia: no authorization code".into()))?;
        self.token_request(
            cx,
            &[
                ("client_id", CLIENT),
                ("redirect_uri", REDIRECT),
                ("scope", CLIENT),
                ("code", code.as_str()),
                ("code_verifier", verifier.as_str()),
                ("grant_type", "authorization_code"),
            ],
        )
        .await?
        .ok_or_else(|| Error::Device("Thermia: the token was refused".into()))
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some((t, _, at, ttl)) = &self.token
            && at.elapsed() < Duration::from_secs(ttl.saturating_sub(60))
        {
            return Ok(t.clone());
        }
        let mut v = None;
        if let Some((_, rt, _, _)) = self.token.clone() {
            v = self
                .token_request(
                    cx,
                    &[
                        ("client_id", CLIENT),
                        ("redirect_uri", REDIRECT),
                        ("scope", CLIENT),
                        ("refresh_token", rt.as_str()),
                        ("grant_type", "refresh_token"),
                    ],
                )
                .await?;
        }
        let v = match v {
            Some(v) => v,
            None => self.sign_in(cx).await?,
        };
        let t = v["access_token"]
            .as_str()
            .ok_or_else(|| Error::Protocol("Thermia: no access token".into()))?
            .to_owned();
        let rt = v["refresh_token"].as_str().unwrap_or_default().to_owned();
        let ttl = v["expires_in"].as_u64().unwrap_or(3600);
        self.token = Some((t.clone(), rt, Instant::now(), ttl));
        Ok(t)
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        let t = self.token(cx).await?;
        let base = match &self.api {
            Some(b) => b.clone(),
            None => {
                let c: Json = cx
                    .http
                    .send(Request::get("https://online.thermia.se/api/configuration"))
                    .await?
                    .json()?;
                let b = c["apiBaseUrl"]
                    .as_str()
                    .ok_or_else(|| Error::Protocol("Thermia: no API address".into()))?
                    .trim_end_matches('/')
                    .to_owned();
                self.api = Some(b.clone());
                b
            }
        };
        let r = cx
            .http
            .send(Request::get(format!("{base}{path}")).bearer(&t))
            .await?;
        if r.status == 401 {
            self.token = None;
        }
        Ok(r.json()?)
    }

    async fn device(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(d) = &self.device {
            return Ok(d.clone());
        }
        let v = self.get(cx, "/api/v1/installationsInfo").await?;
        let id = v
            .pointer("/items/0/id")
            .map(|x| match x {
                Json::String(s) => s.clone(),
                o => o.to_string(),
            })
            .ok_or_else(|| Error::Protocol("no heat pump in the Thermia account".into()))?;
        self.device = Some(id.clone());
        Ok(id)
    }

    async fn boost(&mut self, cx: &DriverCx, on: bool) -> Result<()> {
        let id = self.device(cx).await?;
        let reg = match self.boost_register {
            Some(r) => r,
            None => {
                let g = self
                    .get(
                        cx,
                        &format!("/api/v1/Registers/Installations/{id}/Groups/REG_GROUP_HOT_WATER"),
                    )
                    .await?;
                let (r, _) = register(&g, "REG__HOT_WATER_BOOST").ok_or_else(|| {
                    Error::Unsupported("this Thermia heat pump has no hot water boost".into())
                })?;
                self.boost_register = Some(r);
                r
            }
        };
        let t = self.token(cx).await?;
        let base = self.api.clone().unwrap_or_default();
        let body =
            json!({"registerSpecificationId": reg, "registerValue": i32::from(on), "clientUuid": "openhems"});
        cx.http
            .send(
                Request::post(format!("{base}/api/v1/Registers/Installations/{id}/Registers"))
                    .json(&body)
                    .bearer(&t),
            )
            .await?
            .check()?;
        Ok(())
    }
}

#[async_trait]
impl Driver for Thermia {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Thermia".into(),
            model: "Heat pump (Thermia Online)".into(),
            serial: self.device.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Accepts(Control::SgReady),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.device(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let id = self.device(cx).await?;
        let g = self
            .get(
                cx,
                &format!("/api/v1/Registers/Installations/{id}/Groups/REG_GROUP_TEMPERATURES"),
            )
            .await?;
        let mut out = Vec::new();
        if let Some((_, c)) = register(&g, "REG_HOT_WATER_TEMPERATURE") {
            out.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Temperature(TempRole::HotWater),
                Value::Temperature(Temperature::celsius(c)),
                cx.now(),
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match (control, value) {
            (Control::SgReady, Value::SgReady(s)) => {
                self.boost(cx, matches!(s, SgReady::Recommended | SgReady::Forced))
                    .await?
            }
            (c, v) => return Err(Error::Unsupported(format!("{c} {v:?}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.boost(cx, false).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_page_settings_and_registers() {
        let html = r#"<script>var SETTINGS = {"transId":"StateProperties=eyJUSUQiOiJ4In0","csrf":"abc==","api":"x"};</script>"#;
        assert_eq!(settings(html), Some(("eyJUSUQiOiJ4In0".into(), "abc==".into())));
        let g =
            json!([{"registerName": "REG_HOT_WATER_TEMPERATURE", "registerId": 12, "registerValue": 48.5}]);
        assert_eq!(register(&g, "REG_HOT_WATER_TEMPERATURE"), Some((12, 48.5)));
    }
}
