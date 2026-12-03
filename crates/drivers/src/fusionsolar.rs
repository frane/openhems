//! Huawei FusionSolar through the Northbound API of the FusionSolar portal. The installer
//! creates a Northbound API account (user name and system code) in the portal; the address
//! is the region's portal, for example `https://eu5.fusionsolar.huawei.com`.
//!
//! `POST /thirdData/login` with `{userName, systemCode}` answers with the session token in
//! the `xsrf-token` header, which every further request carries in the same header.
//! Answers carry `failCode`: 0 is success, 305 an expired session, 407 too many requests.
//! `getStationList` (or `stations` with `{pageNo}` where the account lacks it) lists the
//! plants, `getDevList` with `{stationCodes}` their devices (`id`, `devTypeId`), and
//! `getDevRealKpi` with `{devIds, devTypeId}` the live values in `data[].dataItemMap`.
//!
//! Device types: 1 string inverter, 38 residential inverter (`active_power` in kW),
//! 39 battery (`battery_soc` in %), 17 grid meter and 47 power sensor (`active_cap` import
//! and `reverse_active_cap` export in kWh). The portal limits live requests, so it is asked once
//! every five minutes.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

pub const INVERTER_TYPES: [i64; 2] = [1, 38];
pub const BATTERY: i64 = 39;
pub const METERS: [i64; 2] = [17, 47];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FusionSolarConfig {
    /// Region portal, e.g. `https://eu5.fusionsolar.huawei.com`.
    pub host: String,
    pub user: String,
    /// System code of the Northbound API account.
    pub system_code: String,
    /// Plant code; empty takes the first plant of the account.
    #[serde(default)]
    pub station_code: String,
}

pub struct FusionSolar {
    cfg: FusionSolarConfig,
    token: Option<String>,
    devices: Vec<(i64, String)>,
}

fn num(m: &Json, key: &str) -> Option<f64> {
    match m.get(key)? {
        Json::Number(n) => n.as_f64(),
        Json::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Channel updates from the `data` of a `getDevRealKpi` answer for one device type.
pub fn updates(type_id: i64, data: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let maps: Vec<&Json> = data
        .as_array()
        .map(|a| a.iter().filter_map(|d| d.get("dataItemMap")).collect())
        .unwrap_or_default();
    let mut out = Vec::new();
    if maps.is_empty() {
        return out;
    }
    if INVERTER_TYPES.contains(&type_id) {
        let kw: Vec<f64> = maps.iter().filter_map(|m| num(m, "active_power")).collect();
        if !kw.is_empty() {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-kw.iter().sum::<f64>() * 1000.0)),
                now,
            ));
        }
    } else if type_id == BATTERY {
        let soc: Vec<f64> = maps.iter().filter_map(|m| num(m, "battery_soc")).collect();
        if !soc.is_empty() {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(soc.iter().sum::<f64>() / soc.len() as f64)),
                now,
            ));
        }
    } else if METERS.contains(&type_id) {
        let m = maps[0];
        for (key, ch) in [
            ("active_cap", Channel::EnergyIn),
            ("reverse_active_cap", Channel::EnergyOut),
        ] {
            if let Some(kwh) = num(m, key) {
                out.push(ChannelUpdate::new(
                    "grid",
                    ch,
                    Value::Energy(Energy::wh(kwh * 1000.0)),
                    now,
                ));
            }
        }
    }
    out
}

impl FusionSolar {
    pub fn new(cfg: FusionSolarConfig) -> Self {
        Self {
            cfg,
            token: None,
            devices: Vec::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/thirdData/{path}", self.cfg.host.trim().trim_end_matches('/'))
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        let resp = cx
            .http
            .send(
                Request::post(self.url("login"))
                    .header("accept", "application/json")
                    .json(&json!({"userName": self.cfg.user, "systemCode": self.cfg.system_code})),
            )
            .await?;
        resp.check()?;
        let token = resp
            .header("xsrf-token")
            .ok_or_else(|| Error::Config("FusionSolar: sign-in refused (user name, system code?)".into()))?;
        self.token = Some(token.to_string());
        Ok(())
    }

    async fn call(&mut self, cx: &DriverCx, path: &str, body: Json) -> Result<Json> {
        for attempt in 0..2 {
            if self.token.is_none() {
                self.login(cx).await?;
            }
            let d: Json = cx
                .http
                .send(
                    Request::post(self.url(path))
                        .header("accept", "application/json")
                        .header("xsrf-token", self.token.clone().unwrap_or_default())
                        .json(&body),
                )
                .await?
                .json()?;
            match d.get("failCode").and_then(Json::as_i64).unwrap_or(0) {
                0 => return Ok(d.get("data").cloned().unwrap_or(Json::Null)),
                305 if attempt == 0 => self.token = None,
                407 => return Err(Error::Protocol("FusionSolar: request limit reached".into())),
                c => return Err(Error::Protocol(format!("FusionSolar {path}: failCode {c}"))),
            }
        }
        Err(Error::Config("FusionSolar: session expired".into()))
    }

    async fn station(&mut self, cx: &DriverCx) -> Result<String> {
        if !self.cfg.station_code.trim().is_empty() {
            return Ok(self.cfg.station_code.trim().to_string());
        }
        let first = |d: &Json, key: &str| {
            d.as_array()
                .and_then(|a| a.first())
                .and_then(|s| s.get(key))
                .and_then(Json::as_str)
                .map(str::to_string)
        };
        if let Ok(d) = self.call(cx, "getStationList", json!({})).await
            && let Some(c) = first(&d, "stationCode")
        {
            return Ok(c);
        }
        let d = self.call(cx, "stations", json!({"pageNo": 1})).await?;
        first(d.get("list").unwrap_or(&Json::Null), "plantCode")
            .ok_or_else(|| Error::Config("FusionSolar: no plant in this account".into()))
    }
}

#[async_trait]
impl Driver for FusionSolar {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Huawei".into(),
            model: "FusionSolar (Northbound API)".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Soc)],
                },
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![
                        Capability::Reads(Channel::EnergyIn),
                        Capability::Reads(Channel::EnergyOut),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.login(cx).await?;
        let station = self.station(cx).await?;
        let d = self
            .call(cx, "getDevList", json!({"stationCodes": station}))
            .await?;
        self.devices = d
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        let t = x.get("devTypeId")?.as_i64()?;
                        let id = match x.get("id")? {
                            Json::Number(n) => n.to_string(),
                            Json::String(s) => s.clone(),
                            _ => return None,
                        };
                        (INVERTER_TYPES.contains(&t) || t == BATTERY || METERS.contains(&t))
                            .then_some((t, id))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if self.devices.is_empty() {
            return Err(Error::Config(
                "FusionSolar: no inverter, battery or meter in this plant".into(),
            ));
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let mut types: Vec<i64> = self.devices.iter().map(|d| d.0).collect();
        types.sort_unstable();
        types.dedup();
        let mut out = Vec::new();
        for t in types {
            let ids: Vec<&str> = self
                .devices
                .iter()
                .filter(|d| d.0 == t)
                .map(|d| d.1.as_str())
                .collect();
            let d = self
                .call(
                    cx,
                    "getDevRealKpi",
                    json!({"devIds": ids.join(","), "devTypeId": t}),
                )
                .await?;
            out.extend(updates(t, &d, cx.now()));
        }
        Ok(out)
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(300)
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
    fn reads_live_values() {
        let now = jiff::Timestamp::UNIX_EPOCH;
        let inv = json!([{"devId": 1, "dataItemMap": {"active_power": 3.25}}, {"devId": 2, "dataItemMap": {"active_power": "1.5"}}]);
        assert_eq!(
            updates(38, &inv, now)[0].value,
            Value::Power(Power::watts(-4750.0))
        );
        let bat = json!([{"dataItemMap": {"battery_soc": 81.0}}]);
        assert_eq!(updates(39, &bat, now)[0].value, Value::Soc(Soc::percent(81.0)));
        let meter = json!([{"dataItemMap": {"active_cap": 1234.5, "reverse_active_cap": 99.0}}]);
        let u = updates(17, &meter, now);
        assert_eq!(u[0].value, Value::Energy(Energy::wh(1_234_500.0)));
        assert_eq!(u[1].value, Value::Energy(Energy::wh(99_000.0)));
    }
}
