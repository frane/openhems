//! Lightwave Smart devices (sockets and switches, energy monitors, thermostats and
//! radiator valves) through the Lightwave cloud.
//!
//! `POST https://auth.lightwaverf.com/v2/lightwaverf/autouserlogin/lwapps` with header
//! `x-lwrf-appid: ios-01` and `{email, password, version}` answers `tokens.access_token`.
//! The websocket `wss://v1-linkplus-app.lightwaverf.com` takes JSON requests `{version: 1,
//! senderId, transactionId, direction: "request", class, operation, items: [{itemId,
//! payload}]}` and answers with `direction: "response"` and the same item IDs. `user /
//! authenticate {token, clientDeviceId}` signs the socket in, `user / rootGroups` names the
//! groups, `group / hierarchy {groupId}` lists the feature sets (a device or one gang of
//! it: `groupId`, `name`, `features`), `group / read` the features with their
//! `attributes.type`. `feature / read {featureId}` answers `value`, `feature / write
//! {featureId, value}` sets it: `switch` 0/1, `power` W, `energy` Wh, `temperature` and
//! `targetTemperature` in tenths of a degree.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::{Energy, Power, Temperature};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio_tungstenite::tungstenite::Message;

const LOGIN: &str = "https://auth.lightwaverf.com/v2/lightwaverf/autouserlogin/lwapps";
const WS: &str = "wss://v1-linkplus-app.lightwaverf.com";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LightwaveConfig {
    pub email: String,
    pub password: String,
    /// Feature set name as in the app; the first one that fits the role when empty.
    #[serde(default)]
    pub device_name: Option<String>,
    /// `switch` (sockets and relays), `energy` (energy monitors) or `thermostat`.
    #[serde(default = "switch")]
    pub role: String,
}

fn switch() -> String {
    "switch".into()
}

/// The feature types a role needs (at least one of them).
fn wanted(role: &str) -> &'static [&'static str] {
    match role {
        "energy" => &["power", "energy"],
        "thermostat" => &["targetTemperature"],
        _ => &["switch"],
    }
}

/// From `group / hierarchy` and `group / read` payloads: feature type → feature ID of the
/// chosen feature set, and its name.
pub fn pick(
    hierarchy: &Json,
    group: &Json,
    role: &str,
    name: &str,
) -> Option<(String, HashMap<String, String>)> {
    let types: HashMap<&str, &str> = group
        .get("features")
        .and_then(Json::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(id, f)| Some((id.as_str(), f.pointer("/attributes/type")?.as_str()?)))
        .collect();
    hierarchy
        .get("featureSet")
        .and_then(Json::as_array)?
        .iter()
        .map(|fs| {
            let n = fs.get("name").and_then(Json::as_str).unwrap_or_default();
            let map: HashMap<String, String> = fs
                .get("features")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .filter_map(|id| Some(((*types.get(id)?).to_owned(), id.to_owned())))
                .collect();
            (n.to_owned(), map)
        })
        .find(|(n, map)| {
            let fits = wanted(role).iter().any(|t| map.contains_key(*t))
                && (role != "energy" || !map.contains_key("switch"));
            if name.trim().is_empty() {
                fits
            } else {
                n.trim().eq_ignore_ascii_case(name.trim()) && fits
            }
        })
}

/// A random (version 4) UUID.
fn uuid4() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Session {
    ws: Socket,
    sender: String,
    tran: u64,
    item: u64,
}

impl Session {
    /// Sends one request and returns the answered items in request order.
    async fn call(&mut self, class: &str, op: &str, payloads: Vec<Json>) -> Result<Vec<Json>> {
        self.tran += 1;
        let ids: Vec<u64> = payloads
            .iter()
            .map(|_| {
                self.item += 1;
                self.item
            })
            .collect();
        let items: Vec<Json> = ids
            .iter()
            .zip(payloads)
            .map(|(id, p)| json!({"itemId": id, "payload": p}))
            .collect();
        let msg = json!({"version": 1, "senderId": self.sender, "transactionId": self.tran,
            "direction": "request", "class": class, "operation": op, "items": items});
        self.ws
            .send(Message::text(msg.to_string()))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut got: HashMap<u64, Json> = HashMap::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while got.len() < ids.len() {
            let m = tokio::time::timeout_at(deadline, self.ws.next())
                .await
                .map_err(|_| Error::Timeout)?
                .ok_or_else(|| Error::Connect("Lightwave closed the connection".into()))?
                .map_err(|e| Error::Connect(e.to_string()))?;
            let Message::Text(t) = m else { continue };
            let Ok(v) = serde_json::from_str::<Json>(&t) else {
                continue;
            };
            if v.get("direction").and_then(Json::as_str) != Some("response") {
                continue;
            }
            for it in v.get("items").and_then(Json::as_array).into_iter().flatten() {
                if let Some(id) = it.get("itemId").and_then(Json::as_u64)
                    && ids.contains(&id)
                {
                    got.insert(id, it.clone());
                }
            }
        }
        Ok(ids.iter().filter_map(|id| got.remove(id)).collect())
    }
}

fn ok(item: Option<&Json>) -> Option<&Json> {
    item.filter(|i| i.get("success").and_then(Json::as_bool) == Some(true))
        .and_then(|i| i.get("payload"))
}

pub struct Lightwave {
    cfg: LightwaveConfig,
    token: String,
    client_id: String,
    name: Option<String>,
    features: HashMap<String, String>,
}

impl Lightwave {
    pub fn new(cfg: LightwaveConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
            client_id: format!("PLW2-9:{}", uuid4()),
            name: None,
            features: HashMap::new(),
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        let body = json!({"email": self.cfg.email.trim(), "password": self.cfg.password, "version": "1.6.9"});
        let r = cx
            .http
            .send(Request::post(LOGIN).header("x-lwrf-appid", "ios-01").json(&body))
            .await?;
        if r.status == 404 || r.status == 401 {
            return Err(Error::Config(
                "Lightwave refused the e-mail address or password".into(),
            ));
        }
        r.check()?;
        let v: Json = r.json().unwrap_or(Json::Null);
        self.token = v
            .pointer("/tokens/access_token")
            .or_else(|| v.get("access_token"))
            .and_then(Json::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::Protocol("Lightwave: no access token".into()))?
            .to_owned();
        Ok(())
    }

    /// An authenticated websocket; signs in again once when the token is refused.
    async fn session(&mut self, cx: &DriverCx) -> Result<Session> {
        for attempt in 0..2 {
            if self.token.is_empty() || attempt == 1 {
                self.login(cx).await?;
            }
            let (ws, _) = tokio::time::timeout(Duration::from_secs(20), tokio_tungstenite::connect_async(WS))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?;
            let mut s = Session {
                ws,
                sender: uuid4(),
                tran: 0,
                item: 0,
            };
            let r = s
                .call(
                    "user",
                    "authenticate",
                    vec![json!({"token": self.token, "clientDeviceId": self.client_id})],
                )
                .await?;
            let it = r.first();
            let code = it.and_then(|i| i.pointer("/error/code")).map(|c| match c {
                Json::String(s) => s.clone(),
                c => c.to_string(),
            });
            if ok(it).is_some() || code.as_deref() == Some("200") {
                return Ok(s);
            }
            let _ = s.ws.close(None).await;
        }
        Err(Error::Config("Lightwave refused the session".into()))
    }

    async fn discover(&mut self, s: &mut Session) -> Result<()> {
        if !self.features.is_empty() {
            return Ok(());
        }
        let r = s.call("user", "rootGroups", vec![json!({})]).await?;
        let groups: Vec<String> = ok(r.first())
            .and_then(|p| p.get("groupIds"))
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(Json::as_str)
            .map(str::to_owned)
            .collect();
        let want = self.cfg.device_name.clone().unwrap_or_default();
        for g in groups {
            let h = s.call("group", "hierarchy", vec![json!({"groupId": g})]).await?;
            let d = s
                .call(
                    "group",
                    "read",
                    vec![json!({"groupId": g, "devices": true, "devicesDetail": true,
                        "features": true, "subgroups": true, "subgroupDepth": 10})],
                )
                .await?;
            if let (Some(h), Some(d)) = (ok(h.first()), ok(d.first()))
                && let Some((n, f)) = pick(h, d, self.cfg.role.trim(), &want)
            {
                self.name = Some(n);
                self.features = f;
                return Ok(());
            }
        }
        Err(Error::Config(if want.trim().is_empty() {
            "no fitting device in the Lightwave account".into()
        } else {
            format!("no device named \"{}\" in the Lightwave account", want.trim())
        }))
    }

    async fn read(&mut self, cx: &DriverCx) -> Result<HashMap<String, f64>> {
        let mut s = self.session(cx).await?;
        let r = async {
            self.discover(&mut s).await?;
            let keys: Vec<(String, String)> =
                ["switch", "power", "energy", "temperature", "targetTemperature"]
                    .iter()
                    .filter_map(|k| Some(((*k).to_owned(), self.features.get(*k)?.clone())))
                    .collect();
            let items = s
                .call(
                    "feature",
                    "read",
                    keys.iter().map(|(_, id)| json!({"featureId": id})).collect(),
                )
                .await?;
            let mut out = HashMap::new();
            for ((k, _), it) in keys.iter().zip(&items) {
                if let Some(v) = ok(Some(it)).and_then(|p| p.get("value")).and_then(Json::as_f64) {
                    out.insert(k.clone(), v);
                }
            }
            Ok(out)
        }
        .await;
        let _ = s.ws.close(None).await;
        r
    }

    fn role(&self) -> &str {
        self.cfg.role.trim()
    }
}

#[async_trait]
impl Driver for Lightwave {
    fn describe(&self) -> DeviceDescription {
        let (key, kind, capabilities) = match self.role() {
            "energy" => (
                "meter",
                AssetKind::Meter,
                vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                ],
            ),
            "thermostat" => (
                "thermostat",
                AssetKind::Sensor,
                vec![
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            ),
            _ => (
                "load",
                AssetKind::Load,
                vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Accepts(Control::Switch),
                ],
            ),
        };
        DeviceDescription {
            vendor: "Lightwave".into(),
            model: self.name.clone().unwrap_or_else(|| "Lightwave Smart".into()),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: key.into(),
                kind,
                capabilities,
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.read(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = self.read(cx).await?;
        let now = cx.now();
        let key = match self.role() {
            "energy" => "meter",
            "thermostat" => "thermostat",
            _ => "load",
        };
        let mut out = Vec::new();
        if self.role() == "thermostat" {
            if let Some(t) = v.get("temperature") {
                out.push(ChannelUpdate::new(
                    key,
                    Channel::Temperature(TempRole::Room),
                    Value::Temperature(Temperature::celsius(t / 10.0)),
                    now,
                ));
            }
            return Ok(out);
        }
        if let Some(s) = v.get("switch") {
            out.push(ChannelUpdate::new(
                key,
                Channel::SwitchState,
                Value::Bool(*s != 0.0),
                now,
            ));
        }
        if let Some(p) = v.get("power") {
            out.push(ChannelUpdate::new(
                key,
                Channel::Power,
                Value::Power(Power::watts(*p)),
                now,
            ));
        }
        if let Some(e) = v.get("energy") {
            out.push(ChannelUpdate::new(
                key,
                Channel::EnergyIn,
                Value::Energy(Energy::wh(*e)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (feature, value) = match c {
            Control::Switch if self.role() == "switch" => {
                ("switch", json!(i32::from(v.as_bool().unwrap_or(false))))
            }
            Control::TemperatureSetpoint(TempRole::Room) if self.role() == "thermostat" => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                ("targetTemperature", json!((t * 10.0).round() as i64))
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        let mut s = self.session(cx).await?;
        let r = async {
            self.discover(&mut s).await?;
            let id = self
                .features
                .get(feature)
                .cloned()
                .ok_or_else(|| Error::Unsupported(format!("the device has no {feature}")))?;
            let items = s
                .call("feature", "write", vec![json!({"featureId": id, "value": value})])
                .await?;
            if ok(items.first()).is_none()
                && items.first().and_then(|i| i.get("success")) == Some(&json!(false))
            {
                return Err(Error::Protocol(format!("Lightwave refused {feature}")));
            }
            Ok(())
        }
        .await;
        let _ = s.ws.close(None).await;
        r?;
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
    fn feature_sets() {
        let h = json!({"featureSet": [
            {"groupId": "a", "name": "Hall light", "features": ["f1", "f2"]},
            {"groupId": "b", "name": "Kitchen socket", "features": ["f3", "f4", "f5"]},
            {"groupId": "c", "name": "Meter", "features": ["f6", "f7"]}
        ]});
        let g = json!({"features": {
            "f1": {"attributes": {"type": "switch"}}, "f2": {"attributes": {"type": "dimLevel"}},
            "f3": {"attributes": {"type": "switch"}}, "f4": {"attributes": {"type": "power"}},
            "f5": {"attributes": {"type": "energy"}},
            "f6": {"attributes": {"type": "power"}}, "f7": {"attributes": {"type": "energy"}}
        }});
        let (n, f) = pick(&h, &g, "switch", "kitchen socket").unwrap();
        assert_eq!(n, "Kitchen socket");
        assert_eq!(f.get("power").map(String::as_str), Some("f4"));
        assert_eq!(pick(&h, &g, "energy", "").unwrap().0, "Meter");
        assert!(pick(&h, &g, "thermostat", "").is_none());
    }
}
