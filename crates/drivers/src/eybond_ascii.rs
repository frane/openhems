//! Inverters behind an EyeBond Wi-Fi collector that speak a serial ASCII dialect instead
//! of Modbus or PI30 (see `openhems_driver::eybond` for the collector session).
//!
//! * **G-ASCII** (LVYUAN TY-SIC-3.6KBE, Gootu): `GMOD\r` answers the mode letter (`L` line,
//!   `B` battery, ...); `GPDAT0\r` answers `(` and space-separated fields: 12 battery
//!   voltage (V), 13 battery current (A, a magnitude), 16 AC output active power (W), 17
//!   battery capacity (%), 20 PV power (W). The current is charging in mode `B` and `L`
//!   (and for the mode digit `4`), discharging for the mode digit `0`; in other modes the
//!   battery power is not reported.
//! * **09C1** (ZL Power GSIII): fixed columns without checksum. `Q1\r` answers 47 bytes:
//!   `(`, input voltage, fault voltage, output voltage, load % (bytes 19-21 of the body),
//!   input frequency, battery voltage, temperature, eight status bits, CR. `PV?\r` answers
//!   PV voltage (0.1 V, body 0-3) and current (0.1 A, body 5-7). `F\r` answers the rating,
//!   the power in body 6-8 (`12K`, `3.5` kW or three digits in W).
//! * **Short ASCII** (URTU1920 firmware): the command, the device address as one byte and
//!   CR. `Q1` answers 51 bytes (status byte, the Q1 columns, a 16-bit byte sum, CR) with
//!   load % in body 18-20; `F` answers 22 bytes with rated voltage (body 1-5) and rated
//!   current (body 7-9); `RB` answers 40 bytes (status byte, BMS block, 8-bit sum, CR): pack
//!   voltage (u16, 0.1 V), state of charge (u8), charging and discharging current (u16,
//!   0.1 A each).
//! * **VPHB** (099E, V-Series): `CMSG\x06INV-HB\r` answers `VPHB`, a length byte, the data
//!   and an 8-bit sum: state of charge in bytes 27-28 (little endian), load % in byte 29.
//! * **Q1** alone (UPS-style units): load % only.
//!
//! Where a dialect reports only load %, the load power is that share of the rated power
//! (from `F`, or the rated power entered).

use async_trait::async_trait;
use openhems_driver::eybond::{Collector, line_complete};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EybondAsciiConfig {
    /// IP address of the collector (asked to connect back); empty when the router points
    /// the collector's cloud names at OpenHEMS.
    #[serde(default)]
    pub collector: String,
    /// TCP port OpenHEMS listens on (8899 for the callback, else the cloud port).
    #[serde(default)]
    pub collector_port: Option<u16>,
    /// `g_ascii`, `09c1`, `short`, `vphb` or `q1`.
    pub dialect: String,
    /// Device address for the short-ASCII dialect (1 when empty).
    #[serde(default)]
    pub address: Option<u8>,
    /// Rated power (W), for the load power where only load % is reported.
    #[serde(default)]
    pub rated_power: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    GAscii,
    Urtu09c1,
    Short,
    Vphb,
    Q1,
}

impl Dialect {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "g_ascii" | "gascii" => Self::GAscii,
            "09c1" => Self::Urtu09c1,
            "short" | "short_ascii" => Self::Short,
            "vphb" | "099e" => Self::Vphb,
            "q1" => Self::Q1,
            _ => return None,
        })
    }
}

fn num(b: &[u8]) -> Option<f64> {
    std::str::from_utf8(b).ok()?.trim().parse().ok()
}

/// Battery power from G-ASCII voltage, current magnitude and mode.
pub fn g_ascii_battery(v: f64, i: f64, mode: &str) -> Option<f64> {
    let m = mode.trim().to_ascii_uppercase();
    if i == 0.0 {
        return Some(0.0);
    }
    if i < 0.0 {
        return Some(v * i);
    }
    if m.starts_with('B') || m == "L" || m == "4" {
        Some(v * i)
    } else if m.starts_with('0') {
        Some(-v * i)
    } else {
        None
    }
}

/// (battery power, state of charge, load, PV power) from `GPDAT0`.
pub fn gpdat0(answer: &str, mode: &str) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
    let f: Vec<&str> = answer.trim().trim_start_matches('(').split_whitespace().collect();
    let g = |i: usize| f.get(i).and_then(|x| x.parse::<f64>().ok());
    let bat = match (g(12), g(13)) {
        (Some(v), Some(i)) => g_ascii_battery(v, i, mode),
        _ => None,
    };
    (bat, g(17), g(16), g(20))
}

/// Load % from a 09C1 `Q1` answer (47 bytes).
pub fn q1_load(frame: &[u8]) -> Option<f64> {
    if frame.len() != 47 || frame[0] != b'(' || frame[46] != b'\r' {
        return None;
    }
    num(&frame[1..46][18..21])
}

/// PV power from a 09C1 `PV?` answer (19 bytes): voltage × current.
pub fn pv_power(frame: &[u8]) -> Option<f64> {
    if frame.len() != 19 || frame[0] != b'(' {
        return None;
    }
    let body = &frame[1..18];
    Some(num(&body[..4])? / 10.0 * num(&body[5..8])? / 10.0)
}

/// Rated power from a 09C1 `F` answer (22 bytes).
pub fn rated_09c1(frame: &[u8]) -> Option<f64> {
    if frame.len() != 22 || frame[0] != b'(' {
        return None;
    }
    let r = &frame[1..21][6..9];
    if r[2] == b'K' {
        return Some(num(&r[..2])? * 1000.0);
    }
    if r[1] == b'.' {
        return Some(num(r)? * 1000.0);
    }
    num(r)
}

/// Load % from a short-ASCII `Q1` answer (51 bytes, checked).
pub fn short_q1_load(frame: &[u8]) -> Option<f64> {
    if frame.len() != 51 || frame[0] != 1 || frame[50] != b'\r' {
        return None;
    }
    let sum: u32 = frame[1..48].iter().map(|b| u32::from(*b)).sum();
    if (sum & 0xffff) as u16 != u16::from_be_bytes([frame[48], frame[49]]) {
        return None;
    }
    num(&frame[1..48][18..21])
}

/// Rated power (V × A) from a short-ASCII `F` answer (22 bytes).
pub fn short_rated(frame: &[u8]) -> Option<f64> {
    if frame.len() != 22 || frame[0] != b'#' {
        return None;
    }
    Some(num(&frame[1..6])? * num(&frame[7..10])?)
}

/// (battery power, state of charge) from a short-ASCII `RB` answer (40 bytes, checked).
pub fn short_rb(frame: &[u8]) -> Option<(f64, f64)> {
    if frame.len() != 40 || frame[0] != 1 || frame[39] != b'\r' {
        return None;
    }
    let body = &frame[1..38];
    let sum: u32 = body.iter().map(|b| u32::from(*b)).sum();
    if (sum & 0xff) as u8 != frame[38] {
        return None;
    }
    let w = |o: usize| f64::from(u16::from_be_bytes([body[o], body[o + 1]]));
    let v = w(0) / 10.0;
    if v == 0.0 || body[2] > 100 {
        return None;
    }
    Some((v * (w(3) - w(5)) / 10.0, f64::from(body[2])))
}

/// (state of charge, load %) from a VPHB status answer.
pub fn vphb(frame: &[u8]) -> Option<(f64, f64)> {
    if !matches!(frame.len(), 78 | 84) || &frame[..4] != b"VPHB" || usize::from(frame[4]) != frame.len() - 5 {
        return None;
    }
    let sum: u32 = frame[5..frame.len() - 1].iter().map(|b| u32::from(*b)).sum();
    if (sum & 0xff) as u8 != frame[frame.len() - 1] {
        return None;
    }
    Some((
        f64::from(u16::from_le_bytes([frame[27], frame[28]])),
        f64::from(frame[29]),
    ))
}

fn len_47(b: &[u8]) -> bool {
    b.len() >= 47
}
fn len_19(b: &[u8]) -> bool {
    b.len() >= 19
}
fn len_22(b: &[u8]) -> bool {
    b.len() >= 22
}
fn len_51(b: &[u8]) -> bool {
    b.len() >= 51
}
fn len_40(b: &[u8]) -> bool {
    b.len() >= 40
}
fn vphb_complete(b: &[u8]) -> bool {
    b.len() > 5 && b.len() >= usize::from(b[4]) + 5
}

pub struct EybondAscii {
    cfg: EybondAsciiConfig,
    dialect: Dialect,
    link: Collector,
    rated: Option<f64>,
}

impl EybondAscii {
    pub fn new(cfg: EybondAsciiConfig) -> Self {
        let dialect = Dialect::parse(&cfg.dialect).unwrap_or(Dialect::GAscii);
        let link = Collector::new(&cfg.collector, cfg.collector_port.unwrap_or(8899), "");
        let rated = cfg.rated_power.filter(|w| *w > 0.0);
        Self {
            cfg,
            dialect,
            link,
            rated,
        }
    }

    async fn ask(&mut self, cmd: &[u8], complete: fn(&[u8]) -> bool) -> Result<Vec<u8>> {
        self.link.exchange(cmd, complete).await
    }

    fn short(&self, cmd: &str) -> Vec<u8> {
        let mut v = cmd.as_bytes().to_vec();
        v.push(self.cfg.address.unwrap_or(1));
        v.push(b'\r');
        v
    }

    /// (battery power, state of charge, load power, PV power)
    async fn read(&mut self) -> Result<(Option<f64>, Option<f64>, Option<f64>, Option<f64>)> {
        let bad = |what: &str| Error::Protocol(format!("unexpected {what} answer"));
        match self.dialect {
            Dialect::GAscii => {
                let mode = String::from_utf8_lossy(&self.ask(b"GMOD\r", line_complete).await?)
                    .trim()
                    .trim_start_matches('(')
                    .to_owned();
                let d = self.ask(b"GPDAT0\r", line_complete).await?;
                Ok(gpdat0(&String::from_utf8_lossy(&d), &mode))
            }
            Dialect::Urtu09c1 => {
                if self.rated.is_none() {
                    self.rated = rated_09c1(&self.ask(b"F\r", len_22).await?);
                }
                let load = q1_load(&self.ask(b"Q1\r", len_47).await?).ok_or_else(|| bad("Q1"))?;
                let pv = pv_power(&self.ask(b"PV?\r", len_19).await?);
                Ok((None, None, self.rated.map(|r| r * load / 100.0), pv))
            }
            Dialect::Short => {
                if self.rated.is_none() {
                    let f = self.short("F");
                    self.rated = short_rated(&self.ask(&f, len_22).await?);
                }
                let q = self.short("Q1");
                let load = short_q1_load(&self.ask(&q, len_51).await?).ok_or_else(|| bad("Q1"))?;
                let rb = self.short("RB");
                let b = short_rb(&self.ask(&rb, len_40).await?);
                Ok((
                    b.map(|x| x.0),
                    b.map(|x| x.1),
                    self.rated.map(|r| r * load / 100.0),
                    None,
                ))
            }
            Dialect::Vphb => {
                let (soc, load) =
                    vphb(&self.ask(b"CMSG\x06INV-HB\r", vphb_complete).await?).ok_or_else(|| bad("VPHB"))?;
                Ok((None, Some(soc), self.rated.map(|r| r * load / 100.0), None))
            }
            Dialect::Q1 => {
                let load = q1_load(&self.ask(b"Q1\r", len_47).await?).ok_or_else(|| bad("Q1"))?;
                Ok((None, None, self.rated.map(|r| r * load / 100.0), None))
            }
        }
    }
}

#[async_trait]
impl Driver for EybondAscii {
    fn describe(&self) -> DeviceDescription {
        let pv = matches!(self.dialect, Dialect::GAscii | Dialect::Urtu09c1);
        let battery = !matches!(self.dialect, Dialect::Urtu09c1 | Dialect::Q1);
        let mut assets = vec![AssetDescription {
            key: "load".into(),
            kind: AssetKind::Load,
            capabilities: vec![Capability::Reads(Channel::Power)],
        }];
        if pv {
            assets.push(AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![Capability::Reads(Channel::Power)],
            });
        }
        if battery {
            let mut caps = vec![Capability::Reads(Channel::Soc)];
            if !matches!(self.dialect, Dialect::Vphb) {
                caps.push(Capability::Reads(Channel::Power));
            }
            assets.push(AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: caps,
            });
        }
        DeviceDescription {
            vendor: "EyeBond".into(),
            model: format!("Inverter ({:?} over the Wi-Fi collector)", self.dialect),
            serial: self.link.identity.clone(),
            firmware: None,
            assets,
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(15)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if Dialect::parse(&self.cfg.dialect).is_none() {
            return Err(Error::Config("dialect: g_ascii, 09c1, short, vphb or q1".into()));
        }
        self.read().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (bat, soc, load, pv) = self.read().await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(w) = load {
            out.push(ChannelUpdate::new(
                "load",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(w) = pv {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-w.abs())),
                now,
            ));
        }
        if let Some(w) = bat {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(p) = soc {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(p)),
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
    fn g_ascii() {
        let a = "(0 4 0 0 0 230.0 50.0 229.5 50.0 230.0 50.0 1.2 52.4 10.0 12 300 280 85 150.0 5.0 750 35";
        let (b, s, l, p) = gpdat0(a, "L");
        assert_eq!(b, Some(524.0));
        assert_eq!(s, Some(85.0));
        assert_eq!(l, Some(280.0));
        assert_eq!(p, Some(750.0));
        assert_eq!(g_ascii_battery(50.0, 2.0, "0"), Some(-100.0));
        assert_eq!(g_ascii_battery(50.0, 2.0, "S"), None);
    }

    #[test]
    fn urtu_09c1() {
        let q1 = b"(230.0 000.0 230.0 045 50.0 26.8 35.0 00001000\r";
        assert_eq!(q1.len(), 47);
        assert_eq!(q1_load(q1), Some(45.0));
        let pv = b"(3500 080 0 001234\r";
        assert_eq!(pv.len(), 19);
        assert_eq!(pv_power(pv), Some(350.0 * 8.0));
        let f = b"(230.0 12K 48.00 50.0\r";
        assert_eq!(f.len(), 22);
        assert_eq!(rated_09c1(f), Some(12000.0));
    }

    #[test]
    fn short_and_vphb() {
        let mut rb = vec![1u8];
        let mut body = vec![0x02, 0x0c, 55, 0, 50, 0, 10];
        body.resize(37, 0);
        body[23] = 1;
        body[24] = 1;
        let sum: u32 = body.iter().map(|b| u32::from(*b)).sum();
        rb.extend_from_slice(&body);
        rb.push((sum & 0xff) as u8);
        rb.push(b'\r');
        let (w, s) = short_rb(&rb).unwrap();
        assert_eq!(s, 55.0);
        assert!((w - 52.4 * 4.0).abs() < 1e-9);
        assert_eq!(short_rated(b"#230.0 020 48.00 50.0\r"), Some(4600.0));

        let mut v = b"VPHB".to_vec();
        v.push(73);
        v.extend(std::iter::repeat_n(0u8, 72));
        v[27] = 80;
        v[29] = 33;
        let sum: u32 = v[5..].iter().map(|b| u32::from(*b)).sum();
        v.push((sum & 0xff) as u8);
        assert_eq!(v.len(), 78);
        assert_eq!(vphb(&v), Some((80.0, 33.0)));
    }
}
