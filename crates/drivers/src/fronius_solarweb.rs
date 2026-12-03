//! Fronius systems through the Solar.web Query API (`https://api.solarweb.com/swqapi`).
//!
//! Every call carries the headers `AccessKeyId` and `AccessKeyValue`. With user
//! impersonation, `POST iam/jwt` with `userId` and `password` answers `jwtToken` (valid one
//! hour), sent as bearer. `GET pvsystems` lists `pvSystems[].pvSystemId`; `GET
//! pvsystems/<id>/flowdata` answers `data.channels[] {channelName, value}`: PowerFeedIn,
//! PowerPV, PowerBattCharge, PowerLoad (W, with a smart meter; PowerOutput without one),
//! BattSOC (%). Positive values flow to the inverter, negative ones from it (the battery
//! charges while PowerBattCharge is negative).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const API: &str = "https://api.solarweb.com/swqapi";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FroniusSolarwebConfig {
    /// Access key ID of the Query API.
    pub client_id: String,
    /// Access key value.
    pub client_secret: String,
    /// Solar.web user, for user impersonation keys.
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    /// PV system ID; the first system of the key when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

/// Value of a flow data channel.
pub fn channel(v: &Json, name: &str) -> Option<f64> {
    v.pointer("/data/channels")?
        .as_array()?
        .iter()
        .find(|c| c.get("channelName").and_then(Json::as_str) == Some(name))?
        .get("value")
        .and_then(crate::vehicles::num)
}

pub struct FroniusSolarweb {
    cfg: FroniusSolarwebConfig,
    jwt: Option<(String, i64)>,
    system: Option<String>,
    battery: bool,
}

impl FroniusSolarweb {
    pub fn new(cfg: FroniusSolarwebConfig) -> Self {
        Self {
            cfg,
            jwt: None,
            system: None,
            battery: false,
        }
    }

    fn keys(&self, r: Request) -> Request {
        r.header("AccessKeyId", self.cfg.client_id.trim())
            .header("AccessKeyValue", self.cfg.client_secret.trim())
            .header("Accept", "application/json")
    }

    fn user(&self) -> Option<(&str, &str)> {
        let u = self
            .cfg
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        Some((u, self.cfg.password.as_deref().unwrap_or_default()))
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        let now = cx.now().as_second();
        if let Some((u, p)) = self.user()
            && self.jwt.as_ref().is_none_or(|(_, exp)| *exp < now + 60)
        {
            let body = json!({"userId": u, "password": p});
            let r = cx
                .http
                .send(self.keys(Request::post(format!("{API}/iam/jwt"))).json(&body))
                .await?;
            if matches!(r.status, 401 | 403) {
                return Err(Error::Config("Solar.web refused the user sign-in".into()));
            }
            let v: Json = r.json()?;
            let t = v
                .get("jwtToken")
                .and_then(Json::as_str)
                .ok_or_else(|| Error::Protocol("Solar.web: no token".into()))?;
            self.jwt = Some((t.to_owned(), now + 3600));
        }
        let mut req = self.keys(Request::get(format!("{API}/{path}")));
        if let Some((t, _)) = &self.jwt {
            req = req.bearer(t);
        }
        let r = cx.http.send(req).await?;
        if matches!(r.status, 401 | 403) {
            self.jwt = None;
            return Err(Error::Config("Solar.web refused the access key".into()));
        }
        Ok(r.json()?)
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(s) = &self.system {
            return Ok(s.clone());
        }
        let s = match self
            .cfg
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => s.to_owned(),
            None => self
                .get(cx, "pvsystems")
                .await?
                .pointer("/pvSystems/0/pvSystemId")
                .and_then(Json::as_str)
                .map(str::to_owned)
                .ok_or_else(|| Error::Config("no PV system for this access key".into()))?,
        };
        self.system = Some(s.clone());
        Ok(s)
    }
}

#[async_trait]
impl Driver for FroniusSolarweb {
    fn describe(&self) -> DeviceDescription {
        let mut assets = vec![
            AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![Capability::Reads(Channel::Power)],
            },
            AssetDescription {
                key: "grid".into(),
                kind: AssetKind::Grid,
                capabilities: vec![Capability::Reads(Channel::Power)],
            },
        ];
        if self.battery {
            assets.push(AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            });
        }
        DeviceDescription {
            vendor: "Fronius".into(),
            model: "Solar.web (cloud)".into(),
            serial: self.system.clone(),
            firmware: None,
            assets,
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let id = self.find(cx).await?;
        let v = self.get(cx, &format!("pvsystems/{id}/flowdata")).await?;
        self.battery = channel(&v, "BattSOC").is_some() || channel(&v, "PowerBattCharge").is_some();
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let id = self.find(cx).await?;
        let v = self.get(cx, &format!("pvsystems/{id}/flowdata")).await?;
        let now = cx.now();
        let mut out = Vec::new();
        let mut push = |a: &str, c: Channel, x: Value| out.push(ChannelUpdate::new(a, c, x, now));
        if let Some(w) = channel(&v, "PowerPV").or_else(|| channel(&v, "PowerOutput")) {
            push("pv", Channel::Power, Value::Power(Power::watts(-w.abs())));
        }
        if let Some(w) = channel(&v, "PowerFeedIn") {
            push("grid", Channel::Power, Value::Power(Power::watts(w)));
        }
        if self.battery {
            if let Some(w) = channel(&v, "PowerBattCharge") {
                push("battery", Channel::Power, Value::Power(Power::watts(-w)));
            }
            if let Some(s) = channel(&v, "BattSOC") {
                push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
            }
        }
        Ok(out)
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
    fn flow() {
        let v = json!({"data": {"channels": [
            {"channelName": "PowerFeedIn", "value": -496.01},
            {"channelName": "PowerPV", "value": 1682.9},
            {"channelName": "PowerBattCharge", "value": -800}]}});
        assert_eq!(channel(&v, "PowerFeedIn"), Some(-496.01));
        assert_eq!(channel(&v, "PowerBattCharge"), Some(-800.0));
        assert_eq!(channel(&v, "BattSOC"), None);
    }
}
