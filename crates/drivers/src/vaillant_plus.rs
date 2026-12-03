//! Vaillant boilers on the Vaillant Plus app (China, `https://vicapi.vaillant.com.cn`).
//!
//! `POST auth/oauth/token?grant_type=password` (form `appkey`, `scope=server`, `username`,
//! `password`; `Authorization: Basic YXBwLXc6aW90MlExWDNY`) answers `access_token`; requests
//! carry `appkey` and `Authorization: Bearer`. `GET app/device/getBindList?appKey=<key>&
//! version=1.0` lists homes with `allBindList[]` / `shareBindList[]` (`did`, `mac`,
//! `productKey`). The values come over `wss://vicapi.vaillant.com.cn/monitor/ws/app`:
//! after `{type: "msg", productKey, mac, did}` the server sends `{type: "2", did, data}`
//! with attributes such as `Room_Temperature`, `Outdoor_Temperature`, `Flow_temperature`,
//! `DHW_setpoint` and `Heating_Enable`; `{type: "ping"}` keeps it open. `POST
//! app/device/control/<did>` with `{appKey, data: {attrs}, version: "1.0"}` writes
//! attributes.

use std::time::Duration;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const HOST: &str = "vicapi.vaillant.com.cn";
const APP_KEY: &str = "9109fb3ea6c04cf1be34c71ff82a51ec";
const APP_AUTH: &str = "YXBwLXc6aW90MlExWDNY";
const UA: &str = "VaillantPlus/230329005 CFNetwork/1485 Darwin/23.1.0";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VaillantPlusConfig {
    pub username: String,
    pub password: String,
    /// Device ID (`did`); the first device of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

/// The first device of the bind list (did, mac, productKey).
pub fn first_device(v: &Json, want: &str) -> Option<(String, String, String)> {
    let s = |d: &Json, k: &str| d.get(k).map(|x| x.to_string().trim_matches('"').to_owned());
    v.get("data")?
        .as_array()?
        .iter()
        .flat_map(|h| {
            ["allBindList", "shareBindList"]
                .map(|k| h.get(k).and_then(Json::as_array).cloned().unwrap_or_default())
        })
        .flatten()
        .find(|d| want.is_empty() || s(d, "did").as_deref() == Some(want))
        .and_then(|d| Some((s(&d, "did")?, s(&d, "mac")?, s(&d, "productKey")?)))
}

pub struct VaillantPlus {
    cfg: VaillantPlusConfig,
    token: String,
    device: Option<(String, String, String)>,
    ws: Option<Ws>,
    attrs: Map<String, Json>,
}

impl VaillantPlus {
    pub fn new(cfg: VaillantPlusConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
            device: None,
            ws: None,
            attrs: Map::new(),
        }
    }

    fn api(&self, r: Request) -> Request {
        r.header("appkey", APP_KEY)
            .header("User-Agent", UA)
            .bearer(&self.token)
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        let v: Json = cx
            .http
            .send(
                Request::post(format!("https://{HOST}/auth/oauth/token?grant_type=password"))
                    .header("Authorization", format!("Basic {APP_AUTH}"))
                    .header("appkey", APP_KEY)
                    .header("User-Agent", UA)
                    .form(&[
                        ("appkey", APP_KEY),
                        ("scope", "server"),
                        ("username", self.cfg.username.trim()),
                        ("password", &self.cfg.password),
                    ]),
            )
            .await?
            .json()?;
        self.token = v
            .get("access_token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Config("Vaillant Plus refused the sign-in".into()))?
            .to_owned();
        Ok(())
    }

    async fn open(&mut self, cx: &DriverCx) -> Result<()> {
        self.login(cx).await?;
        if self.device.is_none() {
            let v: Json = cx
                .http
                .send(self.api(Request::get(format!(
                    "https://{HOST}/app/device/getBindList?appKey={APP_KEY}&version=1.0"
                ))))
                .await?
                .json()?;
            let want = self.cfg.device_id.clone().unwrap_or_default();
            self.device = Some(
                first_device(&v, want.trim())
                    .ok_or_else(|| Error::Config("no device in the Vaillant Plus account".into()))?,
            );
        }
        let (did, mac, pk) = self.device.clone().expect("set");
        let mut req = format!("wss://{HOST}/monitor/ws/app")
            .into_client_request()
            .map_err(|e| Error::Connect(e.to_string()))?;
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {}", self.token)
                .parse()
                .map_err(|_| Error::Protocol("token".into()))?,
        );
        let (mut ws, _) =
            tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(req))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?;
        ws.send(Message::text(
            json!({"type": "msg", "productKey": pk, "mac": mac, "did": did}).to_string(),
        ))
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
        self.ws = Some(ws);
        Ok(())
    }

    async fn drain(&mut self, mut wait: Duration) -> Result<()> {
        let did = self.device.as_ref().map(|d| d.0.clone()).unwrap_or_default();
        loop {
            let Some(ws) = self.ws.as_mut() else { return Ok(()) };
            match tokio::time::timeout(wait, ws.next()).await {
                Err(_) => return Ok(()),
                Ok(None) | Ok(Some(Err(_))) => {
                    self.ws = None;
                    return Err(Error::Connect("Vaillant Plus connection closed".into()));
                }
                Ok(Some(Ok(Message::Text(t)))) => {
                    if let Ok(v) = serde_json::from_str::<Json>(&t)
                        && v.get("type").and_then(Json::as_str) == Some("2")
                        && v.get("did").map(|x| x.to_string().trim_matches('"').to_owned())
                            == Some(did.clone())
                        && let Some(m) = v.get("data").and_then(Json::as_object)
                    {
                        self.attrs.extend(m.clone());
                    }
                }
                Ok(Some(Ok(_))) => {}
            }
            wait = Duration::from_millis(200);
        }
    }

    fn num(&self, k: &str) -> Option<f64> {
        let v = self.attrs.get(k)?;
        v.as_f64().or_else(|| v.as_str()?.parse().ok())
    }
}

#[async_trait]
impl Driver for VaillantPlus {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Vaillant".into(),
            model: "Boiler (Vaillant Plus)".into(),
            serial: self.device.as_ref().map(|d| d.0.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "boiler".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                    Capability::Reads(Channel::Temperature(TempRole::Flow)),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::HotWater)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.open(cx).await?;
        self.drain(Duration::from_secs(5)).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.ws.is_none() {
            self.open(cx).await?;
        } else if let Some(ws) = self.ws.as_mut()
            && ws.send(Message::text(r#"{"type":"ping"}"#)).await.is_err()
        {
            self.ws = None;
            self.open(cx).await?;
        }
        self.drain(Duration::from_secs(3)).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(b) = self
            .attrs
            .get("Heating_Enable")
            .and_then(|v| v.as_bool().or_else(|| v.as_f64().map(|n| n != 0.0)))
        {
            out.push(ChannelUpdate::new("boiler", Channel::Active, Value::Bool(b), now));
        }
        for (k, role) in [
            ("Room_Temperature", TempRole::Room),
            ("Outdoor_Temperature", TempRole::Outdoor),
            ("Flow_temperature", TempRole::Flow),
        ] {
            if let Some(t) = self.num(k) {
                out.push(ChannelUpdate::new(
                    "boiler",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let Control::TemperatureSetpoint(TempRole::HotWater) = c else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        let t = v
            .as_temperature()
            .map(|t| t.c())
            .or_else(|| v.as_f64())
            .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
        if self.token.is_empty() || self.device.is_none() {
            self.open(cx).await?;
        }
        let did = self.device.as_ref().map(|d| d.0.clone()).unwrap_or_default();
        let body = json!({"appKey": APP_KEY, "data": {"attrs": {"DHW_setpoint": t.round() as i64}}, "version": "1.0"});
        let r: Json = cx
            .http
            .send(self.api(Request::post(format!("https://{HOST}/app/device/control/{did}")).json(&body)))
            .await?
            .json()?;
        if r.get("code").and_then(Json::as_i64) != Some(200) {
            return Err(Error::Device("Vaillant Plus refused the set point".into()));
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.ws = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_list() {
        let v = json!({"code": 200, "data": [{"allBindList": [], "shareBindList": [{"did": "D1", "mac": "M1", "productKey": "P1"}]}]});
        assert_eq!(
            first_device(&v, ""),
            Some(("D1".into(), "M1".into(), "P1".into()))
        );
        assert_eq!(first_device(&v, "X"), None);
    }
}
