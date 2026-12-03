//! Nilan units with the CTS600 controller (VP18, VPL, Comfort), driven by emulating the
//! CTS600 control panel on its RS-485 bus through a transparent TCP gateway (19200 baud,
//! 8N2). The original panel must be disconnected: this driver takes its place, and since
//! the panel also carries the room sensor T15, the room temperature comes from another
//! device of the site.
//!
//! Frames are Modbus RTU with the panel as unit 3. Start-up: report slave ID (17), read
//! holding register 0x102 (3), preset 0x104 = 0x5C (6). Keys are written with the
//! vendor function 66 (`address, count, byte count, words`) to 0x100 as a bitmap (ESC 1,
//! UP 2, DOWN 4, ENTER 8, OFF 16, ON 32), pressed twice and released. Answers of
//! function 66 carry display bytes for register addresses: two rows of eight characters
//! from 0x200, each followed by two attribute bytes (2 bits per character, 2 = blinking).
//! Function 65 carries LED bits. T15 is written to 0x2A as the AD value
//! `round((56.25 - °C) / (22 / 160))`. The main screen reads `MODE…/>fan< NN°C`;
//! the menu SHOW DATA lists `STATUS/…` and the sensors as `description/Tn NN°C`.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::modbus::crc16_modbus;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NilanCts600Config {
    pub host: String,
    pub port: u16,
    /// Asset whose room temperature stands in for the panel's sensor T15.
    pub room_sensor: String,
    /// Asset used while the first one has no valid reading.
    #[serde(default)]
    pub room_sensor_backup: Option<String>,
}

const UNIT: u8 = 3;
const ESC: u16 = 0x01;
const UP: u16 = 0x02;
const DOWN: u16 = 0x04;
const ENTER: u16 = 0x08;
const OFF: u16 = 0x10;
const ON: u16 = 0x20;
/// Room readings older than this are not passed on.
const T15_MAX_AGE_S: i64 = 900;

pub fn celsius_to_ad(c: f64) -> u16 {
    ((56.25 - c) / (22.0 / 160.0)).round().max(0.0) as u16
}

pub fn ad_to_celsius(ad: u16) -> f64 {
    56.25 - f64::from(ad) * (22.0 / 160.0)
}

/// Display bytes as text (the panel's code page, zero bytes dropped); blinking characters
/// are enclosed in `{}`.
pub fn row_text(chars: &[u8], attrs: &[u8]) -> String {
    let map = |b: u8| -> char {
        match b {
            8 => 'Æ',
            9 => 'Ø',
            10 => 'Å',
            11 => 'Ä',
            12 => 'Ö',
            13 => 'Ú',
            223 => '°',
            b => char::from(b),
        }
    };
    let mut out = String::new();
    let mut mode = 0u8;
    for (i, &b) in chars.iter().enumerate() {
        let bit = i * 2;
        let m = attrs.get(bit / 8).map_or(0, |a| (a >> (bit & 7)) & 3);
        if m != mode {
            if m == 0 {
                out.push('}');
            } else if m == 2 {
                out.push('{');
            }
            mode = m;
        }
        if b != 0 {
            out.push(map(b));
        }
    }
    if mode != 0 {
        out.push('}');
    }
    out
}

/// Mode, fan level and room setpoint of the main screen.
pub fn top(display: &str) -> Option<(String, u8, i64)> {
    let clean: String = display.chars().filter(|c| *c != '{' && *c != '}').collect();
    let (first, second) = clean.split_once('/')?;
    let mode = first.split_whitespace().next()?.to_owned();
    if !matches!(mode.as_str(), "AUTO" | "HEAT" | "COOL" | "OFF") {
        return None;
    }
    let lt = second.find('>')?;
    let gt = second[lt + 1..].find('<')? + lt + 1;
    let fan: u8 = second[lt + 1..gt].trim().parse().ok()?;
    let rest = &second[gt + 1..];
    let deg = rest.find("°C")?;
    let t: i64 = rest[..deg].split_whitespace().last()?.parse().ok()?;
    (1..=4).contains(&fan).then_some((mode, fan, t))
}

/// A sensor line of SHOW DATA: (`Tn`, °C).
pub fn sensor(display: &str) -> Option<(String, i64)> {
    let (_, line) = display.split_once('/')?;
    let deg = line.find("°C")?;
    let mut it = line[..deg].split_whitespace();
    let name = it.next()?;
    let v: i64 = it.next()?.parse().ok()?;
    (name.starts_with('T') && name[1..].chars().all(|c| c.is_ascii_digit()) && name.len() > 1)
        .then(|| (name.to_owned(), v))
}

struct Panel {
    s: TcpStream,
    regs: Vec<u16>,
}

impl Panel {
    async fn open(host: &str, port: u16) -> Result<Self> {
        let s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((host, port)))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        let _ = s.set_nodelay(true);
        Ok(Self {
            s,
            regs: vec![0; 0x300],
        })
    }

    async fn read_exact(&mut self, n: usize) -> Result<Vec<u8>> {
        let mut b = vec![0u8; n];
        tokio::time::timeout(Duration::from_secs(3), self.s.read_exact(&mut b))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        Ok(b)
    }

    /// Sends a request and processes the answer.
    async fn request(&mut self, func: u8, body: &[u8]) -> Result<()> {
        let mut f = vec![UNIT, func];
        f.extend_from_slice(body);
        let crc = crc16_modbus(&f);
        f.extend(crc.to_le_bytes());
        self.s
            .write_all(&f)
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut frame = self.read_exact(2).await?;
        if frame[0] != UNIT {
            return Err(Error::Protocol(format!("CTS600: answer from unit {}", frame[0])));
        }
        let (params, n) = match frame[1] {
            17 | 3 | 4 => {
                let h = self.read_exact(1).await?;
                frame.extend(&h);
                (Vec::new(), usize::from(h[0]))
            }
            65 | 66 => {
                let h = self.read_exact(6).await?;
                frame.extend(&h);
                (h.clone(), usize::from(u16::from_be_bytes([h[4], h[5]])))
            }
            6 => {
                let h = self.read_exact(4).await?;
                frame.extend(&h);
                (h, 0)
            }
            x => return Err(Error::Protocol(format!("CTS600: function {x}"))),
        };
        if n > 2048 {
            return Err(Error::Protocol("CTS600: answer too long".into()));
        }
        let data = self.read_exact(n).await?;
        frame.extend(&data);
        let crc = self.read_exact(2).await?;
        if crc16_modbus(&frame).to_le_bytes() != [crc[0], crc[1]] {
            return Err(Error::Protocol("CTS600: CRC mismatch".into()));
        }
        if frame[1] == 66 {
            let at = usize::from(u16::from_be_bytes([params[0], params[1]]));
            if at + data.len() > self.regs.len() {
                return Err(Error::Protocol("CTS600: display range".into()));
            }
            for (i, b) in data.iter().enumerate() {
                self.regs[at + i] = u16::from(*b);
            }
        }
        Ok(())
    }

    async fn write_regs(&mut self, at: u16, value: u16) -> Result<()> {
        let mut b = Vec::new();
        b.extend(at.to_be_bytes());
        b.extend(1u16.to_be_bytes());
        b.extend(2u16.to_be_bytes());
        b.extend(value.to_be_bytes());
        self.request(66, &b).await
    }

    async fn init(&mut self) -> Result<()> {
        self.request(17, &[]).await?;
        self.request(3, &[0x01, 0x02, 0x00, 0x01]).await?;
        self.request(6, &[0x01, 0x04, 0x00, 0x5C]).await
    }

    fn display(&self) -> String {
        (0..2)
            .map(|r| {
                let at = 0x200 + r * 10;
                let chars: Vec<u8> = self.regs[at..at + 8].iter().map(|x| *x as u8).collect();
                let attrs: Vec<u8> = self.regs[at + 8..at + 10].iter().map(|x| *x as u8).collect();
                row_text(&chars, &attrs).trim().to_owned()
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    async fn key(&mut self, k: u16) -> Result<String> {
        self.write_regs(0x100, k).await?;
        if k != 0 {
            self.write_regs(0x100, k).await?;
            self.write_regs(0x100, 0).await?;
        }
        Ok(self.display())
    }

    /// ESC until the display stops changing.
    async fn reset(&mut self) -> Result<String> {
        let mut d = self.key(ESC).await?;
        for _ in 0..10 {
            let n = self.key(ESC).await?;
            if n == d {
                return Ok(n);
            }
            d = n;
        }
        Ok(d)
    }

    async fn set_t15(&mut self, c: f64) -> Result<()> {
        self.write_regs(0x2A, celsius_to_ad(c)).await
    }

    /// Switches the panel language to English (menu texts are parsed in English).
    async fn english(&mut self) -> Result<bool> {
        let blink = |s: &str| -> String {
            match (s.find('{'), s.find('}')) {
                (Some(a), Some(b)) if b > a => s[a + 1..b].trim().to_owned(),
                _ => String::new(),
            }
        };
        self.reset().await?;
        for _ in 0..8 {
            self.key(DOWN).await?;
        }
        let mut cur = blink(&self.key(ENTER).await?);
        for dir in [UP, DOWN] {
            for _ in 0..10 {
                if cur.contains("ENGLISH") {
                    self.key(ENTER).await?;
                    return Ok(true);
                }
                let n = blink(&self.key(dir).await?);
                if n == cur {
                    break;
                }
                cur = n;
            }
        }
        self.key(ESC).await?;
        Ok(false)
    }

    /// Main screen and the SHOW DATA menu.
    async fn scan(&mut self) -> Result<Scan> {
        let main = self.reset().await?;
        let mut s = Scan {
            top: top(&main),
            ..Default::default()
        };
        if self.key(UP).await? != "SHOW/DATA" {
            self.reset().await?;
            return Ok(s);
        }
        let mut d = self.key(ENTER).await?;
        for _ in 0..64 {
            if let Some(st) = d.strip_prefix("STATUS/") {
                s.status = Some(st.trim().to_owned());
            } else if let Some((n, v)) = sensor(&d) {
                s.sensors.insert(n, v);
            }
            let n = self.key(DOWN).await?;
            if n == d {
                break;
            }
            d = n;
        }
        self.reset().await?;
        Ok(s)
    }

    /// Sets the room setpoint on the main screen and confirms it.
    async fn set_setpoint(&mut self, target: i64) -> Result<()> {
        self.reset().await?;
        let d = self.key(ENTER).await?;
        let mut cur = top(&d)
            .map(|t| t.2)
            .ok_or_else(|| Error::Protocol(format!("CTS600: unexpected screen {d}")))?;
        for _ in 0..25 {
            if cur == target {
                break;
            }
            let d = self.key(if target > cur { UP } else { DOWN }).await?;
            let n = top(&d)
                .map(|t| t.2)
                .ok_or_else(|| Error::Protocol(format!("CTS600: unexpected screen {d}")))?;
            if n == cur {
                break;
            }
            cur = n;
        }
        if cur != target {
            self.reset().await?;
            return Err(Error::Protocol("CTS600: setpoint not reached".into()));
        }
        self.key(ENTER).await?;
        let d = self.reset().await?;
        if top(&d).map(|t| t.2) != Some(target) {
            return Err(Error::Protocol("CTS600 did not confirm the setpoint".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct Scan {
    top: Option<(String, u8, i64)>,
    status: Option<String>,
    sensors: BTreeMap<String, i64>,
}

pub struct NilanCts600 {
    cfg: NilanCts600Config,
    panel: Option<Panel>,
    english: bool,
}

impl NilanCts600 {
    pub fn new(cfg: NilanCts600Config) -> Self {
        Self {
            cfg,
            panel: None,
            english: false,
        }
    }

    /// A valid room temperature (5..40 °C, at most 15 minutes old) from the site.
    fn room(&self, cx: &DriverCx) -> Result<f64> {
        let site = cx.site();
        let now = cx.now();
        for a in std::iter::once(&self.cfg.room_sensor).chain(self.cfg.room_sensor_backup.as_ref()) {
            if let Some((v, at)) = site.latest(a.trim(), Channel::Temperature(TempRole::Room))
                && now.as_second() - at.as_second() <= T15_MAX_AGE_S
                && let Some(c) = v.as_temperature().map(|t| t.c()).or_else(|| v.as_f64())
                && (5.0..=40.0).contains(&c)
            {
                return Ok(c);
            }
        }
        Err(Error::Config(
            "no valid room temperature for the Nilan (sensor T15) from the chosen asset".into(),
        ))
    }

    async fn panel(&mut self, cx: &DriverCx) -> Result<&mut Panel> {
        let t15 = self.room(cx)?;
        if self.panel.is_none() {
            let mut p = Panel::open(self.cfg.host.trim(), self.cfg.port).await?;
            p.init().await?;
            p.set_t15(t15).await?;
            if !self.english {
                if !p.english().await? {
                    return Err(Error::Protocol("CTS600: panel language not confirmed".into()));
                }
                self.english = true;
            }
            self.panel = Some(p);
        }
        let p = self.panel.as_mut().expect("panel");
        p.set_t15(t15).await?;
        Ok(p)
    }

    async fn with_panel<T>(
        &mut self,
        cx: &DriverCx,
        f: impl for<'a> FnOnce(
            &'a mut Panel,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<T>> + Send + 'a>>,
    ) -> Result<T> {
        let r = match self.panel(cx).await {
            Ok(p) => f(p).await,
            Err(e) => Err(e),
        };
        if r.is_err() {
            // An incomplete exchange leaves the bus in an unknown state: reconnect.
            self.panel = None;
        }
        r
    }
}

#[async_trait]
impl Driver for NilanCts600 {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Nilan".into(),
            model: "CTS600 (panel emulation)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "unit".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Status),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.with_panel(cx, |p| Box::pin(async move { p.reset().await.map(|_| ()) }))
            .await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let t15 = self.room(cx)?;
        let s = self
            .with_panel(cx, |p| Box::pin(async move { p.scan().await }))
            .await?;
        let now = cx.now();
        let mut out = vec![ChannelUpdate::new(
            "unit",
            Channel::Temperature(TempRole::Room),
            Value::Temperature(Temperature::celsius(t15)),
            now,
        )];
        if let Some((mode, _, _)) = &s.top {
            out.push(ChannelUpdate::new(
                "unit",
                Channel::SwitchState,
                Value::Bool(mode != "OFF"),
                now,
            ));
        }
        if let Some(st) = s.status {
            out.push(ChannelUpdate::new("unit", Channel::Status, Value::Text(st), now));
        }
        // T11: hot water tank sensor of the electric heater.
        if let Some(t) = s.sensors.get("T11") {
            out.push(ChannelUpdate::new(
                "unit",
                Channel::Temperature(TempRole::HotWater),
                Value::Temperature(Temperature::celsius(*t as f64)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        match c {
            Control::Switch => {
                let k = if v.as_bool().unwrap_or(false) { ON } else { OFF };
                self.with_panel(cx, move |p| {
                    Box::pin(async move {
                        p.reset().await?;
                        p.key(k).await.map(|_| ())
                    })
                })
                .await?;
            }
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?
                    .round()
                    .clamp(5.0, 30.0) as i64;
                self.with_panel(cx, move |p| Box::pin(async move { p.set_setpoint(t).await }))
                    .await?;
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.panel = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screens() {
        assert_eq!(celsius_to_ad(21.0), 256);
        assert!((ad_to_celsius(256) - 21.05).abs() < 0.01);
        // Row 2 of the main screen with the setpoint blinking (characters 4 and 5).
        let row = row_text(b">2< 21\xdfC", &[0b0000_0000, 0b0000_1010]);
        assert_eq!(row, ">2< {21}°C");
        assert_eq!(top("AUTO/>2< 21°C"), Some(("AUTO".into(), 2, 21)));
        assert_eq!(top("HEAT/>3< {22}°C"), Some(("HEAT".into(), 3, 22)));
        assert_eq!(top("SHOW/DATA"), None);
        assert_eq!(sensor("WATER/T11  48°C"), Some(("T11".into(), 48)));
        assert_eq!(sensor("STATUS/HEATING"), None);
    }
}
