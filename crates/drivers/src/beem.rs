//! Beem Battery (with its solar panels) through the Beem cloud.
//!
//! `POST https://api-x.beem.energy/beemapp/user/login` with `email` and `password` answers
//! `accessToken` (bearer for the other calls; 401 for wrong credentials, 429 when signing
//! in too often). `GET devices` lists `batteries[] {id, serialNumber}`; `GET
//! batteries/<id>/live-data` answers (possibly inside `data`, `result`, `payload`, `live` or
//! `live_data`) `solarPower`, `batteryPower` (W, positive while charging), `meterPower`
//! (W, positive while feeding in) and `soc`. `PATCH batteries/<id>/control-parameters`
//! sets `mode` (`auto`, `pause`, `advanced`) and, in `advanced`, `allowChargeFromGrid`,
//! `preventDischarge`, `chargeFromGridMaxPower` (500, 1000, 2500 or 5000 W), `minSoc` and
//! `maxSoc`.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const API: &str = "https://api-x.beem.energy/beemapp";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BeemConfig {
    pub username: String,
    pub password: String,
    /// Serial number of the battery; the first one when empty.
    #[serde(default)]
    pub serial: Option<String>,
}

/// The live values, unwrapped.
pub fn live(v: &Json) -> &Json {
    for k in ["data", "result", "payload", "live", "live_data"] {
        if let Some(i) = v.get(k).filter(|i| i.as_object().is_some_and(|o| !o.is_empty())) {
            return i;
        }
    }
    v
}

/// The control parameters of a mode.
pub fn mode_body(mode: &str) -> Option<Json> {
    Some(match mode {
        "auto" | "self_consumption" => json!({"mode": "auto"}),
        "pause" | "hold" | "standby" => json!({"mode": "pause"}),
        "charge" => json!({"mode": "advanced", "allowChargeFromGrid": true, "preventDischarge": true}),
        "no_discharge" => json!({"mode": "advanced", "allowChargeFromGrid": false, "preventDischarge": true}),
        _ => return None,
    })
}

pub struct Beem {
    cfg: BeemConfig,
    token: Option<String>,
    battery: Option<i64>,
    changed: bool,
}

impl Beem {
    pub fn new(cfg: BeemConfig) -> Self {
        Self {
            cfg,
            token: None,
            battery: None,
            changed: false,
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let r = cx
            .http
            .send(Request::post(format!("{API}/user/login")).json(&json!({
                "email": self.cfg.username.trim(), "password": self.cfg.password,
            })))
            .await?;
        match r.status {
            401 => return Err(Error::Device("Beem sign-in refused".into())),
            429 => {
                return Err(Error::Device(
                    "Beem: too many sign-ins, wait a few minutes".into(),
                ));
            }
            _ => {}
        }
        let v: Json = r.json()?;
        let t = v
            .get("accessToken")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("Beem: no access token".into()))?
            .to_owned();
        self.token = Some(t.clone());
        Ok(t)
    }

    async fn call(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<Json> {
        for attempt in 0..2 {
            let t = match self.token.clone() {
                Some(t) => t,
                None => self.login(cx).await?,
            };
            let r = cx
                .http
                .send(make().bearer(&t).header("Accept", "application/json"))
                .await?;
            if r.status == 401 && attempt == 0 {
                self.token = None;
                continue;
            }
            r.check()?;
            if r.body.is_empty() {
                return Ok(Json::Null);
            }
            return Ok(r.json()?);
        }
        Err(Error::Device("Beem refused the session".into()))
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<i64> {
        if let Some(b) = self.battery {
            return Ok(b);
        }
        let v = self.call(cx, || Request::get(format!("{API}/devices"))).await?;
        let want = self
            .cfg
            .serial
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let id = v
            .get("batteries")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .find(|b| {
                want.is_none_or(|w| {
                    b.get("serialNumber")
                        .and_then(Json::as_str)
                        .is_some_and(|s| s.trim().eq_ignore_ascii_case(w))
                })
            })
            .and_then(|b| b.get("id").and_then(Json::as_i64))
            .ok_or_else(|| Error::Config("no such Beem battery in the account".into()))?;
        self.battery = Some(id);
        Ok(id)
    }
}

#[async_trait]
impl Driver for Beem {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Beem".into(),
            model: "Beem Battery (cloud)".into(),
            serial: self.cfg.serial.clone(),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::Soc),
                        Capability::Reads(Channel::ControlMode),
                        Capability::Accepts(Control::Mode),
                    ],
                },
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
            ],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.find(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let id = self.find(cx).await?;
        let v = self
            .call(cx, || Request::get(format!("{API}/batteries/{id}/live-data")))
            .await?;
        let l = live(&v);
        let n = |k: &str| l.get(k).and_then(crate::vehicles::num);
        let now = cx.now();
        let mut out = Vec::new();
        let mut push = |a: &str, c: Channel, v: Value| out.push(ChannelUpdate::new(a, c, v, now));
        if let Some(w) = n("batteryPower") {
            push("battery", Channel::Power, Value::Power(Power::watts(w)));
        }
        if let Some(s) = n("soc") {
            push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
        }
        if let Some(w) = n("solarPower") {
            push("pv", Channel::Power, Value::Power(Power::watts(-w.abs())));
        }
        if let Some(w) = n("meterPower") {
            push("grid", Channel::Power, Value::Power(Power::watts(-w)));
        }
        let p = self
            .call(cx, || {
                Request::get(format!("{API}/batteries/{id}/control-parameters"))
            })
            .await
            .unwrap_or(Json::Null);
        if let Some(m) = p.get("mode").and_then(Json::as_str) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::ControlMode,
                Value::Text(m.to_owned()),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Mode {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let mode = match v {
            Value::Text(t) => t.clone(),
            other => other.to_string(),
        };
        let body = mode_body(mode.trim()).ok_or_else(|| Error::Unsupported(format!("mode {mode}")))?;
        let id = self.find(cx).await?;
        self.call(cx, || {
            Request::patch(format!("{API}/batteries/{id}/control-parameters")).json(&body)
        })
        .await?;
        self.changed = mode.trim() != "auto";
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.changed {
            self.apply(cx, "battery", Control::Mode, &Value::Text("auto".into()))
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload() {
        let v = json!({"data": {"batteryPower": -300, "meterPower": 120, "soc": 55}});
        assert_eq!(live(&v)["batteryPower"], -300);
        assert_eq!(live(&json!({"soc": 1}))["soc"], 1);
        assert_eq!(mode_body("hold").unwrap()["mode"], "pause");
    }
}
