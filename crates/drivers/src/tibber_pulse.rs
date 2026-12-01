//! Tibber Pulse: live measurements of the grid meter through Tibber's GraphQL API.
//!
//! A query to `api.tibber.com` gives the websocket address and the homes; the live data
//! comes as a `liveMeasurement` subscription over `graphql-transport-ws`
//! (`connection_init` with the token, `subscribe`, then `next` messages). Power and
//! production are in W, the meter readings in kWh, currents in A.

use std::time::Duration;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const API: &str = "https://api.tibber.com/v1-beta/gql";
const QUERY: &str = "subscription($homeId: ID!) { liveMeasurement(homeId: $homeId) { power powerProduction lastMeterConsumption lastMeterProduction currentL1 currentL2 currentL3 } }";

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TibberPulseConfig {
    /// Personal access token from developer.tibber.com.
    pub token: String,
    /// Home ID; the first home with a Pulse when empty.
    #[serde(default)]
    pub home: Option<String>,
}

pub struct TibberPulse {
    cfg: TibberPulseConfig,
    ws: Option<Ws>,
    last: Option<Json>,
}

/// Channel updates from one `liveMeasurement`.
pub fn updates(m: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let f = |k: &str| m.get(k).and_then(Json::as_f64);
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("meter", c, v, now));
    if let Some(p) = f("power") {
        push(
            Channel::Power,
            Value::Power(Power::watts(p - f("powerProduction").unwrap_or(0.0))),
        );
    }
    if let Some(e) = f("lastMeterConsumption") {
        push(Channel::EnergyIn, Value::Energy(Energy::wh(e * 1000.0)));
    }
    if let Some(e) = f("lastMeterProduction") {
        push(Channel::EnergyOut, Value::Energy(Energy::wh(e * 1000.0)));
    }
    for (p, k) in Phase::ALL.iter().zip(["currentL1", "currentL2", "currentL3"]) {
        if let Some(a) = f(k) {
            push(Channel::PhaseCurrent(*p), Value::Current(Current::amps(a)));
        }
    }
    out
}

impl TibberPulse {
    pub fn new(cfg: TibberPulseConfig) -> Self {
        Self {
            cfg,
            ws: None,
            last: None,
        }
    }

    async fn open(&mut self, cx: &DriverCx) -> Result<()> {
        let q =
            "{ viewer { websocketSubscriptionUrl homes { id features { realTimeConsumptionEnabled } } } }";
        let r = cx
            .http
            .send(
                Request::post(API)
                    .bearer(&self.cfg.token)
                    .json(&json!({ "query": q })),
            )
            .await?;
        if r.status == 401 {
            return Err(Error::Config("Tibber refused the access token".into()));
        }
        r.check()?;
        let v: Json = r.json().map_err(Error::from)?;
        let viewer = v
            .pointer("/data/viewer")
            .ok_or_else(|| Error::Protocol("no viewer".into()))?;
        let url = viewer
            .get("websocketSubscriptionUrl")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Unsupported("no Tibber Pulse on this account".into()))?
            .to_owned();
        let home = match self.cfg.home.as_deref().filter(|h| !h.is_empty()) {
            Some(h) => h.to_owned(),
            None => viewer
                .get("homes")
                .and_then(Json::as_array)
                .and_then(|hs| {
                    hs.iter()
                        .find(|h| h.pointer("/features/realTimeConsumptionEnabled") == Some(&json!(true)))
                        .or_else(|| hs.first())
                })
                .and_then(|h| h.get("id")?.as_str())
                .ok_or_else(|| Error::Config("no home on this Tibber account".into()))?
                .to_owned(),
        };
        let mut req = url
            .into_client_request()
            .map_err(|e| Error::Connect(e.to_string()))?;
        let h = req.headers_mut();
        h.insert(
            "Sec-WebSocket-Protocol",
            "graphql-transport-ws".parse().map_err(|_| Error::Timeout)?,
        );
        h.insert(
            "User-Agent",
            concat!("OpenHEMS/", env!("CARGO_PKG_VERSION"))
                .parse()
                .map_err(|_| Error::Timeout)?,
        );
        let (mut ws, _) =
            tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(req))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?;
        let send = |m: Json| Message::text(m.to_string());
        ws.send(send(
            json!({"type": "connection_init", "payload": {"token": self.cfg.token}}),
        ))
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
        // Wait for the acknowledgement.
        loop {
            match tokio::time::timeout(Duration::from_secs(15), ws.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => {
                    let m: Json = serde_json::from_str(&t).unwrap_or_default();
                    match m.get("type").and_then(Json::as_str) {
                        Some("connection_ack") => break,
                        Some("connection_error" | "error") => {
                            return Err(Error::Config(format!(
                                "Tibber: {}",
                                m.get("payload").cloned().unwrap_or_default()
                            )));
                        }
                        _ => {}
                    }
                }
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(e))) => return Err(Error::Connect(e.to_string())),
                Ok(None) => return Err(Error::Connect("closed".into())),
                Err(_) => return Err(Error::Timeout),
            }
        }
        ws.send(send(json!({
            "id": "1",
            "type": "subscribe",
            "payload": {"query": QUERY, "variables": {"homeId": home}}
        })))
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
        self.ws = Some(ws);
        Ok(())
    }

    /// Takes the messages that arrived since the last poll.
    async fn drain(&mut self) -> Result<()> {
        let Some(ws) = self.ws.as_mut() else { return Ok(()) };
        let mut wait = Duration::from_secs(2);
        loop {
            match tokio::time::timeout(wait, ws.next()).await {
                Err(_) => return Ok(()),
                Ok(None) => {
                    self.ws = None;
                    return Err(Error::Connect("subscription closed".into()));
                }
                Ok(Some(Err(e))) => {
                    self.ws = None;
                    return Err(Error::Connect(e.to_string()));
                }
                Ok(Some(Ok(Message::Text(t)))) => {
                    let m: Json = serde_json::from_str(&t).unwrap_or_default();
                    match m.get("type").and_then(Json::as_str) {
                        Some("next") => {
                            if let Some(l) = m.pointer("/payload/data/liveMeasurement") {
                                self.last = Some(l.clone());
                            }
                        }
                        Some("ping") => {
                            let _ = ws.send(Message::text(json!({"type": "pong"}).to_string())).await;
                        }
                        Some("complete" | "error") => {
                            self.ws = None;
                            return Err(Error::Connect(format!("subscription ended: {t}")));
                        }
                        _ => {}
                    }
                }
                Ok(Some(Ok(Message::Ping(p)))) => {
                    let _ = ws.send(Message::Pong(p)).await;
                }
                Ok(Some(Ok(_))) => {}
            }
            wait = Duration::from_millis(50);
        }
    }
}

#[async_trait]
impl Driver for TibberPulse {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Tibber".into(),
            model: "Pulse".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::EnergyOut),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.open(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.ws.is_none() {
            self.open(cx).await?;
        }
        self.drain().await?;
        Ok(self
            .last
            .as_ref()
            .map(|m| updates(m, cx.now()))
            .unwrap_or_default())
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        _value: &Value,
    ) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{control}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        if let Some(mut ws) = self.ws.take() {
            let _ = ws
                .send(Message::text(json!({"id": "1", "type": "complete"}).to_string()))
                .await;
            let _ = ws.close(None).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_power_and_readings() {
        let m = json!({"power": 0, "powerProduction": 1500.0, "lastMeterConsumption": 1234.5, "lastMeterProduction": 99.0, "currentL1": 2.1});
        let u = updates(&m, "2026-12-01T10:00:00Z".parse().unwrap());
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(-1500.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::EnergyIn && x.value == Value::Energy(Energy::wh(1_234_500.0)))
        );
    }
}
