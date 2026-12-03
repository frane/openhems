//! UPS through the apcupsd network information server (NIS, TCP port 3551).
//!
//! The request `00 06 "status"` is answered by records of a big-endian 16-bit length and a
//! line `NAME : value`, ended by a zero length. `LOADPCT` is the load in % of the nominal
//! power (`NOMPOWR`, W), `BCHARGE` the battery charge (%), `LINEV` the input voltage,
//! `MODEL` and `SERIALNO` name the unit.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApcupsdConfig {
    pub host: String,
    #[serde(default = "nis")]
    pub port: u16,
    /// Rated real power (W) when the UPS does not report `NOMPOWR`.
    #[serde(default)]
    pub nominal_power: Option<f64>,
}

fn nis() -> u16 {
    3551
}

/// The records of a status answer.
pub fn parse(buf: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut i = 0;
    while i + 2 <= buf.len() {
        let n = usize::from(u16::from_be_bytes([buf[i], buf[i + 1]]));
        i += 2;
        if n == 0 {
            break;
        }
        let Some(line) = buf.get(i..i + n) else { break };
        i += n;
        let line = String::from_utf8_lossy(line);
        if let Some((k, v)) = line.split_once(':') {
            out.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    out
}

/// The number at the start of a value (`"12.0 Percent"`).
pub fn number(v: &str) -> Option<f64> {
    v.split_whitespace().next()?.parse().ok()
}

pub struct Apcupsd {
    cfg: ApcupsdConfig,
    model: Option<String>,
    serial: Option<String>,
}

impl Apcupsd {
    pub fn new(cfg: ApcupsdConfig) -> Self {
        Self {
            cfg,
            model: None,
            serial: None,
        }
    }

    async fn status(&self) -> Result<HashMap<String, String>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect((self.cfg.host.trim(), self.cfg.port)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(io)?;
        s.write_all(b"\x00\x06status").await.map_err(io)?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            // Complete once a zero length follows whole records.
            let mut i = 0;
            let mut done = false;
            while i + 2 <= buf.len() {
                let n = usize::from(u16::from_be_bytes([buf[i], buf[i + 1]]));
                if n == 0 {
                    done = true;
                    break;
                }
                i += 2 + n;
            }
            if done {
                break;
            }
            let n = tokio::time::timeout_at(deadline, s.read(&mut chunk))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let r = parse(&buf);
        if r.is_empty() {
            return Err(Error::Protocol("apcupsd: empty status".into()));
        }
        Ok(r)
    }
}

#[async_trait]
impl Driver for Apcupsd {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "APC".into(),
            model: self.model.clone().unwrap_or_else(|| "UPS (apcupsd)".into()),
            serial: self.serial.clone(),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "ups".into(),
                    kind: AssetKind::Load,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::PhaseVoltage(Phase::L1)),
                    ],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Soc)],
                },
            ],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let s = self.status().await?;
        self.model = s.get("MODEL").cloned().filter(|m| !m.is_empty());
        self.serial = s.get("SERIALNO").cloned().filter(|m| !m.is_empty());
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.status().await?;
        let get = |k: &str| s.get(k).and_then(|v| number(v));
        let now = cx.now();
        let mut out = Vec::new();
        let nominal = get("NOMPOWR").or(self.cfg.nominal_power.filter(|p| *p > 0.0));
        if let (Some(pct), Some(nom)) = (get("LOADPCT"), nominal) {
            out.push(ChannelUpdate::new(
                "ups",
                Channel::Power,
                Value::Power(Power::watts(pct / 100.0 * nom)),
                now,
            ));
        }
        if let Some(v) = get("LINEV") {
            out.push(ChannelUpdate::new(
                "ups",
                Channel::PhaseVoltage(Phase::L1),
                Value::Number(v),
                now,
            ));
        }
        if let Some(c) = get("BCHARGE") {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(c)),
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
    fn status() {
        let mut b = Vec::new();
        for l in [
            "MODEL    : Back-UPS XS 700U \n",
            "LOADPCT  : 12.0 Percent\n",
            "NOMPOWR  : 390 Watts\n",
        ] {
            b.extend((l.len() as u16).to_be_bytes());
            b.extend(l.as_bytes());
        }
        b.extend([0, 0]);
        let s = parse(&b);
        assert_eq!(s["MODEL"], "Back-UPS XS 700U");
        assert_eq!(number(&s["LOADPCT"]), Some(12.0));
        assert_eq!(number(&s["NOMPOWR"]), Some(390.0));
    }
}
