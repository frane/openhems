//! Ratio EV chargers (io6 and others) through the Ratio cloud. The app signs in to an Amazon
//! Cognito user pool (SRP, see [`crate::cognito`]); the API at
//! `https://8q4y72fwo3.execute-api.eu-west-1.amazonaws.com/prod` takes the access token as
//! bearer token. The user ID in the paths is the `sub` claim of that token.
//!
//! `GET users/<user>/chargers/status?id=overview` lists `chargers[]` (`serialNumber`),
//! `GET users/<user>/chargers/<charger>/status?id=overview` carries
//! `chargeSessionStatus.actualChargingPower` (W) and `chargerStatus.indicators`
//! (`isVehicleConnected`, `chargingState`, `isChargingPaused`), `GET users/<user>/vehicles`
//! the account's `vehicles[]` (`vehicleId`). `PUT users/<user>/chargers/<charger>/command`
//! with `?id=start-charge` (body `startCommandParameters.vehicleId`, `transactionId`) or
//! `?id=stop-charge`; `PUT .../settings?id=user` with `userSettings.chargingMode`
//! (`PureSolar`, `SmartSolar`, `Smart`).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const API: &str = "https://8q4y72fwo3.execute-api.eu-west-1.amazonaws.com/prod";

pub const MODES: [&str; 3] = ["PureSolar", "SmartSolar", "Smart"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RatioConfig {
    pub user: String,
    pub password: String,
    #[serde(default = "client_id")]
    pub client_id: String,
    #[serde(default = "pool_id")]
    pub user_pool_id: String,
    /// Serial number of the charger; empty takes the first of the account.
    #[serde(default)]
    pub charger_id: String,
    /// Vehicle to start sessions for; empty takes the first of the account.
    #[serde(default)]
    pub vehicle_id: String,
}

fn client_id() -> String {
    "78cs05mc0hc5ibqv1tui22n962".into()
}

fn pool_id() -> String {
    "eu-west-1_mH4sFjLoF".into()
}

pub struct Ratio {
    cfg: RatioConfig,
    tokens: crate::cognito::Tokens,
    expires_at: i64,
    user_id: String,
    charger: String,
    vehicle: String,
    stopped: bool,
    mode_before: Option<String>,
}

/// Channel updates from a charger status answer.
pub fn updates(d: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    if let Some(w) = d
        .pointer("/chargeSessionStatus/actualChargingPower")
        .and_then(Json::as_f64)
    {
        out.push(ChannelUpdate::new(
            "charger",
            Channel::Power,
            Value::Power(Power::watts(w)),
            now,
        ));
    }
    let ind = d.pointer("/chargerStatus/indicators");
    if let Some(c) = ind
        .and_then(|i| i.get("isVehicleConnected"))
        .and_then(Json::as_bool)
    {
        out.push(ChannelUpdate::new(
            "charger",
            Channel::VehicleConnected,
            Value::Bool(c),
            now,
        ));
    }
    if let Some(s) = ind.and_then(|i| i.get("chargingState")).and_then(Json::as_str) {
        out.push(ChannelUpdate::new(
            "charger",
            Channel::Active,
            Value::Bool(s.trim().eq_ignore_ascii_case("charging")),
            now,
        ));
    }
    out
}

fn transaction() -> String {
    (0..8).map(|_| format!("{:02x}", rand::random::<u8>())).collect()
}

fn first_id(list: Option<&Json>, keys: &[&str]) -> Option<String> {
    let x = list?.as_array()?.first()?;
    keys.iter().find_map(|k| match x.get(*k)? {
        Json::String(s) if !s.is_empty() => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

impl Ratio {
    pub fn new(cfg: RatioConfig) -> Self {
        Self {
            cfg,
            tokens: Default::default(),
            expires_at: 0,
            user_id: String::new(),
            charger: String::new(),
            vehicle: String::new(),
            stopped: false,
            mode_before: None,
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
        self.user_id = crate::vehicles::web::jwt_claims(&self.tokens.access)
            .and_then(|c| c.get("sub").and_then(Json::as_str).map(str::to_string))
            .ok_or_else(|| Error::Protocol("Ratio: no user in the token".into()))?;
        Ok(self.tokens.access.clone())
    }

    async fn call(&mut self, cx: &DriverCx, r: Request) -> Result<Json> {
        let t = self.token(cx).await?;
        let r = cx
            .http
            .send(
                r.bearer(&t)
                    .header("Accept", "*/*")
                    .header("Cache-Control", "no-store"),
            )
            .await?;
        if r.status == 401 || r.status == 403 {
            self.tokens.access.clear();
        }
        r.check()?;
        if r.body.is_empty() {
            return Ok(Json::Null);
        }
        r.json().map_err(Into::into)
    }

    fn url(&self, path: &str) -> String {
        format!("{API}/users/{}/{path}", self.user_id)
    }

    async fn command(&mut self, cx: &DriverCx, start: bool) -> Result<()> {
        let url = self.url(&format!("chargers/{}/command", self.charger));
        let r = if start {
            if self.vehicle.is_empty() {
                return Err(Error::Config("Ratio: no vehicle in the account".into()));
            }
            Request::put(url).query(&[("id", "start-charge")]).json(&json!({
                "startCommandParameters": {"vehicleId": self.vehicle},
                "transactionId": transaction(),
            }))
        } else {
            Request::put(url)
                .query(&[("id", "stop-charge")])
                .json(&json!({"transactionId": transaction()}))
        };
        self.call(cx, r).await.map(|_| ())
    }

    async fn set_mode(&mut self, cx: &DriverCx, mode: &str) -> Result<()> {
        let url = self.url(&format!("chargers/{}/settings", self.charger));
        self.call(
            cx,
            Request::put(url)
                .query(&[("id", "user")])
                .json(&json!({"transactionId": transaction(), "userSettings": {"chargingMode": mode}})),
        )
        .await
        .map(|_| ())
    }
}

#[async_trait]
impl Driver for Ratio {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Ratio".into(),
            model: "EV charger (Ratio cloud)".into(),
            serial: (!self.cfg.charger_id.is_empty()).then(|| self.cfg.charger_id.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::Mode),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.token(cx).await?;
        self.charger = self.cfg.charger_id.trim().to_string();
        if self.charger.is_empty() {
            let d = self
                .call(
                    cx,
                    Request::get(self.url("chargers/status")).query(&[("id", "overview")]),
                )
                .await?;
            self.charger = first_id(d.get("chargers"), &["serialNumber", "id", "chargerId", "serial"])
                .ok_or_else(|| Error::Config("Ratio: no charger in the account".into()))?;
        }
        self.vehicle = self.cfg.vehicle_id.trim().to_string();
        if self.vehicle.is_empty() {
            let d = self.call(cx, Request::get(self.url("vehicles"))).await?;
            self.vehicle = first_id(d.get("vehicles"), &["vehicleId", "id"]).unwrap_or_default();
        }
        let s = self
            .call(
                cx,
                Request::get(self.url(&format!("chargers/{}/settings", self.charger)))
                    .query(&[("id", "user")]),
            )
            .await?;
        self.mode_before = s
            .pointer("/userSettings/chargingMode/value")
            .and_then(Json::as_str)
            .map(str::to_string);
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let url = self.url(&format!("chargers/{}/status", self.charger));
        let d = self
            .call(cx, Request::get(url).query(&[("id", "overview")]))
            .await?;
        Ok(updates(d.get("status").unwrap_or(&d), cx.now()))
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        match (c, v) {
            (Control::Switch, v) => {
                let on = v.as_bool().unwrap_or(false);
                self.command(cx, on).await?;
                self.stopped = !on;
            }
            (Control::Mode, Value::Text(m)) => {
                let mode = MODES
                    .iter()
                    .find(|x| x.eq_ignore_ascii_case(m))
                    .ok_or_else(|| Error::Unsupported(format!("mode {m}")))?;
                self.set_mode(cx, mode).await?;
            }
            (c, v) => return Err(Error::Unsupported(format!("{c} {v:?}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if let Some(m) = self.mode_before.clone() {
            self.set_mode(cx, &m).await?;
        }
        if self.stopped {
            self.command(cx, true).await?;
            self.stopped = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_status() {
        let d = json!({"chargeSessionStatus": {"actualChargingPower": 7400},
            "chargerStatus": {"indicators": {"isVehicleConnected": true, "chargingState": "Charging"}}});
        let u = updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(7400.0)));
        assert_eq!(u[1].value, Value::Bool(true));
        assert_eq!(u[2].value, Value::Bool(true));
        assert_eq!(
            first_id(Some(&json!([{"serialNumber": "R1"}])), &["serialNumber"]).as_deref(),
            Some("R1")
        );
    }
}
