//! Electric heaters with a Helki "Smartbox" (Haverland, Ducasa, Elnur, Climastar, Lucht LHZ,
//! Technotherm and others) through the Helki cloud.
//!
//! `POST https://<server>.helki.com/client/token` with the reseller's client as basic
//! authentication and `grant_type=password` answers `access_token`, `refresh_token` and
//! `expires_in`. `GET /api/v2/devs` lists the boxes (`devs[].dev_id`, `invited_to`),
//! `devs/<id>/mgr/nodes` their heaters (`nodes[] {addr, type}`: `htr` heater, `acm`
//! storage heater, `htr_mod`), `devs/<id>/<type>/<addr>/status` `active`, `power` (W),
//! `mtemp`, `mode` and `sync_status`; `htr_mod` heaters draw their rated power
//! (`.../setup` `power`) while active. `POST .../status` with `{"mode": ..}` sets the mode
//! (`off`, `auto`, `manual`).

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

/// Client of the generic Helki app (basic authentication, Base64).
const GENERIC_CLIENT: &str = "NTRiY2NiZmI0MWE5YTUxMTNmMDQ4OGQwOnZkaXZkaQ==";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SmartboxConfig {
    pub username: String,
    pub password: String,
    /// API host of the reseller below helki.com, e.g. `api`, `api-haverland`, `api-elnur`.
    #[serde(default = "api")]
    pub server: String,
    /// The reseller app's client (Base64 `id:secret`), when it differs from the generic one.
    #[serde(default)]
    pub client: Option<String>,
}

fn api() -> String {
    "api".into()
}

fn num(v: Option<&Json>) -> Option<f64> {
    let v = v?;
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}

/// Power a heater draws (W), from its status and (for `htr_mod`) its rated power.
pub fn node_power(kind: &str, status: &Json, rated: Option<f64>) -> f64 {
    let active = status.get("active").and_then(Json::as_bool) == Some(true)
        || status.get("heating").and_then(Json::as_bool) == Some(true);
    match kind {
        "htr_mod" => {
            if active {
                rated.unwrap_or(0.0)
            } else {
                0.0
            }
        }
        "acm" => num(status.get("power")).unwrap_or(0.0),
        _ => {
            if status.get("sync_status").and_then(Json::as_str) == Some("ok") && active {
                num(status.get("power")).unwrap_or(0.0)
            } else {
                0.0
            }
        }
    }
}

pub struct Smartbox {
    cfg: SmartboxConfig,
    token: Option<(String, i64)>,
    refresh: Option<String>,
    /// (box, type, addr)
    nodes: Vec<(String, String, i64)>,
    rated: BTreeMap<String, f64>,
    modes: BTreeMap<String, String>,
    switched_off: bool,
}

impl Smartbox {
    pub fn new(cfg: SmartboxConfig) -> Self {
        Self {
            cfg,
            token: None,
            refresh: None,
            nodes: Vec::new(),
            rated: BTreeMap::new(),
            modes: BTreeMap::new(),
            switched_off: false,
        }
    }

    fn host(&self) -> String {
        format!("https://{}.helki.com", self.cfg.server.trim())
    }

    async fn auth(&mut self, cx: &DriverCx) -> Result<String> {
        let now = cx.now().as_second();
        if let Some((t, exp)) = &self.token
            && *exp > now + 60
        {
            return Ok(t.clone());
        }
        let client = self
            .cfg
            .client
            .clone()
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| GENERIC_CLIENT.into());
        let form: Vec<(&str, String)> = match &self.refresh {
            Some(r) => vec![
                ("grant_type", "refresh_token".into()),
                ("refresh_token", r.clone()),
            ],
            None => vec![
                ("grant_type", "password".into()),
                ("username", self.cfg.username.trim().into()),
                ("password", self.cfg.password.clone()),
            ],
        };
        let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let r = cx
            .http
            .send(
                Request::post(format!("{}/client/token", self.host()))
                    .header("Authorization", format!("Basic {}", client.trim()))
                    .form(&pairs),
            )
            .await?;
        if !r.is_success() {
            self.refresh = None;
            self.token = None;
            return Err(Error::Device(format!(
                "Smartbox sign-in refused (HTTP {})",
                r.status
            )));
        }
        let v: Json = r.json()?;
        let t = v
            .get("access_token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("Smartbox: no access token".into()))?
            .to_owned();
        let exp = now + v.get("expires_in").and_then(Json::as_i64).unwrap_or(3600);
        self.refresh = v.get("refresh_token").and_then(Json::as_str).map(str::to_owned);
        self.token = Some((t.clone(), exp));
        Ok(t)
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        let t = self.auth(cx).await?;
        let r = cx
            .http
            .send(Request::get(format!("{}/api/v2/{path}", self.host())).bearer(&t))
            .await?;
        if r.status == 401 {
            self.token = None;
        }
        r.check()?;
        Ok(r.json()?)
    }

    async fn discover(&mut self, cx: &DriverCx) -> Result<()> {
        let d = self.get(cx, "devs").await?;
        let ids: Vec<String> = ["devs", "invited_to"]
            .iter()
            .flat_map(|k| d.get(*k).and_then(Json::as_array).cloned().unwrap_or_default())
            .filter_map(|b| b.get("dev_id").and_then(Json::as_str).map(str::to_owned))
            .collect();
        let mut nodes = Vec::new();
        for id in ids {
            let n = self.get(cx, &format!("devs/{id}/mgr/nodes")).await?;
            for node in n.get("nodes").and_then(Json::as_array).into_iter().flatten() {
                let kind = node.get("type").and_then(Json::as_str).unwrap_or("");
                let addr = node.get("addr").and_then(Json::as_i64).unwrap_or(0);
                if matches!(kind, "htr" | "acm" | "htr_mod") {
                    nodes.push((id.clone(), kind.to_owned(), addr));
                }
            }
        }
        if nodes.is_empty() {
            return Err(Error::Device("Smartbox: no heaters in the account".into()));
        }
        for (id, kind, addr) in nodes.clone() {
            if kind == "htr_mod" {
                let s = self.get(cx, &format!("devs/{id}/{kind}/{addr}/setup")).await?;
                if let Some(p) = num(s.get("power")) {
                    self.rated.insert(format!("{id}/{kind}/{addr}"), p);
                }
            }
        }
        self.nodes = nodes;
        Ok(())
    }
}

#[async_trait]
impl Driver for Smartbox {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Helki".into(),
            model: "Smartbox electric heaters (cloud)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heaters".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.discover(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.nodes.is_empty() {
            self.discover(cx).await?;
        }
        let mut watts = 0.0;
        let mut any = false;
        for (id, kind, addr) in self.nodes.clone() {
            let key = format!("{id}/{kind}/{addr}");
            let s = self.get(cx, &format!("devs/{key}/status")).await?;
            watts += node_power(&kind, &s, self.rated.get(&key).copied());
            any |= s.get("active").and_then(Json::as_bool) == Some(true);
            if let Some(m) = s.get("mode").and_then(Json::as_str).filter(|m| *m != "off") {
                self.modes.insert(key, m.to_owned());
            }
        }
        let now = cx.now();
        Ok(vec![
            ChannelUpdate::new("heaters", Channel::Power, Value::Power(Power::watts(watts)), now),
            ChannelUpdate::new("heaters", Channel::Active, Value::Bool(any), now),
        ])
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let on = v.as_bool().unwrap_or(false);
        for (id, kind, addr) in self.nodes.clone() {
            if kind == "htr_mod" {
                continue;
            }
            let key = format!("{id}/{kind}/{addr}");
            let mode = if on {
                self.modes.get(&key).cloned().unwrap_or_else(|| "auto".into())
            } else {
                "off".into()
            };
            let t = self.auth(cx).await?;
            let r = cx
                .http
                .send(
                    Request::post(format!("{}/api/v2/devs/{key}/status", self.host()))
                        .bearer(&t)
                        .json(&json!({ "mode": mode })),
                )
                .await?;
            r.check()?;
        }
        self.switched_off = !on;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        // Only heaters the HEMS switched off go back to their mode.
        if self.switched_off {
            self.apply(cx, "heaters", Control::Switch, &Value::Bool(true))
                .await?;
        }
        Ok(())
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power() {
        let s = json!({"active": true, "power": "1250", "sync_status": "ok", "mode": "auto"});
        assert_eq!(node_power("htr", &s, None), 1250.0);
        assert_eq!(
            node_power("htr", &json!({"active": false, "power": "1250"}), None),
            0.0
        );
        assert_eq!(node_power("acm", &json!({"power": "800"}), None), 800.0);
        assert_eq!(
            node_power("htr_mod", &json!({"active": true}), Some(2000.0)),
            2000.0
        );
    }
}
