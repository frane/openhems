//! Powerpal energy monitors over Bluetooth LE (Linux with BlueZ).
//!
//! The Powerpal reads the meter's pulse LED and sends one notification a minute on
//! `59da0001-…`: the minute's start (u32, Unix seconds) and the pulses counted (u16), little
//! endian. It answers only after bonding, which it accepts only when protection against
//! man-in-the-middle attacks is asked for (a `KeyboardDisplay` agent), and after its
//! six-digit pairing code was written as a write request to `59da0011-…` (u32). It sends
//! nothing while its clock (`59da0004-…`, u32 Unix seconds) is unset, as after a reset, so
//! the clock is set when two and a half minutes pass without a reading or a reading's time
//! is more than two minutes off. The minutes per notification are at `59da0013-…`.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};

pub const MEASUREMENT: &str = "59da0001-12f4-25a6-7d4f-55961dce4205";
pub const TIME: &str = "59da0004-12f4-25a6-7d4f-55961dce4205";
pub const PAIRING_CODE: &str = "59da0011-12f4-25a6-7d4f-55961dce4205";
pub const BATCH: &str = "59da0013-12f4-25a6-7d4f-55961dce4205";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PowerpalBleConfig {
    pub mac: String,
    /// Six-digit pairing code from the Powerpal's card or app.
    pub pairing_code: u32,
    /// The meter's pulse rate (imp/kWh, printed on the meter).
    #[serde(default = "thousand")]
    pub pulses_per_kwh: f64,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn thousand() -> f64 {
    1000.0
}

fn hci0() -> String {
    "hci0".into()
}

/// (minute start, pulses) of a notification.
pub fn measurement(b: &[u8]) -> Option<(u32, u16)> {
    Some((
        u32::from_le_bytes(b.get(0..4)?.try_into().ok()?),
        u16::from_le_bytes(b.get(4..6)?.try_into().ok()?),
    ))
}

/// Average power over a minute with `pulses` pulses.
pub fn watts(pulses: u16, per_kwh: f64) -> f64 {
    f64::from(pulses) * 1000.0 / per_kwh * 60.0
}

pub struct PowerpalBle {
    cfg: PowerpalBleConfig,
    #[cfg(target_os = "linux")]
    link: Option<crate::nrgkick_ble::bluez::Link>,
    last: Option<(u32, f64)>,
    /// When the last notification came (or the link opened).
    heard: Option<std::time::Instant>,
}

impl PowerpalBle {
    pub fn new(cfg: PowerpalBleConfig) -> Self {
        Self {
            cfg,
            #[cfg(target_os = "linux")]
            link: None,
            last: None,
            heard: None,
        }
    }

    #[cfg(target_os = "linux")]
    async fn open(&mut self) -> Result<()> {
        use crate::nrgkick_ble::bluez::Link;
        let link = Link::open_as(&self.cfg.adapter, &self.cfg.mac, "KeyboardDisplay").await?;
        link.write_request(PAIRING_CODE, self.cfg.pairing_code.to_le_bytes().to_vec())
            .await?;
        // One notification a minute.
        link.write_request(BATCH, 1u32.to_le_bytes().to_vec()).await?;
        self.link = Some(link);
        self.heard = Some(std::time::Instant::now());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    async fn set_clock(&self, now: jiff::Timestamp) -> Result<()> {
        let secs = u32::try_from(now.as_second()).unwrap_or(0);
        match &self.link {
            Some(l) => l.write_request(TIME, secs.to_le_bytes().to_vec()).await,
            None => Ok(()),
        }
    }

    #[cfg(target_os = "linux")]
    async fn next(&mut self, now: jiff::Timestamp) -> Result<Option<(u32, u16)>> {
        if self.link.as_ref().is_none() {
            self.open().await?;
        }
        let link = self.link.as_ref().expect("opened");
        if !link.connected().await {
            self.link = None;
            return Err(Error::Connect("Powerpal disconnected".into()));
        }
        match link.next_notification(MEASUREMENT, Duration::from_secs(65)).await {
            Ok(b) => {
                self.heard = Some(std::time::Instant::now());
                let m = measurement(&b);
                // A clock more than two minutes off (unset after a reset, or drifted) is
                // set again.
                if let Some((t, _)) = m
                    && (i64::from(t) - now.as_second()).abs() > 120
                {
                    self.set_clock(now).await?;
                }
                Ok(m)
            }
            // Nothing for two and a half minutes: the clock may be unset.
            Err(Error::Timeout) => {
                if self.heard.is_none_or(|h| h.elapsed() > Duration::from_secs(150)) {
                    self.set_clock(now).await?;
                    self.heard = Some(std::time::Instant::now());
                }
                Ok(None)
            }
            Err(e) => {
                self.link = None;
                Err(e)
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    async fn next(&mut self, _now: jiff::Timestamp) -> Result<Option<(u32, u16)>> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }
}

#[async_trait]
impl Driver for PowerpalBle {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Powerpal".into(),
            model: "Energy monitor (Bluetooth)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        if !(1.0..=100_000.0).contains(&self.cfg.pulses_per_kwh) {
            return Err(Error::Config("pulses per kWh out of range".into()));
        }
        #[cfg(target_os = "linux")]
        {
            let _ = cx;
            self.open().await
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cx;
            Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
        }
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        if let Some((t, pulses)) = self.next(now).await? {
            self.last = Some((t, watts(pulses, self.cfg.pulses_per_kwh)));
        }
        Ok(self
            .last
            .map(|(_, w)| {
                vec![ChannelUpdate::new(
                    "meter",
                    Channel::Power,
                    Value::Power(Power::watts(w)),
                    now,
                )]
            })
            .unwrap_or_default())
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records() {
        let mut b = vec![0u8; 20];
        b[0..4].copy_from_slice(&1_764_590_400u32.to_le_bytes());
        b[4..6].copy_from_slice(&25u16.to_le_bytes());
        assert_eq!(measurement(&b), Some((1_764_590_400, 25)));
        // 25 pulses in a minute at 1000 imp/kWh: 25 Wh per minute, 1.5 kW.
        assert_eq!(watts(25, 1000.0), 1500.0);
        assert_eq!(watts(10, 800.0), 750.0);
    }
}
