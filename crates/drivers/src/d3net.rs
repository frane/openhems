//! Daikin VRV / Sky Air indoor units through the DIII-Net Modbus adapter DTA116A51.
//!
//! Input registers 0-8: system status (bits 16-79: units connected, 80-143: units in
//! error). Per indoor unit `i` (0-63): status at input 2000 + 6·i (bit 0 on, bits 16-19
//! mode, word 2 set temperature, word 4 room temperature; signed tenths with the sign in
//! bit 15), settings at holding 2000 + 3·i (bit 0 on, word 2 set temperature), written as
//! all three words.

use async_trait::async_trait;
use openhems_driver::modbus::{Bus, Endpoint, Table, open};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct D3netConfig {
    pub host: String,
    #[serde(default = "port502")]
    pub port: u16,
    #[serde(default = "one")]
    pub unit_id: u8,
    /// Indoor unit number on the DIII-Net bus (0 to 63).
    #[serde(default)]
    pub indoor_unit: u16,
}

fn port502() -> u16 {
    502
}

fn one() -> u8 {
    1
}

/// A temperature word: tenths of °C, bit 15 the sign.
pub fn temp(w: u16) -> f64 {
    let v = f64::from(w & 0x7FFF) / 10.0;
    if w & 0x8000 != 0 { -v } else { v }
}

pub fn temp_word(c: f64) -> u16 {
    let m = ((c.abs() * 10.0).round() as u16) & 0x7FFF;
    if c < 0.0 { m | 0x8000 } else { m }
}

pub struct D3net {
    cfg: D3netConfig,
    bus: Box<dyn Bus>,
}

impl D3net {
    pub fn new(cfg: D3netConfig) -> Self {
        let bus = open(&Endpoint::Tcp {
            host: cfg.host.trim().to_owned(),
            port: cfg.port,
        });
        Self { cfg, bus }
    }

    async fn holding(&mut self) -> Result<Vec<u16>> {
        let a = 2000 + 3 * self.cfg.indoor_unit;
        self.bus.read(self.cfg.unit_id, Table::Holding, a, 3).await
    }

    async fn write(&mut self, w: &[u16]) -> Result<()> {
        let a = 2000 + 3 * self.cfg.indoor_unit;
        self.bus.write_multiple(self.cfg.unit_id, a, w).await
    }
}

#[async_trait]
impl Driver for D3net {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Daikin".into(),
            model: "DIII-Net indoor unit (DTA116A51)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "unit".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let s = self.bus.read(self.cfg.unit_id, Table::Input, 0, 9).await?;
        let i = usize::from(self.cfg.indoor_unit);
        // Units connected: bits 16 to 79, i.e. words 1 to 4.
        let connected = s.get(1 + i / 16).is_some_and(|w| w & (1 << (i % 16)) != 0);
        if !connected {
            return Err(Error::Config(format!("no indoor unit {i} on the DIII-Net bus")));
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let a = 2000 + 6 * self.cfg.indoor_unit;
        let w = self.bus.read(self.cfg.unit_id, Table::Input, a, 6).await?;
        let now = cx.now();
        Ok(vec![
            ChannelUpdate::new("unit", Channel::Active, Value::Bool(w[0] & 1 != 0), now),
            ChannelUpdate::new(
                "unit",
                Channel::Temperature(TempRole::Room),
                Value::Temperature(Temperature::celsius(temp(w[4]))),
                now,
            ),
        ])
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let mut h = self.holding().await?;
        match c {
            Control::Switch => {
                if v.as_bool().unwrap_or(false) {
                    h[0] |= 1;
                } else {
                    h[0] &= !1;
                }
            }
            Control::TemperatureSetpoint(_) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                h[2] = temp_word(t);
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
        self.write(&h).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temperatures() {
        assert_eq!(temp(225), 22.5);
        assert_eq!(temp(0x8000 | 35), -3.5);
        assert_eq!(temp_word(-3.5), 0x8000 | 35);
        assert_eq!(temp_word(21.0), 210);
    }
}
