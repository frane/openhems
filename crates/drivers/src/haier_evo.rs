//! Haier air conditioners and water heaters on the Haier Evo app (Russia, Kazakhstan,
//! Belarus; `https://evo.haieronline.ru`).
//!
//! `POST /v2/<region>/users/auth/sign-in` (form `email`, `password`; headers `User-Agent:
//! evo-mobile`, `Platform: android`, `Device-Id`) answers `data.token` with `accessToken`,
//! `expire`, `refreshToken`; `.../users/auth/refresh` (form `refreshToken`) renews it.
//! Requests carry `X-Auth-Token`. `GET /v2/<region>/pages/sduiRawPaginated/smartHome?
//! part=1&partitionWeight=6` lists the devices in `data.presentation.layout.
//! scrollContainer[]` (`trackingData.component.componentName` "deviceList", `state` a JSON
//! string with `items[].action.link` carrying `deviceId=<mac>&type=<AC|WH|…>`).
//! `GET https://iot-platform.evo.haieronline.ru/mobile-backend-service/api/v1/config/
//! <mac>?type=DETAILED` answers `attributes[]` (`name` the code, `description`,
//! `currentValue`, `range.data.minValue/maxValue`, `list.data[]` of `{data, name}`,
//! `commandName` for devices taking grouped commands). Commands go over
//! `wss://iot-platform.evo.haieronline.ru/gateway-ws-service/ws/<token>`:
//! `{action: "command", macAddress, command: {commandName: <code>, value}, trace}` or, with
//! a group name, `{action: "operation", macAddress, commandName, commands: [...], trace}`.
//! Attributes are named in Russian: "Текущая температура" (water), "Температура в
//! комнате" (room), "Целевая температура" (target), "Включение/выключение" (on/off, list
//! items named "Активен" / "Выключен", values `true` / `false`), "Поддержка температуры/обогрев" (water heater keeps warm
//! or heats).

use std::time::Duration;

use async_trait::async_trait;
use futures::SinkExt;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio_tungstenite::tungstenite::Message;

const API: &str = "https://evo.haieronline.ru";
const IOT: &str = "https://iot-platform.evo.haieronline.ru/mobile-backend-service/api/v1/config";
const WS: &str = "wss://iot-platform.evo.haieronline.ru/gateway-ws-service/ws/";

const CURRENT_WATER: &str = "Текущая температура";
const CURRENT_ROOM: &str = "Температура в комнате";
const TARGET: &str = "Целевая температура";
const POWER: &str = "Включение/выключение";
const HEATING: &str = "Поддержка температуры/обогрев";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HaierEvoConfig {
    pub username: String,
    pub password: String,
    /// `ru`, `kz` or `by`.
    #[serde(default = "ru")]
    pub region: String,
    /// MAC address of the unit; the first air conditioner or water heater when empty.
    #[serde(default)]
    pub mac_address: Option<String>,
}

fn ru() -> String {
    "ru".into()
}

/// (mac, type) of the devices on the smart home page.
pub fn devices(data: &Json) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let items = data
        .pointer("/presentation/layout/scrollContainer")
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default();
    for item in items {
        if item
            .pointer("/trackingData/component/componentName")
            .and_then(Json::as_str)
            != Some("deviceList")
        {
            continue;
        }
        let state: Json = match item.get("state") {
            Some(Json::String(s)) => serde_json::from_str(s).unwrap_or(Json::Null),
            Some(v) => v.clone(),
            None => Json::Null,
        };
        for e in state.get("items").and_then(Json::as_array).into_iter().flatten() {
            let Some(link) = e.pointer("/action/link").and_then(Json::as_str) else {
                continue;
            };
            let Ok(u) = url::Url::parse(link) else { continue };
            if u.host_str() == Some("non-iot") || u.path().starts_with("/non-iot") {
                continue;
            }
            let q = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
            let mac = q("deviceId").unwrap_or_default();
            let ok = mac.len() == 17
                && mac
                    .split(':')
                    .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()));
            if ok && !out.iter().any(|(m, _)| m.eq_ignore_ascii_case(&mac)) {
                out.push((mac, q("type").unwrap_or_else(|| "UNKNOWN".into())));
            }
        }
    }
    out
}

/// The attributes of a status (nested in `smartDeviceControl` for some devices).
fn attributes(status: &Json) -> Vec<Json> {
    let part = status
        .get("smartDeviceControl")
        .filter(|p| p.is_object())
        .unwrap_or(status);
    part.get("attributes")
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default()
}

fn by_description<'a>(attrs: &'a [Json], d: &str) -> Option<&'a Json> {
    attrs
        .iter()
        .find(|a| a.get("description").and_then(Json::as_str).map(str::trim) == Some(d))
}

fn text(v: &Json) -> Option<String> {
    match v {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        Json::Bool(b) => Some(if *b { "1" } else { "0" }.into()),
        _ => None,
    }
}

fn norm(v: &str) -> &str {
    match v {
        "true" => "1",
        "false" => "0",
        v => v,
    }
}

fn current(a: &Json) -> Option<f64> {
    text(a.get("currentValue")?)?.trim().parse().ok()
}

/// The raw value of a list item by its description.
fn item(a: &Json, description: &str) -> Option<String> {
    a.pointer("/list/data")?
        .as_array()?
        .iter()
        .find(|i| {
            ["name", "description"]
                .iter()
                .any(|k| i.get(*k).and_then(Json::as_str).map(str::trim) == Some(description))
        })
        .and_then(|i| text(i.get("data")?))
        .map(|v| norm(&v).to_owned())
}

fn code(a: &Json) -> Option<String> {
    text(a.get("name")?)
}

pub struct HaierEvo {
    cfg: HaierEvoConfig,
    device_id: String,
    token: String,
    refresh: String,
    until: i64,
    device: Option<(String, String)>,
    attrs: Vec<Json>,
}

impl HaierEvo {
    pub fn new(cfg: HaierEvoConfig) -> Self {
        let device_id = {
            let h = format!("{:032x}", rand::random::<u128>());
            format!(
                "{}-{}-4{}-a{}-{}",
                &h[..8],
                &h[8..12],
                &h[13..16],
                &h[17..20],
                &h[20..32]
            )
        };
        Self {
            cfg,
            device_id,
            token: String::new(),
            refresh: String::new(),
            until: 0,
            device: None,
            attrs: Vec::new(),
        }
    }

    fn region(&self) -> String {
        match self.cfg.region.trim().to_ascii_lowercase().as_str() {
            "" => "ru".into(),
            r => r.to_owned(),
        }
    }

    fn headers(&self, r: Request) -> Request {
        r.header("User-Agent", "evo-mobile")
            .header("Platform", "android")
            .header("Accept", "*/*")
            .header("Device-Id", self.device_id.clone())
            .no_redirect()
    }

    async fn auth(&mut self, cx: &DriverCx, path: &str, form: &[(&str, &str)]) -> Result<bool> {
        let r =
            cx.http
                .send(self.headers(
                    Request::post(format!("{API}/v2/{}/users/auth/{path}", self.region())).form(form),
                ))
                .await?;
        let v: Json = r.json().unwrap_or(Json::Null);
        let Some(t) = v
            .pointer("/data/token/accessToken")
            .and_then(Json::as_str)
            .filter(|t| !t.is_empty())
        else {
            return Ok(false);
        };
        self.token = t.to_owned();
        if let Some(rt) = v.pointer("/data/token/refreshToken").and_then(Json::as_str) {
            self.refresh = rt.to_owned();
        }
        let now = cx.now().as_second();
        // The expiry is a local time of the backend; renewed after an hour.
        self.until = now + 3600;
        Ok(true)
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        if !self.token.is_empty() && cx.now().as_second() < self.until {
            return Ok(self.token.clone());
        }
        if !self.refresh.is_empty() {
            let rt = self.refresh.clone();
            if self.auth(cx, "refresh", &[("refreshToken", rt.as_str())]).await? {
                return Ok(self.token.clone());
            }
            self.refresh.clear();
        }
        let (u, p) = (self.cfg.username.trim().to_owned(), self.cfg.password.clone());
        if !self
            .auth(cx, "sign-in", &[("email", u.as_str()), ("password", p.as_str())])
            .await?
        {
            return Err(Error::Config("Haier Evo refused the sign-in".into()));
        }
        Ok(self.token.clone())
    }

    async fn get(&mut self, cx: &DriverCx, url: String) -> Result<Json> {
        for attempt in 0..2 {
            let t = self.token(cx).await?;
            let r = cx
                .http
                .send(self.headers(Request::get(url.clone())).header("X-Auth-Token", t))
                .await?;
            if (r.status == 401 || r.status == 403) && attempt == 0 {
                self.until = 0;
                continue;
            }
            r.check()?;
            return Ok(r.json()?);
        }
        Err(Error::Config("Haier Evo refused the session".into()))
    }

    async fn device(&mut self, cx: &DriverCx) -> Result<(String, String)> {
        if let Some(d) = &self.device {
            return Ok(d.clone());
        }
        let url = format!(
            "{API}/v2/{}/pages/sduiRawPaginated/smartHome?part=1&partitionWeight=6",
            self.region()
        );
        let v = self.get(cx, url).await?;
        let list = devices(v.get("data").unwrap_or(&Json::Null));
        let want = self.cfg.mac_address.clone().unwrap_or_default();
        let d = list
            .into_iter()
            .find(|(m, t)| {
                if want.trim().is_empty() {
                    t == "AC" || t == "WH"
                } else {
                    m.eq_ignore_ascii_case(want.trim())
                }
            })
            .ok_or_else(|| {
                Error::Config("no air conditioner or water heater in the Haier Evo account".into())
            })?;
        self.device = Some(d.clone());
        Ok(d)
    }

    async fn status(&mut self, cx: &DriverCx) -> Result<()> {
        let (mac, _) = self.device(cx).await?;
        let v = self.get(cx, format!("{IOT}/{mac}?type=DETAILED")).await?;
        self.attrs = attributes(&v);
        Ok(())
    }

    fn water(&self) -> bool {
        self.device.as_ref().is_some_and(|d| d.1 == "WH")
    }

    async fn send(&mut self, cx: &DriverCx, commands: Vec<Json>) -> Result<()> {
        let (mac, _) = self.device(cx).await?;
        let token = self.token(cx).await?;
        let trace = || format!("{:032x}", rand::random::<u128>());
        let group = self
            .attrs
            .iter()
            .find_map(|a| {
                a.get("commandName")
                    .and_then(Json::as_str)
                    .filter(|s| !s.is_empty())
            })
            .map(str::to_owned);
        let messages: Vec<Json> = match group {
            Some(g) => vec![json!({"action": "operation", "macAddress": mac, "commandName": g,
                "commands": commands, "trace": trace()})],
            None => commands
                .into_iter()
                .map(|c| json!({"action": "command", "macAddress": mac, "command": c, "trace": trace()}))
                .collect(),
        };
        let (mut ws, _) = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(format!("{WS}{token}")),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|e| Error::Connect(e.to_string()))?;
        for m in messages {
            ws.send(Message::text(m.to_string()))
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
        }
        let _ = ws.close(None).await;
        Ok(())
    }
}

#[async_trait]
impl Driver for HaierEvo {
    fn describe(&self) -> DeviceDescription {
        let water = self.water();
        let role = if water { TempRole::HotWater } else { TempRole::Room };
        DeviceDescription {
            vendor: "Haier".into(),
            model: if water {
                "Water heater (Haier Evo)"
            } else {
                "Air conditioner (Haier Evo)"
            }
            .into(),
            serial: self.device.as_ref().map(|d| d.0.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "unit".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(role)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(role)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.status(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.status(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        let water = self.water();
        if let Some(a) = by_description(&self.attrs, POWER)
            && let Some(cur) = a.get("currentValue").and_then(text)
        {
            let on = item(a, "Активен").unwrap_or_else(|| "1".into());
            out.push(ChannelUpdate::new(
                "unit",
                Channel::SwitchState,
                Value::Bool(norm(&cur) == on),
                now,
            ));
        }
        if water
            && let Some(a) = by_description(&self.attrs, HEATING)
            && let Some(cur) = a.get("currentValue").and_then(text)
        {
            // 1 keeps warm, 2 heats (ES50V-F7, ES50V-TF7P, ES80V-F7, ES100V-F7).
            let heating = "2";
            out.push(ChannelUpdate::new(
                "unit",
                Channel::Active,
                Value::Bool(norm(&cur) == heating),
                now,
            ));
        }
        let (desc, role) = if water {
            (CURRENT_WATER, TempRole::HotWater)
        } else {
            (CURRENT_ROOM, TempRole::Room)
        };
        if let Some(t) = by_description(&self.attrs, desc).and_then(current) {
            out.push(ChannelUpdate::new(
                "unit",
                Channel::Temperature(role),
                Value::Temperature(Temperature::celsius(t)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if self.attrs.is_empty() {
            self.status(cx).await?;
        }
        let command = match c {
            Control::Switch => {
                let on = v.as_bool().unwrap_or(false);
                let a = by_description(&self.attrs, POWER)
                    .ok_or_else(|| Error::Unsupported("no on/off attribute".into()))?;
                let value = item(a, if on { "Активен" } else { "Выключен" })
                    .unwrap_or_else(|| if on { "1" } else { "0" }.into());
                json!({"commandName": code(a).unwrap_or_default(), "value": value})
            }
            Control::TemperatureSetpoint(TempRole::HotWater | TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                let a = by_description(&self.attrs, TARGET)
                    .ok_or_else(|| Error::Unsupported("no target temperature attribute".into()))?;
                let bound = |k: &str| {
                    a.pointer(&format!("/range/data/{k}"))
                        .and_then(text)
                        .and_then(|x| x.parse::<f64>().ok())
                };
                let mut t = t;
                if let Some(lo) = bound("minValue") {
                    t = t.max(lo);
                }
                if let Some(hi) = bound("maxValue") {
                    t = t.min(hi);
                }
                json!({"commandName": code(a).unwrap_or_default(), "value": format!("{}", t.round() as i64)})
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.send(cx, vec![command]).await?;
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
    fn device_list_and_attributes() {
        let state = json!({"items": [
            {"action": {"link": "evo://device?deviceId=AA:BB:CC:DD:EE:FF&type=WH&serialNum=1"}},
            {"action": {"link": "evo://non-iot?deviceId=x"}}]})
        .to_string();
        let data = json!({"presentation": {"layout": {"scrollContainer": [
            {"trackingData": {"component": {"componentName": "deviceList"}}, "state": state}]}}});
        assert_eq!(devices(&data), vec![("AA:BB:CC:DD:EE:FF".into(), "WH".into())]);
        let st = json!({"attributes": [
            {"name": "0", "description": "Текущая температура", "currentValue": "48"},
            {"name": "35", "description": "Включение/выключение", "currentValue": "1",
             "list": {"data": [{"data": "false", "name": "Выключен"}, {"data": "true", "name": "Активен"}]}}]});
        let a = attributes(&st);
        assert_eq!(by_description(&a, CURRENT_WATER).and_then(current), Some(48.0));
        let p = by_description(&a, POWER).unwrap();
        assert_eq!(item(p, "Выключен").as_deref(), Some("0"));
        assert_eq!(item(p, "Активен").as_deref(), Some("1"));
        assert_eq!(code(p).as_deref(), Some("35"));
    }
}
