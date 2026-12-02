//! Charge points on EVC-net portals (50five and other operators running EVC-net, e.g.
//! `https://50five-sbelux.evc-net.com`), signed in like the portal's web page.
//!
//! The login page `/Login/Login` carries a hidden `_token`; posting `emailField`,
//! `passwordField`, `Login` and `_token` answers a redirect to `/` or `/Overview` and sets
//! the `PHPSESSID` cookie (a redirect to `/2fa` means the account asks for an e-mail code).
//! Data comes from `POST /api/ajax` with the form field `requests`, a JSON batch like
//! `{"0": {"handler": "\\LMS\\EV\\AsyncServices\\RechargeSpotsAsyncService", "method":
//! "overview", "params": {"rechargeSpotId": "<id>"}}}`; the answer's `[0][channel - 1]`
//! carries `MOM_POWER_KW` and `TRANS_ENERGY_DELIVERED_KWH` (numbers, or text with a decimal
//! comma). The `action` method with `StartTransaction` (with `customer` and `card`) and
//! `StopTransaction` starts and stops charging.

use std::sync::Arc;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::vehicles::web::Session;

const SPOTS: &str = "\\LMS\\EV\\AsyncServices\\RechargeSpotsAsyncService";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvcnetConfig {
    /// Portal address, e.g. `https://50five-sbelux.evc-net.com`.
    pub url: String,
    pub username: String,
    pub password: String,
    /// Recharge spot ID as shown in the portal.
    pub spot_id: String,
    #[serde(default = "one")]
    pub channel: u32,
    /// Customer and card IDs for starting a session (from the portal).
    #[serde(default)]
    pub customer_id: String,
    #[serde(default)]
    pub card_id: String,
}

fn one() -> u32 {
    1
}

pub struct Evcnet {
    cfg: EvcnetConfig,
    session: Option<Session>,
    stopped: bool,
}

fn number(v: &Json) -> Option<f64> {
    match v {
        Json::Number(n) => n.as_f64(),
        Json::String(s) if s.contains(',') => s.trim().replace('.', "").replace(',', ".").parse().ok(),
        Json::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Channel updates from an overview answer.
pub fn updates(d: &Json, channel: u32, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let i = channel.saturating_sub(1) as usize;
    let Some(c) = d.get(0).and_then(|x| x.get(i)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(kw) = c.get("MOM_POWER_KW").and_then(number) {
        out.push(ChannelUpdate::new(
            "charger",
            Channel::Power,
            Value::Power(Power::watts(kw * 1000.0)),
            now,
        ));
        out.push(ChannelUpdate::new(
            "charger",
            Channel::Active,
            Value::Bool(kw > 0.0),
            now,
        ));
    }
    out
}

impl Evcnet {
    pub fn new(cfg: EvcnetConfig) -> Self {
        Self {
            cfg,
            session: None,
            stopped: false,
        }
    }

    fn base(&self) -> String {
        self.cfg.url.trim().trim_end_matches('/').to_string()
    }

    async fn login(&mut self, http: Arc<dyn Http>) -> Result<()> {
        let base = self.base();
        let mut s = Session::new(http);
        let page = s.send(Request::get(format!("{base}/Login/Login"))).await?;
        let token =
            regex::Regex::new(r#"name="_token"[^>]*value="([^"]*)"|value="([^"]*)"[^>]*name="_token""#)
                .ok()
                .and_then(|re| {
                    re.captures(&page.text())
                        .and_then(|c| c.get(1).or_else(|| c.get(2)).map(|m| m.as_str().to_string()))
                });
        let mut fields = vec![
            ("emailField", self.cfg.username.as_str()),
            ("passwordField", self.cfg.password.as_str()),
            ("Login", "Login"),
        ];
        if let Some(t) = token.as_deref() {
            fields.push(("_token", t));
        }
        let r = s
            .send(
                Request::post(format!("{base}/Login/Login"))
                    .header("Origin", base.clone())
                    .header("Referer", format!("{base}/Login/Login"))
                    .form(&fields),
            )
            .await?;
        let to = r.header("location").unwrap_or_default().to_string();
        if !(300..400).contains(&r.status) {
            return Err(Error::Config("EVC-net: e-mail or password refused".into()));
        }
        if to.ends_with("/2fa") {
            return Err(Error::Config(
                "EVC-net: the account asks for an e-mail code; switch the second step off for it".into(),
            ));
        }
        self.session = Some(s);
        Ok(())
    }

    async fn ajax(&mut self, cx: &DriverCx, method: &str, params: Json) -> Result<Json> {
        let body = json!({"0": {"handler": SPOTS, "method": method, "params": params}}).to_string();
        for attempt in 0..2 {
            if self.session.is_none() {
                self.login(cx.http.clone()).await?;
            }
            let base = self.base();
            let s = self.session.as_mut().expect("signed in");
            let r = s
                .send(Request::post(format!("{base}/api/ajax")).form(&[("requests", body.as_str())]))
                .await?;
            let v: Option<Json> = (r.status == 200)
                .then(|| serde_json::from_slice(&r.body).ok())
                .flatten();
            match v {
                Some(v) if v.is_array() => return Ok(v),
                _ if attempt == 0 => self.session = None,
                _ => {}
            }
        }
        Err(Error::Protocol("EVC-net: unexpected answer".into()))
    }

    async fn action(&mut self, cx: &DriverCx, start: bool) -> Result<()> {
        let mut p = json!({
            "action": if start { "StartTransaction" } else { "StopTransaction" },
            "rechargeSpotId": self.cfg.spot_id,
            "clickedButtonId": 0,
            "channel": self.cfg.channel.to_string(),
        });
        if start {
            p["customer"] = self.cfg.customer_id.clone().into();
            p["card"] = self.cfg.card_id.clone().into();
        }
        self.ajax(cx, "action", p).await.map(|_| ())
    }
}

#[async_trait]
impl Driver for Evcnet {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "EVC-net".into(),
            model: "Charge point (EVC-net portal)".into(),
            serial: Some(self.cfg.spot_id.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.login(cx.http.clone()).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self
            .ajax(cx, "overview", json!({"rechargeSpotId": self.cfg.spot_id}))
            .await?;
        Ok(updates(&d, self.cfg.channel, cx.now()))
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let on = v.as_bool().unwrap_or(false);
        if on && (self.cfg.customer_id.is_empty() || self.cfg.card_id.is_empty()) {
            return Err(Error::Config(
                "EVC-net: customer and card ID are needed to start".into(),
            ));
        }
        self.action(cx, on).await?;
        self.stopped = !on;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.stopped && !self.cfg.card_id.is_empty() {
            self.action(cx, true).await?;
            self.stopped = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_channel() {
        let d = json!([[{"MOM_POWER_KW": "7,36"}, {"MOM_POWER_KW": 0}]]);
        let u = updates(&d, 1, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(7360.0)));
        let u = updates(&d, 2, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[1].value, Value::Bool(false));
    }
}
