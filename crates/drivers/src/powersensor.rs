//! Powersensor plugs and sensors on the local network. The plug relays the readings of
//! its sensors as JSON lines over TCP port 49476 after `subscribe(60)`. A sensor with the
//! role `house-net` sits on the mains (positive is import, negative export); one with the
//! role `solar` on the inverter (negative is generation).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PowersensorConfig {
    /// Address of the Powersensor plug.
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    49476
}

pub struct Powersensor {
    cfg: PowersensorConfig,
    conn: Option<BufReader<TcpStream>>,
    grid: Option<f64>,
    solar: Option<f64>,
}

/// The role and the power (W) of an `instant_power` message in watts.
pub fn reading(line: &str) -> Option<(String, f64)> {
    let m: Json = serde_json::from_str(line).ok()?;
    if m.get("type")?.as_str()? != "instant_power" || !matches!(m.get("unit")?.as_str()?, "W" | "w") {
        return None;
    }
    Some((m.get("role")?.as_str()?.to_owned(), m.get("power")?.as_f64()?))
}

impl Powersensor {
    pub fn new(cfg: PowersensorConfig) -> Self {
        Self {
            cfg,
            conn: None,
            grid: None,
            solar: None,
        }
    }

    async fn open(&mut self) -> Result<()> {
        let addr = format!("{}:{}", self.cfg.host, self.cfg.port);
        let mut s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&addr))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        s.write_all(b"subscribe(60)\n")
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        self.conn = Some(BufReader::new(s));
        Ok(())
    }
}

#[async_trait]
impl Driver for Powersensor {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Powersensor".into(),
            model: "Plug with sensors".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "meter".into(),
                    kind: AssetKind::Meter,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.open().await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.conn.is_none() {
            self.open().await?;
        }
        let Some(c) = self.conn.as_mut() else {
            return Ok(Vec::new());
        };
        let mut line = String::new();
        let mut wait = Duration::from_secs(5);
        let mut fresh = false;
        loop {
            line.clear();
            match tokio::time::timeout(wait, c.read_line(&mut line)).await {
                Ok(Ok(0)) | Ok(Err(_)) => {
                    self.conn = None;
                    break;
                }
                Ok(Ok(_)) => {
                    if line.contains("\"subscription\"") && line.contains("warning") {
                        // The plug asks to renew the subscription before it lapses.
                        let _ = c.get_mut().write_all(b"subscribe(60)\n").await;
                    }
                    if let Some((role, w)) = reading(&line) {
                        match role.as_str() {
                            "house-net" => self.grid = Some(w),
                            "solar" => self.solar = Some(w),
                            _ => {}
                        }
                        fresh = true;
                    }
                    wait = Duration::from_millis(100);
                }
                Err(_) => break,
            }
        }
        if !fresh && self.grid.is_none() && self.solar.is_none() {
            return Err(Error::Timeout);
        }
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(w) = self.grid {
            out.push(ChannelUpdate::new(
                "meter",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(w) = self.solar {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts((-w).max(0.0))),
                now,
            ));
        }
        Ok(out)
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
        self.conn = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_instant_power() {
        let l = r#"{"type":"instant_power","device":"sensor","mac":"aa","role":"house-net","unit":"w","power":-812.0,"starttime":1.0,"duration":1.0}"#;
        assert_eq!(super::reading(l), Some(("house-net".into(), -812.0)));
        let u =
            r#"{"type":"instant_power","device":"sensor","mac":"aa","role":"solar","unit":"U","power":3.0}"#;
        assert_eq!(super::reading(u), None);
    }
}
