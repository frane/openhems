//! Smappee EV chargers (EV Wall, EV One, EV Base) and the Smappee site they measure,
//! through the Smappee dashboard. Sign-in: `POST https://dashboard.smappee.net/dashapi/login`
//! with `{userName, password}` answers `token`; API requests to
//! `https://dashboard.smappee.net/api/` carry it in the `token` header.
//!
//! - `GET v11/user/servicelocations?fullDetails=true`: locations with `id`, `parentId`,
//!   `serviceLocationUuid`, `chargingStation.serialNumber`, `gateways[]` (`role`,
//!   `serialNumber`). The station's location may sit under a site location (`parentId`).
//! - `GET v10/chargingstations/<serial>?includeDetails=true`: `modules[].smartDevice` with
//!   `type.category` `CARCHARGER` and the `id` that actions take.
//! - `GET v10/servicelocation/<id>/highlevelconfiguration`: `measurements[]` (`type` GRID,
//!   PRODUCTION, or APPLIANCE with `appliance.type` CAR_CHARGER) whose `updateChannels`
//!   (`activePower`, `meterReadings`) name an MQTT topic with `userName`, `password` and
//!   `aspectPaths` like `$.activePowerData[3]`.
//! - `POST v10/servicelocation/<id>/homecontrol/smart/devices/<device>/actions/<action>`:
//!   `startCharging` (`percentageLimit`), `pauseCharging`, `setChargingMode` (STANDARD,
//!   SMART, SOLAR); `PATCH .../devices/<device>` sets the maximum current.
//!
//! Live values come from `mqtt.smappee.net:443` (TLS) after a tracking request on
//! `servicelocation/<uuid>/tracking` (`{"value":"ON","type":"RT_VALUES",...}`, repeated every
//! minute). Payloads carry `activePowerData` (W per measured phase),
//! `importActiveEnergyData` and `exportActiveEnergyData` (Wh) and `solarPower` (W).

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::mqtt::{Broker, Connection};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const DASHAPI: &str = "https://dashboard.smappee.net/dashapi";
const API: &str = "https://dashboard.smappee.net/api";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SmappeeEvConfig {
    pub username: String,
    pub password: String,
    /// Serial number of the charging station; empty takes the first of the account.
    #[serde(default)]
    pub station_serial: String,
}

/// What a group of payload values stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    ChargerPower,
    GridImport,
    GridExport,
    PvEnergy,
}

/// Where a value sits in the MQTT payloads.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub topic: String,
    pub field: String,
    pub indexes: Vec<usize>,
    pub role: Role,
}

/// Topic credentials of one measurement channel.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Login {
    pub username: String,
    pub password: String,
}

pub struct SmappeeEv {
    cfg: SmappeeEvConfig,
    token: Option<String>,
    control_id: i64,
    device_id: String,
    site_uuid: String,
    gateway: String,
    routes: Vec<Route>,
    conns: Vec<Connection>,
    client_id: String,
    last_track: Option<jiff::Timestamp>,
    paused: bool,
}

fn as_id(v: Option<&Json>) -> Option<i64> {
    match v? {
        Json::Number(n) => n.as_i64(),
        Json::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn text(v: Option<&Json>) -> Option<String> {
    v.and_then(Json::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "null")
        .map(str::to_string)
}

/// `$.field[3]` into field and index.
pub fn aspect(path: &str) -> Option<(String, usize)> {
    let rest = path.strip_prefix("$.")?;
    let (field, idx) = rest.strip_suffix(']')?.split_once('[')?;
    Some((field.to_string(), idx.parse().ok()?))
}

fn indexes(channel: &Json, fields: &[&str]) -> Option<(String, Vec<usize>)> {
    let mut field: Option<String> = None;
    let mut out = Vec::new();
    for a in channel.get("aspectPaths")?.as_array()? {
        let Some((f, i)) = a.get("path").and_then(Json::as_str).and_then(aspect) else {
            continue;
        };
        if !fields.contains(&f.as_str()) {
            continue;
        }
        if field.get_or_insert_with(|| f.clone()) == &f {
            out.push(i);
        }
    }
    Some((field?, out)).filter(|(_, v)| !v.is_empty())
}

/// Payload routes and topic credentials from a highlevel configuration.
pub fn routes(cfg: &Json) -> (Vec<Route>, BTreeMap<String, Login>) {
    let mut out = Vec::new();
    let mut logins = BTreeMap::new();
    for m in cfg
        .get("measurements")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
    {
        let ty = m.get("type").and_then(Json::as_str).unwrap_or("").to_uppercase();
        let appliance = m
            .pointer("/appliance/type")
            .or_else(|| m.get("category"))
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_uppercase()
            .replace('_', "");
        let kind = match ty.as_str() {
            "GRID" => "grid",
            "PRODUCTION" => "pv",
            "APPLIANCE" if appliance == "CARCHARGER" => "charger",
            _ => continue,
        };
        let ch = m.get("updateChannels");
        let mut add = |name: &str, fields: &[&str], role: Role| {
            let Some(c) = ch.and_then(|c| c.get(name)) else {
                return;
            };
            if c.get("protocol")
                .and_then(Json::as_str)
                .map(str::to_uppercase)
                .as_deref()
                != Some("MQTT")
            {
                return;
            }
            let Some(topic) = text(c.get("name")) else {
                return;
            };
            let Some((field, idx)) = indexes(c, fields) else {
                return;
            };
            if let (Some(u), Some(p)) = (text(c.get("userName")), text(c.get("password"))) {
                logins.insert(
                    topic.clone(),
                    Login {
                        username: u,
                        password: p,
                    },
                );
            }
            out.push(Route {
                topic,
                field,
                indexes: idx,
                role,
            });
        };
        match kind {
            "charger" => add(
                "activePower",
                &["activePowerData", "channelData"],
                Role::ChargerPower,
            ),
            "grid" => {
                add("meterReadings", &["importActiveEnergyData"], Role::GridImport);
                if let Some(r) = out.last().filter(|r| r.role == Role::GridImport).cloned() {
                    out.push(Route {
                        field: "exportActiveEnergyData".into(),
                        role: Role::GridExport,
                        ..r
                    });
                }
            }
            _ => add("meterReadings", &["importActiveEnergyData"], Role::PvEnergy),
        }
    }
    (out, logins)
}

/// The payload itself, or the JSON inside `jsonContent`.
fn payload(b: &[u8]) -> Option<Json> {
    let v: Json = serde_json::from_slice(b).ok()?;
    match v.get("jsonContent").and_then(Json::as_str) {
        Some(inner) => serde_json::from_str(inner).ok(),
        None => Some(v),
    }
}

fn pick(p: &Json, field: &str, idx: &[usize]) -> Option<f64> {
    let a = p.get(field)?.as_array()?;
    idx.iter().map(|i| a.get(*i)?.as_f64()).sum()
}

/// Channel updates from the latest payload of each topic.
pub fn updates(
    routes: &[Route],
    payloads: &BTreeMap<String, Json>,
    now: jiff::Timestamp,
) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    for r in routes {
        let Some(p) = payloads.get(&r.topic) else {
            continue;
        };
        let Some(v) = pick(p, &r.field, &r.indexes) else {
            continue;
        };
        let (asset, ch, val) = match r.role {
            Role::ChargerPower => ("charger", Channel::Power, Value::Power(Power::watts(v))),
            Role::GridImport => ("grid", Channel::EnergyIn, Value::Energy(Energy::wh(v))),
            Role::GridExport => ("grid", Channel::EnergyOut, Value::Energy(Energy::wh(v))),
            Role::PvEnergy => ("pv", Channel::EnergyOut, Value::Energy(Energy::wh(v))),
        };
        out.push(ChannelUpdate::new(asset, ch, val, now));
    }
    if let Some(w) = payloads
        .values()
        .find_map(|p| p.get("solarPower").and_then(Json::as_f64))
    {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        ));
    }
    out
}

impl SmappeeEv {
    pub fn new(cfg: SmappeeEvConfig) -> Self {
        let client_id = format!("openhems-{:08x}", rand::random::<u32>());
        Self {
            cfg,
            token: None,
            control_id: 0,
            device_id: String::new(),
            site_uuid: String::new(),
            gateway: String::new(),
            routes: Vec::new(),
            conns: Vec::new(),
            client_id,
            last_track: None,
            paused: false,
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let r = cx
            .http
            .send(
                Request::post(format!("{DASHAPI}/login"))
                    .json(&json!({"userName": self.cfg.username, "password": self.cfg.password})),
            )
            .await?;
        if r.status == 401 || r.status == 403 {
            return Err(Error::Config(
                "Smappee: sign-in refused (user name, password?)".into(),
            ));
        }
        r.check()?;
        let v: Json = r.json()?;
        let t = text(v.get("token")).ok_or_else(|| Error::Protocol("Smappee: no token".into()))?;
        self.token = Some(t.clone());
        Ok(t)
    }

    async fn call(&mut self, cx: &DriverCx, method: &str, path: &str, body: Option<Json>) -> Result<Json> {
        for attempt in 0..2 {
            let t = match self.token.clone() {
                Some(t) => t,
                None => self.login(cx).await?,
            };
            let url = format!("{API}/{path}");
            let mut r = match method {
                "POST" => Request::post(url),
                "PATCH" => Request::patch(url),
                _ => Request::get(url),
            }
            .header("token", t);
            if let Some(b) = &body {
                r = r.json(b);
            }
            let resp = cx.http.send(r).await?;
            if (resp.status == 401 || resp.status == 403) && attempt == 0 {
                self.token = None;
                continue;
            }
            resp.check()?;
            return Ok(serde_json::from_slice(&resp.body).unwrap_or(Json::Null));
        }
        Err(Error::Config("Smappee: sign-in expired".into()))
    }

    async fn action(&mut self, cx: &DriverCx, name: &str, body: Json) -> Result<()> {
        let path = format!(
            "v10/servicelocation/{}/homecontrol/smart/devices/{}/actions/{name}",
            self.control_id, self.device_id
        );
        self.call(cx, "POST", &path, Some(body)).await.map(|_| ())
    }

    async fn start(&mut self, cx: &DriverCx) -> Result<()> {
        self.action(
            cx,
            "startCharging",
            json!([{"spec": {"name": "percentageLimit", "species": "Integer", "unit": "%", "required": true},
                     "values": [{"Integer": 100}]}]),
        )
        .await
    }

    fn track(&mut self, now: jiff::Timestamp) {
        if self
            .last_track
            .is_some_and(|t| now.as_second() - t.as_second() < 60)
        {
            return;
        }
        self.last_track = Some(now);
        let topic = format!("servicelocation/{}/tracking", self.site_uuid);
        let body = json!({"value": "ON", "clientId": self.client_id, "serialNumber": self.gateway, "type": "RT_VALUES"})
            .to_string();
        for c in &self.conns {
            let _ = c
                .client
                .try_publish(topic.clone(), rumqttc::QoS::AtMostOnce, false, body.clone());
        }
    }
}

#[async_trait]
impl Driver for SmappeeEv {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Smappee".into(),
            model: "EV charger (Smappee dashboard)".into(),
            serial: (!self.cfg.station_serial.is_empty()).then(|| self.cfg.station_serial.clone()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "charger".into(),
                    kind: AssetKind::Wallbox,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Accepts(Control::Switch),
                        Capability::Accepts(Control::CurrentLimit),
                        Capability::Accepts(Control::Mode),
                    ],
                },
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![
                        Capability::Reads(Channel::EnergyIn),
                        Capability::Reads(Channel::EnergyOut),
                    ],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyOut),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.login(cx).await?;
        let locs = self
            .call(cx, "GET", "v11/user/servicelocations?fullDetails=true", None)
            .await?;
        let list = locs.as_array().cloned().unwrap_or_default();
        let want = self.cfg.station_serial.trim().to_string();
        let control = list
            .iter()
            .find(|l| {
                let s = text(l.pointer("/chargingStation/serialNumber"));
                s.is_some() && (want.is_empty() || s.as_deref() == Some(want.as_str()))
            })
            .ok_or_else(|| Error::Config("Smappee: no charging station in the account".into()))?
            .clone();
        let serial = text(control.pointer("/chargingStation/serialNumber")).unwrap_or_default();
        self.control_id = as_id(control.get("id").or_else(|| control.get("serviceLocationId")))
            .ok_or_else(|| Error::Protocol("Smappee: location without id".into()))?;
        let site = as_id(control.get("parentId"))
            .and_then(|p| {
                list.iter()
                    .find(|l| as_id(l.get("id").or_else(|| l.get("serviceLocationId"))) == Some(p))
            })
            .cloned()
            .unwrap_or_else(|| control.clone());
        let site_id =
            as_id(site.get("id").or_else(|| site.get("serviceLocationId"))).unwrap_or(self.control_id);
        self.site_uuid =
            text(site.get("serviceLocationUuid").or_else(|| site.get("uuid"))).unwrap_or_default();
        let gateways = site
            .get("gateways")
            .and_then(Json::as_array)
            .cloned()
            .unwrap_or_default();
        self.gateway = gateways
            .iter()
            .find(|g| g.get("role").and_then(Json::as_str) == Some("MAIN"))
            .or_else(|| gateways.first())
            .and_then(|g| text(g.get("serialNumber")))
            .unwrap_or_else(|| serial.clone());

        let details = self
            .call(
                cx,
                "GET",
                &format!("v10/chargingstations/{serial}?includeDetails=true"),
                None,
            )
            .await?;
        self.device_id = details
            .get("modules")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| m.get("smartDevice"))
            .find(|d| {
                let t = d.get("type");
                let cat = t
                    .and_then(|t| t.get("category"))
                    .or(t)
                    .and_then(Json::as_str)
                    .unwrap_or("");
                cat.eq_ignore_ascii_case("CARCHARGER")
            })
            .and_then(|d| match d.get("id")? {
                Json::Number(n) => Some(n.to_string()),
                Json::String(s) => Some(s.clone()),
                _ => None,
            })
            .ok_or_else(|| Error::Protocol("Smappee: no charger module at the station".into()))?;

        let mut ids = vec![site_id];
        if self.control_id != site_id {
            ids.push(self.control_id);
        }
        let mut logins = BTreeMap::new();
        self.routes.clear();
        for id in ids {
            let cfg = self
                .call(
                    cx,
                    "GET",
                    &format!("v10/servicelocation/{id}/highlevelconfiguration"),
                    None,
                )
                .await?;
            let (r, l) = routes(&cfg);
            self.routes.extend(r);
            logins.extend(l);
        }
        // One connection per set of credentials.
        let mut groups: BTreeMap<Login, Vec<String>> = BTreeMap::new();
        for r in &self.routes {
            let login = logins.get(&r.topic).cloned().unwrap_or_default();
            let g = groups.entry(login).or_default();
            if !g.contains(&r.topic) {
                g.push(r.topic.clone());
            }
        }
        self.conns = groups
            .into_iter()
            .map(|(login, topics)| {
                let b = Broker {
                    host: "mqtt.smappee.net".into(),
                    port: 443,
                    username: Some(login.username).filter(|u| !u.is_empty()),
                    password: Some(login.password).filter(|p| !p.is_empty()),
                    client_id: self.client_id.clone(),
                    tls: true,
                    insecure: false,
                };
                Connection::start(&b, topics)
            })
            .collect();
        self.last_track = None;
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        self.track(now);
        let mut payloads = BTreeMap::new();
        for r in &self.routes {
            for c in &self.conns {
                if let Some((b, at)) = c.retained.get(&r.topic)
                    && now.as_second() - at.as_second() < 300
                    && let Some(p) = payload(&b)
                {
                    payloads.insert(r.topic.clone(), p);
                }
            }
        }
        Ok(updates(&self.routes, &payloads, now))
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(10)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        match (c, v) {
            (Control::Switch, v) => {
                if v.as_bool().unwrap_or(false) {
                    self.start(cx).await?;
                    self.paused = false;
                } else {
                    self.action(cx, "pauseCharging", json!([])).await?;
                    self.paused = true;
                }
            }
            (Control::CurrentLimit, v) => {
                let a = v.as_current().map_or(0.0, |c| c.a()).round() as i64;
                let path = format!(
                    "v10/servicelocation/{}/homecontrol/smart/devices/{}",
                    self.control_id, self.device_id
                );
                self.call(
                    cx,
                    "PATCH",
                    &path,
                    Some(json!({"configurationProperties": [{
                        "spec": {"name": "etc.smart.device.type.car.charger.config.max.current"},
                        "values": [{"Quantity": {"value": a, "unit": "A"}}]
                    }]})),
                )
                .await?;
            }
            (Control::Mode, Value::Text(m)) => {
                let mode = m.to_uppercase();
                if !["STANDARD", "SMART", "SOLAR"].contains(&mode.as_str()) {
                    return Err(Error::Unsupported(format!("mode {m}")));
                }
                self.action(
                    cx,
                    "setChargingMode",
                    json!([{"spec": {"name": "mode", "species": "String", "required": true,
                              "possibleValues": {"values": [{"String": "STANDARD"}, {"String": "SMART"}, {"String": "SOLAR"}], "exhaustive": true}},
                            "values": [{"String": mode}]}]),
                )
                .await?;
            }
            (c, v) => return Err(Error::Unsupported(format!("{c} {v:?}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.paused {
            self.start(cx).await?;
            self.paused = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_and_values() {
        let cfg = json!({"measurements": [
            {"type": "GRID", "updateChannels": {"meterReadings": {"protocol": "MQTT", "name": "servicelocation/u/power", "userName": "a", "password": "b",
                "aspectPaths": [{"path": "$.importActiveEnergyData[0]"}, {"path": "$.importActiveEnergyData[1]"}]}}},
            {"type": "APPLIANCE", "appliance": {"type": "CAR_CHARGER"}, "updateChannels": {"activePower": {"protocol": "MQTT", "name": "servicelocation/u/power",
                "aspectPaths": [{"path": "$.activePowerData[3]"}, {"path": "$.activePowerData[4]"}]}}}
        ]});
        let (r, l) = routes(&cfg);
        assert_eq!(r.len(), 3);
        assert_eq!(l["servicelocation/u/power"].username, "a");
        let mut p = BTreeMap::new();
        p.insert(
            "servicelocation/u/power".to_string(),
            json!({"importActiveEnergyData": [1000, 2000], "exportActiveEnergyData": [5, 6], "activePowerData": [0, 0, 0, 3600, 3700], "solarPower": 900}),
        );
        let u = updates(&r, &p, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Energy(Energy::wh(3000.0)));
        assert_eq!(u[1].value, Value::Energy(Energy::wh(11.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(7300.0)));
        assert_eq!(u[3].value, Value::Power(Power::watts(-900.0)));
        assert_eq!(aspect("$.channelData[12]"), Some(("channelData".into(), 12)));
    }
}
