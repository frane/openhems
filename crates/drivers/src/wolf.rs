//! Wolf heat pumps (CHA and others with the Link home or ISM7 module) through the Wolf
//! SmartSet portal. Sign-in like the web portal: OpenID Connect authorization code with
//! PKCE at `www.wolf-smartset.com/idsrv` (client `smartset.web`, the portal's own), the
//! login form posted with the account's e-mail and password, then a portal session
//! (`CreateSession2`, kept alive with `UpdateSession`).
//!
//! Values are read with `GetParameterValues` (bundle 1000) by value id; Wolf assigns the
//! ids per device template: 27004900001 power consumption of heat pump and electric
//! heater (kW), 27000700001 hot water temperature (°C), 22004200000 one-time hot water
//! charge (0/1, written with `WriteParameterValues`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, SgReady, TempRole, Value};
use openhems_units::{Power, Temperature};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use url::Url;

use crate::vehicles::web::{self, Session};

const BASE: &str = "https://www.wolf-smartset.com";
const CLIENT_ID: &str = "smartset.web";
const REDIRECT: &str = "https://www.wolf-smartset.com/signin-callback.html";
const BUNDLE: i64 = 1000;
const POWER: i64 = 27_004_900_001;
const HOT_WATER: i64 = 27_000_700_001;
const ONE_TIME_DHW: i64 = 22_004_200_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WolfConfig {
    pub username: String,
    pub password: String,
}

pub struct Wolf {
    cfg: WolfConfig,
    session: Option<Session>,
    token: Option<(String, Instant, u64)>,
    portal: Option<(i64, Instant)>,
    /// System id and gateway id.
    system: Option<(i64, i64)>,
}

/// Channel updates from GetParameterValues.
pub fn updates(d: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let get = |id: i64| {
        d.get("Values")?
            .as_array()?
            .iter()
            .find(|v| v.get("ValueId").and_then(Json::as_i64) == Some(id))?
            .get("Value")?
            .as_str()?
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            .ok()
    };
    let mut out = Vec::new();
    if let Some(kw) = get(POWER) {
        out.push(ChannelUpdate::new(
            "heat_pump",
            Channel::Power,
            Value::Power(Power::watts(kw * 1000.0)),
            now,
        ));
    }
    if let Some(c) = get(HOT_WATER) {
        out.push(ChannelUpdate::new(
            "heat_pump",
            Channel::Temperature(TempRole::HotWater),
            Value::Temperature(Temperature::celsius(c)),
            now,
        ));
    }
    if let Some(x) = get(ONE_TIME_DHW) {
        out.push(ChannelUpdate::new(
            "heat_pump",
            Channel::Active,
            Value::Bool(x != 0.0),
            now,
        ));
    }
    out
}

impl Wolf {
    pub fn new(cfg: WolfConfig) -> Self {
        Self {
            cfg,
            session: None,
            token: None,
            portal: None,
            system: None,
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some((t, at, ttl)) = &self.token
            && at.elapsed() < Duration::from_secs(ttl.saturating_sub(60))
        {
            return Ok(t.clone());
        }
        let http: Arc<dyn openhems_http::Http> = cx.http.clone();
        let s = self.session.get_or_insert_with(|| Session::new(http));
        let (verifier, challenge) = web::pkce();
        let state = web::random_string(22);
        let mut auth = Url::parse(&format!("{BASE}/idsrv/connect/authorize")).expect("url");
        auth.query_pairs_mut()
            .append_pair("client_id", CLIENT_ID)
            .append_pair("redirect_uri", REDIRECT)
            .append_pair("response_type", "code")
            .append_pair("scope", "openid profile api role")
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("response_mode", "query");
        let stop = |u: &Url| u.as_str().starts_with(REDIRECT);
        let mut land = s.follow(Request::get(auth.to_string()), stop).await?;
        if !land.stopped {
            let html = land.response.text();
            let mut f = web::form(&html, "")
                .filter(|f| f.get("__RequestVerificationToken").is_some())
                .ok_or_else(|| Error::Device("Wolf SmartSet: no login form (maintenance?)".into()))?;
            f.set("Input.Username", &self.cfg.username);
            f.set("Input.Password", &self.cfg.password);
            land = s.follow(f.request(&land.url)?, stop).await?;
            if !land.stopped {
                return Err(Error::Device(
                    "Wolf SmartSet: e-mail or password not accepted".into(),
                ));
            }
        }
        if web::param(&land.url, "state").as_deref() != Some(state.as_str()) {
            return Err(Error::Protocol("Wolf SmartSet: state mismatch".into()));
        }
        let code =
            web::param(&land.url, "code").ok_or_else(|| Error::Protocol("no authorization code".into()))?;
        let r = s
            .send(Request::post(format!("{BASE}/idsrv/connect/token")).form(&[
                ("client_id", CLIENT_ID),
                ("code", code.as_str()),
                ("redirect_uri", REDIRECT),
                ("code_verifier", verifier.as_str()),
                ("grant_type", "authorization_code"),
            ]))
            .await?;
        let v: Json = r.json()?;
        let t = v["access_token"]
            .as_str()
            .ok_or_else(|| Error::Protocol("no access token".into()))?
            .to_owned();
        let ttl = v["expires_in"].as_u64().unwrap_or(3600);
        self.token = Some((t.clone(), Instant::now(), ttl));
        self.portal = None;
        Ok(t)
    }

    async fn api(&mut self, cx: &DriverCx, method: &str, path: &str, body: Option<Json>) -> Result<Json> {
        for attempt in 0..2 {
            let t = self.login(cx).await?;
            let url = format!("{BASE}/portal/api/portal/{path}");
            let req = match (method, &body) {
                ("GET", _) => Request::get(url),
                (_, Some(b)) => Request::post(url).json(b),
                _ => Request::post(url),
            };
            let r = cx.http.send(req.bearer(&t)).await?;
            if r.status == 401 && attempt == 0 {
                self.token = None;
                continue;
            }
            if r.status == 429 {
                return Err(Error::Device("Wolf SmartSet: too many requests".into()));
            }
            let v: Json = serde_json::from_slice(&r.body).unwrap_or(Json::Null);
            if let Some(code) = v.get("ErrorCode").and_then(Json::as_i64) {
                if code == 1 && attempt == 0 {
                    self.portal = None;
                    continue;
                }
                return Err(Error::Device(format!(
                    "Wolf SmartSet: error {code} {}",
                    v.get("Message").and_then(Json::as_str).unwrap_or("")
                )));
            }
            r.check()?;
            return Ok(v);
        }
        Err(Error::Device("Wolf SmartSet refused the session".into()))
    }

    async fn ensure(&mut self, cx: &DriverCx) -> Result<(i64, i64, i64)> {
        self.login(cx).await?;
        let sid = match self.portal {
            Some((id, at)) if at.elapsed() < Duration::from_secs(60) => id,
            Some((id, _)) => {
                self.api(cx, "POST", "UpdateSession", Some(json!({"SessionId": id})))
                    .await?;
                self.portal = Some((id, Instant::now()));
                id
            }
            None => {
                let ts = jiff::Timestamp::now().strftime("%Y-%m-%d %H:%M:%S").to_string();
                let v = self
                    .api(cx, "POST", "CreateSession2", Some(json!({"Timestamp": ts})))
                    .await?;
                let id = v["BrowserSessionId"]
                    .as_i64()
                    .ok_or_else(|| Error::Protocol("no portal session".into()))?;
                self.portal = Some((id, Instant::now()));
                id
            }
        };
        let (sys, gw) = match self.system {
            Some(s) => s,
            None => {
                let l = self.api(cx, "GET", "GetSystemList", None).await?;
                let s = l
                    .get(0)
                    .and_then(|s| Some((s.get("Id")?.as_i64()?, s.get("GatewayId")?.as_i64()?)))
                    .ok_or_else(|| Error::Protocol("no system in the Wolf account".into()))?;
                self.system = Some(s);
                s
            }
        };
        Ok((sid, sys, gw))
    }

    async fn one_time_dhw(&mut self, cx: &DriverCx, on: bool) -> Result<()> {
        let (sid, sys, gw) = self.ensure(cx).await?;
        let body = json!({
            "WriteParameterValues": [{"ValueId": ONE_TIME_DHW, "Value": if on { "1" } else { "0" }, "ParameterName": "1x Warmwasser"}],
            "SystemId": sys, "GatewayId": gw, "BundleId": BUNDLE, "SessionId": sid,
        });
        self.api(cx, "POST", "WriteParameterValues", Some(body))
            .await
            .map(|_| ())
    }
}

#[async_trait]
impl Driver for Wolf {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Wolf".into(),
            model: "Heat pump (Wolf SmartSet)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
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
        self.ensure(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (sid, sys, gw) = self.ensure(cx).await?;
        let body = json!({
            "BundleId": BUNDLE, "IsSubBundle": false, "ValueIdList": [POWER, HOT_WATER, ONE_TIME_DHW],
            "GatewayId": gw, "SystemId": sys, "LastAccess": null, "GuiIdChanged": false, "SessionId": sid,
        });
        let v = self.api(cx, "POST", "GetParameterValues", Some(body)).await?;
        Ok(updates(&v, cx.now()))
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
                let on = matches!(s, SgReady::Recommended | SgReady::Forced);
                self.one_time_dhw(cx, on).await?;
            }
            (c, v) => return Err(Error::Unsupported(format!("{c} {v:?}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.one_time_dhw(cx, false).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_values() {
        let d = json!({"Values": [
            {"ValueId": 27004900001i64, "Value": "0.5", "State": 1},
            {"ValueId": 27000700001i64, "Value": "44.7", "State": 1},
            {"ValueId": 22004200000i64, "Value": "0", "State": 1}
        ]});
        let u = updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(500.0)));
        assert_eq!(u[1].value, Value::Temperature(Temperature::celsius(44.7)));
    }
}
