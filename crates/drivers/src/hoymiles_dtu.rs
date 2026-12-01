//! Hoymiles DTU-Pro(-S) over Modbus TCP: the micro-inverter ports in blocks of 40
//! registers from 0x1000 (20 read each).
//!
//! In each block (bytes): serial number 1–6, port number 7 (0 ends the list), power in
//! 0.1 W at 16–17, total production in Wh at 20–23. The list ends at the first block
//! with an empty serial number or port 0.

use async_trait::async_trait;
use openhems_driver::modbus::{Bus, Table};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};

const START: u16 = 0x1000;
const STRIDE: u16 = 0x28;
const MAX_PORTS: u16 = 99;

pub struct HoymilesDtu {
    bus: Box<dyn Bus>,
    unit: u8,
}

/// Power (W) and production (Wh) of one block, or `None` past the last port.
pub fn port(words: &[u16]) -> Option<(f64, f64)> {
    let b: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
    let serial = b.get(1..7)?;
    let port = *b.get(7)?;
    if serial.iter().all(|x| *x == 0) || port == 0 {
        return None;
    }
    let p = u16::from_be_bytes([*b.get(16)?, *b.get(17)?]);
    let e = u32::from_be_bytes([*b.get(20)?, *b.get(21)?, *b.get(22)?, *b.get(23)?]);
    Some((f64::from(p) / 10.0, f64::from(e)))
}

impl HoymilesDtu {
    pub fn new(bus: Box<dyn Bus>, unit: u8) -> Self {
        Self { bus, unit }
    }
}

#[async_trait]
impl Driver for HoymilesDtu {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Hoymiles".into(),
            model: "DTU-Pro (Modbus TCP)".into(),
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

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.bus
            .read(self.unit, Table::Holding, START, 20)
            .await
            .map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (mut w, mut wh) = (0.0, 0.0);
        for i in 0..MAX_PORTS {
            let words = self
                .bus
                .read(self.unit, Table::Holding, START + i * STRIDE, 20)
                .await?;
            let Some((p, e)) = port(&words) else { break };
            w += p;
            wh += e;
        }
        let now = cx.now();
        // Production is power out of the inverters: negative by our convention.
        Ok(vec![
            ChannelUpdate::new("pv", Channel::Power, Value::Power(Power::watts(-w)), now),
            ChannelUpdate::new("pv", Channel::EnergyOut, Value::Energy(Energy::wh(wh)), now),
        ])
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn block_layout() {
        let mut b = [0u8; 40];
        b[1..7].copy_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);
        b[7] = 1;
        b[16..18].copy_from_slice(&3125u16.to_be_bytes());
        b[20..24].copy_from_slice(&123_456u32.to_be_bytes());
        let words: Vec<u16> = b.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        assert_eq!(super::port(&words), Some((312.5, 123_456.0)));
        assert_eq!(super::port(&[0; 20]), None);
    }
}
