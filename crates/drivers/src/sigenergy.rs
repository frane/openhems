//! Sigenergy hybrid systems (SigenStor) over Modbus TCP, plant address 247.
//!
//! Quirks:
//! - Remote EMS control must be allowed for the Modbus client in the installer settings;
//!   otherwise writes to 40029 are refused.
//! - Control modes act only while remote EMS is enabled (40029 = 1); releasing writes 0 and
//!   the system returns to its own operating mode.

use async_trait::async_trait;
use openhems_driver::codec::{RegType, WordOrder, decode, encode};
use openhems_driver::modbus::{Bus, Table};
use openhems_driver::{
    AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome,
};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Direction, Value};
use openhems_units::{Energy, Power, Soc};

pub const PLANT: u8 = 247;

mod reg {
    pub const EMS_MODE: u16 = 30003;
    pub const GRID_POWER: u16 = 30005;
    pub const SOC: u16 = 30014;
    pub const PLANT_POWER: u16 = 30031;
    pub const PV_POWER: u16 = 30035;
    pub const ESS_POWER: u16 = 30037;
    pub const MAX_CHARGE: u16 = 30047;
    pub const MAX_DISCHARGE: u16 = 30049;
    pub const CAPACITY: u16 = 30083;
    pub const REMOTE_EMS: u16 = 40029;
    pub const CONTROL_MODE: u16 = 40031;
    pub const ESS_CHARGE_LIMIT: u16 = 40032;
    pub const ESS_DISCHARGE_LIMIT: u16 = 40034;
    pub const PV_LIMIT: u16 = 40036;
}

/// Remote EMS control modes (register 40031).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Mode {
    Pcs = 0,
    Standby = 1,
    MaxSelfConsumption = 2,
    ChargeGridFirst = 3,
    ChargePvFirst = 4,
    DischargePvFirst = 5,
    DischargeEssFirst = 6,
}

pub struct Sigenergy {
    bus: Box<dyn Bus>,
    unit: u8,
    capacity: Option<f64>,
    max_power: f64,
}

impl Sigenergy {
    pub fn new(bus: Box<dyn Bus>, unit: Option<u8>) -> Self {
        Self {
            bus,
            unit: unit.unwrap_or(PLANT),
            capacity: None,
            max_power: 100_000.0,
        }
    }

    async fn read(&mut self, table: Table, addr: u16, ty: RegType) -> Result<Option<f64>> {
        let w = self.bus.read(self.unit, table, addr, ty.words()).await?;
        Ok(decode(&w, ty, WordOrder::Big))
    }

    async fn write(&mut self, addr: u16, v: f64, ty: RegType) -> Result<()> {
        self.bus
            .write_registers(self.unit, addr, &encode(v, ty, WordOrder::Big))
            .await
    }

    async fn mode(&mut self, m: Mode) -> Result<()> {
        self.write(reg::REMOTE_EMS, 1.0, RegType::U16).await?;
        self.write(reg::CONTROL_MODE, f64::from(m as u16), RegType::U16)
            .await
    }
}

#[async_trait]
impl Driver for Sigenergy {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Sigenergy".into(),
            model: "SigenStor".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Accepts(Control::PowerLimit(Direction::Out)),
                    ],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::Soc),
                        Capability::Reads(Channel::StoredEnergy),
                        Capability::Reads(Channel::MaxChargePower),
                        Capability::Reads(Channel::MaxDischargePower),
                        Capability::Reads(Channel::ControlMode),
                        Capability::Accepts(Control::PowerSetpoint),
                        Capability::Accepts(Control::PowerLimit(Direction::In)),
                        Capability::Accepts(Control::PowerLimit(Direction::Out)),
                        Capability::Accepts(Control::Mode),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        // Capacity in 0.01 kWh.
        self.capacity = self
            .read(Table::Input, reg::CAPACITY, RegType::U32)
            .await?
            .map(|x| x * 10.0);
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        let grid = self.read(Table::Input, reg::GRID_POWER, RegType::I32).await?;
        let soc = self.read(Table::Input, reg::SOC, RegType::U16).await?;
        let pv = self.read(Table::Input, reg::PV_POWER, RegType::I32).await?;
        let ess = self.read(Table::Input, reg::ESS_POWER, RegType::I32).await?;
        let maxc = self.read(Table::Input, reg::MAX_CHARGE, RegType::U32).await?;
        let maxd = self.read(Table::Input, reg::MAX_DISCHARGE, RegType::U32).await?;
        let mode = self.read(Table::Input, reg::EMS_MODE, RegType::U16).await?;
        let _plant = self.read(Table::Input, reg::PLANT_POWER, RegType::I32).await?;
        if let Some(g) = grid {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::Power,
                Value::Power(Power::watts(g)),
                now,
            ));
        }
        if let Some(p) = pv {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-p)),
                now,
            ));
        }
        if let Some(e) = ess {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(e)),
                now,
            ));
        }
        if let Some(s) = soc {
            let soc = Soc::percent(s / 10.0);
            out.push(ChannelUpdate::new("battery", Channel::Soc, Value::Soc(soc), now));
            if let Some(c) = self.capacity {
                out.push(ChannelUpdate::new(
                    "battery",
                    Channel::StoredEnergy,
                    Value::Energy(Energy::wh(c * soc.as_fraction())),
                    now,
                ));
            }
        }
        if let Some(m) = maxc {
            // Some firmware reports 0 when the value is not available.
            if m > 0.0 {
                self.max_power = m;
            }
            out.push(ChannelUpdate::new(
                "battery",
                Channel::MaxChargePower,
                Value::Power(Power::watts(m)),
                now,
            ));
        }
        if let Some(m) = maxd {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::MaxDischargePower,
                Value::Power(Power::watts(m)),
                now,
            ));
        }
        if let Some(m) = mode {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::ControlMode,
                Value::Number(m),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match (asset, control) {
            ("battery", Control::Mode) => {
                let m = match value {
                    Value::Text(t) if t == "self_consumption" => Mode::MaxSelfConsumption,
                    Value::Text(t) if t == "standby" => Mode::Standby,
                    _ => return Err(Error::Unsupported(format!("mode {value}"))),
                };
                self.mode(m).await?;
                if m == Mode::MaxSelfConsumption {
                    // No limits of our own in self-consumption.
                    let max = self.max_power;
                    self.write(reg::ESS_CHARGE_LIMIT, max, RegType::U32).await?;
                    self.write(reg::ESS_DISCHARGE_LIMIT, max, RegType::U32).await?;
                }
                let rb = self.read(Table::Holding, reg::CONTROL_MODE, RegType::U16).await?;
                Ok(outcome(
                    &Value::Number(f64::from(m as u16)),
                    rb.map(Value::Number),
                    0.0,
                ))
            }
            ("battery", Control::PowerSetpoint) => {
                let w = value
                    .as_power()
                    .ok_or_else(|| Error::Unsupported(format!("{value}")))?
                    .w();
                let (mode, limit_reg) = if w > 0.5 {
                    (Mode::ChargeGridFirst, Some(reg::ESS_CHARGE_LIMIT))
                } else if w < -0.5 {
                    (Mode::DischargeEssFirst, Some(reg::ESS_DISCHARGE_LIMIT))
                } else {
                    (Mode::Standby, None)
                };
                if let Some(r) = limit_reg {
                    self.write(r, w.abs(), RegType::U32).await?;
                }
                self.mode(mode).await?;
                let rb = match limit_reg {
                    Some(r) => self
                        .read(Table::Holding, r, RegType::U32)
                        .await?
                        .map(|x| Value::Power(Power::watts(x.copysign(w)))),
                    None => Some(Value::Power(Power::ZERO)),
                };
                Ok(outcome(value, rb, 50.0))
            }
            ("battery", Control::PowerLimit(dir)) => {
                let w = value
                    .as_power()
                    .ok_or_else(|| Error::Unsupported(format!("{value}")))?
                    .w()
                    .max(0.0);
                let r = match dir {
                    Direction::In => reg::ESS_CHARGE_LIMIT,
                    Direction::Out => reg::ESS_DISCHARGE_LIMIT,
                };
                // Limits apply in self-consumption mode under remote control.
                self.mode(Mode::MaxSelfConsumption).await?;
                self.write(r, w, RegType::U32).await?;
                let rb = self
                    .read(Table::Holding, r, RegType::U32)
                    .await?
                    .map(|x| Value::Power(Power::watts(x)));
                Ok(outcome(value, rb, 50.0))
            }
            ("pv", Control::PowerLimit(Direction::Out)) => {
                let w = value
                    .as_power()
                    .ok_or_else(|| Error::Unsupported(format!("{value}")))?
                    .w()
                    .max(0.0);
                self.write(reg::REMOTE_EMS, 1.0, RegType::U16).await?;
                self.write(reg::PV_LIMIT, w, RegType::U32).await?;
                let rb = self
                    .read(Table::Holding, reg::PV_LIMIT, RegType::U32)
                    .await?
                    .map(|x| Value::Power(Power::watts(x)));
                Ok(outcome(value, rb, 50.0))
            }
            _ => Err(Error::Unsupported(format!("{asset}: {control}"))),
        }
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.write(reg::REMOTE_EMS, 0.0, RegType::U16).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_driver::modbus::Bank;
    use std::sync::Arc;

    #[tokio::test]
    async fn reads_and_controls() {
        let bank = Bank::new();
        let o = WordOrder::Big;
        bank.set_value(PLANT, Table::Input, reg::GRID_POWER, 1200.0, RegType::I32, o);
        bank.set_value(PLANT, Table::Input, reg::SOC, 553.0, RegType::U16, o);
        bank.set_value(PLANT, Table::Input, reg::PV_POWER, 3000.0, RegType::I32, o);
        bank.set_value(PLANT, Table::Input, reg::ESS_POWER, -2000.0, RegType::I32, o);
        bank.set_value(PLANT, Table::Input, reg::MAX_CHARGE, 5000.0, RegType::U32, o);
        bank.set_value(PLANT, Table::Input, reg::CAPACITY, 800.0, RegType::U32, o);
        struct C;
        impl openhems_driver::Clock for C {
            fn now(&self) -> jiff::Timestamp {
                "2026-11-30T10:00:00Z".parse().unwrap()
            }
        }
        let cx = DriverCx::new(Arc::new(C), Arc::new(openhems_http::ScriptedHttp::new()));
        let mut d = Sigenergy::new(Box::new(bank.client()), None);
        d.connect(&cx).await.unwrap();
        let u = d.poll(&cx).await.unwrap();
        let get = |a: &str, c: Channel| {
            u.iter()
                .find(|x| x.asset == a && x.channel == c)
                .map(|x| x.value.clone())
        };
        assert_eq!(
            get("pv", Channel::Power),
            Some(Value::Power(Power::watts(-3000.0)))
        );
        assert_eq!(get("battery", Channel::Soc), Some(Value::Soc(Soc::percent(55.3))));
        let stored = get("battery", Channel::StoredEnergy)
            .and_then(|v| v.as_energy())
            .unwrap();
        assert!((stored.as_wh() - 4424.0).abs() < 1e-6);

        let r = d
            .apply(
                &cx,
                "battery",
                Control::PowerSetpoint,
                &Value::Power(Power::watts(3000.0)),
            )
            .await
            .unwrap();
        assert!(r.is_applied(), "{r:?}");
        assert_eq!(
            bank.value(PLANT, Table::Holding, reg::CONTROL_MODE, RegType::U16, o),
            Some(3.0)
        );
        assert_eq!(
            bank.value(PLANT, Table::Holding, reg::ESS_CHARGE_LIMIT, RegType::U32, o),
            Some(3000.0)
        );
        let r = d
            .apply(
                &cx,
                "battery",
                Control::PowerSetpoint,
                &Value::Power(Power::watts(-2500.0)),
            )
            .await
            .unwrap();
        assert!(r.is_applied(), "{r:?}");
        assert_eq!(
            bank.value(PLANT, Table::Holding, reg::CONTROL_MODE, RegType::U16, o),
            Some(6.0)
        );
        d.apply(
            &cx,
            "battery",
            Control::PowerLimit(Direction::Out),
            &Value::Power(Power::ZERO),
        )
        .await
        .unwrap();
        assert_eq!(
            bank.value(PLANT, Table::Holding, reg::ESS_DISCHARGE_LIMIT, RegType::U32, o),
            Some(0.0)
        );
        d.release(&cx).await.unwrap();
        assert_eq!(
            bank.value(PLANT, Table::Holding, reg::REMOTE_EMS, RegType::U16, o),
            Some(0.0)
        );
    }
}
