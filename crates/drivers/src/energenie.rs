//! Energenie EG-PM(S)2 USB power strips (USB 04b4:fd10 to fd15) through the Linux hidraw
//! device of the strip. Each socket is an HID feature report with the ID `3 × socket`
//! (sockets 1 to 4; the single-socket EG-PMS has socket 0 only): reading it answers the
//! report ID and a status byte whose lowest bit is the switch state, writing
//! `[3 × socket, 0x03]` switches the socket on, `[3 × socket, 0x00]` off.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnergenieConfig {
    /// The strip's hidraw device, e.g. `/dev/hidraw0`.
    pub hidraw: String,
    /// Socket number (1 to 4; 0 on the single-socket model).
    #[serde(default = "first")]
    pub socket: u8,
}

fn first() -> u8 {
    1
}

pub struct Energenie {
    cfg: EnergenieConfig,
}

/// The feature report that switches a socket.
pub fn switch_report(socket: u8, on: bool) -> [u8; 2] {
    [3 * socket, if on { 0x03 } else { 0x00 }]
}

#[cfg(target_os = "linux")]
mod hid {
    use std::os::fd::AsRawFd;

    use openhems_driver::{Error, Result};

    const fn ioc(nr: u64, len: usize) -> u64 {
        (3 << 30) | ((len as u64) << 16) | ((b'H' as u64) << 8) | nr
    }

    fn open(path: &str) -> Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| Error::Connect(format!("{path}: {e}")))
    }

    pub fn get(path: &str, report: u8) -> Result<[u8; 5]> {
        let f = open(path)?;
        let mut buf = [0u8; 5];
        buf[0] = report;
        // SAFETY: HIDIOCGFEATURE reads at most `buf.len()` bytes into the buffer we own.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), ioc(0x07, buf.len()) as _, buf.as_mut_ptr()) };
        if r < 0 {
            return Err(Error::Device(format!(
                "{path}: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(buf)
    }

    pub fn set(path: &str, data: &[u8]) -> Result<()> {
        let f = open(path)?;
        let mut buf = data.to_vec();
        // SAFETY: HIDIOCSFEATURE reads `buf.len()` bytes from the buffer we own.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), ioc(0x06, buf.len()) as _, buf.as_mut_ptr()) };
        if r < 0 {
            return Err(Error::Device(format!(
                "{path}: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod hid {
    use openhems_driver::{Error, Result};

    pub fn get(_path: &str, _report: u8) -> Result<[u8; 5]> {
        Err(Error::Unsupported("USB power strips need Linux".into()))
    }

    pub fn set(_path: &str, _data: &[u8]) -> Result<()> {
        Err(Error::Unsupported("USB power strips need Linux".into()))
    }
}

impl Energenie {
    pub fn new(cfg: EnergenieConfig) -> Self {
        Self { cfg }
    }
}

#[async_trait]
impl Driver for Energenie {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Energenie".into(),
            model: format!("USB power strip, socket {}", self.cfg.socket),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "socket".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if self.cfg.socket > 4 {
            return Err(Error::Config("Energenie: socket 0 to 4".into()));
        }
        hid::get(&self.cfg.hidraw, 3 * self.cfg.socket).map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let b = hid::get(&self.cfg.hidraw, 3 * self.cfg.socket)?;
        Ok(vec![ChannelUpdate::new(
            "socket",
            Channel::SwitchState,
            Value::Bool(b[1] & 1 == 1),
            cx.now(),
        )])
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        hid::set(
            &self.cfg.hidraw,
            &switch_report(self.cfg.socket, v.as_bool().unwrap_or(false)),
        )?;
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
    fn reports() {
        assert_eq!(switch_report(2, true), [6, 3]);
        assert_eq!(switch_report(4, false), [12, 0]);
    }
}
