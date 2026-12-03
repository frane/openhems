//! Ingeteam INGECON SUN STORAGE 1Play TL M hybrid inverters through the communication
//! board's web interface (HTTP basic authentication, port 80).
//!
//! `GET /system/events/sse/stream` is a server-sent event stream; events named
//! `/ems/sse/phases` carry JSON with `Phases[]`, where the entry with `Phase` 4 is the
//! whole system: `pv` (W), `cons` household consumption (W), `W` grid power (W, positive
//! while drawn from the grid), `soc` (%), `PacCharge` and `PacDischarge` (W), `StatusBat`
//! (7: no battery).

use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const EVENT: &str = "/ems/sse/phases";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IngeteamConfig {
    pub host: String,
    pub username: String,
    pub password: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    80
}

pub struct Ingeteam {
    cfg: IngeteamConfig,
}

/// The JSON of the first phases event in a stream excerpt.
pub fn phases_event(stream: &str) -> Option<Json> {
    let mut lines = stream.lines().map(str::trim);
    while let Some(l) = lines.next() {
        if l.strip_prefix("event:").map(str::trim) == Some(EVENT) {
            for d in lines.by_ref() {
                if let Some(data) = d.strip_prefix("data:") {
                    return serde_json::from_str(data.trim()).ok();
                }
                if d.is_empty() {
                    break;
                }
            }
        }
    }
    None
}

/// Channel updates from a phases event.
pub fn updates(e: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let Some(p) = e.get("Phases").and_then(Json::as_array).and_then(|a| {
        a.iter()
            .find(|p| p.get("Phase").and_then(Json::as_f64) == Some(4.0))
    }) else {
        return Vec::new();
    };
    let get = |k: &str| p.get(k).and_then(Json::as_f64);
    let mut out = Vec::new();
    let mut push = |a: &str, c: Channel, v: Value| out.push(ChannelUpdate::new(a, c, v, now));
    if let Some(w) = get("pv") {
        push("pv", Channel::Power, Value::Power(Power::watts(-w)));
    }
    if let Some(w) = get("W") {
        push("grid", Channel::Power, Value::Power(Power::watts(w)));
    }
    let battery = get("StatusBat").is_some_and(|s| s != 7.0);
    if battery {
        if let (Some(c), Some(d)) = (get("PacCharge"), get("PacDischarge")) {
            push("battery", Channel::Power, Value::Power(Power::watts(c - d)));
        }
        if let Some(s) = get("soc").filter(|s| (0.0..=100.0).contains(s)) {
            push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
        }
    }
    out
}

impl Ingeteam {
    pub fn new(cfg: IngeteamConfig) -> Self {
        Self { cfg }
    }

    async fn read_event(&self) -> Result<Json> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let host = self.cfg.host.trim();
        let mut s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((host, self.cfg.port)))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(io)?;
        let auth = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", self.cfg.username, self.cfg.password));
        let req = format!(
            "GET /system/events/sse/stream HTTP/1.1\r\nHost: {host}\r\nAccept: text/event-stream\r\nCache-Control: no-cache\r\nAuthorization: Basic {auth}\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.map_err(io)?;
        let mut buf = Vec::new();
        let mut b = [0u8; 4096];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let n = tokio::time::timeout_at(deadline, s.read(&mut b))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if n == 0 {
                return Err(Error::Connect("stream closed".into()));
            }
            buf.extend_from_slice(&b[..n]);
            let text = String::from_utf8_lossy(&buf);
            if text.starts_with("HTTP/1.1 401") || text.starts_with("HTTP/1.1 403") {
                return Err(Error::Config("Ingeteam: user name or password refused".into()));
            }
            if let Some(e) = phases_event(&text) {
                return Ok(e);
            }
        }
    }
}

#[async_trait]
impl Driver for Ingeteam {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Ingeteam".into(),
            model: "INGECON SUN STORAGE 1Play TL M".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.read_event().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let e = self.read_event().await?;
        Ok(updates(&e, cx.now()))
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
    fn reads_the_phases_event() {
        let s = "HTTP/1.1 200 OK\r\n\r\n4a\r\nevent: /ems/sse/phases\ndata: {\"Phases\":[{\"Phase\":1,\"pv\":1},{\"Phase\":4,\"pv\":2500,\"cons\":800,\"W\":-1200,\"soc\":64,\"PacCharge\":500,\"PacDischarge\":0,\"StatusBat\":2}]}\n\n";
        let e = phases_event(s).unwrap();
        let u = updates(&e, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-2500.0)));
        assert_eq!(u[1].value, Value::Power(Power::watts(-1200.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(500.0)));
        assert_eq!(u[3].value, Value::Soc(Soc::percent(64.0)));
    }
}
