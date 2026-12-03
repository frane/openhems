//! 1-Wire temperature sensors (DS18B20 and relatives) through the Linux w1 subsystem.
//!
//! The kernel driver (`w1-gpio` on a GPIO pin, or `ds2490` for the USB adapter) lists
//! each sensor under `/sys/bus/w1/devices/<family>-<serial>/`. `temperature` holds the
//! value in thousandths of a degree Celsius; older kernels only have `w1_slave`, whose
//! second line ends in `t=<millidegrees>` after a first line ending in `YES` when the
//! CRC matched.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};

const ROOT: &str = "/sys/bus/w1/devices";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OneWireConfig {
    /// Sensor id as the kernel lists it, e.g. `28-0316a2794d3f`.
    pub sensor: String,
    /// What the sensor measures: outdoor, room, flow, return, hot_water, buffer, pool.
    #[serde(default = "room")]
    pub role: String,
}

fn room() -> String {
    "room".into()
}

pub struct OneWire {
    cfg: OneWireConfig,
    role: TempRole,
}

/// The role named in the configuration.
pub fn role(s: &str) -> Option<TempRole> {
    serde_json::from_value(serde_json::Value::String(s.trim().to_lowercase())).ok()
}

/// Degrees Celsius from `temperature` (millidegrees) or `w1_slave` (CRC line, `t=` line).
pub fn parse(text: &str) -> Option<f64> {
    let t = text.trim();
    let raw = if t.contains("t=") {
        let mut lines = t.lines();
        if !lines.next()?.trim_end().ends_with("YES") {
            return None;
        }
        lines.next()?.rsplit("t=").next()?.trim()
    } else {
        t
    };
    let milli: i64 = raw.parse().ok()?;
    // 85 °C is the power-on value of a DS18B20 that has not converted yet.
    (milli != 85_000).then_some(milli as f64 / 1000.0)
}

impl OneWire {
    pub fn new(cfg: OneWireConfig) -> Self {
        let role = role(&cfg.role).unwrap_or(TempRole::Room);
        Self { cfg, role }
    }

    fn dir(&self) -> PathBuf {
        PathBuf::from(ROOT).join(self.cfg.sensor.trim())
    }

    async fn read(&self) -> Result<f64> {
        let dir = self.dir();
        let text = match tokio::fs::read_to_string(dir.join("temperature")).await {
            Ok(t) => t,
            Err(_) => tokio::fs::read_to_string(dir.join("w1_slave"))
                .await
                .map_err(|e| Error::Connect(format!("{}: {e}", dir.display())))?,
        };
        parse(&text).ok_or_else(|| Error::Protocol(format!("1-Wire {}: no valid reading", self.cfg.sensor)))
    }
}

#[async_trait]
impl Driver for OneWire {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "1-Wire".into(),
            model: "Temperature sensor".into(),
            serial: Some(self.cfg.sensor.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "sensor".into(),
                kind: AssetKind::Sensor,
                capabilities: vec![Capability::Reads(Channel::Temperature(self.role))],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if role(&self.cfg.role).is_none() {
            return Err(Error::Config(format!("unknown role `{}`", self.cfg.role)));
        }
        self.read().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let c = self.read().await?;
        Ok(vec![ChannelUpdate::new(
            "sensor",
            Channel::Temperature(self.role),
            Value::Temperature(Temperature::celsius(c)),
            cx.now(),
        )])
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(30)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings() {
        assert_eq!(parse("21437\n"), Some(21.437));
        assert_eq!(parse("-1250"), Some(-1.25));
        let slave = "72 01 4b 46 7f ff 0e 10 57 : crc=57 YES\n72 01 4b 46 7f ff 0e 10 57 t=23125\n";
        assert_eq!(parse(slave), Some(23.125));
        assert_eq!(parse(&slave.replace("YES", "NO")), None);
        assert_eq!(parse("85000"), None);
        assert_eq!(role("hot_water"), Some(TempRole::HotWater));
        assert_eq!(role("Outdoor"), Some(TempRole::Outdoor));
    }
}
