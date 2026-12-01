//! pulsatrix charge controllers (SECC), local WebSocket API (`ws://<host>/api/ws`).
//!
//! The controller sends JSON messages `{"message": {...}}` with the fields `vehicleStatus`
//! (IEC 61851 letter), `lastActivePower` (W), `voltage` and `amperage` (three phases),
//! `amperageLimit` and `energyImported` (kWh); `NaN` may appear for missing values.
//! Commands are text frames of a name and a value on two lines: `setEnabled\ntrue`,
//! `setCurrentLimit\n16`, `set1p3p\ntrue` (true: one phase). The release is sent again
//! every three minutes as a sign of life.

use std::time::Duration;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power};
use serde_json::{Map, Value as Json};
use tokio_tungstenite::tungstenite::Message;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub struct Pulsatrix {
    host: String,
    ws: Option<Ws>,
    data: Map<String, Json>,
    enabled: bool,
    last_enable: Option<jiff::Timestamp>,
}

/// The fields of one message (`NaN` read as missing).
pub fn parse(text: &str) -> Option<Map<String, Json>> {
    let t = text
        .replace(":NaN", ":null")
        .replace(",NaN", ",null")
        .replace("[NaN", "[null");
    let v: Json = serde_json::from_str(&t).ok()?;
    v.get("message")?.as_object().cloned()
}

pub fn updates(d: &Map<String, Json>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
    if let Some(s) = d.get("vehicleStatus").and_then(Json::as_str) {
        let s = s.trim();
        push(Channel::Status, Value::Text(s.to_owned()));
        let l = s.chars().next().unwrap_or('A');
        push(
            Channel::VehicleConnected,
            Value::Bool(matches!(l, 'B' | 'C' | 'D')),
        );
        push(Channel::Active, Value::Bool(matches!(l, 'C' | 'D')));
    }
    if let Some(p) = d.get("lastActivePower").and_then(Json::as_f64) {
        push(Channel::Power, Value::Power(Power::watts(p)));
    }
    if let Some(e) = d.get("energyImported").and_then(Json::as_f64) {
        push(Channel::EnergyIn, Value::Energy(Energy::wh(e * 1000.0)));
    }
    if let Some(a) = d.get("amperageLimit").and_then(Json::as_f64) {
        push(Channel::CurrentLimit, Value::Current(Current::amps(a)));
    }
    for (i, ph) in Phase::ALL.iter().enumerate() {
        if let Some(u) = d.get("voltage").and_then(|v| v.get(i)).and_then(Json::as_f64) {
            push(Channel::PhaseVoltage(*ph), Value::Number(u));
        }
        if let Some(a) = d.get("amperage").and_then(|v| v.get(i)).and_then(Json::as_f64) {
            push(Channel::PhaseCurrent(*ph), Value::Current(Current::amps(a)));
        }
    }
    out
}

impl Pulsatrix {
    pub fn new(host: &str) -> Self {
        Self {
            host: host
                .trim_start_matches("http://")
                .trim_end_matches('/')
                .to_owned(),
            ws: None,
            data: Map::new(),
            enabled: false,
            last_enable: None,
        }
    }

    async fn open(&mut self) -> Result<()> {
        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(format!("ws://{}/api/ws", self.host)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|e| Error::Connect(e.to_string()))?;
        self.ws = Some(ws);
        // Start paused, as the controller's own state is unknown.
        self.send(&format!("setEnabled\n{}", self.enabled)).await
    }

    async fn send(&mut self, text: &str) -> Result<()> {
        let Some(ws) = self.ws.as_mut() else {
            return Err(Error::Connect("not connected".into()));
        };
        if let Err(e) = ws.send(Message::text(text.to_owned())).await {
            self.ws = None;
            return Err(Error::Connect(e.to_string()));
        }
        Ok(())
    }

    async fn drain(&mut self, wait: Duration) -> Result<()> {
        let Some(ws) = self.ws.as_mut() else { return Ok(()) };
        let mut wait = wait;
        loop {
            match tokio::time::timeout(wait, ws.next()).await {
                Err(_) => return Ok(()),
                Ok(None) => {
                    self.ws = None;
                    return Err(Error::Connect("connection closed".into()));
                }
                Ok(Some(Err(e))) => {
                    self.ws = None;
                    return Err(Error::Connect(e.to_string()));
                }
                Ok(Some(Ok(Message::Text(t)))) => {
                    if let Some(m) = parse(&t) {
                        self.data.extend(m);
                    }
                }
                Ok(Some(Ok(_))) => {}
            }
            wait = Duration::from_millis(50);
        }
    }

    async fn command(&mut self, text: &str) -> Result<()> {
        if self.ws.is_none() {
            self.open().await?;
        }
        self.send(text).await
    }
}

#[async_trait]
impl Driver for Pulsatrix {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "pulsatrix".into(),
            model: "SECC".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::CurrentLimit),
                    Capability::Accepts(Control::Phases),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.open().await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        if self.ws.is_none() {
            self.open().await?;
        }
        // Sign of life every three minutes.
        if self
            .last_enable
            .is_none_or(|t| now.as_second() - t.as_second() >= 180)
        {
            self.command(&format!("setEnabled\n{}", self.enabled)).await?;
            self.last_enable = Some(now);
        }
        self.drain(Duration::from_millis(1500)).await?;
        Ok(updates(&self.data, now))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match control {
            Control::CurrentLimit => {
                let a = value.as_current().map_or(0.0, |c| c.a());
                if a < 6.0 {
                    self.enabled = false;
                    self.command("setEnabled\nfalse").await?;
                } else {
                    self.command(&format!("setCurrentLimit\n{}", (a * 10.0).round() / 10.0))
                        .await?;
                    self.enabled = true;
                    self.command("setEnabled\ntrue").await?;
                }
                self.last_enable = Some(cx.now());
            }
            Control::Phases => {
                let one = value.as_f64().unwrap_or(3.0) <= 1.0;
                self.command(&format!("set1p3p\n{one}")).await?;
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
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
    fn reads_messages_with_nan() {
        let m = parse(r#"{"message":{"vehicleStatus":"C2","lastActivePower":7200.5,"voltage":[230,NaN,229],"amperage":[10.4,10.5,10.3],"energyImported":1234.5}}"#)
            .unwrap();
        let u = updates(&m, "2026-12-01T10:00:00Z".parse().unwrap());
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Active && x.value == Value::Bool(true))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::EnergyIn && x.value == Value::Energy(Energy::wh(1_234_500.0)))
        );
        assert!(!u.iter().any(|x| x.channel == Channel::PhaseVoltage(Phase::L2)));
    }
}
