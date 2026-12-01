//! openWB series 1 and 2 hardware run by OpenHEMS directly on the wallbox's Raspberry Pi
//! (instead of the openWB software).
//!
//! The charge controller is an EVSE DIN on the internal RS485 line (the EVSE DIN profile);
//! phase switching and CP interruption use GPIO lines of the Pi:
//! - charge point 1: CP 25, one phase 5, three phases 26;
//! - charge point 2: CP 22, one phase 17, three phases 27.
//!
//! A phase switch pauses charging, opens CP (also releasing the phase relay), pulses the
//! line of the wanted phase count on the latching relay for the CP wait time, closes CP
//! again and resumes.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::modbus::{Endpoint, open};
use openhems_driver::profile::ProfileDriver;
use openhems_driver::{ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, Capability, Control, Value};
use serde::{Deserialize, Serialize};

use crate::gpio::sys::Lines;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenWbNativeConfig {
    /// 1 or 2.
    #[serde(default = "one")]
    pub connector: u8,
    /// Serial line of the EVSE DIN.
    #[serde(default = "serial")]
    pub device: String,
    #[serde(default = "gpiochip")]
    pub chip: String,
    /// The wallbox has the phase switching relay.
    #[serde(default)]
    pub phases1p3p: bool,
    /// Time CP stays open, at least 5 s.
    #[serde(default = "cp_wait")]
    pub cp_wait_s: u64,
}

fn one() -> u8 {
    1
}
fn serial() -> String {
    "/dev/serial0".into()
}
fn gpiochip() -> String {
    "/dev/gpiochip0".into()
}
fn cp_wait() -> u64 {
    10
}

/// GPIO offsets (CP, one phase, three phases) of a charge point.
pub fn pins(connector: u8) -> (u32, u32, u32) {
    if connector == 2 { (22, 17, 27) } else { (25, 5, 26) }
}

pub struct OpenWbNative {
    cfg: OpenWbNativeConfig,
    evse: ProfileDriver,
    lines: Option<Lines>,
}

impl OpenWbNative {
    pub fn new(cfg: OpenWbNativeConfig, profile: openhems_driver::profile::Profile) -> Self {
        let evse = ProfileDriver::new(
            profile,
            open(&Endpoint::Rtu {
                device: cfg.device.clone(),
                baud: 9600,
                parity: "none".into(),
                stop_bits: 1,
            }),
            Some(1),
        );
        Self {
            cfg,
            evse,
            lines: None,
        }
    }

    fn lines(&mut self) -> Result<&Lines> {
        if self.lines.is_none() {
            let (cp, p1, p3) = pins(self.cfg.connector);
            self.lines = Some(Lines::request(
                &self.cfg.chip,
                &[(cp, false, false), (p1, false, false), (p3, false, false)],
                true,
                &[false, false, false],
            )?);
        }
        Ok(self.lines.as_ref().expect("requested"))
    }

    async fn switch_phases(&mut self, cx: &DriverCx, three: bool) -> Result<()> {
        let wait = Duration::from_secs(self.cfg.cp_wait_s.max(5));
        // Pause, so the contactor opens before the relay moves.
        self.evse
            .apply(
                cx,
                "charger",
                Control::CurrentLimit,
                &Value::Current(openhems_units::Current::amps(0.0)),
            )
            .await?;
        let steps: [([bool; 3], Duration); 4] = [
            ([true, false, false], Duration::from_secs(1)),
            ([true, !three, three], wait / 2),
            ([true, false, false], wait / 2),
            ([false, false, false], Duration::from_secs(1)),
        ];
        for (v, d) in steps {
            self.lines()?.set(&v)?;
            tokio::time::sleep(d).await;
        }
        Ok(())
    }
}

#[async_trait]
impl Driver for OpenWbNative {
    fn describe(&self) -> DeviceDescription {
        let mut d = self.evse.describe();
        d.vendor = "openWB".into();
        d.model = format!("series 1/2, charge point {} (EVSE DIN)", self.cfg.connector);
        if self.cfg.phases1p3p
            && let Some(a) = d.assets.first_mut()
        {
            a.capabilities.push(Capability::Accepts(Control::Phases));
        }
        d
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.evse.connect(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.evse.poll(cx).await
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match control {
            Control::Phases if self.cfg.phases1p3p => {
                let three = value.as_f64().unwrap_or(3.0) > 1.0;
                self.switch_phases(cx, three).await?;
                Ok(ApplyOutcome::Applied { read_back: None })
            }
            Control::Phases => Err(Error::Unsupported("this openWB has no phase switching".into())),
            c => self.evse.apply(cx, asset, c, value).await,
        }
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.evse.release(cx).await
    }

    async fn keepalive(&mut self, cx: &DriverCx) -> Result<()> {
        self.evse.keepalive(cx).await
    }

    fn keepalive_interval(&self) -> Option<Duration> {
        self.evse.keepalive_interval()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pin_assignment() {
        assert_eq!(super::pins(1), (25, 5, 26));
        assert_eq!(super::pins(2), (22, 17, 27));
    }
}
