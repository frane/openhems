//! ALLPOWERS power stations (R600, VOLIX P1800, R1500 LITE, S300) over Bluetooth LE
//! through BlueZ on Linux.
//!
//! The status request `A5 65 B1 00 01 06 01 00 00 00 00 00` goes to `fff2`; the unit
//! answers on `fff1` with `A5 65`, three bytes, the payload length `n` at byte 5, the
//! command at byte 6, `n` payload bytes and a byte that makes the XOR of the whole frame 0.
//! Command 1 (status): flags, state of charge (%), input power (u16 BE, W), output power
//! (u16 BE, W), minutes left (u16 BE). The battery power is the input minus the output.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};

pub const NOTIFY: &str = "0000fff1-0000-1000-8000-00805f9b34fb";
pub const WRITE: &str = "0000fff2-0000-1000-8000-00805f9b34fb";
pub const STATUS_REQUEST: [u8; 12] = [0xA5, 0x65, 0xB1, 0x00, 0x01, 0x06, 0x01, 0, 0, 0, 0, 0];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AllpowersBleConfig {
    pub mac: String,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn hci0() -> String {
    "hci0".into()
}

/// The first complete status frame: (state of charge, input W, output W).
pub fn status(buf: &[u8]) -> Option<(f64, f64, f64)> {
    let mut i = 0;
    while i + 8 <= buf.len() {
        if buf[i..i + 2] != [0xA5, 0x65] {
            i += 1;
            continue;
        }
        let n = usize::from(buf[i + 5]);
        let f = buf.get(i..i + 8 + n)?;
        let ok = f.iter().fold(0u8, |a, b| a ^ b) == 0;
        if ok && f[6] == 1 && n >= 8 && f[8] <= 100 {
            let p = &f[7..];
            let be = |o: usize| f64::from(u16::from_be_bytes([p[o], p[o + 1]]));
            return Some((f64::from(p[1]), be(2), be(4)));
        }
        i += 1;
    }
    None
}

pub struct AllpowersBle {
    cfg: AllpowersBleConfig,
    #[cfg(target_os = "linux")]
    link: Option<crate::nrgkick_ble::bluez::Link>,
}

impl AllpowersBle {
    pub fn new(cfg: AllpowersBleConfig) -> Self {
        Self {
            cfg,
            #[cfg(target_os = "linux")]
            link: None,
        }
    }

    #[cfg(target_os = "linux")]
    async fn read(&mut self) -> Result<Vec<u8>> {
        if self.link.is_none() {
            self.link = Some(crate::nrgkick_ble::bluez::Link::open(&self.cfg.adapter, &self.cfg.mac).await?);
        }
        let link = self.link.as_ref().expect("opened");
        let r = link
            .exchange(WRITE, NOTIFY, STATUS_REQUEST.to_vec(), |b| status(b).is_some())
            .await;
        if r.is_err() {
            self.link = None;
        }
        r
    }

    #[cfg(not(target_os = "linux"))]
    async fn read(&mut self) -> Result<Vec<u8>> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }
}

#[async_trait]
impl Driver for AllpowersBle {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "ALLPOWERS".into(),
            model: "Power station".into(),
            serial: Some(self.cfg.mac.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.read().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let b = self.read().await?;
        let (soc, input, output) =
            status(&b).ok_or_else(|| Error::Protocol("ALLPOWERS: no status".into()))?;
        let now = cx.now();
        Ok(vec![
            ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(input - output)),
                now,
            ),
            ChannelUpdate::new("battery", Channel::Soc, Value::Soc(Soc::percent(soc)), now),
        ])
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
    fn frame() {
        let mut f = vec![
            0xA5, 0x65, 0x00, 0xB1, 0x01, 8, 0x01, 0x03, 87, 0x01, 0x2C, 0x00, 0x50, 0x01, 0x00,
        ];
        let x = f.iter().fold(0u8, |a, b| a ^ b);
        f.push(x);
        let mut buf = vec![0, 1];
        buf.extend_from_slice(&f);
        assert_eq!(status(&buf), Some((87.0, 300.0, 80.0)));
        f[8] = 88;
        assert_eq!(status(&f), None);
    }
}
