//! Charge Amps chargers through the Charge Amps cloud API (v5).
//!
//! `POST https://eapi.charge.space/api/v5/auth/login` with the header `apiKey` and
//! `{email, password}` answers `{token, refreshToken}`; later requests carry
//! `Authorization: Bearer <token>` and the `apiKey` header. `GET chargepoints/owned` lists
//! the chargers with their connectors; `GET chargepoints/<id>/status` answers
//! `connectorStatuses: [{connectorId, status, chargingPowerKw, totalConsumptionKwh,
//! measurements: [{phase, current, voltage}]}]`. The connector settings at
//! `chargepoints/<id>/connectors/<n>/settings` carry `maxCurrent` (0 or 6 to 32 A) and are
//! written back whole with PUT.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Current, Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const BASE: &str = "https://eapi.charge.space/api/v5";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChargeAmpsConfig {
    pub username: String,
    pub password: String,
    /// API key from Charge Amps support.
    pub api_key: String,
    /// Charger id (first owned charger when empty).
    #[serde(default)]
    pub charger: Option<String>,
    #[serde(default = "one")]
    pub connector: u32,
}

fn one() -> u32 {
    1
}

/// Statuses with a vehicle plugged in (OCPP names, the cloud's own `Connected`, and the
/// numeric OCPP codes 1 to 5).
const PLUGGED: [&str; 11] = [
    "Preparing",
    "Charging",
    "Connected",
    "SuspendedEVSE",
    "SuspendedEV",
    "Finishing",
    "1",
    "2",
    "3",
    "4",
    "5",
];

/// Channel updates of one connector from a charger status.
pub fn updates(status: &Json, connector: u32, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let Some(c) = status
        .get("connectorStatuses")
        .and_then(Json::as_array)
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("connectorId").and_then(Json::as_u64) == Some(u64::from(connector)))
        })
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push = |ch: Channel, v: Value| out.push(ChannelUpdate::new("charger", ch, v, now));
    if let Some(s) = c.get("status").map(|s| match s {
        Json::String(t) => t.clone(),
        other => other.to_string(),
    }) {
        push(
            Channel::VehicleConnected,
            Value::Bool(PLUGGED.contains(&s.as_str())),
        );
        push(Channel::Active, Value::Bool(s == "Charging" || s == "2"));
        push(Channel::Status, Value::Text(s));
    }
    if let Some(kw) = c.get("chargingPowerKw").and_then(Json::as_f64) {
        push(Channel::Power, Value::Power(Power::watts(kw * 1000.0)));
    }
    if let Some(kwh) = c.get("totalConsumptionKwh").and_then(Json::as_f64) {
        push(Channel::EnergyIn, Value::Energy(Energy::wh(kwh * 1000.0)));
    }
    out
}

pub struct ChargeAmps {
    cfg: ChargeAmpsConfig,
    token: Option<String>,
    charger: Option<String>,
}

impl ChargeAmps {
    pub fn new(cfg: ChargeAmpsConfig) -> Self {
        let charger = cfg.charger.clone().filter(|c| !c.trim().is_empty());
        Self {
            cfg,
            token: None,
            charger,
        }
    }

    fn req(&self, r: Request) -> Request {
        let r = r.header("apiKey", self.cfg.api_key.trim());
        match &self.token {
            Some(t) => r.bearer(t),
            None => r,
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        let r = cx
            .http
            .send(self.req(
                Request::post(format!("{BASE}/auth/login")).json(&serde_json::json!({
                    "email": self.cfg.username.trim(), "password": self.cfg.password
                })),
            ))
            .await?;
        r.check()?;
        let v: Json = r.json()?;
        self.token = v.get("token").and_then(Json::as_str).map(str::to_owned);
        if self.token.is_none() {
            return Err(Error::Protocol("Charge Amps: no token".into()));
        }
        Ok(())
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        if self.token.is_none() {
            self.login(cx).await?;
        }
        let mut r = cx
            .http
            .send(self.req(Request::get(format!("{BASE}/{path}"))))
            .await?;
        if r.status == 401 {
            self.login(cx).await?;
            r = cx
                .http
                .send(self.req(Request::get(format!("{BASE}/{path}"))))
                .await?;
        }
        r.check()?;
        Ok(r.json()?)
    }

    async fn charger_id(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(c) = &self.charger {
            return Ok(c.clone());
        }
        let owned = self.get(cx, "chargepoints/owned").await?;
        let id = owned
            .as_array()
            .and_then(|a| a.first())
            .and_then(|c| c.get("id"))
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Device("Charge Amps: no charger on this account".into()))?
            .to_owned();
        self.charger = Some(id.clone());
        Ok(id)
    }
}

#[async_trait]
impl Driver for ChargeAmps {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Charge Amps".into(),
            model: "Charger (cloud)".into(),
            serial: self.charger.clone(),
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
        self.login(cx).await?;
        self.charger_id(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let id = self.charger_id(cx).await?;
        let s = self.get(cx, &format!("chargepoints/{id}/status")).await?;
        Ok(updates(&s, self.cfg.connector, cx.now()))
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (Control::CurrentLimit, Some(a)) = (c, v.as_current()) else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        let id = self.charger_id(cx).await?;
        let path = format!("chargepoints/{id}/connectors/{}/settings", self.cfg.connector);
        let mut settings = self.get(cx, &path).await?;
        // 0 stops; otherwise 6 to 32 A.
        let amps = a.a();
        let amps = if amps < 6.0 { 0.0 } else { amps.min(32.0).round() };
        settings["maxCurrent"] = serde_json::json!(amps);
        let r = cx
            .http
            .send(self.req(Request::put(format!("{BASE}/{path}")).json(&settings)))
            .await?;
        r.check()?;
        Ok(ApplyOutcome::Applied {
            read_back: Some(Value::Current(Current::amps(amps))),
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connector_status() {
        let s = serde_json::json!({"id": "C1", "status": "Online", "connectorStatuses": [
            {"chargePointId": "C1", "connectorId": 1, "status": "Charging", "chargingPowerKw": 7.2,
             "totalConsumptionKwh": 1234.5},
            {"chargePointId": "C1", "connectorId": 2, "status": "Available"}
        ]});
        let u = updates(&s, 1, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Bool(true));
        assert_eq!(u[1].value, Value::Bool(true));
        assert!(u.iter().any(|x| x.value == Value::Power(Power::watts(7200.0))));
        let u = updates(&s, 2, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Bool(false));
    }
}
