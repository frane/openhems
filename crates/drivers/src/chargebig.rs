//! chargeBIG charge points (car parks, workplaces) through the chargeBIG cloud, signed in
//! as the charging user. `POST /v1/auth/charger-user/login` (e-mail, password) returns a
//! bearer token; `GET /v1/charging-processes/active` lists the running sessions with
//! `chargePointCode` and `chargingProcessDto` (`id`, `chargingStatus`,
//! `chargingActivePowerKW`, `chargedAmountCorrectedKWh`). A session is paused and resumed
//! with `POST /v1/charging-processes/<id>/pause` and `/resume`. Starting a session needs a
//! payment method and stays with the chargeBIG app.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChargebigConfig {
    pub username: String,
    pub password: String,
    /// Code of the charge point; any active session of the account when empty.
    #[serde(default)]
    pub charge_point: String,
}

const API: &str = "https://carica.chargebig.com";
const ORIGIN: &str = "https://app.carica.chargebig.com";

pub struct Chargebig {
    cfg: ChargebigConfig,
    token: Option<String>,
    process: Option<i64>,
}

/// The session of the charge point among the active ones.
pub fn session<'a>(list: &'a Json, code: &str) -> Option<&'a Json> {
    list.as_array()?
        .iter()
        .find(|s| code.is_empty() || s.get("chargePointCode").and_then(Json::as_str) == Some(code))
}

/// Channel updates from a session (or none: no vehicle charging).
pub fn updates(s: Option<&Json>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let p = s.and_then(|s| s.get("chargingProcessDto"));
    let kw = p
        .and_then(|p| p.get("chargingActivePowerKW"))
        .and_then(Json::as_f64)
        .unwrap_or(0.0);
    let status = p
        .and_then(|p| p.get("chargingStatus"))
        .and_then(Json::as_str)
        .unwrap_or("");
    vec![
        ChannelUpdate::new(
            "charger",
            Channel::Power,
            Value::Power(Power::watts(kw * 1000.0)),
            now,
        ),
        ChannelUpdate::new(
            "charger",
            Channel::VehicleConnected,
            Value::Bool(p.is_some()),
            now,
        ),
        ChannelUpdate::new("charger", Channel::Active, Value::Bool(status == "CHARGING"), now),
    ]
}

impl Chargebig {
    pub fn new(cfg: ChargebigConfig) -> Self {
        Self {
            cfg,
            token: None,
            process: None,
        }
    }

    fn headers(r: Request) -> Request {
        r.header("Accept", "*/*")
            .header("Origin", ORIGIN)
            .header("Referer", format!("{ORIGIN}/"))
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(t) = &self.token {
            return Ok(t.clone());
        }
        let body = json!({"email": self.cfg.username, "password": self.cfg.password, "fireBaseId": "", "language": "en"});
        let r = cx
            .http
            .send(Self::headers(
                Request::post(format!("{API}/v1/auth/charger-user/login")).json(&body),
            ))
            .await?;
        if (400..500).contains(&r.status) {
            return Err(Error::Device("chargeBIG: e-mail or password not accepted".into()));
        }
        r.check()?;
        let v: Json = r.json()?;
        let t = v["accessToken"]
            .as_str()
            .ok_or_else(|| Error::Protocol("no access token".into()))?
            .to_owned();
        self.token = Some(t.clone());
        Ok(t)
    }

    async fn call(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<openhems_http::Response> {
        for _ in 0..2 {
            let t = self.login(cx).await?;
            let r = cx.http.send(Self::headers(make()).bearer(&t)).await?;
            if r.status == 401 {
                self.token = None;
                continue;
            }
            if let Some(a) = r.header("accesstoken") {
                self.token = Some(a.to_owned());
            }
            r.check()?;
            return Ok(r);
        }
        Err(Error::Device("chargeBIG refused the token".into()))
    }
}

#[async_trait]
impl Driver for Chargebig {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "chargeBIG".into(),
            model: "Charge point (chargeBIG cloud)".into(),
            serial: (!self.cfg.charge_point.is_empty()).then(|| self.cfg.charge_point.clone()),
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
        self.login(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = self
            .call(cx, || Request::get(format!("{API}/v1/charging-processes/active")))
            .await?;
        let list: Json = if r.body.is_empty() {
            Json::Array(Vec::new())
        } else {
            r.json()?
        };
        let s = session(&list, &self.cfg.charge_point);
        self.process = s
            .and_then(|s| s.pointer("/chargingProcessDto/id"))
            .and_then(Json::as_i64);
        Ok(updates(s, cx.now()))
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
        let Some(id) = self.process else {
            return Err(Error::Device("no charging session at the charge point".into()));
        };
        let what = if on { "resume" } else { "pause" };
        self.call(cx, || {
            Request::post(format!("{API}/v1/charging-processes/{id}/{what}"))
        })
        .await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if let Some(id) = self.process {
            self.call(cx, || {
                Request::post(format!("{API}/v1/charging-processes/{id}/resume"))
            })
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_active_session() {
        let l = json!([{"chargePointCode": "CB-1", "chargingProcessDto": {"id": 7, "chargingStatus": "CHARGING", "chargingActivePowerKW": 7.2}}]);
        let u = updates(session(&l, "CB-1"), jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(7200.0)));
        assert_eq!(u[2].value, Value::Bool(true));
        assert!(session(&l, "other").is_none());
    }
}
