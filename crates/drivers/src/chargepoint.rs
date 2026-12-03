//! ChargePoint Home Flex through the ChargePoint cloud.
//!
//! `POST https://discovery.chargepoint.com/discovery/v3/globalconfig` with `{username}`
//! answers the region and the endpoints of the account (`endPoints.<name>.value`). The
//! session is the `coulomb_sess` cookie: from `POST <sso>/v1/user/login` with
//! `{username, password}`, or copied from a signed-in browser when the login is blocked by
//! a bot check. Requests carry the cookie and the headers `cp-session-type:
//! CP_SESSION_TOKEN`, `cp-session-token` and `cp-region`; answers may renew the cookie.
//!
//! `GET <accounts>/v1/driver/profile/user` gives `user.userId`;
//! `GET <hcpo_hcm>/api/v1/configuration/users/<user>/chargers` the chargers (`data[].id`);
//! `.../chargers/<id>/status` `isPluggedIn`, `chargingStatus` and
//! `chargeAmperageSettings {chargeLimit, possibleChargeLimit}`.
//! `POST <mapcache>/v2` with `{"user_status": {"mfhs": {}}}` answers the running session
//! (`user_status.charging {sessionId, stations[].deviceId}`), and
//! `POST <internal_api_gateway>/driver-bff/v1/sessions/<session>` its `charging_status`
//! with `power_kw`, `energy_kwh` and `outlet_number`.
//! `PUT <hcpo_hcm>/api/v1/configuration/chargers/<id>/charge-amperage-limit` with
//! `{chargeAmperageLimit}` sets the limit; `POST <accounts>/v1/driver/station/startsession`
//! (`{deviceId}`) and `.../stopSession` (`{deviceId, portNumber, sessionId}`) answer an
//! `ackId` that `.../station/session/ack` confirms with status 200.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Current, Power};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const DISCOVERY: &str = "https://discovery.chargepoint.com/discovery/v3/globalconfig";
const COOKIE: &str = "coulomb_sess";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChargePointConfig {
    /// ChargePoint account (user name or e-mail).
    pub username: String,
    #[serde(default)]
    pub password: Option<String>,
    /// The `coulomb_sess` cookie of a signed-in browser, when the password login is blocked.
    #[serde(default)]
    pub token: Option<String>,
    /// Charger id (first charger of the account when empty).
    #[serde(default)]
    pub charger: Option<String>,
}

/// Endpoints of the account's region.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Endpoints {
    pub region: String,
    pub sso: String,
    pub accounts: String,
    pub hcm: String,
    pub mapcache: String,
    pub gateway: String,
}

pub fn endpoints(config: &Json) -> Option<Endpoints> {
    let e = config.get("endPoints")?;
    let get = |k: &str| -> Option<String> {
        let v = e.get(k)?;
        let s = v.get("value").unwrap_or(v).as_str()?;
        Some(s.trim_end_matches('/').to_owned())
    };
    Some(Endpoints {
        region: config
            .get("region")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned(),
        sso: get("sso_endpoint")?,
        accounts: get("accounts_endpoint")?,
        hcm: get("hcpo_hcm_endpoint")?,
        mapcache: get("mapcache_endpoint")?,
        gateway: get("internal_api_gateway_endpoint")?,
    })
}

/// The `coulomb_sess` value of a `Set-Cookie` header.
pub fn session_cookie(set_cookie: &str) -> Option<String> {
    set_cookie
        .split(';')
        .find_map(|p| p.trim().strip_prefix("coulomb_sess="))
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// Largest offered limit at or below `amps` (the smallest offered when all are higher).
pub fn pick_limit(possible: &[i64], amps: f64) -> Option<i64> {
    possible
        .iter()
        .copied()
        .filter(|l| (*l as f64) <= amps + 1e-9)
        .max()
        .or_else(|| possible.iter().copied().min())
}

/// The running session at this charger: (session id, outlet).
pub fn running_session(user_status: &Json, charger: &str) -> Option<i64> {
    let c = user_status.pointer("/user_status/charging")?;
    let here = c
        .get("stations")
        .and_then(Json::as_array)?
        .iter()
        .any(|s| s.get("deviceId").map(id_text).as_deref() == Some(charger));
    here.then(|| c.get("sessionId").and_then(Json::as_i64)).flatten()
}

fn id_text(v: &Json) -> String {
    match v {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub struct ChargePoint {
    cfg: ChargePointConfig,
    ep: Option<Endpoints>,
    token: Option<String>,
    user: Option<i64>,
    charger: Option<String>,
    possible: Vec<i64>,
    session: Option<(i64, i64)>,
}

impl ChargePoint {
    pub fn new(cfg: ChargePointConfig) -> Self {
        let token = cfg
            .token
            .clone()
            .filter(|t| !t.trim().is_empty())
            .map(|t| t.trim().to_owned());
        let charger = cfg
            .charger
            .clone()
            .filter(|c| !c.trim().is_empty())
            .map(|c| c.trim().to_owned());
        Self {
            cfg,
            ep: None,
            token,
            user: None,
            charger,
            possible: Vec::new(),
            session: None,
        }
    }

    fn ep(&self) -> Result<&Endpoints> {
        self.ep
            .as_ref()
            .ok_or_else(|| Error::Protocol("ChargePoint: not connected".into()))
    }

    fn req(&self, r: Request) -> Request {
        let r = r.header("User-Agent", "openhems");
        let (Some(t), Some(ep)) = (&self.token, &self.ep) else {
            return r;
        };
        r.header("Cookie", format!("{COOKIE}={t}"))
            .header("cp-session-type", "CP_SESSION_TOKEN")
            .header("cp-session-token", t.as_str())
            .header("cp-region", ep.region.as_str())
    }

    async fn send(&mut self, cx: &DriverCx, r: Request) -> Result<Response> {
        let r = cx.http.send(self.req(r)).await?;
        if let Some(t) = r.header("set-cookie").and_then(session_cookie) {
            self.token = Some(t);
        }
        match r.status {
            401 => Err(Error::Device(
                "ChargePoint: session expired, sign in again".into(),
            )),
            403 => Err(Error::Device(
                "ChargePoint: blocked by the bot check, enter the coulomb_sess cookie of a signed-in browser"
                    .into(),
            )),
            _ => {
                r.check()?;
                Ok(r)
            }
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        let ep = self.ep()?.clone();
        let Some(pw) = self.cfg.password.clone().filter(|p| !p.is_empty()) else {
            return Err(Error::Config("password or session cookie needed".into()));
        };
        let r = cx
            .http
            .send(
                Request::post(format!("{}/v1/user/login", ep.sso))
                    .header("User-Agent", "openhems")
                    .json(&json!({"username": self.cfg.username.trim(), "password": pw})),
            )
            .await?;
        if r.status == 403 {
            return Err(Error::Device(
                "ChargePoint: login blocked by the bot check, enter the coulomb_sess cookie of a signed-in browser"
                    .into(),
            ));
        }
        r.check()?;
        self.token = r.header("set-cookie").and_then(session_cookie);
        if self.token.is_none() {
            return Err(Error::Device("ChargePoint: login answered no session".into()));
        }
        Ok(())
    }

    async fn charger_id(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(c) = &self.charger {
            return Ok(c.clone());
        }
        let ep = self.ep()?.clone();
        let user = self
            .user
            .ok_or_else(|| Error::Protocol("ChargePoint: no user".into()))?;
        let r = self
            .send(
                cx,
                Request::get(format!("{}/api/v1/configuration/users/{user}/chargers", ep.hcm)),
            )
            .await?;
        let v: Json = r.json()?;
        let id = v
            .pointer("/data/0/id")
            .map(id_text)
            .ok_or_else(|| Error::Device("ChargePoint: no home charger on this account".into()))?;
        self.charger = Some(id.clone());
        Ok(id)
    }

    async fn command(&mut self, cx: &DriverCx, path: &str, body: Json, action: &str) -> Result<()> {
        let acc = self.ep()?.accounts.clone();
        let r = self
            .send(
                cx,
                Request::post(format!("{acc}/v1/driver/station/{path}")).json(&body),
            )
            .await?;
        let v: Json = r.json()?;
        let ack = v.get("ackId").cloned().unwrap_or(Json::Null);
        for _ in 0..10 {
            let r = cx
                .http
                .send(
                    self.req(
                        Request::post(format!("{acc}/v1/driver/station/session/ack"))
                            .json(&json!({"ackId": ack, "action": action})),
                    ),
                )
                .await?;
            if r.status == 200 {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        Err(Error::Device(format!("ChargePoint: {action} not confirmed")))
    }
}

#[async_trait]
impl Driver for ChargePoint {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "ChargePoint".into(),
            model: "Home Flex (cloud)".into(),
            serial: self.charger.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::CurrentLimit),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let r = cx
            .http
            .send(
                Request::post(DISCOVERY)
                    .header("User-Agent", "openhems")
                    .json(&json!({"username": self.cfg.username.trim()})),
            )
            .await?;
        r.check()?;
        let config: Json = r.json()?;
        self.ep =
            Some(endpoints(&config).ok_or_else(|| Error::Protocol("ChargePoint: no endpoints".into()))?);
        if self.token.is_none() {
            self.login(cx).await?;
        }
        let acc = self.ep()?.accounts.clone();
        let r = self
            .send(cx, Request::get(format!("{acc}/v1/driver/profile/user")))
            .await?;
        let v: Json = r.json()?;
        self.user = v.pointer("/user/userId").and_then(Json::as_i64);
        self.charger_id(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let ep = self.ep()?.clone();
        let user = self
            .user
            .ok_or_else(|| Error::Protocol("ChargePoint: no user".into()))?;
        let id = self.charger_id(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        let st: Json = self
            .send(
                cx,
                Request::get(format!(
                    "{}/api/v1/configuration/users/{user}/chargers/{id}/status",
                    ep.hcm
                )),
            )
            .await?
            .json()?;
        if let Some(p) = st.get("isPluggedIn").and_then(Json::as_bool) {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::VehicleConnected,
                Value::Bool(p),
                now,
            ));
        }
        if let Some(s) = st.get("chargingStatus").and_then(Json::as_str) {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::Status,
                Value::Text(s.to_owned()),
                now,
            ));
        }
        self.possible = st
            .pointer("/chargeAmperageSettings/possibleChargeLimit")
            .and_then(Json::as_array)
            .map(|a| a.iter().filter_map(Json::as_i64).collect())
            .unwrap_or_default();

        let us: Json = self
            .send(
                cx,
                Request::post(format!("{}/v2", ep.mapcache)).json(&json!({"user_status": {"mfhs": {}}})),
            )
            .await?
            .json()?;
        self.session = None;
        let mut watts = 0.0;
        if let Some(sid) = running_session(&us, &id) {
            let s: Json = self
                .send(
                    cx,
                    Request::post(format!("{}/driver-bff/v1/sessions/{sid}", ep.gateway))
                        .json(&json!({"charging_status": {"session_id": sid, "mfhs": []}})),
                )
                .await?
                .json()?;
            let cs = s.get("charging_status").cloned().unwrap_or(Json::Null);
            watts = cs.get("power_kw").and_then(Json::as_f64).unwrap_or(0.0) * 1000.0;
            let outlet = cs.get("outlet_number").and_then(Json::as_i64).unwrap_or(1);
            self.session = Some((sid, outlet));
        }
        out.push(ChannelUpdate::new(
            "charger",
            Channel::Power,
            Value::Power(Power::watts(watts)),
            now,
        ));
        out.push(ChannelUpdate::new(
            "charger",
            Channel::Active,
            Value::Bool(watts > 0.0),
            now,
        ));
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let id = self.charger_id(cx).await?;
        let device: Json = id
            .parse::<i64>()
            .map(Json::from)
            .unwrap_or_else(|_| Json::from(id.clone()));
        let on = match c {
            Control::Switch => v.as_bool().unwrap_or(false),
            Control::CurrentLimit => {
                let amps = v.as_current().map(|a| a.a()).unwrap_or(0.0);
                if amps >= 6.0 {
                    let limit = pick_limit(&self.possible, amps).unwrap_or(amps.round() as i64);
                    let hcm = self.ep()?.hcm.clone();
                    self.send(
                        cx,
                        Request::put(format!(
                            "{hcm}/api/v1/configuration/chargers/{id}/charge-amperage-limit"
                        ))
                        .json(&json!({"chargeAmperageLimit": limit})),
                    )
                    .await?;
                    if self.session.is_none() {
                        self.command(cx, "startsession", json!({"deviceId": device}), "start_session")
                            .await?;
                    }
                    return Ok(ApplyOutcome::Applied {
                        read_back: Some(Value::Current(Current::amps(limit as f64))),
                    });
                }
                false
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        match (on, self.session) {
            (true, None) => {
                self.command(cx, "startsession", json!({"deviceId": device}), "start_session")
                    .await?
            }
            (false, Some((sid, outlet))) => {
                self.command(
                    cx,
                    "stopSession",
                    json!({"deviceId": device, "portNumber": outlet, "sessionId": sid}),
                    "stop_session",
                )
                .await?
            }
            _ => {}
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
    fn parsing() {
        let cfg = json!({"region": "NA-US", "endPoints": {
            "sso_endpoint": {"value": "https://sso.example/"},
            "accounts_endpoint": {"value": "https://account.example/"},
            "hcpo_hcm_endpoint": {"value": "https://hcm.example/"},
            "mapcache_endpoint": {"value": "https://mc.example/map-prod/"},
            "internal_api_gateway_endpoint": {"value": "https://gw.example/"}
        }});
        let e = endpoints(&cfg).unwrap();
        assert_eq!(e.mapcache, "https://mc.example/map-prod");
        assert_eq!(e.region, "NA-US");
        assert_eq!(
            session_cookie("coulomb_sess=abc%3D; Max-Age=7200; Path=/; Domain=.chargepoint.com").as_deref(),
            Some("abc%3D")
        );
        assert_eq!(pick_limit(&[8, 16, 24, 32], 20.0), Some(16));
        assert_eq!(pick_limit(&[8, 16], 6.0), Some(8));
        let us = json!({"user_status": {"charging": {"sessionId": 42, "state": "in_use",
            "stations": [{"deviceId": 1234, "name": "Home"}]}}});
        assert_eq!(running_session(&us, "1234"), Some(42));
        assert_eq!(running_session(&us, "99"), None);
        assert_eq!(running_session(&json!({"user_status": {}}), "1234"), None);
    }
}
