//! Ohme chargers (Home Pro, ePod, Go) through the Ohme cloud. Sign-in with the app's
//! e-mail and password at Google Identity Toolkit (Ohme's Firebase project), then
//! `api.ohme.io` with `Authorization: Firebase <id token>`. The charger sets the current
//! itself; openHEMS charges at full power ("max charge") or stops.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OhmeConfig {
    pub username: String,
    pub password: String,
}

/// The web API key of the Ohme app's Firebase project (public, part of the app).
const FIREBASE_KEY: &str = "AIzaSyC8ZeZngm33tpOXLpbXeKfwtyZ1WrkbdBY";
const API: &str = "https://api.ohme.io";

pub struct Ohme {
    cfg: OhmeConfig,
    token: Option<(String, String, Instant)>,
    serial: Option<String>,
    session: Option<String>,
}

/// Channel updates from the active charge session.
pub fn updates(s: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
    let w = s.pointer("/power/watt").and_then(Json::as_f64).unwrap_or(0.0);
    push(Channel::Power, Value::Power(Power::watts(w)));
    let mode = s.get("mode").and_then(Json::as_str).unwrap_or("");
    push(Channel::VehicleConnected, Value::Bool(mode != "DISCONNECTED"));
    push(Channel::Active, Value::Bool(w > 0.0));
    out
}

impl Ohme {
    pub fn new(cfg: OhmeConfig) -> Self {
        Self {
            cfg,
            token: None,
            serial: None,
            session: None,
        }
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some((t, _, at)) = &self.token
            && at.elapsed() < Duration::from_secs(45 * 60)
        {
            return Ok(t.clone());
        }
        let refresh = self.token.as_ref().map(|(_, r, _)| r.clone());
        let r = match refresh {
            Some(rt) => {
                let r = cx
                    .http
                    .send(
                        Request::post(format!(
                            "https://securetoken.googleapis.com/v1/token?key={FIREBASE_KEY}"
                        ))
                        .form(&[("grantType", "refresh_token"), ("refreshToken", rt.as_str())]),
                    )
                    .await?;
                let v: Json = r.json()?;
                (
                    v["id_token"].as_str().map(str::to_owned),
                    v["refresh_token"].as_str().map(str::to_owned),
                )
            }
            None => (None, None),
        };
        let (id, rt) = match r {
            (Some(id), Some(rt)) => (id, rt),
            _ => {
                let r = cx
                    .http
                    .send(
                        Request::post(format!(
                            "https://www.googleapis.com/identitytoolkit/v3/relyingparty/verifyPassword?key={FIREBASE_KEY}"
                        ))
                        .form(&[
                            ("email", self.cfg.username.as_str()),
                            ("password", self.cfg.password.as_str()),
                            ("returnSecureToken", "true"),
                        ]),
                    )
                    .await?;
                if r.status != 200 {
                    return Err(Error::Device("Ohme: e-mail or password not accepted".into()));
                }
                let v: Json = r.json()?;
                let id = v["idToken"]
                    .as_str()
                    .ok_or_else(|| Error::Protocol("no idToken".into()))?;
                let rt = v["refreshToken"].as_str().unwrap_or_default();
                (id.to_owned(), rt.to_owned())
            }
        };
        self.token = Some((id.clone(), rt, Instant::now()));
        Ok(id)
    }

    async fn call(&mut self, cx: &DriverCx, req: Request) -> Result<openhems_http::Response> {
        let t = self.token(cx).await?;
        let r = cx
            .http
            .send(
                req.header("Authorization", format!("Firebase {t}"))
                    .header("Content-Type", "application/json"),
            )
            .await?;
        if r.status == 401 {
            self.token = None;
        }
        r.check()?;
        Ok(r)
    }

    async fn serial(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(s) = &self.serial {
            return Ok(s.clone());
        }
        let v: Json = self
            .call(cx, Request::get(format!("{API}/v1/users/me/account")))
            .await?
            .json()?;
        let s = v
            .pointer("/chargeDevices/0/id")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("no charger in the Ohme account".into()))?
            .to_owned();
        self.serial = Some(s.clone());
        Ok(s)
    }

    async fn charge_session(&mut self, cx: &DriverCx) -> Result<Json> {
        let v: Json = self
            .call(cx, Request::get(format!("{API}/v1/chargeSessions")))
            .await?
            .json()?;
        let s = v
            .get(0)
            .cloned()
            .ok_or_else(|| Error::Protocol("no charge session".into()))?;
        self.session = s.get("sessionId").and_then(Json::as_str).map(str::to_owned);
        Ok(s)
    }
}

#[async_trait]
impl Driver for Ohme {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Ohme".into(),
            model: "Charger (Ohme cloud)".into(),
            serial: self.serial.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::CurrentLimit),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.serial(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        Ok(updates(&self.charge_session(cx).await?, cx.now()))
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
        let serial = self.serial(cx).await?;
        let id = self.session.clone().unwrap_or_else(|| serial.clone());
        if on {
            self.call(cx, Request::post(format!("{API}/v1/chargeSessions/{id}/resume")))
                .await?;
            self.call(
                cx,
                Request::put(format!(
                    "{API}/v2/charge-devices/{serial}/charge-sessions/active/{serial}/max-charge?enabled=true"
                )),
            )
            .await?;
        } else {
            self.call(cx, Request::post(format!("{API}/v1/chargeSessions/{id}/stop")))
                .await?;
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        // Back to Ohme's own smart charging.
        let serial = self.serial(cx).await?;
        self.call(
            cx,
            Request::put(format!(
                "{API}/v2/charge-devices/{serial}/charge-sessions/active/{serial}/max-charge?enabled=false"
            )),
        )
        .await
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_session() {
        let s: Json = serde_json::from_str(r#"{"mode":"MAX_CHARGE","power":{"watt":7100}}"#).unwrap();
        let u = updates(&s, jiff::Timestamp::UNIX_EPOCH);
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(7100.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Active && x.value == Value::Bool(true))
        );
        let d: Json = serde_json::from_str(r#"{"mode":"DISCONNECTED"}"#).unwrap();
        let u = updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::VehicleConnected && x.value == Value::Bool(false))
        );
    }
}
