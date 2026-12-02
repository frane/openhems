//! DeWarmte heat pumps (Ao, Pomp T and others) through the DeWarmte cloud
//! (`https://api.mydewarmte.com/v1`).
//!
//! `POST /auth/token/` with `{email, password}` (and `Authorization: Bearer null`) answers
//! `access`, sent as bearer token afterwards. `GET /customer/products/` answers `results[]`
//! with `id` and `status` (`electricity_consumption` in kW); `GET
//! /customer/products/tb-status/` carries `outdoor_temperature` (°C).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::{Power, Temperature};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const API: &str = "https://api.mydewarmte.com/v1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DewarmteConfig {
    pub username: String,
    pub password: String,
    /// Product ID; empty takes the first product of the account.
    #[serde(default)]
    pub device_id: String,
}

pub struct Dewarmte {
    cfg: DewarmteConfig,
    token: Option<String>,
}

fn num(v: Option<&Json>) -> Option<f64> {
    match v? {
        Json::Number(n) => n.as_f64(),
        Json::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The product from the products answer (by ID, or the first).
pub fn product<'a>(d: &'a Json, id: &str) -> Option<&'a Json> {
    let list = d.get("results")?.as_array()?;
    list.iter().find(|p| {
        id.is_empty()
            || match p.get("id") {
                Some(Json::String(s)) => s == id,
                Some(Json::Number(n)) => n.to_string() == id,
                _ => false,
            }
    })
}

/// Channel updates from a product and the tb-status answer.
pub fn updates(p: &Json, tb: Option<&Json>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let kw =
        num(p.pointer("/status/electricity_consumption")).or_else(|| num(p.get("electricity_consumption")));
    if let Some(kw) = kw {
        out.push(ChannelUpdate::new(
            "heat_pump",
            Channel::Power,
            Value::Power(Power::watts(kw * 1000.0)),
            now,
        ));
    }
    if let Some(t) = tb.and_then(|t| num(t.get("outdoor_temperature"))) {
        out.push(ChannelUpdate::new(
            "heat_pump",
            Channel::Temperature(TempRole::Outdoor),
            Value::Temperature(Temperature::celsius(t)),
            now,
        ));
    }
    out
}

impl Dewarmte {
    pub fn new(cfg: DewarmteConfig) -> Self {
        Self { cfg, token: None }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let r = cx
            .http
            .send(
                Request::post(format!("{API}/auth/token/"))
                    .header("Authorization", "Bearer null")
                    .json(&json!({"email": self.cfg.username, "password": self.cfg.password})),
            )
            .await?;
        if r.status == 400 || r.status == 401 {
            return Err(Error::Config("DeWarmte: e-mail or password refused".into()));
        }
        r.check()?;
        let v: Json = r.json()?;
        let t = v
            .get("access")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("DeWarmte: no token".into()))?
            .to_string();
        self.token = Some(t.clone());
        Ok(t)
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        for attempt in 0..2 {
            let t = match self.token.clone() {
                Some(t) => t,
                None => self.login(cx).await?,
            };
            let r = cx
                .http
                .send(Request::get(format!("{API}{path}")).bearer(&t))
                .await?;
            if r.status == 401 && attempt == 0 {
                self.token = None;
                continue;
            }
            r.check()?;
            return r.json().map_err(Into::into);
        }
        Err(Error::Config("DeWarmte: sign-in expired".into()))
    }
}

#[async_trait]
impl Driver for Dewarmte {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "DeWarmte".into(),
            model: "Heat pump (DeWarmte cloud)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.login(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self.get(cx, "/customer/products/").await?;
        let p = product(&d, self.cfg.device_id.trim())
            .ok_or_else(|| Error::Config("DeWarmte: product not found in the account".into()))?
            .clone();
        let tb = self.get(cx, "/customer/products/tb-status/").await.ok();
        Ok(updates(&p, tb.as_ref(), cx.now()))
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
    fn reads_the_product() {
        let d = json!({"results": [{"id": "x1", "status": {"electricity_consumption": "0.84"}}]});
        let p = product(&d, "").unwrap();
        let u = updates(
            p,
            Some(&json!({"outdoor_temperature": 4.5})),
            jiff::Timestamp::UNIX_EPOCH,
        );
        assert_eq!(u[0].value, Value::Power(Power::watts(840.0)));
        assert_eq!(u[1].value, Value::Temperature(Temperature::celsius(4.5)));
    }
}
