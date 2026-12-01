//! SunSpec over Modbus: discovers the models a device offers and maps inverters (101–103,
//! 111–113, and the DER measurement model 701 of IEEE 1547 devices), meters (201–204,
//! 211–214), storage (124) and controls (120, 123, 124).

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_driver::codec::{RegType, WordOrder, decode, decode_string};
use openhems_driver::modbus::{Bus, Table};
use openhems_driver::{
    AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome,
};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Direction, Phase, Value};
use openhems_units::{Current, Energy, Power, Soc};

pub const BASES: [u16; 3] = [40000, 0, 50000];
const SUNS: [u16; 2] = [0x5375, 0x6E53];

/// A model block found on the device: id, start of its data (after id and length), length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block {
    pub id: u16,
    pub start: u16,
    pub len: u16,
}

/// Walks the model chain from a base address.
pub async fn discover(bus: &mut dyn Bus, unit: u8) -> Result<Vec<Block>> {
    for base in BASES {
        let Ok(w) = bus.read(unit, Table::Holding, base, 2).await else {
            continue;
        };
        if w != SUNS {
            continue;
        }
        let mut blocks = Vec::new();
        let mut addr = base + 2;
        for _ in 0..64 {
            let h = bus.read(unit, Table::Holding, addr, 2).await?;
            if h[0] == 0xFFFF || h[0] == 0 {
                break;
            }
            blocks.push(Block {
                id: h[0],
                start: addr + 2,
                len: h[1],
            });
            addr = addr + 2 + h[1];
        }
        return Ok(blocks);
    }
    Err(Error::Protocol("no SunSpec marker at 40000, 0 or 50000".into()))
}

fn sf(words: &[u16], at: usize) -> Option<i32> {
    let v = *words.get(at)? as i16;
    (v != i16::MIN).then_some(i32::from(v))
}

fn scaled(words: &[u16], at: usize, ty: RegType, sf_at: usize) -> Option<f64> {
    let w = words.get(at..at + ty.words() as usize)?;
    if ty.is_unimplemented(w) {
        return None;
    }
    let raw = decode(w, ty, WordOrder::Big)?;
    let s = sf(words, sf_at)?;
    Some(raw * 10f64.powi(s))
}

fn float(words: &[u16], at: usize) -> Option<f64> {
    let w = words.get(at..at + 2)?;
    if RegType::F32.is_unimplemented(w) {
        return None;
    }
    decode(w, RegType::F32, WordOrder::Big).filter(|x| x.is_finite())
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SunSpecConfig {
    #[serde(default = "unit1")]
    pub unit: u8,
    /// Meters whose power is positive for export get flipped.
    #[serde(default)]
    pub invert_meter: bool,
    /// Revert time written with limits (device returns to defaults after it).
    #[serde(default = "revert")]
    pub revert_s: u16,
}

fn unit1() -> u8 {
    1
}
fn revert() -> u16 {
    120
}

pub struct SunSpec {
    cfg: SunSpecConfig,
    bus: Box<dyn Bus>,
    blocks: Vec<Block>,
    common: BTreeMap<&'static str, String>,
    /// Nameplate active power (for percentage limits).
    w_rtg: Option<f64>,
    max_charge: Option<f64>,
}

impl SunSpec {
    pub fn new(cfg: SunSpecConfig, bus: Box<dyn Bus>) -> Self {
        Self {
            cfg,
            bus,
            blocks: Vec::new(),
            common: BTreeMap::new(),
            w_rtg: None,
            max_charge: None,
        }
    }

    fn block(&self, ids: &[u16]) -> Option<Block> {
        self.blocks.iter().find(|b| ids.contains(&b.id)).copied()
    }

    async fn read_block(&mut self, b: Block) -> Result<Vec<u16>> {
        let mut out = Vec::with_capacity(b.len as usize);
        let mut off = 0u16;
        while off < b.len {
            let n = (b.len - off).min(120);
            out.extend(
                self.bus
                    .read(self.cfg.unit, Table::Holding, b.start + off, n)
                    .await?,
            );
            off += n;
        }
        Ok(out)
    }

    fn has_inverter(&self) -> bool {
        self.block(&[101, 102, 103, 111, 112, 113, 701]).is_some()
    }
}

#[async_trait]
impl Driver for SunSpec {
    fn describe(&self) -> DeviceDescription {
        let mut assets = Vec::new();
        if self.has_inverter() {
            let mut caps = vec![
                Capability::Reads(Channel::Power),
                Capability::Reads(Channel::EnergyOut),
                Capability::Reads(Channel::Status),
            ];
            if self.block(&[123]).is_some() && self.w_rtg.is_some() {
                caps.push(Capability::Accepts(Control::PowerLimit(Direction::Out)));
            }
            assets.push(AssetDescription {
                key: "inverter".into(),
                kind: AssetKind::Pv,
                capabilities: caps,
            });
        }
        if self.block(&[201, 202, 203, 204, 211, 212, 213, 214]).is_some() {
            let mut caps = vec![
                Capability::Reads(Channel::Power),
                Capability::Reads(Channel::EnergyIn),
                Capability::Reads(Channel::EnergyOut),
                Capability::Reads(Channel::Frequency),
            ];
            for p in Phase::ALL {
                caps.push(Capability::Reads(Channel::PhasePower(p)));
                caps.push(Capability::Reads(Channel::PhaseCurrent(p)));
                caps.push(Capability::Reads(Channel::PhaseVoltage(p)));
            }
            assets.push(AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: caps,
            });
        }
        if self.block(&[124]).is_some() {
            assets.push(AssetDescription {
                key: "storage".into(),
                kind: AssetKind::Battery,
                capabilities: vec![
                    Capability::Reads(Channel::Soc),
                    Capability::Accepts(Control::PowerLimit(Direction::In)),
                    Capability::Accepts(Control::PowerLimit(Direction::Out)),
                ],
            });
        }
        DeviceDescription {
            vendor: self
                .common
                .get("vendor")
                .cloned()
                .unwrap_or_else(|| "SunSpec".into()),
            model: self.common.get("model").cloned().unwrap_or_default(),
            serial: self.common.get("serial").cloned(),
            firmware: self.common.get("version").cloned(),
            assets,
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.blocks = discover(self.bus.as_mut(), self.cfg.unit).await?;
        if let Some(b) = self.block(&[1]) {
            let w = self.read_block(b).await?;
            for (k, at, n) in [
                ("vendor", 0usize, 16usize),
                ("model", 16, 16),
                ("version", 40, 8),
                ("serial", 48, 16),
            ] {
                if let Some(s) = w.get(at..at + n) {
                    self.common.insert(k, decode_string(s));
                }
            }
        }
        if let Some(b) = self.block(&[120]) {
            let w = self.read_block(b).await?;
            self.w_rtg = scaled(&w, 1, RegType::U16, 2);
        }
        if let Some(b) = self.block(&[124]) {
            let w = self.read_block(b).await?;
            self.max_charge = scaled(&w, 0, RegType::U16, 16);
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        let mut push = |asset: &str, ch: Channel, v: Option<Value>| {
            if let Some(v) = v {
                out.push(ChannelUpdate::new(asset, ch, v, now));
            }
        };
        if let Some(b) = self.block(&[101, 102, 103]) {
            let w = self.read_block(b).await?;
            // Production is power out of the inverter: negative by our convention.
            push(
                "inverter",
                Channel::Power,
                scaled(&w, 12, RegType::I16, 13).map(|x| Value::Power(Power::watts(-x))),
            );
            push(
                "inverter",
                Channel::EnergyOut,
                scaled(&w, 22, RegType::U32, 24).map(|x| Value::Energy(Energy::wh(x))),
            );
            push(
                "inverter",
                Channel::Status,
                w.get(36).map(|s| Value::Number(f64::from(*s))),
            );
        } else if let Some(b) = self.block(&[111, 112, 113]) {
            let w = self.read_block(b).await?;
            push(
                "inverter",
                Channel::Power,
                float(&w, 20).map(|x| Value::Power(Power::watts(-x))),
            );
            push(
                "inverter",
                Channel::EnergyOut,
                float(&w, 30).map(|x| Value::Energy(Energy::wh(x))),
            );
            push(
                "inverter",
                Channel::Status,
                w.get(46).map(|s| Value::Number(f64::from(*s))),
            );
        } else if let Some(b) = self.block(&[701]) {
            // DER AC measurement: W 8, TotWhInj 17 (u64), per phase from 39 in steps of 23
            // (W, VA, Var, PF, A, line-line V, V); scale factors A 111, V 112, W 114,
            // TotWh 118.
            let w = self.read_block(b).await?;
            push(
                "inverter",
                Channel::Power,
                scaled(&w, 8, RegType::I16, 114).map(|x| Value::Power(Power::watts(-x))),
            );
            push(
                "inverter",
                Channel::EnergyOut,
                scaled(&w, 17, RegType::U64, 118).map(|x| Value::Energy(Energy::wh(x))),
            );
            push(
                "inverter",
                Channel::Status,
                w.get(1).map(|s| Value::Number(f64::from(*s))),
            );
            for (i, p) in Phase::ALL.iter().enumerate() {
                let base = 39 + 23 * i;
                push(
                    "inverter",
                    Channel::PhasePower(*p),
                    scaled(&w, base, RegType::I16, 114).map(|x| Value::Power(Power::watts(-x))),
                );
                push(
                    "inverter",
                    Channel::PhaseCurrent(*p),
                    scaled(&w, base + 4, RegType::I16, 111).map(|x| Value::Current(Current::amps(x.abs()))),
                );
                push(
                    "inverter",
                    Channel::PhaseVoltage(*p),
                    scaled(&w, base + 6, RegType::U16, 112).map(Value::Number),
                );
            }
        }
        let sign = if self.cfg.invert_meter { -1.0 } else { 1.0 };
        if let Some(b) = self.block(&[201, 202, 203, 204]) {
            let w = self.read_block(b).await?;
            push(
                "meter",
                Channel::Power,
                scaled(&w, 16, RegType::I16, 20).map(|x| Value::Power(Power::watts(sign * x))),
            );
            for (i, p) in Phase::ALL.iter().enumerate() {
                push(
                    "meter",
                    Channel::PhasePower(*p),
                    scaled(&w, 17 + i, RegType::I16, 20).map(|x| Value::Power(Power::watts(sign * x))),
                );
                push(
                    "meter",
                    Channel::PhaseCurrent(*p),
                    scaled(&w, 1 + i, RegType::I16, 4).map(|x| Value::Current(Current::amps(x.abs()))),
                );
                push(
                    "meter",
                    Channel::PhaseVoltage(*p),
                    scaled(&w, 6 + i, RegType::I16, 13).map(Value::Number),
                );
            }
            push(
                "meter",
                Channel::Frequency,
                scaled(&w, 14, RegType::I16, 15).map(Value::Number),
            );
            let (imp, exp) = (scaled(&w, 44, RegType::U32, 52), scaled(&w, 36, RegType::U32, 52));
            let (imp, exp) = if self.cfg.invert_meter {
                (exp, imp)
            } else {
                (imp, exp)
            };
            push(
                "meter",
                Channel::EnergyIn,
                imp.map(|x| Value::Energy(Energy::wh(x))),
            );
            push(
                "meter",
                Channel::EnergyOut,
                exp.map(|x| Value::Energy(Energy::wh(x))),
            );
        } else if let Some(b) = self.block(&[211, 212, 213, 214]) {
            let w = self.read_block(b).await?;
            push(
                "meter",
                Channel::Power,
                float(&w, 26).map(|x| Value::Power(Power::watts(sign * x))),
            );
            for (i, p) in Phase::ALL.iter().enumerate() {
                push(
                    "meter",
                    Channel::PhasePower(*p),
                    float(&w, 28 + 2 * i).map(|x| Value::Power(Power::watts(sign * x))),
                );
                push(
                    "meter",
                    Channel::PhaseCurrent(*p),
                    float(&w, 2 + 2 * i).map(|x| Value::Current(Current::amps(x.abs()))),
                );
                push(
                    "meter",
                    Channel::PhaseVoltage(*p),
                    float(&w, 10 + 2 * i).map(Value::Number),
                );
            }
            push("meter", Channel::Frequency, float(&w, 24).map(Value::Number));
            let (imp, exp) = (float(&w, 66), float(&w, 58));
            let (imp, exp) = if self.cfg.invert_meter {
                (exp, imp)
            } else {
                (imp, exp)
            };
            push(
                "meter",
                Channel::EnergyIn,
                imp.map(|x| Value::Energy(Energy::wh(x))),
            );
            push(
                "meter",
                Channel::EnergyOut,
                exp.map(|x| Value::Energy(Energy::wh(x))),
            );
        }
        if let Some(b) = self.block(&[124]) {
            let w = self.read_block(b).await?;
            push(
                "storage",
                Channel::Soc,
                scaled(&w, 6, RegType::U16, 20).map(|x| Value::Soc(Soc::percent(x))),
            );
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
        let unit = self.cfg.unit;
        let want = value
            .as_power()
            .ok_or_else(|| Error::Unsupported(format!("{value}")))?
            .w()
            .max(0.0);
        match (asset, control) {
            ("inverter", Control::PowerLimit(Direction::Out)) => {
                let b = self
                    .block(&[123])
                    .ok_or_else(|| Error::Unsupported("no model 123".into()))?;
                let rtg = self
                    .w_rtg
                    .ok_or_else(|| Error::Unsupported("no nameplate (model 120)".into()))?;
                let w = self.read_block(b).await?;
                let s = sf(&w, 21).unwrap_or(0);
                let pct = (want / rtg * 100.0).clamp(0.0, 100.0);
                let raw = (pct / 10f64.powi(s)).round() as u16;
                // WMaxLimPct, its revert timeout, then enable.
                self.bus.write_registers(unit, b.start + 3, &[raw]).await?;
                self.bus
                    .write_registers(unit, b.start + 5, &[self.cfg.revert_s])
                    .await?;
                self.bus
                    .write_registers(unit, b.start + 7, &[u16::from(pct < 100.0)])
                    .await?;
                let rb = self.bus.read(unit, Table::Holding, b.start + 3, 1).await?;
                let got = f64::from(rb[0]) * 10f64.powi(s) / 100.0 * rtg;
                Ok(outcome(
                    &Value::Power(Power::watts(pct / 100.0 * rtg)),
                    Some(Value::Power(Power::watts(got))),
                    rtg * 0.01 + 1.0,
                ))
            }
            ("storage", Control::PowerLimit(dir)) => {
                let b = self
                    .block(&[124])
                    .ok_or_else(|| Error::Unsupported("no model 124".into()))?;
                let max = self
                    .max_charge
                    .ok_or_else(|| Error::Unsupported("no WChaMax".into()))?;
                let w = self.read_block(b).await?;
                let s = sf(&w, 23).unwrap_or(0);
                let pct = (want / max * 100.0).clamp(0.0, 100.0);
                let raw = (pct / 10f64.powi(s)).round() as i16 as u16;
                let (reg, bit) = match dir {
                    Direction::In => (11u16, 0b01u16),
                    Direction::Out => (10, 0b10),
                };
                self.bus.write_registers(unit, b.start + reg, &[raw]).await?;
                self.bus
                    .write_registers(unit, b.start + 13, &[self.cfg.revert_s])
                    .await?;
                let mode = w.get(3).copied().unwrap_or(0) | bit;
                self.bus.write_registers(unit, b.start + 3, &[mode]).await?;
                let rb = self.bus.read(unit, Table::Holding, b.start + reg, 1).await?;
                let got = f64::from(rb[0] as i16) * 10f64.powi(s) / 100.0 * max;
                Ok(outcome(
                    &Value::Power(Power::watts(pct / 100.0 * max)),
                    Some(Value::Power(Power::watts(got))),
                    max * 0.01 + 1.0,
                ))
            }
            _ => Err(Error::Unsupported(format!("{asset}: {control}"))),
        }
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        let unit = self.cfg.unit;
        if let Some(b) = self.block(&[123]) {
            self.bus.write_registers(unit, b.start + 7, &[0]).await?;
        }
        if let Some(b) = self.block(&[124]) {
            self.bus.write_registers(unit, b.start + 3, &[0]).await?;
        }
        Ok(())
    }
}

/// Builds a SunSpec register image for simulation and tests.
pub mod image {
    use super::*;
    use openhems_driver::modbus::Bank;

    pub fn string(s: &str, words: usize) -> Vec<u16> {
        let mut b = s.as_bytes().to_vec();
        b.resize(words * 2, 0);
        b.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect()
    }

    /// Writes the marker and the given models (id, data) at 40000 and terminates the chain.
    pub fn write(bank: &Bank, unit: u8, models: &[(u16, Vec<u16>)]) -> Vec<Block> {
        let mut addr = 40000u16;
        bank.set(unit, Table::Holding, addr, &SUNS);
        addr += 2;
        let mut blocks = Vec::new();
        for (id, data) in models {
            bank.set(unit, Table::Holding, addr, &[*id, data.len() as u16]);
            bank.set(unit, Table::Holding, addr + 2, data);
            blocks.push(Block {
                id: *id,
                start: addr + 2,
                len: data.len() as u16,
            });
            addr += 2 + data.len() as u16;
        }
        bank.set(unit, Table::Holding, addr, &[0xFFFF, 0]);
        blocks
    }

    pub fn common(vendor: &str, model: &str, serial: &str) -> Vec<u16> {
        let mut d = string(vendor, 16);
        d.extend(string(model, 16));
        d.extend(string("", 8));
        d.extend(string("1.0", 8));
        d.extend(string(serial, 16));
        d.push(1);
        d.push(0);
        d
    }

    /// Model 103 with power `w` (W), lifetime energy (Wh) and state.
    pub fn inverter_103(w: i16, wh: u32, state: u16) -> Vec<u16> {
        let mut d = vec![0u16; 50];
        d[12] = w as u16;
        d[13] = 0;
        d[22] = (wh >> 16) as u16;
        d[23] = wh as u16;
        d[24] = 0;
        d[36] = state;
        d
    }

    /// Model 203 with total and per-phase power (W) and import/export energy (Wh).
    pub fn meter_203(w: i16, phases: [i16; 3], imp: u32, exp: u32) -> Vec<u16> {
        let mut d = vec![0u16; 105];
        d[1] = 10;
        d[2] = 11;
        d[3] = 12;
        d[4] = 0;
        d[6] = 230;
        d[7] = 231;
        d[8] = 229;
        d[13] = 0;
        d[14] = 5000;
        d[15] = (-2i16) as u16;
        d[16] = w as u16;
        for (i, p) in phases.iter().enumerate() {
            d[17 + i] = *p as u16;
        }
        d[20] = 0;
        d[36] = (exp >> 16) as u16;
        d[37] = exp as u16;
        d[44] = (imp >> 16) as u16;
        d[45] = imp as u16;
        d[52] = 0;
        d
    }

    pub fn nameplate_120(w_rtg: u16) -> Vec<u16> {
        let mut d = vec![0u16; 26];
        d[0] = 4;
        d[1] = w_rtg;
        d[2] = 0;
        d
    }

    pub fn controls_123() -> Vec<u16> {
        let mut d = vec![0u16; 24];
        d[3] = 100;
        d[21] = 0;
        d
    }

    pub fn storage_124(w_cha_max: u16, soc_pct: u16) -> Vec<u16> {
        let mut d = vec![0u16; 24];
        d[0] = w_cha_max;
        d[6] = soc_pct;
        d[10] = 100;
        d[11] = 100;
        d[16] = 0;
        d[20] = 0;
        d[23] = 0;
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_driver::modbus::Bank;
    use std::sync::Arc;

    fn cx() -> DriverCx {
        struct C;
        impl openhems_driver::Clock for C {
            fn now(&self) -> jiff::Timestamp {
                "2026-11-30T10:00:00Z".parse().unwrap()
            }
        }
        DriverCx::new(Arc::new(C), Arc::new(openhems_http::ScriptedHttp::new()))
    }

    #[tokio::test]
    async fn discovers_reads_and_limits() {
        let bank = Bank::new();
        let blocks = image::write(
            &bank,
            1,
            &[
                (1, image::common("Acme", "Inv 10", "SN1")),
                (103, image::inverter_103(4200, 1_234_567, 4)),
                (120, image::nameplate_120(10_000)),
                (123, image::controls_123()),
                (203, image::meter_203(-1500, [-500, -500, -500], 1000, 2000)),
                (124, image::storage_124(5000, 55)),
            ],
        );
        let mut d = SunSpec::new(
            SunSpecConfig {
                unit: 1,
                invert_meter: false,
                revert_s: 120,
            },
            Box::new(bank.client()),
        );
        let cx = cx();
        d.connect(&cx).await.unwrap();
        let desc = d.describe();
        assert_eq!(desc.vendor, "Acme");
        assert_eq!(desc.serial.as_deref(), Some("SN1"));
        assert_eq!(desc.assets.len(), 3);
        let u = d.poll(&cx).await.unwrap();
        let get = |a: &str, c: Channel| {
            u.iter()
                .find(|x| x.asset == a && x.channel == c)
                .map(|x| x.value.clone())
        };
        assert_eq!(
            get("inverter", Channel::Power),
            Some(Value::Power(Power::watts(-4200.0)))
        );
        assert_eq!(
            get("inverter", Channel::EnergyOut),
            Some(Value::Energy(Energy::wh(1_234_567.0)))
        );
        assert_eq!(
            get("meter", Channel::Power),
            Some(Value::Power(Power::watts(-1500.0)))
        );
        assert_eq!(get("meter", Channel::Frequency), Some(Value::Number(50.0)));
        assert_eq!(get("storage", Channel::Soc), Some(Value::Soc(Soc::percent(55.0))));

        let o = d
            .apply(
                &cx,
                "inverter",
                Control::PowerLimit(Direction::Out),
                &Value::Power(Power::watts(6000.0)),
            )
            .await
            .unwrap();
        assert!(o.is_applied(), "{o:?}");
        let b123 = blocks.iter().find(|b| b.id == 123).unwrap();
        assert_eq!(bank.get(1, Table::Holding, b123.start + 3, 1), vec![60]);
        assert_eq!(bank.get(1, Table::Holding, b123.start + 7, 1), vec![1]);
        let o = d
            .apply(
                &cx,
                "storage",
                Control::PowerLimit(Direction::Out),
                &Value::Power(Power::ZERO),
            )
            .await
            .unwrap();
        assert!(o.is_applied());
        let b124 = blocks.iter().find(|b| b.id == 124).unwrap();
        assert_eq!(bank.get(1, Table::Holding, b124.start + 3, 1), vec![2]);
        d.release(&cx).await.unwrap();
        assert_eq!(bank.get(1, Table::Holding, b123.start + 7, 1), vec![0]);
    }
}
