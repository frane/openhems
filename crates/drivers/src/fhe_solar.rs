//! FHE Master 1000 micro inverters through the FHE cloud.
//!
//! `POST https://api.fhe.fhe-france.fr/fhemaster/v2/signIn` with `email` and `password`
//! answers `token` and `user.homeId` (400 for wrong credentials). `GET /homes/<id>` with the
//! token as bearer answers `fheMaster1000s[] {serialNumber}` and `instantData`, an object
//! keyed by serial number with `outputPower`, `pv1Power`, `pv2Power` (kW) and `todayYield`
//! (kWh); a refused token answers 401. Inverters drop out of `instantData` when they stop
//! producing.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const API: &str = "https://api.fhe.fhe-france.fr/fhemaster/v2";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FheSolarConfig {
    pub username: String,
    pub password: String,
}

/// Output of all inverters (W, positive).
pub fn output(home: &Json) -> f64 {
    home.get("instantData")
        .and_then(Json::as_object)
        .map(|m| {
            m.values()
                .filter_map(|i| i.get("outputPower").and_then(Json::as_f64))
                .sum::<f64>()
                * 1000.0
        })
        .unwrap_or(0.0)
}

pub struct FheSolar {
    cfg: FheSolarConfig,
    token: Option<String>,
    home: Option<i64>,
}

impl FheSolar {
    pub fn new(cfg: FheSolarConfig) -> Self {
        Self {
            cfg,
            token: None,
            home: None,
        }
    }

    async fn sign_in(&mut self, cx: &DriverCx) -> Result<()> {
        let r = cx
            .http
            .send(Request::post(format!("{API}/signIn")).json(&json!({
                "email": self.cfg.username.trim(),
                "password": self.cfg.password,
            })))
            .await?;
        if matches!(r.status, 400 | 401 | 403) {
            return Err(Error::Device("FHE sign-in refused".into()));
        }
        r.check()?;
        let v: Json = r.json()?;
        self.token = Some(
            v.get("token")
                .and_then(Json::as_str)
                .ok_or_else(|| Error::Protocol("FHE: no token".into()))?
                .to_owned(),
        );
        self.home = v.pointer("/user/homeId").and_then(Json::as_i64);
        if self.home.is_none() {
            return Err(Error::Protocol("FHE: no home in the account".into()));
        }
        Ok(())
    }

    async fn home(&mut self, cx: &DriverCx) -> Result<Json> {
        for attempt in 0..2 {
            if self.token.is_none() {
                self.sign_in(cx).await?;
            }
            let (Some(t), Some(h)) = (self.token.clone(), self.home) else {
                continue;
            };
            let r = cx
                .http
                .send(Request::get(format!("{API}/homes/{h}")).bearer(&t))
                .await?;
            if r.status == 401 && attempt == 0 {
                self.token = None;
                continue;
            }
            r.check()?;
            return Ok(r.json()?);
        }
        Err(Error::Device("FHE token refused".into()))
    }
}

#[async_trait]
impl Driver for FheSolar {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "FHE".into(),
            model: "FHE Master 1000 (cloud)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.home(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let h = self.home(cx).await?;
        Ok(vec![ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-output(&h))),
            cx.now(),
        )])
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power() {
        let h = json!({"instantData": {"A1": {"outputPower": 0.35}, "B2": {"outputPower": 0.15, "pv1Power": 0.1}}});
        assert!((output(&h) - 500.0).abs() < 1e-9);
        assert_eq!(output(&json!({"instantData": {}})), 0.0);
    }
}
