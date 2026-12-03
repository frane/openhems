//! Sense home energy monitors through the Sense cloud (`https://api.sense.com/apiservice/api/v1/`).
//! Every request carries `x-sense-device-id` (an ID the client picks).
//!
//! `POST authenticate` (form `email`, `password`) answers `access_token`, `user_id`,
//! `refresh_token` and `monitors[0].id`; accounts with two-factor sign-in answer 401 with an
//! `mfa_token` instead. `POST renew` (`user_id`, `refresh_token`) gives a new access token.
//! `GET app/<monitor>/realtime_update` with `Authorization: bearer <token>` answers the live
//! values on monitor software 1.64 and later: `w` (household consumption, W) and `solar_w`
//! (W).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const API: &str = "https://api.sense.com/apiservice/api/v1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SenseConfig {
    pub username: String,
    pub password: String,
}

pub struct Sense {
    cfg: SenseConfig,
    device_id: String,
    token: Option<String>,
    user_id: String,
    refresh: String,
    monitor: String,
}

/// Channel updates from a realtime update.
pub fn updates(d: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    if let Some(w) = d.get("w").and_then(Json::as_f64) {
        out.push(ChannelUpdate::new(
            "house",
            Channel::Power,
            Value::Power(Power::watts(w)),
            now,
        ));
    }
    if let Some(w) = d.get("solar_w").and_then(Json::as_f64) {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        ));
    }
    out
}

impl Sense {
    pub fn new(cfg: SenseConfig) -> Self {
        let device_id = (0..16).map(|_| format!("{:02x}", rand::random::<u8>())).collect();
        Self {
            cfg,
            device_id,
            token: None,
            user_id: String::new(),
            refresh: String::new(),
            monitor: String::new(),
        }
    }

    fn keep(&mut self, v: &Json) -> Result<()> {
        let s = |k: &str| v.get(k).and_then(Json::as_str).map(str::to_string);
        self.token = Some(s("access_token").ok_or_else(|| Error::Protocol("Sense: no token".into()))?);
        if let Some(u) = v.get("user_id") {
            self.user_id = match u {
                Json::Number(n) => n.to_string(),
                Json::String(s) => s.clone(),
                _ => String::new(),
            };
        }
        if let Some(r) = s("refresh_token") {
            self.refresh = r;
        }
        if let Some(m) = v.pointer("/monitors/0/id") {
            self.monitor = match m {
                Json::Number(n) => n.to_string(),
                Json::String(s) => s.clone(),
                _ => String::new(),
            };
        }
        Ok(())
    }

    async fn sign_in(&mut self, cx: &DriverCx) -> Result<()> {
        if !self.refresh.is_empty() {
            let r = cx
                .http
                .send(
                    Request::post(format!("{API}/renew"))
                        .header("x-sense-device-id", self.device_id.clone())
                        .form(&[
                            ("user_id", self.user_id.as_str()),
                            ("refresh_token", self.refresh.as_str()),
                        ]),
                )
                .await?;
            if r.status == 200 {
                return self.keep(&r.json()?);
            }
        }
        let r = cx
            .http
            .send(
                Request::post(format!("{API}/authenticate"))
                    .header("x-sense-device-id", self.device_id.clone())
                    .form(&[
                        ("email", self.cfg.username.as_str()),
                        ("password", self.cfg.password.as_str()),
                    ]),
            )
            .await?;
        if r.status == 401 {
            let v: Json = serde_json::from_slice(&r.body).unwrap_or(Json::Null);
            if v.get("mfa_token").is_some() {
                return Err(Error::Config(
                    "Sense: the account asks for a second sign-in step; switch it off for this account"
                        .into(),
                ));
            }
            return Err(Error::Config("Sense: e-mail or password refused".into()));
        }
        r.check()?;
        self.keep(&r.json()?)
    }
}

#[async_trait]
impl Driver for Sense {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Sense".into(),
            model: "Home energy monitor (Sense cloud)".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "house".into(),
                    kind: AssetKind::Meter,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.sign_in(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        for attempt in 0..2 {
            if self.token.is_none() {
                self.sign_in(cx).await?;
            }
            let r = cx
                .http
                .send(
                    Request::get(format!("{API}/app/{}/realtime_update", self.monitor))
                        .header("x-sense-device-id", self.device_id.clone())
                        .header(
                            "Authorization",
                            format!("bearer {}", self.token.clone().unwrap_or_default()),
                        ),
                )
                .await?;
            if r.status == 401 && attempt == 0 {
                self.token = None;
                continue;
            }
            r.check()?;
            return Ok(updates(&r.json()?, cx.now()));
        }
        Err(Error::Config("Sense: sign-in expired".into()))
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
    fn reads_the_realtime_update() {
        let u = updates(
            &serde_json::json!({"w": 812.5, "solar_w": 2400}),
            jiff::Timestamp::UNIX_EPOCH,
        );
        assert_eq!(u[0].value, Value::Power(Power::watts(812.5)));
        assert_eq!(u[1].value, Value::Power(Power::watts(-2400.0)));
    }
}
