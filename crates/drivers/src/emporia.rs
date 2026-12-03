//! Emporia energy monitors (Vue), EV chargers, smart outlets and linked vehicles through the
//! Emporia cloud.
//!
//! Sign-in with the Amazon Cognito user pool `us-east-2_ghlOXVLi1` (client
//! `4qte47jbstod8apnfic0bunmrq`, SRP); requests to `https://api.emporiaenergy.com` carry
//! the ID token in the header `authtoken`. `GET customers/devices` lists `devices[]` (with
//! nested `devices[]`) by `deviceGid`, with `evCharger` or `outlet` objects where present.
//! `GET AppAPI?apiMethod=getDeviceListUsages&deviceGids=<gid>&instant=<UTC>&scale=1MIN&energyUnit=KilowattHours`
//! answers `deviceListUsages.devices[].channelUsages[] {channelNum, usage}`: kWh over the
//! minute, channel `1,2,3` is the device total. `GET customers/devices/status` answers
//! `evChargers[] {deviceGid, loadGid, chargerOn, chargingRate, maxChargingRate, status}` and
//! `outlets[] {deviceGid, loadGid, outletOn}`; `PUT devices/evcharger` and `PUT
//! devices/outlet` with these objects set them. `GET customers/vehicles` lists
//! `vehicleGid`s, `GET vehicles/v2/settings?vehicleGid=<gid>` answers `settings
//! {batteryLevel, chargingState, chargeLimitPercent}`.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const API: &str = "https://api.emporiaenergy.com";
const POOL: &str = "us-east-2_ghlOXVLi1";
const CLIENT: &str = "4qte47jbstod8apnfic0bunmrq";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EmporiaConfig {
    pub username: String,
    pub password: String,
    /// `monitor`, `charger`, `outlet` or `vehicle`.
    pub kind: String,
    /// Device (or vehicle) GID; the first of its kind when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Monitor,
    Charger,
    Outlet,
    Vehicle,
}

/// Power (W) of a device's total channel from a usage answer (kWh per minute).
pub fn usage_power(v: &Json, gid: i64) -> Option<f64> {
    v.pointer("/deviceListUsages/devices")?
        .as_array()?
        .iter()
        .find(|d| d.get("deviceGid").and_then(Json::as_i64) == Some(gid))?
        .get("channelUsages")?
        .as_array()?
        .iter()
        .find(|c| c.get("channelNum").and_then(Json::as_str) == Some("1,2,3"))?
        .get("usage")?
        .as_f64()
        .map(|kwh| kwh * 60_000.0)
}

/// All devices of a `customers/devices` answer, nested ones included.
pub fn devices(v: &Json) -> Vec<Json> {
    let mut out = Vec::new();
    for d in v.get("devices").and_then(Json::as_array).into_iter().flatten() {
        out.push(d.clone());
        out.extend(
            d.get("devices")
                .and_then(Json::as_array)
                .cloned()
                .unwrap_or_default(),
        );
    }
    out
}

pub struct Emporia {
    cfg: EmporiaConfig,
    kind: Kind,
    token: Option<(String, i64)>,
    refresh: Option<String>,
    gid: Option<i64>,
    /// Charger settings before the first change.
    original: Option<Json>,
}

impl Emporia {
    pub fn new(cfg: EmporiaConfig) -> Self {
        let kind = match cfg.kind.trim() {
            "charger" => Kind::Charger,
            "outlet" => Kind::Outlet,
            "vehicle" => Kind::Vehicle,
            _ => Kind::Monitor,
        };
        Self {
            cfg,
            kind,
            token: None,
            refresh: None,
            gid: None,
            original: None,
        }
    }

    async fn auth(&mut self, cx: &DriverCx) -> Result<String> {
        let now = cx.now();
        if let Some((t, exp)) = &self.token
            && *exp > now.as_second() + 60
        {
            return Ok(t.clone());
        }
        let refreshed = match &self.refresh {
            Some(r) => crate::cognito::refresh(cx.http.as_ref(), POOL, CLIENT, r)
                .await
                .ok(),
            None => None,
        };
        let t = match refreshed {
            Some(t) => t,
            None => {
                crate::cognito::sign_in(
                    cx.http.as_ref(),
                    POOL,
                    CLIENT,
                    None,
                    self.cfg.username.trim(),
                    &self.cfg.password,
                    now,
                )
                .await?
            }
        };
        if !t.refresh.is_empty() {
            self.refresh = Some(t.refresh.clone());
        }
        self.token = Some((t.id.clone(), now.as_second() + t.expires_in));
        Ok(t.id)
    }

    async fn call(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<Json> {
        for attempt in 0..2 {
            let t = self.auth(cx).await?;
            let r = cx.http.send(make().header("authtoken", t)).await?;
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
        Err(Error::Device("Emporia refused the session".into()))
    }

    fn want(&self) -> Option<i64> {
        self.cfg.device_id.as_deref().and_then(|s| s.trim().parse().ok())
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<i64> {
        if let Some(g) = self.gid {
            return Ok(g);
        }
        let want = self.want();
        let gid = if self.kind == Kind::Vehicle {
            let v = self
                .call(cx, || Request::get(format!("{API}/customers/vehicles")))
                .await?;
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.get("vehicleGid").and_then(Json::as_i64))
                .find(|g| want.is_none_or(|w| w == *g))
        } else {
            let v = self
                .call(cx, || Request::get(format!("{API}/customers/devices")))
                .await?;
            let kind = self.kind;
            devices(&v)
                .into_iter()
                .filter(|d| {
                    let has = |k: &str| d.get(k).is_some_and(|x| !x.is_null());
                    match kind {
                        Kind::Charger => has("evCharger"),
                        Kind::Outlet => has("outlet"),
                        _ => !has("evCharger") && !has("outlet"),
                    }
                })
                .filter_map(|d| d.get("deviceGid").and_then(Json::as_i64))
                .find(|g| want.is_none_or(|w| w == *g))
        };
        let g = gid.ok_or_else(|| Error::Config("no such Emporia device in the account".into()))?;
        self.gid = Some(g);
        Ok(g)
    }

    async fn power(&mut self, cx: &DriverCx, gid: i64) -> Result<Option<f64>> {
        let instant = cx.now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
        let url = format!(
            "{API}/AppAPI?apiMethod=getDeviceListUsages&deviceGids={gid}&instant={instant}&scale=1MIN&energyUnit=KilowattHours"
        );
        let v = self.call(cx, || Request::get(url.clone())).await?;
        Ok(usage_power(&v, gid))
    }

    async fn status(&mut self, cx: &DriverCx, list: &str, gid: i64) -> Result<Option<Json>> {
        let v = self
            .call(cx, || Request::get(format!("{API}/customers/devices/status")))
            .await?;
        Ok(v.get(list)
            .and_then(Json::as_array)
            .and_then(|a| {
                a.iter()
                    .find(|x| x.get("deviceGid").and_then(Json::as_i64) == Some(gid))
            })
            .cloned())
    }

    async fn put_charger(&mut self, cx: &DriverCx, c: &Json) -> Result<()> {
        let body = serde_json::json!({
            "deviceGid": c["deviceGid"], "loadGid": c["loadGid"], "chargerOn": c["chargerOn"],
            "chargingRate": c["chargingRate"], "maxChargingRate": c["maxChargingRate"],
        });
        self.call(cx, || {
            Request::put(format!("{API}/devices/evcharger")).json(&body)
        })
        .await
        .map(|_| ())
    }

    fn key(&self) -> (&'static str, AssetKind) {
        match self.kind {
            Kind::Monitor => ("grid", AssetKind::Grid),
            Kind::Charger => ("charger", AssetKind::Wallbox),
            Kind::Outlet => ("outlet", AssetKind::Load),
            Kind::Vehicle => ("vehicle", AssetKind::Vehicle),
        }
    }
}

#[async_trait]
impl Driver for Emporia {
    fn describe(&self) -> DeviceDescription {
        let (key, kind) = self.key();
        let caps = match self.kind {
            Kind::Monitor => vec![Capability::Reads(Channel::Power)],
            Kind::Charger => vec![
                Capability::Reads(Channel::Power),
                Capability::Reads(Channel::Status),
                Capability::Reads(Channel::CurrentLimit),
                Capability::Accepts(Control::CurrentLimit),
            ],
            Kind::Outlet => vec![
                Capability::Reads(Channel::Power),
                Capability::Reads(Channel::SwitchState),
                Capability::Accepts(Control::Switch),
            ],
            Kind::Vehicle => vec![
                Capability::Reads(Channel::Soc),
                Capability::Reads(Channel::Status),
            ],
        };
        DeviceDescription {
            vendor: "Emporia".into(),
            model: format!("{} (cloud)", self.cfg.kind.trim()),
            serial: self.gid.map(|g| g.to_string()),
            firmware: None,
            assets: vec![AssetDescription {
                key: key.into(),
                kind,
                capabilities: caps,
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(if self.kind == Kind::Vehicle { 300 } else { 60 })
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.find(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let gid = self.find(cx).await?;
        let (key, _) = self.key();
        let now = cx.now();
        let mut out = Vec::new();
        let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new(key, c, v, now));
        if self.kind == Kind::Vehicle {
            let v = self
                .call(cx, || {
                    Request::get(format!("{API}/vehicles/v2/settings?vehicleGid={gid}"))
                })
                .await?;
            let s = v.get("settings").cloned().unwrap_or(Json::Null);
            if let Some(b) = s.get("batteryLevel").and_then(crate::vehicles::num) {
                push(Channel::Soc, Value::Soc(Soc::percent(b)));
            }
            if let Some(t) = s.get("chargingState").and_then(Json::as_str) {
                push(Channel::Status, Value::Text(t.to_owned()));
            }
            return Ok(out);
        }
        let p = self.power(cx, gid).await?;
        let st = match self.kind {
            Kind::Charger => self.status(cx, "evChargers", gid).await?,
            Kind::Outlet => self.status(cx, "outlets", gid).await?,
            _ => None,
        };
        let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new(key, c, v, now));
        if let Some(p) = p {
            push(Channel::Power, Value::Power(Power::watts(p)));
        }
        if let Some(s) = st {
            if let Some(t) = s.get("status").and_then(Json::as_str) {
                push(Channel::Status, Value::Text(t.to_owned()));
            }
            if self.kind == Kind::Charger {
                let on = s.get("chargerOn").and_then(Json::as_bool).unwrap_or(false);
                let a = s.get("chargingRate").and_then(Json::as_f64).unwrap_or(0.0);
                push(Channel::CurrentLimit, Value::Number(if on { a } else { 0.0 }));
            }
            if let Some(on) = s.get("outletOn").and_then(Json::as_bool) {
                push(Channel::SwitchState, Value::Bool(on));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let gid = self.find(cx).await?;
        match (self.kind, c) {
            (Kind::Outlet, Control::Switch) => {
                let s = self
                    .status(cx, "outlets", gid)
                    .await?
                    .ok_or_else(|| Error::Device("outlet not in the status".into()))?;
                let body = serde_json::json!({
                    "deviceGid": gid, "loadGid": s["loadGid"], "outletOn": v.as_bool().unwrap_or(false),
                });
                self.call(cx, || Request::put(format!("{API}/devices/outlet")).json(&body))
                    .await?;
            }
            (Kind::Charger, Control::CurrentLimit) => {
                let a = v
                    .as_current()
                    .map(|a| a.a())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                let mut s = self
                    .status(cx, "evChargers", gid)
                    .await?
                    .ok_or_else(|| Error::Device("charger not in the status".into()))?;
                if self.original.is_none() {
                    self.original = Some(s.clone());
                }
                let max = s.get("maxChargingRate").and_then(Json::as_f64).unwrap_or(32.0);
                if a < 6.0 {
                    s["chargerOn"] = false.into();
                } else {
                    s["chargerOn"] = true.into();
                    s["chargingRate"] = (a.min(max).floor() as i64).into();
                }
                self.put_charger(cx, &s).await?;
            }
            (_, c) => return Err(Error::Unsupported(format!("{c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if let Some(o) = self.original.take() {
            self.put_charger(cx, &o).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage() {
        let v = json!({"deviceListUsages": {"devices": [{"deviceGid": 7, "channelUsages": [
            {"channelNum": "1", "usage": 0.01}, {"channelNum": "1,2,3", "usage": 0.025}]}]}});
        assert!((usage_power(&v, 7).unwrap() - 1500.0).abs() < 1e-9);
        assert_eq!(usage_power(&v, 8), None);
        let d = json!({"devices": [{"deviceGid": 1, "devices": [{"deviceGid": 2, "outlet": {"outletOn": true}}]}]});
        assert_eq!(devices(&d).len(), 2);
    }
}
