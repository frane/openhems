//! OBI ENERGY TRACKER (meter sensors and outlets behind an OBI bridge) through the OBI cloud.
//!
//! Sign-in with OpenID Connect and PKCE at `auth.obi.com` (realm `energy-tracker-clients`,
//! public client `home-assistant-user`, scope with `offline_access`). The API
//! `https://energy-tracking-backend.prod-eks.dbs.obi.solutions` takes the access token as
//! bearer and vendor media types: `GET /bridges` (`...bridge.v2+json`) lists bridges with
//! `sensors[]` and `outlets[]` (`id`, `isOnline`, outlets `state` `on`/`off`);
//! `GET /historical-data/<bridge>/measures?to=now&duration=PT15M&measures=energy&measures=negative_energy`
//! (`...historical-record.v2+json`) answers `devices.<id>[] {time, value, measure}`, meter
//! readings in Wh (`energy` import, `negative_energy` feed-in); `PATCH /outlets/<id>` with
//! `{"id", "state"}` (`...outlet.v1+json`) switches an outlet. Power is the average over the
//! last two readings.

use std::path::PathBuf;

use async_trait::async_trait;
use openhems_driver::http_json::OAuth;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::vehicles::State;

const OIDC: &str = "https://auth.obi.com/auth/realms/energy-tracker-clients/protocol/openid-connect";
const API: &str = "https://energy-tracking-backend.prod-eks.dbs.obi.solutions";
const CLIENT: &str = "home-assistant-user";
const VND: &str = "application/vnd.obi.companion.energy-tracking";

/// The OAuth endpoints of the sign-in.
pub fn oauth() -> OAuth {
    OAuth {
        authorize: format!("{OIDC}/auth"),
        token: format!("{OIDC}/token"),
        client_id: CLIENT.into(),
        client_secret: None,
        redirect_uri: "https://my.home-assistant.io/redirect/oauth".into(),
        scope: "openid email profile offline_access".into(),
        pkce: true,
        extra: Default::default(),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObiEnergyConfig {
    /// Refresh token from the sign-in.
    #[serde(default)]
    pub credentials: String,
    /// Sensor or outlet ID; the first sensor when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

/// (time, Wh) readings of one measure, oldest first.
pub fn series(records: &Json, measure: &str) -> Vec<(jiff::Timestamp, f64)> {
    let mut v: Vec<(jiff::Timestamp, f64)> = records
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r.get("measure").and_then(Json::as_str).unwrap_or("energy") == measure)
        .filter_map(|r| {
            let t = r.get("time")?.as_str()?.replace(' ', "T");
            let t = t.parse::<jiff::Timestamp>().ok()?;
            Some((t, crate::vehicles::num(r.get("value")?)?))
        })
        .collect();
    v.sort_by_key(|x| x.0);
    v
}

/// Average power (W) between the last two readings.
pub fn power(s: &[(jiff::Timestamp, f64)]) -> Option<f64> {
    let [.., a, b] = s else { return None };
    let h = (b.0 - a.0).as_secs_f64() / 3600.0;
    (h > 0.0).then(|| (b.1 - a.1) / h)
}

pub struct ObiEnergy {
    cfg: ObiEnergyConfig,
    state: State,
    access: Option<(String, i64)>,
    /// (bridge, device, outlet)
    device: Option<(String, String, bool)>,
}

impl ObiEnergy {
    pub fn new(cfg: ObiEnergyConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = cfg.credentials.chars().rev().take(8).collect();
        Self {
            state: State::load(state_dir, &format!("obi-energy-{tag}")),
            cfg,
            access: None,
            device: None,
        }
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        let now = cx.now().as_second();
        if let Some((t, exp)) = &self.access
            && *exp > now + 60
        {
            return Ok(t.clone());
        }
        let refresh = self
            .state
            .str("refresh_token")
            .map(str::to_owned)
            .unwrap_or_else(|| self.cfg.credentials.trim().to_owned());
        if refresh.is_empty() {
            return Err(Error::Config("sign in to the OBI account first".into()));
        }
        let r = cx
            .http
            .send(Request::post(format!("{OIDC}/token")).form(&[
                ("grant_type", "refresh_token"),
                ("client_id", CLIENT),
                ("refresh_token", &refresh),
            ]))
            .await?;
        if matches!(r.status, 400 | 401) {
            self.state.remove("refresh_token");
            self.state.save();
            return Err(Error::Config("the OBI sign-in expired, sign in again".into()));
        }
        let v: Json = r.json()?;
        let t = v
            .get("access_token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("OBI: no access token".into()))?
            .to_owned();
        if let Some(rt) = v.get("refresh_token").and_then(Json::as_str) {
            self.state.set("refresh_token", rt);
            self.state.save();
        }
        self.access = Some((
            t.clone(),
            now + v.get("expires_in").and_then(Json::as_i64).unwrap_or(300),
        ));
        Ok(t)
    }

    async fn get(&mut self, cx: &DriverCx, path: &str, accept: &str) -> Result<Json> {
        let t = self.token(cx).await?;
        let r = cx
            .http
            .send(
                Request::get(format!("{API}{path}"))
                    .bearer(&t)
                    .header("Accept", accept),
            )
            .await?;
        if matches!(r.status, 401 | 403) {
            self.access = None;
        }
        Ok(r.json()?)
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<(String, String, bool)> {
        if let Some(d) = &self.device {
            return Ok(d.clone());
        }
        let b = self.get(cx, "/bridges", &format!("{VND}.bridge.v2+json")).await?;
        let want = self
            .cfg
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut found = None;
        for bridge in b.as_array().into_iter().flatten() {
            let Some(bid) = bridge.get("id").and_then(Json::as_str) else {
                continue;
            };
            for (key, outlet) in [("sensors", false), ("outlets", true)] {
                for d in bridge.get(key).and_then(Json::as_array).into_iter().flatten() {
                    let Some(id) = d.get("id").and_then(Json::as_str) else {
                        continue;
                    };
                    let pick = match want {
                        Some(w) => w == id,
                        None => !outlet,
                    };
                    if pick && found.is_none() {
                        found = Some((bid.to_owned(), id.to_owned(), outlet));
                    }
                }
            }
        }
        let d =
            found.ok_or_else(|| Error::Config("no such OBI ENERGY TRACKER device in the account".into()))?;
        self.device = Some(d.clone());
        Ok(d)
    }

    fn asset(&self) -> (&'static str, AssetKind) {
        match &self.device {
            Some((_, _, true)) => ("outlet", AssetKind::Load),
            _ => ("meter", AssetKind::Meter),
        }
    }
}

#[async_trait]
impl Driver for ObiEnergy {
    fn describe(&self) -> DeviceDescription {
        let (key, kind) = self.asset();
        let mut caps = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::EnergyIn),
        ];
        if kind == AssetKind::Load {
            caps.push(Capability::Reads(Channel::SwitchState));
            caps.push(Capability::Accepts(Control::Switch));
        } else {
            caps.push(Capability::Reads(Channel::EnergyOut));
        }
        DeviceDescription {
            vendor: "OBI".into(),
            model: "ENERGY TRACKER (cloud)".into(),
            serial: self.device.as_ref().map(|d| d.1.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: key.into(),
                kind,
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
        let (bridge, id, outlet) = self.find(cx).await?;
        let m = self
            .get(
                cx,
                &format!(
                    "/historical-data/{bridge}/measures?to=now&duration=PT15M&measures=energy&measures=negative_energy"
                ),
                &format!("{VND}.historical-record.v2+json"),
            )
            .await?;
        let recs = m
            .pointer(&format!("/devices/{id}"))
            .cloned()
            .unwrap_or(Json::Null);
        let imp = series(&recs, "energy");
        let exp = series(&recs, "negative_energy");
        let (key, _) = self.asset();
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(p) = power(&imp) {
            let p = p - power(&exp).unwrap_or(0.0);
            out.push(ChannelUpdate::new(
                key,
                Channel::Power,
                Value::Power(Power::watts(p)),
                now,
            ));
        }
        if let Some((_, e)) = imp.last() {
            out.push(ChannelUpdate::new(
                key,
                Channel::EnergyIn,
                Value::Energy(Energy::wh(*e)),
                now,
            ));
        }
        if let Some((_, e)) = exp.last() {
            out.push(ChannelUpdate::new(
                key,
                Channel::EnergyOut,
                Value::Energy(Energy::wh(*e)),
                now,
            ));
        }
        if outlet {
            let b = self.get(cx, "/bridges", &format!("{VND}.bridge.v2+json")).await?;
            let on = b
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|x| {
                    x.get("outlets")
                        .and_then(Json::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .find(|o| o.get("id").and_then(Json::as_str) == Some(id.as_str()))
                .and_then(|o| o.get("state").and_then(Json::as_str).map(|s| s == "on"));
            if let Some(on) = on {
                out.push(ChannelUpdate::new(
                    key,
                    Channel::SwitchState,
                    Value::Bool(on),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (_, id, outlet) = self.find(cx).await?;
        if c != Control::Switch || !outlet {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let state = if v.as_bool().unwrap_or(false) { "on" } else { "off" };
        let t = self.token(cx).await?;
        let ct = format!("{VND}.outlet.v1+json");
        let mut req = Request::patch(format!("{API}/outlets/{id}"))
            .bearer(&t)
            .header("Accept", ct.clone())
            .header("Content-Type", ct);
        req.body = Some(serde_json::to_vec(&json!({"id": id, "state": state})).unwrap_or_default());
        let r = cx.http.send(req).await?;
        if r.status == 504 {
            return Err(Error::Device(
                "the outlet did not answer, it may be offline".into(),
            ));
        }
        r.check()?;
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
    fn readings() {
        let r = json!([
            {"time": "2026-12-03T10:00:00Z", "value": 1000.0, "measure": "energy"},
            {"time": "2026-12-03T10:15:00Z", "value": 1250.0, "measure": "energy"},
            {"time": "2026-12-03T10:15:00Z", "value": 50.0, "measure": "negative_energy"},
        ]);
        let s = series(&r, "energy");
        assert_eq!(s.len(), 2);
        assert!((power(&s).unwrap() - 1000.0).abs() < 1e-9);
        assert_eq!(power(&series(&r, "negative_energy")), None);
    }
}
