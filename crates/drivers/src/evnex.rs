//! Evnex wallboxes through the Evnex cloud (`https://client-api.evnex.io`). The app signs in
//! to an Amazon Cognito user pool (SRP, see [`crate::cognito`]); requests carry the access
//! token as `Authorization` header (without a scheme).
//!
//! `GET /v2/apps/user` answers `data.organisations[].id`;
//! `GET /v2/apps/organisations/<org>/charge-points` lists `data.items[].id`;
//! `GET /charge-points/<id>` answers `data.attributes.connectors[]` with `ocppStatus`
//! (`AVAILABLE`, `PREPARING`, `CHARGING`, `SUSPENDED_EV`, ...) and `meter` (`power` in W,
//! `register` in Wh). `PUT /v2/apps/charge-points/<id>/load-management` with
//! `{chargingProfilePeriods: [{limit, start: 0}], enabled, units: "A", duration}` limits the
//! current; `enabled: false` removes the limit.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const API: &str = "https://client-api.evnex.io";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvnexConfig {
    pub user: String,
    pub password: String,
    /// Charge point ID; empty takes the first of the account.
    #[serde(default)]
    pub charger_id: String,
    #[serde(default = "client_id")]
    pub client_id: String,
    #[serde(default = "pool_id")]
    pub user_pool_id: String,
}

fn client_id() -> String {
    "rol3lsv2vg41783550i18r7vi".into()
}

fn pool_id() -> String {
    "ap-southeast-2_zWnqo6ASv".into()
}

pub struct Evnex {
    cfg: EvnexConfig,
    tokens: crate::cognito::Tokens,
    expires_at: i64,
    charger: String,
    limited: bool,
}

/// Channel updates from a charge point detail answer (connector 1).
pub fn updates(d: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let Some(c) = d.pointer("/data/attributes/connectors/0") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let status = c.get("ocppStatus").and_then(Json::as_str).unwrap_or("");
    if !status.is_empty() {
        out.push(ChannelUpdate::new(
            "charger",
            Channel::VehicleConnected,
            Value::Bool(!matches!(
                status,
                "AVAILABLE" | "UNAVAILABLE" | "FAULTED" | "RESERVED"
            )),
            now,
        ));
        out.push(ChannelUpdate::new(
            "charger",
            Channel::Active,
            Value::Bool(status == "CHARGING"),
            now,
        ));
    }
    if let Some(w) = c.pointer("/meter/power").and_then(Json::as_f64) {
        let w = if status == "CHARGING" { w } else { 0.0 };
        out.push(ChannelUpdate::new(
            "charger",
            Channel::Power,
            Value::Power(Power::watts(w)),
            now,
        ));
    }
    if let Some(wh) = c.pointer("/meter/register").and_then(Json::as_f64) {
        out.push(ChannelUpdate::new(
            "charger",
            Channel::EnergyIn,
            Value::Energy(Energy::wh(wh)),
            now,
        ));
    }
    out
}

impl Evnex {
    pub fn new(cfg: EvnexConfig) -> Self {
        Self {
            cfg,
            tokens: Default::default(),
            expires_at: 0,
            charger: String::new(),
            limited: false,
        }
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        let now = cx.now().as_second();
        if !self.tokens.access.is_empty() && now < self.expires_at - 60 {
            return Ok(self.tokens.access.clone());
        }
        let refreshed = if self.tokens.refresh.is_empty() {
            None
        } else {
            crate::cognito::refresh(
                cx.http.as_ref(),
                &self.cfg.user_pool_id,
                &self.cfg.client_id,
                &self.tokens.refresh,
            )
            .await
            .ok()
        };
        let t = match refreshed {
            Some(t) => t,
            None => {
                crate::cognito::sign_in(
                    cx.http.as_ref(),
                    &self.cfg.user_pool_id,
                    &self.cfg.client_id,
                    None,
                    &self.cfg.user,
                    &self.cfg.password,
                    cx.now(),
                )
                .await?
            }
        };
        self.expires_at = now + t.expires_in;
        self.tokens = t;
        Ok(self.tokens.access.clone())
    }

    async fn call(&mut self, cx: &DriverCx, r: Request) -> Result<Json> {
        let t = self.token(cx).await?;
        let r = cx
            .http
            .send(r.header("Authorization", t).header("Accept", "application/json"))
            .await?;
        if r.status == 401 {
            self.tokens.access.clear();
        }
        r.check()?;
        Ok(serde_json::from_slice(&r.body).unwrap_or(Json::Null))
    }

    async fn limit(&mut self, cx: &DriverCx, amps: Option<f64>) -> Result<()> {
        let body = match amps {
            Some(a) => {
                json!({"chargingProfilePeriods": [{"limit": a.round() as i64, "start": 0}], "enabled": true, "units": "A", "duration": 86400})
            }
            None => {
                json!({"chargingProfilePeriods": [{"limit": 32, "start": 0}], "enabled": false, "units": "A", "duration": 86400})
            }
        };
        let url = format!("{API}/v2/apps/charge-points/{}/load-management", self.charger);
        self.call(cx, Request::put(url).json(&body)).await.map(|_| ())
    }
}

#[async_trait]
impl Driver for Evnex {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Evnex".into(),
            model: "Wallbox (Evnex cloud)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::CurrentLimit),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.charger = self.cfg.charger_id.trim().to_string();
        if self.charger.is_empty() {
            let u = self.call(cx, Request::get(format!("{API}/v2/apps/user"))).await?;
            let org = u
                .pointer("/data/organisations/0/id")
                .and_then(Json::as_str)
                .ok_or_else(|| Error::Config("Evnex: no organisation in the account".into()))?
                .to_string();
            let l = self
                .call(
                    cx,
                    Request::get(format!("{API}/v2/apps/organisations/{org}/charge-points")),
                )
                .await?;
            self.charger = l
                .pointer("/data/items/0/id")
                .and_then(Json::as_str)
                .ok_or_else(|| Error::Config("Evnex: no charge point in the account".into()))?
                .to_string();
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self
            .call(cx, Request::get(format!("{API}/charge-points/{}", self.charger)))
            .await?;
        Ok(updates(&d, cx.now()))
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::CurrentLimit {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let a = v.as_current().map_or(0.0, |c| c.a()).max(0.0);
        self.limit(cx, Some(a)).await?;
        self.limited = true;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.limited {
            self.limit(cx, None).await?;
            self.limited = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_connector() {
        let d = json!({"data": {"attributes": {"connectors": [
            {"ocppStatus": "CHARGING", "meter": {"power": 7100.0, "register": 1234567.0}}
        ]}}});
        let u = updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Bool(true));
        assert_eq!(u[2].value, Value::Power(Power::watts(7100.0)));
        assert_eq!(u[3].value, Value::Energy(Energy::wh(1_234_567.0)));
    }
}
