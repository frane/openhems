//! Volkszähler push server (`ws://<host>:8082/socket`): every new value of every channel
//! arrives as `{"data": {"uuid": …, "tuples": [[time, value, count]]}}`; the channel with
//! the configured UUID is the power reading in W.

use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio_tungstenite::tungstenite::Message;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VolkszaehlerWsConfig {
    pub host: String,
    #[serde(default = "port8082")]
    pub port: u16,
    pub uuid: String,
}

fn port8082() -> u16 {
    8082
}

pub struct VolkszaehlerWs {
    cfg: VolkszaehlerWsConfig,
    ws: Option<Ws>,
    last: Option<f64>,
}

/// The value of `uuid` in one push message.
pub fn value(text: &str, uuid: &str) -> Option<f64> {
    let v: Json = serde_json::from_str(text).ok()?;
    let d = v.get("data")?;
    (d.get("uuid")?.as_str()? == uuid).then_some(())?;
    d.get("tuples")?.get(0)?.get(1)?.as_f64()
}

impl VolkszaehlerWs {
    pub fn new(cfg: VolkszaehlerWsConfig) -> Self {
        Self {
            cfg,
            ws: None,
            last: None,
        }
    }
}

#[async_trait]
impl Driver for VolkszaehlerWs {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Volkszähler".into(),
            model: "Push server (WebSocket)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let url = format!("ws://{}:{}/socket", self.cfg.host, self.cfg.port);
        let (ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(url))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        self.ws = Some(ws);
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.ws.is_none() {
            self.connect(cx).await?;
        }
        let Some(ws) = self.ws.as_mut() else {
            return Ok(Vec::new());
        };
        let mut wait = Duration::from_secs(2);
        loop {
            match tokio::time::timeout(wait, ws.next()).await {
                Err(_) => break,
                Ok(Some(Ok(Message::Text(t)))) => {
                    if let Some(x) = value(&t, &self.cfg.uuid) {
                        self.last = Some(x);
                    }
                }
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(e))) => {
                    self.ws = None;
                    return Err(Error::Connect(e.to_string()));
                }
                Ok(None) => {
                    self.ws = None;
                    return Err(Error::Connect("closed".into()));
                }
            }
            wait = Duration::from_millis(50);
        }
        Ok(self
            .last
            .map(|w| {
                vec![ChannelUpdate::new(
                    "meter",
                    Channel::Power,
                    Value::Power(Power::watts(w)),
                    cx.now(),
                )]
            })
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn picks_the_channel() {
        let t = r#"{"version":"0.3","data":{"uuid":"abc","tuples":[[1764583200000,512.5,1]]}}"#;
        assert_eq!(super::value(t, "abc"), Some(512.5));
        assert_eq!(super::value(t, "other"), None);
    }
}
