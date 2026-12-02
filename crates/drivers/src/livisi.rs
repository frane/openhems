//! LIVISI (formerly RWE/innogy SmartHome) controllers on the local network (port 8080).
//! Switch actuators (adapter plugs, flush-mounted switches) become switchable loads.
//!
//! `POST /auth/token` with `{"username": "admin", "password", "grant_type": "password"}` and
//! the fixed basic authentication `clientId:clientPass` answers `access_token`; further
//! requests carry it as bearer token. `GET /device` lists devices (`id`, `type`,
//! `config.name`), `GET /capability` their capabilities (`id`, `type`, `device` as
//! `/device/<id>`). A `SwitchActuator` capability has the state `onState` (`GET
//! /capability/<id>/state`) and is switched with `POST /action`
//! `{"type": "SetState", "namespace": "core.RWE", "target": "/capability/<id>",
//! "params": {"onState": {"type": "Constant", "value": true}}}`.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LivisiConfig {
    pub host: String,
    pub password: String,
    /// Device name as shown in the LIVISI app, or its ID.
    pub device_name: String,
}

pub struct Livisi {
    cfg: LivisiConfig,
    token: Option<String>,
    capability: String,
}

/// The switch state from a capability state answer (`onState` as value or object).
pub fn on_state(d: &Json) -> Option<bool> {
    let s = d.get("onState")?;
    s.as_bool().or_else(|| s.get("value")?.as_bool())
}

/// The `SwitchActuator` capability of the device named `want` (name or ID).
pub fn switch_capability(devices: &Json, caps: &Json, want: &str) -> Option<String> {
    let dev = devices.as_array()?.iter().find(|d| {
        d.get("id").and_then(Json::as_str) == Some(want)
            || d.pointer("/config/name")
                .and_then(Json::as_str)
                .is_some_and(|n| n.eq_ignore_ascii_case(want))
    })?;
    let id = dev.get("id")?.as_str()?;
    caps.as_array()?
        .iter()
        .find(|c| {
            c.get("type").and_then(Json::as_str) == Some("SwitchActuator")
                && c.get("device")
                    .and_then(Json::as_str)
                    .map(|d| d.trim_start_matches("/device/"))
                    == Some(id)
        })?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

impl Livisi {
    pub fn new(cfg: LivisiConfig) -> Self {
        Self {
            cfg,
            token: None,
            capability: String::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}:8080/{path}", self.cfg.host.trim())
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let r = cx
            .http
            .send(
                Request::post(self.url("auth/token"))
                    .basic("clientId", "clientPass")
                    .json(&json!({"username": "admin", "password": self.cfg.password, "grant_type": "password"})),
            )
            .await?;
        if r.status == 400 || r.status == 401 {
            return Err(Error::Config("LIVISI: password refused".into()));
        }
        r.check()?;
        let v: Json = r.json()?;
        let t = v
            .get("access_token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("LIVISI: no token".into()))?
            .to_string();
        self.token = Some(t.clone());
        Ok(t)
    }

    async fn call(&mut self, cx: &DriverCx, r: impl Fn(String) -> Request) -> Result<Json> {
        for attempt in 0..2 {
            let t = match self.token.clone() {
                Some(t) => t,
                None => self.login(cx).await?,
            };
            let resp = cx.http.send(r(t)).await?;
            if resp.status == 401 && attempt == 0 {
                self.token = None;
                continue;
            }
            resp.check()?;
            return Ok(serde_json::from_slice(&resp.body).unwrap_or(Json::Null));
        }
        Err(Error::Config("LIVISI: sign-in expired".into()))
    }
}

#[async_trait]
impl Driver for Livisi {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "LIVISI".into(),
            model: "Switch actuator".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "switch".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let dev_url = self.url("device");
        let cap_url = self.url("capability");
        let devices = self
            .call(cx, |t| Request::get(dev_url.clone()).bearer(&t))
            .await?;
        let caps = self
            .call(cx, |t| Request::get(cap_url.clone()).bearer(&t))
            .await?;
        self.capability = switch_capability(&devices, &caps, self.cfg.device_name.trim())
            .ok_or_else(|| Error::Config(format!("LIVISI: no switch named {}", self.cfg.device_name)))?;
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let url = self.url(&format!("capability/{}/state", self.capability));
        let d = self.call(cx, |t| Request::get(url.clone()).bearer(&t)).await?;
        Ok(on_state(&d)
            .map(|on| ChannelUpdate::new("switch", Channel::SwitchState, Value::Bool(on), cx.now()))
            .into_iter()
            .collect())
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let on = v.as_bool().unwrap_or(false);
        let id: String = (0..16).map(|_| format!("{:02x}", rand::random::<u8>())).collect();
        let body = json!({
            "id": id,
            "type": "SetState",
            "namespace": "core.RWE",
            "target": format!("/capability/{}", self.capability),
            "params": {"onState": {"type": "Constant", "value": on}},
        });
        let url = self.url("action");
        let r = self
            .call(cx, |t| Request::post(url.clone()).bearer(&t).json(&body))
            .await?;
        if r.get("resultCode")
            .and_then(Json::as_str)
            .is_some_and(|c| c != "Success")
        {
            return Err(Error::Device(format!("LIVISI: {}", r["resultCode"])));
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_switch() {
        let devices = json!([{"id": "d1", "type": "PSS", "config": {"name": "Pool pump"}}]);
        let caps = json!([{"id": "c9", "type": "SwitchActuator", "device": "/device/d1"}]);
        assert_eq!(
            switch_capability(&devices, &caps, "pool pump").as_deref(),
            Some("c9")
        );
        assert_eq!(on_state(&json!({"onState": {"value": true}})), Some(true));
        assert_eq!(on_state(&json!({"onState": false})), Some(false));
    }
}
