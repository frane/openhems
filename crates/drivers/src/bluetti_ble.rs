//! BLUETTI power stations of the first generation over Bluetooth LE (AC200M, AC300, EB3A,
//! EP500, EP500Pro and others without encryption), through BlueZ on Linux.
//!
//! Requests are Modbus RTU frames (unit 1, function 3, CRC little endian) written to the
//! characteristic `ff02`; the answer arrives as notifications on `ff01`. Holding registers
//! 36 DC input power (W), 37 AC input power (W), 38 AC output power (W), 39 DC output power
//! (W), 43 battery state of charge (%).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};

pub const NOTIFY: &str = "0000ff01-0000-1000-8000-00805f9b34fb";
pub const WRITE: &str = "0000ff02-0000-1000-8000-00805f9b34fb";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BluettiBleConfig {
    /// Bluetooth address of the power station.
    pub mac: String,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn hci0() -> String {
    "hci0".into()
}

pub struct BluettiBle {
    cfg: BluettiBleConfig,
    #[cfg(target_os = "linux")]
    link: Option<crate::nrgkick_ble::bluez::Link>,
}

/// The RTU request for `count` holding registers from `addr`.
pub fn request(addr: u16, count: u16) -> Vec<u8> {
    let mut v = vec![1, 3];
    v.extend_from_slice(&addr.to_be_bytes());
    v.extend_from_slice(&count.to_be_bytes());
    let c = openhems_driver::modbus::crc16_modbus(&v);
    v.extend_from_slice(&c.to_le_bytes());
    v
}

/// The register words of a complete, valid answer.
pub fn words(answer: &[u8]) -> Option<Vec<u16>> {
    let n = usize::from(*answer.get(2)?);
    let frame = answer.get(..n + 5)?;
    if answer[1] != 3 {
        return None;
    }
    let crc = openhems_driver::modbus::crc16_modbus(&frame[..n + 3]).to_le_bytes();
    if frame[n + 3..] != crc {
        return None;
    }
    Some(
        frame[3..n + 3]
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect(),
    )
}

/// Channel updates from registers 36 to 43.
pub fn updates(w: &[u16], now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |asset: &str, ch: Channel, v: Value| out.push(ChannelUpdate::new(asset, ch, v, now));
    if let Some(p) = w.first() {
        push("pv", Channel::Power, Value::Power(Power::watts(-f64::from(*p))));
    }
    if let Some(p) = w.get(1) {
        push("grid", Channel::Power, Value::Power(Power::watts(f64::from(*p))));
    }
    if let (Some(ac), Some(dc)) = (w.get(2), w.get(3)) {
        push(
            "output",
            Channel::Power,
            Value::Power(Power::watts(f64::from(*ac) + f64::from(*dc))),
        );
    }
    if let Some(s) = w.get(7) {
        push("battery", Channel::Soc, Value::Soc(Soc::percent(f64::from(*s))));
    }
    out
}

impl BluettiBle {
    pub fn new(cfg: BluettiBleConfig) -> Self {
        Self {
            cfg,
            #[cfg(target_os = "linux")]
            link: None,
        }
    }

    #[cfg(target_os = "linux")]
    async fn read(&mut self) -> Result<Vec<u16>> {
        if self.link.is_none() {
            self.link = Some(crate::nrgkick_ble::bluez::Link::open(&self.cfg.adapter, &self.cfg.mac).await?);
        }
        let link = self.link.as_ref().expect("opened");
        let r = link
            .exchange(WRITE, NOTIFY, request(36, 8), |b| words(b).is_some())
            .await;
        match r {
            Ok(b) => words(&b).ok_or_else(|| Error::Protocol("bad answer".into())),
            Err(e) => {
                self.link = None;
                Err(e)
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    async fn read(&mut self) -> Result<Vec<u16>> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }
}

#[async_trait]
impl Driver for BluettiBle {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "BLUETTI".into(),
            model: "Power station (Bluetooth)".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Soc)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Meter,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "output".into(),
                    kind: AssetKind::Meter,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.read().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let w = self.read().await?;
        Ok(updates(&w, cx.now()))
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
    fn request_and_answer() {
        let r = request(36, 8);
        assert_eq!(&r[..6], &[1, 3, 0, 36, 0, 8]);
        let mut a = vec![1, 3, 16];
        for v in [450u16, 0, 120, 30, 0, 0, 0, 87] {
            a.extend_from_slice(&v.to_be_bytes());
        }
        let c = openhems_driver::modbus::crc16_modbus(&a).to_le_bytes();
        a.extend_from_slice(&c);
        let w = words(&a).unwrap();
        let u = updates(&w, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-450.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(150.0)));
        assert_eq!(u[3].value, Value::Soc(Soc::percent(87.0)));
        assert!(words(&a[..10]).is_none());
    }
}
