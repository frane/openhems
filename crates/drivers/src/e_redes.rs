//! E-REDES Smart Metering Plus (Portugal): the grid operator pushes meter readings to an
//! address of the customer's choice. This driver listens for them on a local port; the
//! address E-REDES posts to must reach it (usually through a reverse proxy with HTTPS).
//!
//! Every POST carries a JSON object with `cpe`, `SourceTimestamp` / `LocalTimestamp` /
//! `clock`, `instantaneousActivePowerImport` and `…Export` (W), `activeEnergyImport` and
//! `…Export` (Wh), `voltageL1` … `voltageL3` (V) and, on three-phase meters,
//! `instantaneousActivePowerImportL1` … (W). E-REDES can send a fixed `Authorization`
//! header; a configured token is checked against it (as is or after `Bearer `).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ERedesConfig {
    /// CPE of the meter (PT…, 20 characters).
    pub cpe: String,
    /// Local port the pushes arrive at.
    #[serde(default = "port")]
    pub listen_port: u16,
    /// Value E-REDES sends in the Authorization header; not checked when empty.
    #[serde(default)]
    pub token: Option<String>,
}

fn port() -> u16 {
    8095
}

type Latest = Arc<Mutex<Option<(Json, Timestamp)>>>;

/// Status and reason phrase for one request: checks the token and the CPE and keeps the
/// payload.
pub fn handle(
    head: &str,
    body: &[u8],
    cfg: &ERedesConfig,
    latest: &Latest,
    now: Timestamp,
) -> (u16, &'static str) {
    if !head.starts_with("POST ") {
        return (405, "Method Not Allowed");
    }
    if let Some(t) = cfg.token.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        let auth = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("authorization")
                    .then(|| v.trim().to_owned())
            })
            .unwrap_or_default();
        let bearer = auth
            .split_once(' ')
            .filter(|(s, _)| s.eq_ignore_ascii_case("bearer"))
            .map(|(_, c)| c.trim().to_owned());
        if auth != t && bearer.as_deref() != Some(t) {
            return (401, "Unauthorized");
        }
    }
    let Ok(v) = serde_json::from_slice::<Json>(body) else {
        return (400, "Bad Request");
    };
    let Some(cpe) = v.get("cpe").and_then(Json::as_str) else {
        return (400, "Bad Request");
    };
    if !cpe.trim().eq_ignore_ascii_case(cfg.cpe.trim()) {
        return (403, "Forbidden");
    }
    let at = ["SourceTimestamp", "LocalTimestamp", "clock"]
        .iter()
        .find_map(|k| crate::portal::parse_time(&v.get(*k)?.as_str()?.replace(' ', "T"), "Z"))
        .unwrap_or(now);
    if let Ok(mut l) = latest.lock() {
        *l = Some((v, at));
    }
    (200, "OK")
}

fn num(v: &Json, k: &str) -> Option<f64> {
    let x = v.get(k)?;
    x.as_f64()
        .or_else(|| x.as_str()?.trim().parse().ok())
        .filter(|f| f.is_finite())
}

/// The readings of a payload.
pub fn updates(v: &Json, at: Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let imp = num(v, "instantaneousActivePowerImport");
    let exp = num(v, "instantaneousActivePowerExport");
    if imp.is_some() || exp.is_some() {
        let w = imp.unwrap_or(0.0) - exp.unwrap_or(0.0);
        out.push(ChannelUpdate::new(
            "grid",
            Channel::Power,
            Value::Power(Power::watts(w)),
            at,
        ));
    }
    if let Some(e) = num(v, "activeEnergyImport") {
        out.push(ChannelUpdate::new(
            "grid",
            Channel::EnergyIn,
            Value::Energy(Energy::wh(e)),
            at,
        ));
    }
    if let Some(e) = num(v, "activeEnergyExport") {
        out.push(ChannelUpdate::new(
            "grid",
            Channel::EnergyOut,
            Value::Energy(Energy::wh(e)),
            at,
        ));
    }
    for (i, p) in [Phase::L1, Phase::L2, Phase::L3].into_iter().enumerate() {
        if let Some(u) = num(v, &format!("voltageL{}", i + 1)) {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::PhaseVoltage(p),
                Value::Number(u),
                at,
            ));
        }
    }
    out
}

async fn serve(mut s: tokio::net::TcpStream, cfg: ERedesConfig, latest: Latest) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > 16 * 1024 {
            return;
        }
        match tokio::time::timeout(Duration::from_secs(10), s.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => return,
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let len: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())?
        })
        .unwrap_or(0)
        .min(256 * 1024);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        match tokio::time::timeout(Duration::from_secs(10), s.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => body.extend_from_slice(&chunk[..n]),
            _ => return,
        }
    }
    body.truncate(len);
    let (code, reason) = handle(&head, &body, &cfg, &latest, Timestamp::now());
    let resp = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reason}",
        reason.len()
    );
    let _ = s.write_all(resp.as_bytes()).await;
    let _ = s.shutdown().await;
}

pub struct ERedes {
    cfg: ERedesConfig,
    latest: Latest,
    task: Option<tokio::task::JoinHandle<()>>,
    reported: Option<Timestamp>,
}

impl ERedes {
    pub fn new(cfg: ERedesConfig) -> Self {
        Self {
            cfg,
            latest: Arc::new(Mutex::new(None)),
            task: None,
            reported: None,
        }
    }
}

impl Drop for ERedes {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

#[async_trait]
impl Driver for ERedes {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "E-REDES".into(),
            model: "Smart Metering Plus".into(),
            serial: Some(self.cfg.cpe.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "grid".into(),
                kind: AssetKind::Grid,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::EnergyOut),
                    Capability::Reads(Channel::PhaseVoltage(Phase::L1)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(15)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if self.task.as_ref().is_some_and(|t| !t.is_finished()) {
            return Ok(());
        }
        let l = tokio::net::TcpListener::bind(("0.0.0.0", self.cfg.listen_port))
            .await
            .map_err(|e| Error::Connect(format!("port {}: {e}", self.cfg.listen_port)))?;
        let (cfg, latest) = (self.cfg.clone(), self.latest.clone());
        self.task = Some(tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                tokio::spawn(serve(s, cfg.clone(), latest.clone()));
            }
        }));
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.task.as_ref().is_none_or(|t| t.is_finished()) {
            self.connect(cx).await?;
        }
        let got = self.latest.lock().ok().and_then(|l| l.clone());
        match got {
            Some((v, at)) if self.reported != Some(at) => {
                self.reported = Some(at);
                Ok(updates(&v, at))
            }
            _ => Ok(Vec::new()),
        }
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pushes() {
        let cfg = ERedesConfig {
            cpe: "PT0002000012345678AB".into(),
            listen_port: 0,
            token: Some("s3cret".into()),
        };
        let latest: Latest = Arc::new(Mutex::new(None));
        let body = br#"{"cpe":"pt0002000012345678ab","SourceTimestamp":"2026-01-01 10:00:00",
            "instantaneousActivePowerImport":1200,"instantaneousActivePowerExport":"200",
            "activeEnergyImport":5000.5,"voltageL1":231}"#;
        let now = Timestamp::UNIX_EPOCH;
        assert_eq!(
            handle("POST / HTTP/1.1\r\nHost: x", body, &cfg, &latest, now).0,
            401
        );
        let head = "POST /x HTTP/1.1\r\nAuthorization: Bearer s3cret";
        assert_eq!(handle(head, body, &cfg, &latest, now).0, 200);
        let (v, at) = latest.lock().unwrap().clone().unwrap();
        assert_eq!(at, crate::portal::parse_time("2026-01-01T10:00:00", "Z").unwrap());
        let u = updates(&v, at);
        assert_eq!(u[0].value.as_f64(), Some(1000.0));
        assert_eq!(u.len(), 3);
        let other = br#"{"cpe":"PT0002000099999999ZZ"}"#;
        assert_eq!(handle(head, other, &cfg, &latest, now).0, 403);
    }
}
