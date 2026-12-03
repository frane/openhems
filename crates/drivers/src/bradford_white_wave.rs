//! Bradford White water heaters on the Wave app (`https://gw.prdapi.bradfordwhiteapps.com`).
//!
//! Sign-in at Azure AD B2C (`consumer.bradfordwhiteapps.com`, policy B2C_1_Wave_SignIn):
//! the authorize page's `SETTINGS` give `transId` and `csrf`, e-mail and password go to
//! `SelfAsserted`, `CombinedSigninAndSignup/confirmed` redirects to the app's
//! `com.bradfordwhiteapps.bwconnect://oauth/redirect?code=…`, and the code is exchanged at
//! `oauth2/v2.0/token`. The account ID is the `oid` claim of the access token.
//! `GET /wave/getApplianceList?username=<oid>` lists `appliances[]` (`macAddress`,
//! `serialNumber`); `GET /wave/changeSetpoint?mac_address=&temperature=<°F>` sets the
//! hot water temperature. The cloud answers set points and modes, no measurements.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Control, TempRole, Value};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use url::Url;

use crate::vehicles::web::{self, Session};

const API: &str = "https://gw.prdapi.bradfordwhiteapps.com";
const B2C: &str = "https://consumer.bradfordwhiteapps.com/consumer.bradfordwhiteapps.com/B2C_1_Wave_SignIn";
const POLICY: &str = "B2C_1_Wave_SignIn";
const CLIENT: &str = "7899415d-1c23-46d8-8a79-4c15ed5f7f22";
const SCOPE: &str = "openid email offline_access profile";
const REDIRECT: &str = "com.bradfordwhiteapps.bwconnect://oauth/redirect";
const UA: &str = "Dart/3.8 (dart:io)";
const BROWSER: &str = "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BradfordWhiteWaveConfig {
    pub username: String,
    pub password: String,
    /// Serial number of the water heater; the first one of the account when empty.
    #[serde(default)]
    pub serial: Option<String>,
}

/// `transId` and `csrf` of the B2C login page.
pub fn settings(html: &str) -> Option<(String, String)> {
    let s = html.split("var SETTINGS = ").nth(1)?;
    let s = format!("{}}}", s.split("};").next()?);
    let v: Json = serde_json::from_str(&s).ok()?;
    Some((
        v.get("transId")?.as_str()?.to_owned(),
        v.get("csrf")?.as_str()?.to_owned(),
    ))
}

/// MAC address of the chosen appliance.
pub fn appliance(v: &Json, serial: &str) -> Option<String> {
    v.get("appliances")?
        .as_array()?
        .iter()
        .find(|a| serial.is_empty() || a.get("serialNumber").and_then(Json::as_str) == Some(serial))?
        .get("macAddress")?
        .as_str()
        .map(str::to_owned)
}

pub struct BradfordWhiteWave {
    cfg: BradfordWhiteWaveConfig,
    token: Option<(String, String, Instant, u64)>,
    mac: Option<String>,
}

impl BradfordWhiteWave {
    pub fn new(cfg: BradfordWhiteWaveConfig) -> Self {
        Self {
            cfg,
            token: None,
            mac: None,
        }
    }

    async fn token_request(&self, cx: &DriverCx, pairs: &[(&str, &str)]) -> Result<Option<Json>> {
        let r = cx
            .http
            .send(
                Request::post(format!("{B2C}/oauth2/v2.0/token"))
                    .header("User-Agent", UA)
                    .form(pairs),
            )
            .await?;
        if r.status != 200 {
            return Ok(None);
        }
        Ok(Some(r.json()?))
    }

    async fn sign_in(&self, cx: &DriverCx) -> Result<Json> {
        let http: Arc<dyn openhems_http::Http> = cx.http.clone();
        let mut s = Session::new(http);
        let state = web::random_string(22);
        let mut auth = Url::parse(&format!("{B2C}/oauth2/v2.0/authorize")).expect("url");
        auth.query_pairs_mut()
            .append_pair("client_id", CLIENT)
            .append_pair("redirect_uri", REDIRECT)
            .append_pair("response_type", "code")
            .append_pair("scope", SCOPE)
            .append_pair("state", &state)
            .append_pair("nonce", &web::random_string(22))
            .append_pair("prompt", "login");
        let stop = |u: &Url| u.as_str().starts_with(REDIRECT);
        let page = s
            .follow(Request::get(auth.to_string()).header("User-Agent", BROWSER), stop)
            .await?;
        let (tx, csrf) = settings(&page.response.text())
            .ok_or_else(|| Error::Protocol("Bradford White: no sign-in settings on the login page".into()))?;
        let mut sa = Url::parse(&format!("{B2C}/SelfAsserted")).expect("url");
        sa.query_pairs_mut()
            .append_pair("tx", &tx)
            .append_pair("p", POLICY);
        let r = s
            .send(
                Request::post(sa.to_string())
                    .form(&[
                        ("request_type", "RESPONSE"),
                        ("email", self.cfg.username.trim()),
                        ("password", self.cfg.password.as_str()),
                    ])
                    .header("User-Agent", BROWSER)
                    .header("X-CSRF-TOKEN", csrf.clone())
                    .header("X-Requested-With", "XMLHttpRequest")
                    .header("Referer", page.url.to_string()),
            )
            .await?;
        let ok = r.status == 200
            && r.json::<Json>()
                .ok()
                .and_then(|v| {
                    v.get("status")
                        .map(|s| s.to_string().trim_matches('"').to_owned())
                })
                .as_deref()
                == Some("200");
        if !ok {
            return Err(Error::Config(
                "Bradford White: e-mail or password not accepted".into(),
            ));
        }
        let mut conf = Url::parse(&format!("{B2C}/api/CombinedSigninAndSignup/confirmed")).expect("url");
        conf.query_pairs_mut()
            .append_pair("rememberMe", "false")
            .append_pair("csrf_token", &csrf)
            .append_pair("tx", &tx)
            .append_pair("p", POLICY);
        let land = s
            .follow(Request::get(conf.to_string()).header("User-Agent", BROWSER), stop)
            .await?;
        if web::param(&land.url, "state").as_deref() != Some(state.as_str()) {
            return Err(Error::Protocol("Bradford White: sign-in state mismatch".into()));
        }
        let code = web::param(&land.url, "code")
            .ok_or_else(|| Error::Protocol("Bradford White: no authorization code".into()))?;
        self.token_request(
            cx,
            &[
                ("grant_type", "authorization_code"),
                ("client_id", CLIENT),
                ("scope", SCOPE),
                ("code", code.as_str()),
                ("redirect_uri", REDIRECT),
            ],
        )
        .await?
        .ok_or_else(|| Error::Device("Bradford White: the token was refused".into()))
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
                        ("grant_type", "refresh_token"),
                        ("client_id", CLIENT),
                        ("refresh_token", rt.as_str()),
                        ("scope", SCOPE),
                    ],
                )
                .await?;
        }
        let v = match v {
            Some(v) => v,
            None => self.sign_in(cx).await?,
        };
        let t = v
            .get("access_token")
            .or_else(|| v.get("id_token"))
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("Bradford White: no access token".into()))?
            .to_owned();
        let old_rt = self.token.as_ref().map(|t| t.1.clone()).unwrap_or_default();
        let rt = v
            .get("refresh_token")
            .and_then(Json::as_str)
            .map_or(old_rt, str::to_owned);
        let ttl = v.get("expires_in").and_then(Json::as_u64).unwrap_or(3600);
        self.token = Some((t.clone(), rt, Instant::now(), ttl));
        Ok(t)
    }

    async fn get(&mut self, cx: &DriverCx, path: &str, query: &[(&str, &str)]) -> Result<Json> {
        for attempt in 0..2 {
            let t = self.token(cx).await?;
            let r = cx
                .http
                .send(
                    Request::get(format!("{API}{path}"))
                        .query(query)
                        .header("User-Agent", UA)
                        .bearer(&t),
                )
                .await?;
            if r.status == 401 && attempt == 0 {
                if let Some(tok) = self.token.as_mut() {
                    tok.3 = 0;
                }
                continue;
            }
            r.check()?;
            return Ok(r.json()?);
        }
        Err(Error::Config("Bradford White refused the session".into()))
    }

    async fn mac(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(m) = &self.mac {
            return Ok(m.clone());
        }
        let t = self.token(cx).await?;
        let oid = web::jwt_claims(&t)
            .and_then(|c| c.get("oid")?.as_str().map(str::to_owned))
            .ok_or_else(|| Error::Protocol("Bradford White: no account ID in the token".into()))?;
        let v = self
            .get(cx, "/wave/getApplianceList", &[("username", oid.as_str())])
            .await?;
        let want = self.cfg.serial.clone().unwrap_or_default();
        let m = appliance(&v, want.trim())
            .ok_or_else(|| Error::Config("no water heater in the Bradford White account".into()))?;
        self.mac = Some(m.clone());
        Ok(m)
    }
}

#[async_trait]
impl Driver for BradfordWhiteWave {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Bradford White".into(),
            model: "Water heater (Wave)".into(),
            serial: self.cfg.serial.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "water_heater".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![Capability::Accepts(Control::TemperatureSetpoint(
                    TempRole::HotWater,
                ))],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(600)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.mac(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.mac(cx).await?;
        Ok(Vec::new())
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
        let f = ((t * 1.8 + 32.0).round() as i64).to_string();
        let mac = self.mac(cx).await?;
        self.get(
            cx,
            "/wave/changeSetpoint",
            &[("mac_address", mac.as_str()), ("temperature", f.as_str())],
        )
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
    use serde_json::json;

    #[test]
    fn page_and_list() {
        let html = r#"<script>var SETTINGS = {"transId":"StateProperties=eyJ4In0","csrf":"c==","api":"CombinedSigninAndSignup"};</script>"#;
        assert_eq!(
            settings(html),
            Some(("StateProperties=eyJ4In0".into(), "c==".into()))
        );
        let v = json!({"appliances": [{"macAddress": "AA", "serialNumber": "S1"}, {"macAddress": "BB", "serialNumber": "S2"}]});
        assert_eq!(appliance(&v, "").as_deref(), Some("AA"));
        assert_eq!(appliance(&v, "S2").as_deref(), Some("BB"));
    }
}
