//! SAJ inverters with the MC20 Bluetooth module, locally over Bluetooth LE through BlueZ.
//!
//! Requests are Modbus RTU frames (unit 1, function 3, CRC little endian) written to the
//! characteristic `00001834-0000-1000-8000-00805f9b34fb`; the answer comes back on the same
//! characteristic, sometimes after the text `Authenticated` and with a leading 0x32 byte.
//! Second-generation inverters answer 59 registers at 0x0100: word 19 output power (W),
//! words 49 and 50 total energy (0.01 kWh). R6 inverters answer 95 registers at 0x6004:
//! words 0 and 1 total energy (0.01 kWh), words 25 and 26 output power (W).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};

use crate::bluetti_ble::{request, words};

pub const CHAR: &str = "00001834-0000-1000-8000-00805f9b34fb";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SajBleConfig {
    /// Bluetooth address of the MC20 module.
    pub mac: String,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn hci0() -> String {
    "hci0".into()
}

/// The register words of the first valid Modbus answer in the collected bytes.
pub fn frame(b: &[u8]) -> Option<Vec<u16>> {
    (0..b.len().saturating_sub(4)).find_map(|i| {
        if b[i] == 1 && b[i + 1] == 3 {
            words(&b[i..])
        } else {
            None
        }
    })
}

fn u32w(w: &[u16], i: usize) -> Option<f64> {
    Some(f64::from(
        (u32::from(*w.get(i)?) << 16) | u32::from(*w.get(i + 1)?),
    ))
}

/// (power W, total energy Wh) of a second-generation answer.
pub fn gen2(w: &[u16]) -> Option<(f64, Option<f64>)> {
    if w.len() < 51 {
        return None;
    }
    Some((f64::from(w[19]), u32w(w, 49).map(|e| e * 10.0)))
}

/// (power W, total energy Wh) of an R6 answer.
pub fn r6(w: &[u16]) -> Option<(f64, Option<f64>)> {
    if w.len() < 27 {
        return None;
    }
    Some((u32w(w, 25)?, u32w(w, 0).map(|e| e * 10.0)))
}

pub struct SajBle {
    cfg: SajBleConfig,
    #[cfg(target_os = "linux")]
    link: Option<crate::nrgkick_ble::bluez::Link>,
    r6: Option<bool>,
}

impl SajBle {
    pub fn new(cfg: SajBleConfig) -> Self {
        Self {
            cfg,
            #[cfg(target_os = "linux")]
            link: None,
            r6: None,
        }
    }

    #[cfg(target_os = "linux")]
    async fn ask(&mut self, addr: u16, count: u16) -> Result<Vec<u16>> {
        if self.link.is_none() {
            self.link = Some(crate::nrgkick_ble::bluez::Link::open(&self.cfg.adapter, &self.cfg.mac).await?);
        }
        let link = self.link.as_ref().expect("opened");
        let req = request(addr, count);
        let r = match link
            .exchange(CHAR, CHAR, req.clone(), |b| frame(b).is_some())
            .await
        {
            Ok(b) => Ok(b),
            // Modules whose notifications BlueZ cannot switch on answer to reads.
            Err(_) => {
                link.write(CHAR, req).await?;
                let mut out = Vec::new();
                for _ in 0..15 {
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                    out.extend(link.read(CHAR).await.unwrap_or_default());
                    if frame(&out).is_some() {
                        break;
                    }
                }
                Ok(out)
            }
        };
        match r {
            Ok(b) => frame(&b).ok_or(Error::Timeout),
            Err(e) => {
                self.link = None;
                Err(e)
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    async fn ask(&mut self, _addr: u16, _count: u16) -> Result<Vec<u16>> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }

    async fn reading(&mut self) -> Result<(f64, Option<f64>)> {
        if self.r6 != Some(true)
            && let Ok(w) = self.ask(0x0100, 59).await
            && let Some(v) = gen2(&w)
        {
            self.r6 = Some(false);
            return Ok(v);
        }
        let w = self.ask(0x6004, 95).await?;
        let v = r6(&w).ok_or_else(|| Error::Protocol("SAJ: unexpected answer".into()))?;
        self.r6 = Some(true);
        Ok(v)
    }
}

#[async_trait]
impl Driver for SajBle {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "SAJ".into(),
            model: "Inverter (MC20 Bluetooth)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyOut),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.reading().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (w, e) = self.reading().await?;
        let now = cx.now();
        let mut out = vec![ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        )];
        if let Some(e) = e {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::EnergyOut,
                Value::Energy(Energy::wh(e)),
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
    fn frames() {
        let mut w = vec![0u16; 59];
        w[19] = 1234;
        w[49] = 0;
        w[50] = 56789;
        let mut a = vec![1u8, 3, 118];
        for x in &w {
            a.extend_from_slice(&x.to_be_bytes());
        }
        let c = openhems_driver::modbus::crc16_modbus(&a);
        a.extend_from_slice(&c.to_le_bytes());
        let mut b = b"Authenticated".to_vec();
        b.push(0x32);
        b.extend_from_slice(&a);
        let got = frame(&b).unwrap();
        assert_eq!(gen2(&got), Some((1234.0, Some(567_890.0))));
    }
}
