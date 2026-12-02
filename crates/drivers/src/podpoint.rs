//! Pod Point chargers through the Pod Point cloud (the app's API). Sign-in with the app's
//! e-mail and password at Google Identity Toolkit (Pod Point's Firebase project), then a
//! session at `mobile-api.pod-point.com` that names the user; the account's first pod is
//! used. The API reports the charging state of the connector but no power.
//!
//! Charging is allowed or blocked with the charge schedules of the unit: seven inactive
//! schedules let it charge at any time, seven active ones of one second a day block it.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PodPointConfig {
    pub username: String,
    pub password: String,
}

/// The web API key of the Pod Point app's Firebase project (public, part of the app).
const FIREBASE_KEY: &str = "AIzaSyCwhF8IOl_7qHXML0pOd5HmziYP46IZAGU";
const MOBILE: &str = "https://mobile-api.pod-point.com";
const API: &str = "https://mobile-api.pod-point.com/api3/v5";

pub struct PodPoint {
    cfg: PodPointConfig,
    token: Option<(String, String, Instant, u64)>,
    /// User id, PPID and unit id of the pod.
    pod: Option<(String, String, String)>,
}

/// Connected and charging from a connectivity status.
pub fn state(d: &Json) -> Option<(bool, bool)> {
    let s = d.pointer("/evses/0/connectors/0/chargingState")?.as_str()?;
    Some((
        matches!(s, "CHARGING" | "SUSPENDED_EV" | "SUSPENDED_EVSE"),
        s == "CHARGING",
    ))
}

/// Seven daily schedules of one second, active (blocking) or not.
pub fn schedules(active: bool) -> Json {
    let d: Vec<Json> = (1..=7)
        .map(|day| {
            json!({
                "start_day": day, "start_time": "00:00:00",
                "end_day": day, "end_time": "00:00:01",
                "status": {"is_active": active},
            })
        })
        .collect();
    json!({ "data": d })
}

fn text(v: &Json) -> Option<String> {
    match v {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

impl PodPoint {
    pub fn new(cfg: PodPointConfig) -> Self {
        Self {
            cfg,
            token: None,
            pod: None,
        }
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some((t, _, at, ttl)) = &self.token
            && at.elapsed() < Duration::from_secs(ttl.saturating_sub(60))
        {
            return Ok(t.clone());
        }
        let refreshed = match self.token.as_ref().map(|(_, r, _, _)| r.clone()) {
            Some(rt) => {
                let r = cx
                    .http
                    .send(
                        Request::post(format!(
                            "https://securetoken.googleapis.com/v1/token?key={FIREBASE_KEY}"
                        ))
                        .form(&[("grant_type", "refresh_token"), ("refresh_token", rt.as_str())]),
                    )
                    .await?;
                let v: Json = r.json().unwrap_or_default();
                match (v["id_token"].as_str(), v["refresh_token"].as_str()) {
                    (Some(i), Some(r)) => Some((i.to_owned(), r.to_owned(), text(&v["expires_in"]))),
                    _ => None,
                }
            }
            None => None,
        };
        let (id, rt, ttl) = match refreshed {
            Some(x) => x,
            None => {
                let r = cx
                    .http
                    .send(
                        Request::post(format!(
                            "https://www.googleapis.com/identitytoolkit/v3/relyingparty/verifyPassword?key={FIREBASE_KEY}"
                        ))
                        .json(&json!({
                            "email": self.cfg.username,
                            "password": self.cfg.password,
                            "returnSecureToken": true,
                        })),
                    )
                    .await?;
                if r.status != 200 {
                    return Err(Error::Device("Pod Point: e-mail or password not accepted".into()));
                }
                let v: Json = r.json()?;
                let id = v["idToken"]
                    .as_str()
                    .ok_or_else(|| Error::Protocol("no idToken".into()))?;
                (
                    id.to_owned(),
                    v["refreshToken"].as_str().unwrap_or_default().to_owned(),
                    text(&v["expiresIn"]),
                )
            }
        };
        let ttl = ttl.and_then(|s| s.parse().ok()).unwrap_or(3600);
        self.token = Some((id.clone(), rt, Instant::now(), ttl));
        Ok(id)
    }

    async fn call(&mut self, cx: &DriverCx, req: Request) -> Result<openhems_http::Response> {
        let t = self.token(cx).await?;
        let r = cx
            .http
            .send(
                req.bearer(&t)
                    .header("Content-type", "application/json; charset=UTF-8"),
            )
            .await?;
        if r.status == 401 {
            self.token = None;
        }
        r.check()?;
        Ok(r)
    }

    async fn pod(&mut self, cx: &DriverCx) -> Result<(String, String, String)> {
        if let Some(p) = &self.pod {
            return Ok(p.clone());
        }
        let body = json!({"email": self.cfg.username, "password": self.cfg.password});
        let s: Json = self
            .call(cx, Request::post(format!("{API}/sessions")).json(&body))
            .await?
            .json()?;
        let user = s
            .pointer("/sessions/user_id")
            .and_then(text)
            .ok_or_else(|| Error::Protocol("no user in the Pod Point session".into()))?;
        let p: Json = self
            .call(
                cx,
                Request::get(format!("{API}/users/{user}/pods?perpage=5&page=1")),
            )
            .await?
            .json()?;
        let pod = p
            .pointer("/pods/0")
            .ok_or_else(|| Error::Protocol("no charger in the Pod Point account".into()))?;
        let (Some(ppid), Some(unit)) = (pod.get("ppid").and_then(text), pod.get("unit_id").and_then(text))
        else {
            return Err(Error::Protocol("pod without ppid or unit".into()));
        };
        let out = (user, ppid, unit);
        self.pod = Some(out.clone());
        Ok(out)
    }

    async fn allow(&mut self, cx: &DriverCx, on: bool) -> Result<()> {
        let (_, _, unit) = self.pod(cx).await?;
        self.call(
            cx,
            Request::put(format!("{API}/units/{unit}/charge-schedules")).json(&schedules(!on)),
        )
        .await
        .map(|_| ())
    }
}

#[async_trait]
impl Driver for PodPoint {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Pod Point".into(),
            model: "Charger (Pod Point cloud)".into(),
            serial: self.pod.as_ref().map(|p| p.1.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::CurrentLimit),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.pod(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (_, ppid, _) = self.pod(cx).await?;
        let d: Json = self
            .call(
                cx,
                Request::get(format!("{MOBILE}/chargers/{ppid}/connectivity-status")),
            )
            .await?
            .json()?;
        let (connected, charging) = state(&d).ok_or_else(|| Error::Protocol("no connector state".into()))?;
        let now = cx.now();
        Ok(vec![
            ChannelUpdate::new("charger", Channel::VehicleConnected, Value::Bool(connected), now),
            ChannelUpdate::new("charger", Channel::Active, Value::Bool(charging), now),
        ])
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let on = match control {
            Control::Switch => value.as_bool().unwrap_or(false),
            Control::CurrentLimit => value.as_current().is_some_and(|a| a.a() >= 6.0),
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.allow(cx, on).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.allow(cx, true).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_connector() {
        let d: Json = serde_json::from_str(
            r#"{"ppid":"PSL-1","evses":[{"id":1,"connectors":[{"id":1,"door":"A","chargingState":"SUSPENDED_EV"}]}]}"#,
        )
        .unwrap();
        assert_eq!(state(&d), Some((true, false)));
        assert_eq!(schedules(true)["data"].as_array().unwrap().len(), 7);
    }
}
