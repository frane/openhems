//! Battery systems built from a battery inverter and a separate battery management system
//! (BMS), as in commercial and DIY storage: the BMS reports what the cells allow, and the
//! driver passes those limits to the inverter before every setpoint, starts the BMS
//! (contactors) before the inverter and holds the power at zero whenever the BMS is not
//! running or its data are missing.
//!
//! BMS (Modbus TCP, holding registers unless noted):
//! - BYD Battery-Box Commercial C130 (unit 1): voltage 0x2100 (0.1 V), SoC 0x2103, SoH
//!   0x2104, highest cell temperature 0x210A (0.1 °C), allowed charge / discharge current
//!   0x216C / 0x216D (0.1 A), charge / discharge voltage limits 0x216E / 0x216F (0.1 V; 820 /
//!   638 V on older firmware). Contactors 0x2010: write 1 to start, 0 to stop; 3 = running.
//! - Soltaro single rack A (unit 1), B (unit 11), C (unit 0): voltage 0x2100 (0.1 V), SoC
//!   0x2103, SoH 0x2104; current limits 0x2160 / 0x2161 (A, B) or 0x210F / 0x2110 (C), 0.1 A;
//!   voltage limits 0x2042 / 0x2048 (A, else 854 / 696 V), 0x2082 / 0x2088 (B), 0x2402 /
//!   0x2408 (C), 0.1 V. Contactors 0x2010 as above.
//! - Soltaro cluster B / C (unit 0): SoC 0x1047, voltage 0x1049 (0.1 V), current limits
//!   0x104E / 0x104F (0.1 A); voltage limits 42.7 / 34.8 V per module in series. Start 1 /
//!   stop 2 at 0x1017 (B) or 0x10C3 (C), rack usage (1 used, 2 unused) in the five registers
//!   after it.
//! - BMW i3 battery rack (input registers): state 1000 (16 operation), voltage limits 1008 /
//!   1009 (0.1 V), SoC 1017 (0.01 %, 4..96 % usable), voltage 1028 (0.1 V), highest cell
//!   temperature 1032 (0.1 °C), discharge / charge current limits 1041 / 1042 (0.1 A).
//!   Starting needs the rack's web API: `POST /login/` with `userCredentials {name,
//!   password}` answers `jwtToken`; `bcsPowerState/<n>` and `releaseStatus/<n>` answer
//!   `{data: 0|1}` (bearer token) and take `POST {data: {data: "1"}}`; then holding
//!   register 1400 = 4 closes the contactors (0 opens them).
//!
//! Inverters:
//! - KACO blueplanet gridsave (SunSpec, unit 1): model 64201 requested state (+2: 11 grid
//!   connected, 1 off), current state (+3: 11 running), control mode (+4), watchdog (+6, s),
//!   active power setpoint in % of WMax (+7, negative charges, scale factor +44), power (+33,
//!   scale factor +49); model 64202 battery limits: voltage / current scale factors (+4/+5),
//!   discharge minimum voltage (+6), discharge current (+7), charge maximum voltage (+9),
//!   charge current (+10), enable (+13 = 1); model 64203 SoC (+7, sf +3), SoH (+8, sf +4),
//!   temperature (+9, sf +5).
//! - REFU REFUstore 50K / 88K (SunSpec): model 64800 controller heartbeat (+2), operation
//!   (+4: 1 start, 2 stop, 4 leave standby), battery current limits (+5 charge, +6 discharge,
//!   scale factor +9, at most 655 A); model 123 power limit in % of WMax (+3, negative
//!   charges, sf +21) with enable (+7 = 1); model 103 power (+12, sf +13) and state (+36: 3
//!   starting, 8 standby, 4/5 running).
//! - Sinexcel (unit 1): status 32 (bit 0 fault, bit 2 running), power 122 (10 W, positive
//!   discharging), setpoint 135 (100 W), start 650 = 1, stop 651 = 1, on-grid mode 653 = 1;
//!   battery limits: float / topping charge voltage 808 / 809, charge / discharge current
//!   811 / 812 (0.1 A, at most 90 A), discharge minimum / charge maximum voltage 813 / 814
//!   (0.1 V; topping and float at most 750 V).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::modbus::{self, Bus, Endpoint, Table};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::{Power, Soc, Temperature};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatterySystemConfig {
    /// BMS: `byd_c130`, `soltaro_a`, `soltaro_b`, `soltaro_c`, `soltaro_cluster_b`,
    /// `soltaro_cluster_c`, `bmw`.
    pub bms: String,
    pub bms_host: String,
    #[serde(default = "p502")]
    pub bms_port: u16,
    #[serde(default)]
    pub bms_unit: Option<u8>,
    /// Inverter: `kaco_gridsave`, `refu`, `sinexcel`.
    pub inverter: String,
    pub inverter_host: String,
    #[serde(default = "p502")]
    pub inverter_port: u16,
    #[serde(default)]
    pub inverter_unit: Option<u8>,
    /// Soltaro clusters: racks in use (1..5) and modules in series per rack.
    #[serde(default)]
    pub racks: Option<u8>,
    #[serde(default)]
    pub modules: Option<u16>,
    /// BMW racks: web login and the rack's number.
    #[serde(default)]
    pub bms_username: Option<String>,
    #[serde(default)]
    pub bms_password: Option<String>,
    #[serde(default)]
    pub battery_index: Option<u8>,
}

fn p502() -> u16 {
    502
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BmsKind {
    BydC130,
    SoltaroA,
    SoltaroB,
    SoltaroC,
    SoltaroClusterB,
    SoltaroClusterC,
    Bmw,
}

impl BmsKind {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "byd_c130" | "byd" => Self::BydC130,
            "soltaro_a" => Self::SoltaroA,
            "soltaro_b" => Self::SoltaroB,
            "soltaro_c" => Self::SoltaroC,
            "soltaro_cluster_b" => Self::SoltaroClusterB,
            "soltaro_cluster_c" => Self::SoltaroClusterC,
            "bmw" => Self::Bmw,
            _ => return None,
        })
    }

    fn unit(self) -> u8 {
        match self {
            Self::BydC130 | Self::SoltaroA | Self::Bmw => 1,
            Self::SoltaroB => 11,
            Self::SoltaroC | Self::SoltaroClusterB | Self::SoltaroClusterC => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InverterKind {
    KacoGridsave,
    Refu,
    Sinexcel,
}

impl InverterKind {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "kaco_gridsave" | "kaco" => Self::KacoGridsave,
            "refu" => Self::Refu,
            "sinexcel" => Self::Sinexcel,
            _ => return None,
        })
    }
}

/// What the BMS allows and reports.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BmsData {
    pub soc: Option<f64>,
    pub soh: Option<f64>,
    pub voltage: Option<f64>,
    pub charge_a: f64,
    pub discharge_a: f64,
    pub charge_v: Option<f64>,
    pub discharge_v: Option<f64>,
    pub max_temp: Option<f64>,
    pub running: bool,
}

impl BmsData {
    /// Charge / discharge power allowed by the currents at the present voltage (W).
    pub fn power_limits(&self) -> (f64, f64) {
        let v = self.voltage.unwrap_or(0.0).max(0.0);
        (self.charge_a.max(0.0) * v, self.discharge_a.max(0.0) * v)
    }
}

/// The usable SoC of a BMW rack from its raw value (% within 4..96 %).
pub fn bmw_soc(raw_pct: f64) -> f64 {
    ((raw_pct - 4.0) / (96.0 - 4.0) * 100.0).clamp(0.0, 100.0)
}

/// A SunSpec scale factor.
pub fn sf(w: u16) -> i32 {
    i32::from(w as i16)
}

/// Raw register value of `x` under scale factor `s`.
pub fn unscale(x: f64, s: i32) -> f64 {
    x / 10f64.powi(s)
}

async fn hreg(bus: &mut dyn Bus, unit: u8, table: Table, addr: u16, n: u16) -> Result<Vec<u16>> {
    bus.read(unit, table, addr, n).await
}

pub struct BatterySystem {
    cfg: BatterySystemConfig,
    bms_kind: Option<BmsKind>,
    inv_kind: Option<InverterKind>,
    bms: Option<Box<dyn Bus>>,
    inv: Option<Box<dyn Bus>>,
    blocks: Vec<crate::sunspec::Block>,
    data: Option<BmsData>,
    last_start: Option<jiff::Timestamp>,
    inverter_started: bool,
    token: Option<String>,
    heartbeat: u16,
}

impl BatterySystem {
    pub fn new(cfg: BatterySystemConfig) -> Self {
        Self {
            bms_kind: BmsKind::parse(&cfg.bms),
            inv_kind: InverterKind::parse(&cfg.inverter),
            cfg,
            bms: None,
            inv: None,
            blocks: Vec::new(),
            data: None,
            last_start: None,
            inverter_started: false,
            token: None,
            heartbeat: 0,
        }
    }

    /// With already open connections (tests, shared gateways).
    pub fn with_buses(cfg: BatterySystemConfig, bms: Box<dyn Bus>, inv: Box<dyn Bus>) -> Self {
        let mut s = Self::new(cfg);
        s.bms = Some(bms);
        s.inv = Some(inv);
        s
    }

    fn kinds(&self) -> Result<(BmsKind, InverterKind)> {
        match (self.bms_kind, self.inv_kind) {
            (Some(b), Some(i)) => Ok((b, i)),
            (None, _) => Err(Error::Config(format!("unknown BMS `{}`", self.cfg.bms))),
            (_, None) => Err(Error::Config(format!("unknown inverter `{}`", self.cfg.inverter))),
        }
    }

    fn bms_unit(&self) -> u8 {
        self.cfg
            .bms_unit
            .unwrap_or_else(|| self.bms_kind.map_or(1, BmsKind::unit))
    }

    fn inv_unit(&self) -> u8 {
        self.cfg.inverter_unit.unwrap_or(1)
    }

    fn block(&self, id: u16) -> Result<crate::sunspec::Block> {
        self.blocks
            .iter()
            .find(|b| b.id == id)
            .copied()
            .ok_or_else(|| Error::Protocol(format!("inverter without SunSpec model {id}")))
    }

    async fn open(&mut self) -> Result<()> {
        if self.bms.is_none() {
            self.bms = Some(modbus::open(&Endpoint::Tcp {
                host: self.cfg.bms_host.trim().to_owned(),
                port: self.cfg.bms_port,
            }));
        }
        if self.inv.is_none() {
            let mut b = modbus::open(&Endpoint::Tcp {
                host: self.cfg.inverter_host.trim().to_owned(),
                port: self.cfg.inverter_port,
            });
            if matches!(
                self.inv_kind,
                Some(InverterKind::KacoGridsave | InverterKind::Refu)
            ) {
                self.blocks = crate::sunspec::discover(b.as_mut(), self.inv_unit()).await?;
            }
            self.inv = Some(b);
        }
        Ok(())
    }

    // ---- BMS ----

    async fn read_bms(&mut self) -> Result<BmsData> {
        let (kind, _) = self.kinds()?;
        let unit = self.bms_unit();
        let modules = f64::from(self.cfg.modules.unwrap_or(20));
        let bus = self.bms.as_mut().ok_or(Error::Timeout)?.as_mut();
        let t = 0.1;
        let mut d = BmsData::default();
        match kind {
            BmsKind::BydC130 | BmsKind::SoltaroA | BmsKind::SoltaroB | BmsKind::SoltaroC => {
                let s = hreg(bus, unit, Table::Holding, 0x2100, 13).await?;
                d.voltage = Some(f64::from(s[0]) * t);
                d.soc = Some(f64::from(s[3]));
                d.soh = Some(f64::from(s[4]));
                if kind == BmsKind::BydC130 {
                    d.max_temp = Some(f64::from(s[10] as i16) * t);
                }
                let (lim, vlim): (u16, Option<(u16, u16)>) = match kind {
                    BmsKind::BydC130 => (0x216C, Some((0x216E, 0x216F))),
                    BmsKind::SoltaroA => (0x2160, Some((0x2042, 0x2048))),
                    BmsKind::SoltaroB => (0x2160, Some((0x2082, 0x2088))),
                    _ => (0x210F, Some((0x2402, 0x2408))),
                };
                let l = hreg(bus, unit, Table::Holding, lim, 2).await?;
                d.charge_a = f64::from(l[0]) * t;
                d.discharge_a = f64::from(l[1]) * t;
                if let Some((cv, dv)) = vlim {
                    let c = hreg(bus, unit, Table::Holding, cv, 1)
                        .await
                        .ok()
                        .map(|w| f64::from(w[0]) * t);
                    let dd = hreg(bus, unit, Table::Holding, dv, 1)
                        .await
                        .ok()
                        .map(|w| f64::from(w[0]) * t);
                    let (c0, d0) = match kind {
                        BmsKind::BydC130 => (Some(820.0), Some(638.0)),
                        BmsKind::SoltaroA => (Some(854.0), Some(696.0)),
                        _ => (None, None),
                    };
                    d.charge_v = c.filter(|x| *x > 0.0).or(c0);
                    d.discharge_v = dd.filter(|x| *x > 0.0).or(d0);
                }
                let c = hreg(bus, unit, Table::Holding, 0x2010, 1).await?;
                d.running = c[0] == 3;
            }
            BmsKind::SoltaroClusterB | BmsKind::SoltaroClusterC => {
                let s = hreg(bus, unit, Table::Holding, 0x1047, 9).await?;
                d.soc = Some(f64::from(s[0]));
                d.voltage = Some(f64::from(s[2]) * t);
                d.charge_a = f64::from(s[7]) * t;
                d.discharge_a = f64::from(s[8]) * t;
                d.charge_v = Some(modules * 42.7);
                d.discharge_v = Some(modules * 34.8);
                let at = if kind == BmsKind::SoltaroClusterB {
                    0x1017
                } else {
                    0x10C3
                };
                d.running = hreg(bus, unit, Table::Holding, at, 1).await?[0] == 1;
            }
            BmsKind::Bmw => {
                let s = hreg(bus, unit, Table::Input, 1000, 43).await?;
                d.running = s[0] == 16;
                d.charge_v = Some(f64::from(s[8] as i16) * t);
                d.discharge_v = Some(f64::from(s[9] as i16) * t);
                d.soc = Some(bmw_soc(f64::from(s[17]) * 0.01));
                d.voltage = Some(f64::from(s[28]) * t);
                d.max_temp = Some(f64::from(s[32] as i16) * t);
                d.discharge_a = f64::from(s[41]) * t;
                d.charge_a = f64::from(s[42]) * t;
            }
        }
        Ok(d)
    }

    async fn bmw_call(&mut self, cx: &DriverCx, path: &str, set: Option<&str>) -> Result<bool> {
        let host = self.cfg.bms_host.trim().to_owned();
        if self.token.is_none() {
            let r = cx
                .http
                .send(Request::post(format!("http://{host}/login/")).json(&json!({
                    "userCredentials": {
                        "name": self.cfg.bms_username.clone().unwrap_or_default(),
                        "password": self.cfg.bms_password.clone().unwrap_or_default(),
                    }
                })))
                .await?;
            r.check()?;
            self.token = r
                .json::<Json>()?
                .get("jwtToken")
                .and_then(Json::as_str)
                .map(str::to_owned);
            if self.token.is_none() {
                return Err(Error::Config("the BMW rack refused the login".into()));
            }
        }
        let n = self.cfg.battery_index.unwrap_or(0);
        let url = format!("http://{host}/{path}/{n}");
        if let Some(v) = set {
            cx.http
                .send(Request::post(&url).json(&json!({"data": {"data": v}})))
                .await?
                .check()?;
        }
        let r = cx
            .http
            .send(Request::get(&url).bearer(self.token.as_deref().unwrap_or_default()))
            .await?;
        if r.status == 401 {
            self.token = None;
            return Ok(false);
        }
        r.check()?;
        Ok(r.json::<Json>()?.get("data").and_then(Json::as_i64) == Some(1))
    }

    /// Asks the BMS to start (at most every 30 s).
    async fn start_bms(&mut self, cx: &DriverCx) -> Result<()> {
        let now = cx.now();
        if self
            .last_start
            .is_some_and(|t| now.as_second() - t.as_second() < 30)
        {
            return Ok(());
        }
        self.last_start = Some(now);
        let (kind, _) = self.kinds()?;
        let unit = self.bms_unit();
        match kind {
            BmsKind::BydC130 | BmsKind::SoltaroA | BmsKind::SoltaroB | BmsKind::SoltaroC => {
                let bus = self.bms.as_mut().ok_or(Error::Timeout)?;
                bus.write_registers(unit, 0x2010, &[1]).await
            }
            BmsKind::SoltaroClusterB | BmsKind::SoltaroClusterC => {
                let at = if kind == BmsKind::SoltaroClusterB {
                    0x1017
                } else {
                    0x10C3
                };
                let racks = self.cfg.racks.unwrap_or(1).clamp(1, 5);
                let mut w = vec![1u16];
                w.extend((1..=5).map(|r| if r <= racks { 1 } else { 2 }));
                let bus = self.bms.as_mut().ok_or(Error::Timeout)?;
                bus.write_registers(unit, at, &w).await
            }
            BmsKind::Bmw => {
                if !self.bmw_call(cx, "bcsPowerState", None).await? {
                    self.bmw_call(cx, "bcsPowerState", Some("1")).await?;
                    return Ok(());
                }
                if !self.bmw_call(cx, "releaseStatus", None).await? {
                    self.bmw_call(cx, "releaseStatus", Some("1")).await?;
                    return Ok(());
                }
                let bus = self.bms.as_mut().ok_or(Error::Timeout)?;
                bus.write_registers(unit, 1400, &[4]).await
            }
        }
    }

    // ---- inverter ----

    /// Passes the BMS data and limits on, starts the inverter and keeps its watchdog alive.
    async fn sync_inverter(&mut self, d: &BmsData) -> Result<()> {
        let (_, kind) = self.kinds()?;
        let unit = self.inv_unit();
        self.heartbeat = self.heartbeat.wrapping_add(1);
        let (cha, dis) = if d.running {
            (d.charge_a.max(0.0), d.discharge_a.max(0.0))
        } else {
            (0.0, 0.0)
        };
        match kind {
            InverterKind::KacoGridsave => {
                let m1 = self.block(64201)?;
                let m2 = self.block(64202)?;
                let m3 = self.block(64203).ok();
                let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                bus.write_registers(unit, m1.start + 6, &[60]).await?;
                let s = hreg(bus, unit, Table::Holding, m2.start, 14).await?;
                let (vsf, asf) = (sf(s[4]), sf(s[5]));
                let w = |x: f64, s: i32| unscale(x, s).round().clamp(0.0, 65535.0) as u16;
                if let Some(v) = d.discharge_v.filter(|v| *v > 0.0) {
                    bus.write_registers(unit, m2.start + 6, &[w(v, vsf)]).await?;
                }
                bus.write_registers(unit, m2.start + 7, &[w(dis, asf)]).await?;
                if let Some(v) = d.charge_v.filter(|v| *v > 0.0) {
                    bus.write_registers(unit, m2.start + 9, &[w(v, vsf)]).await?;
                }
                bus.write_registers(unit, m2.start + 10, &[w(cha, asf)]).await?;
                bus.write_registers(unit, m2.start + 13, &[1]).await?;
                if let Some(m3) = m3 {
                    let s = hreg(bus, unit, Table::Holding, m3.start, 10).await?;
                    if let Some(x) = d.soc {
                        bus.write_registers(unit, m3.start + 7, &[w(x, sf(s[3]))]).await?;
                    }
                    if let Some(x) = d.soh {
                        bus.write_registers(unit, m3.start + 8, &[w(x, sf(s[4]))]).await?;
                    }
                    if let Some(x) = d.max_temp {
                        let raw = unscale(x, sf(s[5])).round() as i16;
                        bus.write_registers(unit, m3.start + 9, &[raw as u16]).await?;
                    }
                }
                if d.running && !self.inverter_started {
                    // Fixed reactive power (0 %), then connect to the grid.
                    bus.write_registers(unit, m1.start + 8, &[0]).await?;
                    bus.write_registers(unit, m1.start + 4, &[1]).await?;
                    bus.write_registers(unit, m1.start + 2, &[11]).await?;
                    self.inverter_started = true;
                }
            }
            InverterKind::Refu => {
                let m = self.block(64800)?;
                let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                let s = hreg(bus, unit, Table::Holding, m.start, 12).await?;
                let asf = sf(s[9]);
                let w = |x: f64| unscale(x.clamp(0.0, 655.0), asf).round().clamp(0.0, 65535.0) as u16;
                bus.write_registers(unit, m.start + 2, &[self.heartbeat % 60])
                    .await?;
                bus.write_registers(unit, m.start + 5, &[w(cha)]).await?;
                bus.write_registers(unit, m.start + 6, &[w(dis)]).await?;
                if d.running && !self.inverter_started {
                    bus.write_registers(unit, m.start + 4, &[1]).await?;
                    self.inverter_started = true;
                }
            }
            InverterKind::Sinexcel => {
                let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                let v = |x: f64| (x * 10.0).round().clamp(0.0, 32767.0) as u16;
                if let (Some(cv), Some(dv)) = (d.charge_v, d.discharge_v) {
                    let top = cv.min(750.0);
                    bus.write_registers(unit, 813, &[v(dv)]).await?;
                    bus.write_registers(unit, 814, &[v(cv)]).await?;
                    bus.write_registers(unit, 809, &[v(top)]).await?;
                    bus.write_registers(unit, 808, &[v(top)]).await?;
                }
                bus.write_registers(unit, 811, &[v(cha.min(90.0))]).await?;
                bus.write_registers(unit, 812, &[v(dis.min(90.0))]).await?;
                if d.running && !self.inverter_started {
                    bus.write_registers(unit, 653, &[1]).await?;
                    bus.write_registers(unit, 650, &[1]).await?;
                    self.inverter_started = true;
                }
            }
        }
        Ok(())
    }

    /// Inverter AC power, positive charging (W), and whether it runs.
    async fn read_inverter(&mut self) -> Result<(Option<f64>, bool)> {
        let (_, kind) = self.kinds()?;
        let unit = self.inv_unit();
        match kind {
            InverterKind::KacoGridsave => {
                let m = self.block(64201)?;
                let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                let s = hreg(bus, unit, Table::Holding, m.start, 52).await?;
                let p = f64::from(s[33] as i16) * 10f64.powi(sf(s[49]));
                Ok((Some(-p), s[3] == 11))
            }
            InverterKind::Refu => {
                let m = self.block(103)?;
                let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                let s = hreg(bus, unit, Table::Holding, m.start, 38).await?;
                let p = f64::from(s[12] as i16) * 10f64.powi(sf(s[13]));
                Ok((Some(-p), matches!(s[36], 3..=5 | 8)))
            }
            InverterKind::Sinexcel => {
                let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                let st = hreg(bus, unit, Table::Holding, 32, 1).await?[0];
                let p = f64::from(hreg(bus, unit, Table::Holding, 122, 1).await?[0] as i16) * 10.0;
                Ok((Some(-p), st & 4 != 0 && st & 1 == 0))
            }
        }
    }

    /// Writes the setpoint (W, positive charging) within the BMS limits.
    async fn setpoint(&mut self, w: f64) -> Result<f64> {
        let (_, kind) = self.kinds()?;
        let unit = self.inv_unit();
        let d = self.data.unwrap_or_default();
        let (cmax, dmax) = d.power_limits();
        let w = if d.running { w.clamp(-dmax, cmax) } else { 0.0 };
        // Inverters take discharge as positive.
        let out = -w;
        match kind {
            InverterKind::KacoGridsave | InverterKind::Refu => {
                let wmax = {
                    let m = self.block(121)?;
                    let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                    let s = hreg(bus, unit, Table::Holding, m.start, 21).await?;
                    f64::from(s[0]) * 10f64.powi(sf(s[20]))
                };
                let pct = if wmax > 0.0 {
                    (out * 100.0 / wmax).clamp(-100.0, 100.0)
                } else {
                    0.0
                };
                let actual = -pct * wmax / 100.0;
                if kind == InverterKind::KacoGridsave {
                    let m = self.block(64201)?;
                    let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                    let s = hreg(bus, unit, Table::Holding, m.start + 44, 1).await?;
                    let raw = unscale(pct, sf(s[0])).round() as i16;
                    bus.write_registers(unit, m.start + 7, &[raw as u16]).await?;
                } else {
                    let m = self.block(123)?;
                    let st = self.block(103).ok();
                    let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                    if let Some(st) = st
                        && hreg(bus, unit, Table::Holding, st.start + 36, 1).await?[0] == 8
                        && out != 0.0
                    {
                        let ext = self.block(64800)?;
                        let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                        bus.write_registers(unit, ext.start + 4, &[4]).await?;
                    }
                    let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                    let s = hreg(bus, unit, Table::Holding, m.start + 21, 1).await?;
                    let raw = unscale(pct, sf(s[0])).round() as i16;
                    bus.write_registers(unit, m.start + 3, &[raw as u16]).await?;
                    bus.write_registers(unit, m.start + 7, &[1]).await?;
                }
                Ok(actual)
            }
            InverterKind::Sinexcel => {
                // 30 kVA units.
                let raw = (out / 100.0).round().clamp(-300.0, 300.0) as i16;
                let bus = self.inv.as_mut().ok_or(Error::Timeout)?.as_mut();
                bus.write_registers(unit, 135, &[raw as u16]).await?;
                Ok(-f64::from(raw) * 100.0)
            }
        }
    }

    fn drop_buses(&mut self) {
        self.bms = None;
        self.inv = None;
        self.inverter_started = false;
    }
}

#[async_trait]
impl Driver for BatterySystem {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "openHEMS".into(),
            model: format!("Battery system ({} + {})", self.cfg.inverter, self.cfg.bms),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![
                    Capability::Reads(Channel::Soc),
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::MaxChargePower),
                    Capability::Reads(Channel::MaxDischargePower),
                    Capability::Reads(Channel::Temperature(TempRole::Battery)),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::PowerSetpoint),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(5)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.kinds()?;
        if self.open().await.is_err() {
            self.drop_buses();
            return Err(Error::Connect("battery system not reachable".into()));
        }
        let d = self.read_bms().await?;
        self.data = Some(d);
        if !d.running {
            self.start_bms(cx).await?;
        }
        self.sync_inverter(&d).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if let Err(e) = self.open().await {
            self.drop_buses();
            return Err(e);
        }
        let d = match self.read_bms().await {
            Ok(d) => d,
            Err(e) => {
                // Without BMS data the inverter must not move power.
                self.data = None;
                let _ = self.setpoint(0.0).await;
                self.drop_buses();
                return Err(e);
            }
        };
        self.data = Some(d);
        if !d.running {
            self.start_bms(cx).await?;
            self.setpoint(0.0).await?;
        }
        self.sync_inverter(&d).await?;
        let (p, inv_running) = self.read_inverter().await?;
        let now = cx.now();
        let (cmax, dmax) = d.power_limits();
        let mut out = vec![
            ChannelUpdate::new(
                "battery",
                Channel::Active,
                Value::Bool(d.running && inv_running),
                now,
            ),
            ChannelUpdate::new(
                "battery",
                Channel::MaxChargePower,
                Value::Power(Power::watts(if d.running { cmax } else { 0.0 })),
                now,
            ),
            ChannelUpdate::new(
                "battery",
                Channel::MaxDischargePower,
                Value::Power(Power::watts(if d.running { dmax } else { 0.0 })),
                now,
            ),
        ];
        if let Some(s) = d.soc {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(s)),
                now,
            ));
        }
        if let Some(p) = p {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(p)),
                now,
            ));
        }
        if let Some(t) = d.max_temp {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Temperature(TempRole::Battery),
                Value::Temperature(Temperature::celsius(t)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::PowerSetpoint {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let w = v
            .as_power()
            .map(|p| p.w())
            .or_else(|| v.as_f64())
            .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
        let set = self.setpoint(w).await?;
        Ok(ApplyOutcome::Applied {
            read_back: Some(Value::Power(Power::watts(set))),
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.setpoint(0.0).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_driver::modbus::Bank;
    use std::sync::Arc;

    struct C;
    impl openhems_driver::Clock for C {
        fn now(&self) -> jiff::Timestamp {
            "2026-12-03T22:00:00Z".parse().unwrap()
        }
    }

    fn cfg(bms: &str, inv: &str) -> BatterySystemConfig {
        BatterySystemConfig {
            bms: bms.into(),
            bms_host: "x".into(),
            bms_port: 502,
            bms_unit: None,
            inverter: inv.into(),
            inverter_host: "y".into(),
            inverter_port: 502,
            inverter_unit: None,
            racks: None,
            modules: None,
            bms_username: None,
            bms_password: None,
            battery_index: None,
        }
    }

    #[tokio::test]
    async fn byd_with_sinexcel() {
        let bms = Bank::new();
        let inv = Bank::new();
        // 800 V, SoC 55 %, contactors closed, 50 A charge / 60 A discharge, 820 / 640 V.
        bms.set(
            1,
            Table::Holding,
            0x2100,
            &[8000, 0, 0, 55, 98, 0, 0, 0, 0, 0, 250, 0, 0],
        );
        bms.set(1, Table::Holding, 0x2010, &[3]);
        bms.set(1, Table::Holding, 0x216C, &[500, 600, 8200, 6400]);
        inv.set(1, Table::Holding, 32, &[4]);
        inv.set(1, Table::Holding, 122, &[(-300i16) as u16]);
        let mut s = BatterySystem::with_buses(
            cfg("byd_c130", "sinexcel"),
            Box::new(bms.client()),
            Box::new(inv.client()),
        );
        let cx = DriverCx::new(Arc::new(C), Arc::new(openhems_http::ScriptedHttp::new()));
        let u = s.poll(&cx).await.unwrap();
        let get = |ch: Channel| u.iter().find(|x| x.channel == ch).and_then(|x| x.value.as_f64());
        assert_eq!(get(Channel::Soc), Some(0.55));
        assert_eq!(get(Channel::Power), Some(3000.0));
        assert_eq!(get(Channel::MaxChargePower), Some(40_000.0));
        // Limits passed on: 50 A / 60 A, 640 / 820 V, topping and float 750 V; started.
        assert_eq!(inv.get(1, Table::Holding, 811, 2), vec![500, 600]);
        assert_eq!(inv.get(1, Table::Holding, 813, 2), vec![6400, 8200]);
        assert_eq!(inv.get(1, Table::Holding, 808, 2), vec![7500, 7500]);
        assert_eq!(inv.get(1, Table::Holding, 650, 1), vec![1]);
        // 60 kW charge asked, 40 kW allowed by the BMS, 30 kW by the inverter: -300 (100 W,
        // discharge positive).
        let r = s
            .apply(
                &cx,
                "battery",
                Control::PowerSetpoint,
                &Value::Power(Power::watts(60_000.0)),
            )
            .await
            .unwrap();
        assert!(matches!(r, ApplyOutcome::Applied { .. }));
        assert_eq!(inv.get(1, Table::Holding, 135, 1), vec![(-300i16) as u16]);
        // Contactors open: the setpoint goes to zero.
        bms.set(1, Table::Holding, 0x2010, &[0]);
        s.poll(&cx).await.unwrap();
        assert_eq!(inv.get(1, Table::Holding, 135, 1), vec![0]);
        assert_eq!(bms.get(1, Table::Holding, 0x2010, 1), vec![1]);
    }

    #[test]
    fn limits_and_scales() {
        let d = BmsData {
            voltage: Some(800.0),
            charge_a: 50.0,
            discharge_a: 60.0,
            running: true,
            ..Default::default()
        };
        assert_eq!(d.power_limits(), (40_000.0, 48_000.0));
        assert_eq!(bmw_soc(50.0), 50.0);
        assert_eq!(bmw_soc(2.0), 0.0);
        assert_eq!(sf(0xFFFE), -2);
        assert_eq!(unscale(12.5, -1), 125.0);
        assert_eq!(
            BmsKind::parse("Soltaro_Cluster_C"),
            Some(BmsKind::SoltaroClusterC)
        );
        assert_eq!(InverterKind::parse("refu"), Some(InverterKind::Refu));
    }
}
