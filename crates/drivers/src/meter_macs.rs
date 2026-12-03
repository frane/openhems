//! Meter MACS prepaid electricity (marina and park bollards) through the Meter MACS
//! portal. The portal's sign-in is protected by a human check, so the user signs in with a
//! browser and enters the session cookie `__Secure-meter-macs.session_token`.
//!
//! `GET https://portal.meter-macs.com/api/auth/get-session` answers the user with its
//! sites (`site.siteId`, `assets[]` with `assetId`); without sites, `GET /api/accounts/
//! <user id>/sites`. `GET /api/sites/<site>/assets/<asset number>` answers `data.
//! utilityTypes[0]` with `reading` (kWh) and `balance`.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Energy;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const BASE: &str = "https://portal.meter-macs.com";
const COOKIE: &str = "__Secure-meter-macs.session_token";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeterMacsConfig {
    /// Value of the portal's session cookie (or the whole cookie header).
    pub session_cookie: String,
    /// Asset (bollard socket) number; the first asset of the account when empty.
    #[serde(default)]
    pub asset_id: Option<String>,
}

/// The cookie value out of whatever was pasted: the value, `name=value` or a Cookie header.
pub fn cookie_value(raw: &str) -> String {
    let t = raw
        .trim()
        .trim_start_matches("Cookie:")
        .trim_start_matches("cookie:")
        .trim();
    t.split(';')
        .map(str::trim)
        .find_map(|p| {
            let (k, v) = p.split_once('=')?;
            k.trim().ends_with("session_token").then(|| v.trim().to_owned())
        })
        .unwrap_or_else(|| t.to_owned())
}

fn unwrap(v: &Json) -> &Json {
    match v.get("data") {
        Some(d) if d.is_object() || d.is_array() => d,
        _ => v,
    }
}

/// (site, asset) pairs of a session or sites answer.
pub fn assets(v: &Json) -> Vec<(String, String)> {
    let d = unwrap(v);
    let sites = d
        .as_array()
        .or_else(|| d.get("sites")?.as_array())
        .or_else(|| d.pointer("/user/sites")?.as_array())
        .cloned()
        .unwrap_or_default();
    let id = |x: &Json| match x {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    };
    let mut out = Vec::new();
    for s in &sites {
        let site = s.get("site").filter(|x| x.is_object()).unwrap_or(s);
        let Some(site_id) = site.get("siteId").and_then(id) else {
            continue;
        };
        let list = s
            .get("assets")
            .or_else(|| site.get("assets"))
            .and_then(Json::as_array)
            .cloned()
            .unwrap_or_default();
        for a in &list {
            if let Some(a) = a.get("assetId").or_else(|| a.get("_id")).and_then(id) {
                out.push((site_id.clone(), a.trim_start_matches('0').to_owned()));
            }
        }
    }
    out
}

pub struct MeterMacs {
    cfg: MeterMacsConfig,
    cookie: String,
    target: Option<(String, String)>,
}

impl MeterMacs {
    pub fn new(cfg: MeterMacsConfig) -> Self {
        let cookie = cookie_value(&cfg.session_cookie);
        Self {
            cfg,
            cookie,
            target: None,
        }
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        let r = cx
            .http
            .send(
                Request::get(format!("{BASE}{path}"))
                    .header("Cookie", format!("{COOKIE}={}", self.cookie))
                    .header("Accept", "application/json"),
            )
            .await?;
        if r.status == 401 || r.status == 403 {
            return Err(Error::Config(
                "the Meter MACS session has ended; sign in with a browser and enter the new cookie".into(),
            ));
        }
        r.check()?;
        // The portal renews the session cookie now and then.
        if let Some(c) = r.header("set-cookie")
            && let Some(v) = c
                .split(';')
                .next()
                .and_then(|p| p.strip_prefix(&format!("{COOKIE}=")))
            && !v.is_empty()
        {
            self.cookie = v.to_owned();
        }
        r.json()
            .map_err(|_| Error::Config("the Meter MACS session has ended; enter a new cookie".into()))
    }

    async fn target(&mut self, cx: &DriverCx) -> Result<(String, String)> {
        if let Some(t) = &self.target {
            return Ok(t.clone());
        }
        let s = self.get(cx, "/api/auth/get-session").await?;
        let mut list = assets(&s);
        if list.is_empty()
            && let Some(uid) = unwrap(&s)
                .pointer("/user/id")
                .and_then(Json::as_str)
                .map(str::to_owned)
        {
            list = assets(&self.get(cx, &format!("/api/accounts/{uid}/sites")).await?);
        }
        let want = self.cfg.asset_id.clone().unwrap_or_default();
        let want = want.trim().trim_start_matches('0');
        let t = list
            .into_iter()
            .find(|(_, a)| want.is_empty() || a == want)
            .ok_or_else(|| Error::Config("no asset in the Meter MACS account".into()))?;
        self.target = Some(t.clone());
        Ok(t)
    }
}

#[async_trait]
impl Driver for MeterMacs {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Meter MACS".into(),
            model: "Prepaid electricity".into(),
            serial: self.target.as_ref().map(|(s, a)| format!("{s}/{a}")),
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::EnergyIn)],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(300)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.target(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (site, asset) = self.target(cx).await?;
        let d = self.get(cx, &format!("/api/sites/{site}/assets/{asset}")).await?;
        let kwh = unwrap(&d)
            .pointer("/utilityTypes/0/reading")
            .and_then(|x| x.as_f64().or_else(|| x.as_str()?.trim().parse().ok()))
            .ok_or_else(|| Error::Protocol("Meter MACS: no meter reading".into()))?;
        Ok(vec![ChannelUpdate::new(
            "meter",
            Channel::EnergyIn,
            Value::Energy(Energy::wh(kwh * 1000.0)),
            cx.now(),
        )])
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
    use serde_json::json;

    #[test]
    fn session() {
        assert_eq!(cookie_value("abc.def"), "abc.def");
        assert_eq!(
            cookie_value("Cookie: x=1; __Secure-meter-macs.session_token=tok; y=2"),
            "tok"
        );
        let s = json!({"user": {"id": "u1", "sites": [{"site": {"siteId": "CRT_WM"},
            "assets": [{"assetId": "003378", "assetName": "Bollard"}]}]}});
        assert_eq!(assets(&s), vec![("CRT_WM".to_owned(), "3378".to_owned())]);
    }
}
