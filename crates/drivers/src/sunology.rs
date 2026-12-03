//! Sunology systems through the STREAM Connect hub's local WebSocket
//! (`ws://<hub>:20199/ws`, no sign-in).
//!
//! The hub pushes JSON events `{event, data}`, each `data` carrying the device `id`:
//! `solarEvent` (`pvP` PV power in W, `batP` battery power in W, positive while charging,
//! `batPct` state of charge in %), `batteryEvent`
//! (state of charge as `pct`, or `batPct` flat or below `battery`) and `gridEvent` from
//! the meter (`electrical_data.power` in W, positive while feeding into the grid).

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio_tungstenite::tungstenite::Message;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SunologyConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    20199
}

pub struct Sunology {
    cfg: SunologyConfig,
    ws: Option<Ws>,
    /// Latest values per device id: PV power, state of charge, grid power.
    pv: BTreeMap<String, f64>,
    soc: BTreeMap<String, f64>,
    bat: BTreeMap<String, f64>,
    grid: Option<f64>,
}

/// What one event says: (kind, device id, PV W, SoC %, grid W drawn).
pub fn event(text: &str) -> Option<(String, Option<f64>, Option<f64>, Option<f64>)> {
    let m: Json = serde_json::from_str(text).ok()?;
    let d = m.get("data")?;
    let id = match d.get("id")? {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    };
    let f = |v: Option<&Json>| v.and_then(Json::as_f64);
    match m.get("event")?.as_str()? {
        "solarEvent" => Some((id, f(d.get("pvP")), f(d.get("batPct")), None)),
        "batteryEvent" => {
            let soc = f(d.get("pct"))
                .or_else(|| f(d.get("batPct")))
                .or_else(|| f(d.pointer("/battery/batPct")));
            Some((id, None, soc, None))
        }
        "gridEvent" => Some((id, None, None, f(d.pointer("/electrical_data/power")).map(|p| -p))),
        _ => None,
    }
}

/// Battery power (positive while charging) of a `solarEvent`, with the device id.
pub fn battery_power(text: &str) -> Option<(String, f64)> {
    let m: Json = serde_json::from_str(text).ok()?;
    if m.get("event")?.as_str()? != "solarEvent" {
        return None;
    }
    let d = m.get("data")?;
    let id = match d.get("id")? {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    };
    Some((id, d.get("batP")?.as_f64()?))
}

impl Sunology {
    pub fn new(cfg: SunologyConfig) -> Self {
        Self {
            cfg,
            ws: None,
            pv: BTreeMap::new(),
            soc: BTreeMap::new(),
            bat: BTreeMap::new(),
            grid: None,
        }
    }

    async fn open(&mut self) -> Result<()> {
        let url = format!("ws://{}:{}/ws", self.cfg.host.trim(), self.cfg.port);
        let (ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(url))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        self.ws = Some(ws);
        Ok(())
    }

    fn take(&mut self, text: &str) {
        if let Some((id, w)) = battery_power(text) {
            self.bat.insert(id, w);
        }
        if let Some((id, pv, soc, grid)) = event(text) {
            if let Some(p) = pv {
                self.pv.insert(id.clone(), p);
            }
            if let Some(s) = soc {
                self.soc.insert(id, s);
            }
            if grid.is_some() {
                self.grid = grid;
            }
        }
    }

    /// Reads what arrived, waiting up to ten seconds for the first event.
    async fn drain(&mut self) -> Result<()> {
        if self.ws.is_none() {
            self.open().await?;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut got = false;
        loop {
            let wait = if got {
                tokio::time::Instant::now() + Duration::from_millis(300)
            } else {
                deadline
            };
            let ws = self.ws.as_mut().expect("open");
            match tokio::time::timeout_at(wait.min(deadline), ws.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => {
                    self.take(t.as_str());
                    got = true;
                }
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(e))) => {
                    self.ws = None;
                    return Err(Error::Connect(e.to_string()));
                }
                Ok(None) => {
                    self.ws = None;
                    return Err(Error::Connect("hub closed the connection".into()));
                }
                Err(_) if got => return Ok(()),
                Err(_) => {
                    // Nothing new: keep the connection, report what is known.
                    return if self.pv.is_empty() && self.soc.is_empty() && self.grid.is_none() {
                        Err(Error::Timeout)
                    } else {
                        Ok(())
                    };
                }
            }
        }
    }
}

#[async_trait]
impl Driver for Sunology {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Sunology".into(),
            model: "STREAM Connect".into(),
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
                    capabilities: vec![Capability::Reads(Channel::Soc), Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.open().await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.drain().await?;
        let now = cx.now();
        let mut out = Vec::new();
        if !self.pv.is_empty() {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-self.pv.values().sum::<f64>())),
                now,
            ));
        }
        if !self.soc.is_empty() {
            let s = self.soc.values().sum::<f64>() / self.soc.len() as f64;
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(s)),
                now,
            ));
        }
        if !self.bat.is_empty() {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(self.bat.values().sum())),
                now,
            ));
        }
        if let Some(g) = self.grid {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::Power,
                Value::Power(Power::watts(g)),
                now,
            ));
        }
        Ok(out)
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
    fn reads_events() {
        let mut s = Sunology::new(SunologyConfig {
            host: "x".into(),
            port: 20199,
        });
        s.take(r#"{"event":"solarEvent","data":{"id":"a","pvP":135.5,"batP":-101.4,"batPct":65}}"#);
        s.take(r#"{"event":"solarEvent","data":{"id":"b","pvP":200}}"#);
        s.take(r#"{"event":"batteryEvent","data":{"id":"c","power":234.0,"pct":48}}"#);
        s.take(r#"{"event":"gridEvent","data":{"id":"1218","electrical_data":{"power":319.96}}}"#);
        s.take("not json");
        assert_eq!(s.pv.values().sum::<f64>(), 335.5);
        assert_eq!(s.soc.len(), 2);
        assert_eq!(s.grid, Some(-319.96));
        assert_eq!(s.bat.values().sum::<f64>(), -101.4);
    }
}
