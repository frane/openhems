//! Pool Lab PL MAX controllers (Poolpower Australia) over their local TCP port (8080).
//!
//! On connection the controller sends `connected` and a status line; every command (text
//! ending in `;` and CR) is answered with a new status line of `KEY=VALUE;` pairs:
//! `FILTER` (0 off, 1 on, 2 automatic), `WATERTEMP` (0.1 °C), `POOLSET` (°C), `PUMPSPEED`
//! (1 to 3). `up;` asks for the status, `fi,<mode>;` sets the filter, `sp,<0.1 °C>;` the
//! pool temperature.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PoolLabConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    8080
}

/// `KEY=VALUE` pairs of a status line.
pub fn status(line: &str) -> Vec<(String, String)> {
    line.split(';')
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((k.trim().to_owned(), v.trim().to_owned()))
        })
        .collect()
}

pub struct PoolLab {
    cfg: PoolLabConfig,
}

impl PoolLab {
    pub fn new(cfg: PoolLabConfig) -> Self {
        Self { cfg }
    }

    async fn exchange(&self, command: &str) -> Result<Vec<(String, String)>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let s = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::TcpStream::connect((self.cfg.host.trim(), self.cfg.port)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(io)?;
        let (r, mut w) = s.into_split();
        let mut lines = BufReader::new(r).lines();
        let mut next = async || -> Result<String> {
            tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?
                .ok_or_else(|| Error::Connect("Pool Lab closed the connection".into()))
        };
        if next().await?.trim() != "connected" {
            return Err(Error::Protocol("Pool Lab: unexpected greeting".into()));
        }
        let first = next().await?;
        if command == "up;" {
            return Ok(status(&first));
        }
        w.write_all(format!("{command}\r").as_bytes()).await.map_err(io)?;
        Ok(status(&next().await?))
    }
}

#[async_trait]
impl Driver for PoolLab {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Pool Lab".into(),
            model: "PL MAX".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "pool".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Temperature(TempRole::Pool)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Pool)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.exchange("up;").await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.exchange("up;").await?;
        let get = |k: &str| s.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(f) = get("FILTER").and_then(|v| v.parse::<u8>().ok()) {
            out.push(ChannelUpdate::new(
                "pool",
                Channel::SwitchState,
                Value::Bool(f == 1),
                now,
            ));
        }
        if let Some(t) = get("WATERTEMP").and_then(|v| v.parse::<f64>().ok()) {
            out.push(ChannelUpdate::new(
                "pool",
                Channel::Temperature(TempRole::Pool),
                Value::Temperature(Temperature::celsius(t / 10.0)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let cmd = match c {
            Control::Switch => format!("fi,{};", u8::from(v.as_bool().unwrap_or(false))),
            Control::TemperatureSetpoint(TempRole::Pool) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                format!("sp,{};", (t * 10.0) as i64)
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.exchange(&cmd).await?;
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
    fn parses_status() {
        let s =
            status("FG1=1aea09ff;FG2=0;FILTER=1;SPAMODE=0;PUMPSPEED=2;WATERTEMP=270;POOLSET=28.00;AUX[1]=2;");
        assert!(s.contains(&("WATERTEMP".into(), "270".into())));
        assert!(s.contains(&("AUX[1]".into(), "2".into())));
    }
}
