//! HomeWizard Lite smart plugs through the HomeWizard cloud.
//!
//! `GET https://cloud.homewizard.com/account/login` with basic authentication (user, SHA-1
//! hex of the password) answers `{status: "ok", session}`; the session goes in the header
//! `X-Session-Token`. `GET https://plug.homewizard.com/plugs` lists `[{id, devices[] {id,
//! name}}]`; `POST plugs/<plug>/devices/<device>/action` with `{"action": "On" | "Off"}`
//! switches a socket. The cloud reports neither state nor power, so the driver keeps the
//! last command.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha1::{Digest, Sha1};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HomewizardLiteConfig {
    pub username: String,
    pub password: String,
    /// Socket ID or name; the first socket when empty.
    #[serde(default)]
    pub device_id: Option<String>,
    /// Rated power of the load (W), to report its power.
    #[serde(default)]
    pub rated_power: Option<f64>,
}

fn id(v: &Json) -> Option<String> {
    match v {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// (plug, device) of the wanted socket.
pub fn socket(plugs: &Json, want: Option<&str>) -> Option<(String, String)> {
    plugs.as_array()?.iter().find_map(|p| {
        let pid = id(p.get("id")?)?;
        p.get("devices")?.as_array()?.iter().find_map(|d| {
            let did = id(d.get("id")?)?;
            let name = d.get("name").and_then(Json::as_str).unwrap_or_default();
            want.is_none_or(|w| w == did || w.eq_ignore_ascii_case(name))
                .then(|| (pid.clone(), did))
        })
    })
}

pub struct HomewizardLite {
    cfg: HomewizardLiteConfig,
    session: Option<String>,
    socket: Option<(String, String)>,
    on: Option<bool>,
}

impl HomewizardLite {
    pub fn new(cfg: HomewizardLiteConfig) -> Self {
        Self {
            cfg,
            session: None,
            socket: None,
            on: None,
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let hash: String = Sha1::digest(self.cfg.password.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let v: Json = cx
            .http
            .send(
                Request::get("https://cloud.homewizard.com/account/login")
                    .basic(self.cfg.username.trim(), &hash),
            )
            .await?
            .json()?;
        if v.get("status").and_then(Json::as_str) != Some("ok") {
            return Err(Error::Device("HomeWizard Lite refused the sign-in".into()));
        }
        let s = v
            .get("session")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("HomeWizard Lite: no session".into()))?
            .to_owned();
        self.session = Some(s.clone());
        Ok(s)
    }

    async fn send(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<Json> {
        for attempt in 0..2 {
            let s = match self.session.clone() {
                Some(s) => s,
                None => self.login(cx).await?,
            };
            let r = cx.http.send(make().header("X-Session-Token", s)).await?;
            if matches!(r.status, 401 | 403) && attempt == 0 {
                self.session = None;
                continue;
            }
            r.check()?;
            return Ok(if r.body.is_empty() { Json::Null } else { r.json()? });
        }
        Err(Error::Device("HomeWizard Lite session refused".into()))
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<(String, String)> {
        if let Some(s) = &self.socket {
            return Ok(s.clone());
        }
        let plugs = self
            .send(cx, || Request::get("https://plug.homewizard.com/plugs"))
            .await?;
        let want = self.cfg.device_id.clone();
        let s = socket(&plugs, want.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .ok_or_else(|| Error::Config("no such HomeWizard Lite socket".into()))?;
        self.socket = Some(s.clone());
        Ok(s)
    }
}

#[async_trait]
impl Driver for HomewizardLite {
    fn describe(&self) -> DeviceDescription {
        let mut caps = vec![Capability::Accepts(Control::Switch)];
        if self.cfg.rated_power.is_some() {
            caps.push(Capability::Reads(Channel::Power));
        }
        DeviceDescription {
            vendor: "HomeWizard".into(),
            model: "Lite smart plug (cloud)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "plug".into(),
                kind: AssetKind::Load,
                capabilities: caps,
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.find(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (Some(on), Some(w)) = (self.on, self.cfg.rated_power) else {
            return Ok(Vec::new());
        };
        Ok(vec![ChannelUpdate::new(
            "plug",
            Channel::Power,
            Value::Power(Power::watts(if on { w } else { 0.0 })),
            cx.now(),
        )])
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let on = v.as_bool().unwrap_or(false);
        let (p, d) = self.find(cx).await?;
        let body = json!({"action": if on { "On" } else { "Off" }});
        self.send(cx, || {
            Request::post(format!(
                "https://plug.homewizard.com/plugs/{p}/devices/{d}/action"
            ))
            .json(&body)
        })
        .await?;
        self.on = Some(on);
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
    fn sockets() {
        let p =
            json!([{"id": "P1", "devices": [{"id": "a", "name": "Boiler"}, {"id": "b", "name": "Pump"}]}]);
        assert_eq!(socket(&p, None), Some(("P1".into(), "a".into())));
        assert_eq!(socket(&p, Some("pump")), Some(("P1".into(), "b".into())));
        assert_eq!(socket(&p, Some("x")), None);
    }
}
