//! Power NI Keypad+ prepayment meters (Freedom Units, Northern Ireland) over Bluetooth LE
//! through BlueZ on Linux. The keypad is paired once with its PIN: `bluetoothctl` with
//! `agent DisplayOnly`, `pair <address>`, the shown six digits and `#` typed on the keypad.
//!
//! The meter speaks through a transparent UART service (write `49535343-8841-…`, notify
//! `49535343-1e4d-…`). `55 BB 01 44` enters transparent mode (answer `55 CC 01 33`),
//! `55 BB 03 42` keeps it alive (`55 CC 03 31`), `55 BB 02 43` leaves it. Keys answer with
//! the LCD text: blocks of 10 bytes, a line ends with a block whose last byte is `0D`, and
//! the characters of a line arrive in reverse order. `C2 30` clears the display
//! (`%%%%%%%%%`), `C2 36` shows the load (`KW  0.452`), `C2 39` steps through the counters
//! (`12345 IMP UNITS`, `543 EXP UNITS`, whole kWh).

use std::time::{Duration, Instant};

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use regex::Regex;
use serde::{Deserialize, Serialize};

pub const WRITE: &str = "49535343-8841-43f4-a8d4-ecbe34729bb3";
pub const NOTIFY: &str = "49535343-1e4d-4bd9-ba61-23c647249616";
const ENTER: [u8; 4] = [0x55, 0xBB, 0x01, 0x44];
const KEEPALIVE: [u8; 4] = [0x55, 0xBB, 0x03, 0x42];
const LEAVE: [u8; 4] = [0x55, 0xBB, 0x02, 0x43];
const ENTER_ACK: [u8; 4] = [0x55, 0xCC, 0x01, 0x33];
const KEEPALIVE_ACK: [u8; 4] = [0x55, 0xCC, 0x03, 0x31];
const LEAVE_ACK: [u8; 4] = [0x55, 0xCC, 0x02, 0x32];
const KEY_RESET: [u8; 2] = [0xC2, 0x30];
const KEY_LOAD: [u8; 2] = [0xC2, 0x36];
const KEY_UNITS: [u8; 2] = [0xC2, 0x39];
/// The counters change slowly; reading them takes several key presses.
const UNITS_EVERY: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PowerniKeypadConfig {
    pub mac: String,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn hci0() -> String {
    "hci0".into()
}

/// The LCD lines in a stream of notifications, control answers left out.
pub fn lines(buf: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seg: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        if let Some(f) = buf.get(i..i + 4)
            && [ENTER_ACK, KEEPALIVE_ACK, LEAVE_ACK].iter().any(|a| a == f)
        {
            i += 4;
            continue;
        }
        let Some(block) = buf.get(i..i + 10) else {
            break;
        };
        if let Some(cr) = block[..9].iter().position(|b| *b == 0x0D) {
            // Out of step: continue after the line end.
            seg.clear();
            i += cr + 1;
            continue;
        }
        seg.extend_from_slice(block);
        i += 10;
        if block[9] == 0x0D {
            let text: String = seg[..seg.len() - 1]
                .iter()
                .rev()
                .map(|b| {
                    if *b == b'\r' || *b == b'\n' {
                        ' '
                    } else {
                        char::from(*b)
                    }
                })
                .collect();
            out.push(text);
            seg.clear();
        }
    }
    out
}

/// The first match of `re` in a line, or in a line joined with the one before it.
pub fn find(buf: &[u8], re: &Regex) -> Option<String> {
    let mut prev: Option<String> = None;
    for l in lines(buf) {
        let mut cands = vec![l.clone()];
        if let Some(p) = &prev {
            cands.push(format!("{l} {p}"));
            cands.push(format!("{p} {l}"));
        }
        if let Some(c) = cands.iter().find_map(|c| re.captures(c)) {
            return c.get(1).map(|m| m.as_str().to_owned());
        }
        if !l.contains("%%%%%%%%%") {
            prev = Some(l);
        }
    }
    None
}

struct Patterns {
    reset: Regex,
    load: Regex,
    import: Regex,
    export: Regex,
    step: Regex,
}

impl Patterns {
    fn new() -> Self {
        let re = |p: &str| Regex::new(p).expect("valid pattern");
        Self {
            reset: re(r"(%%%%%%%%%)"),
            load: re(r"KW\s*(-?\d+\.\d+)"),
            import: re(r"(\d+)\s*IMP UNITS"),
            export: re(r"(\d+)\s*EXP UNITS"),
            step: re(r"(\d+\s*EXP UNITS|TEST IMP|\d+\s*IMP UNITS)"),
        }
    }
}

#[derive(Default)]
struct Reading {
    load_kw: Option<f64>,
    import_kwh: Option<f64>,
    export_kwh: Option<f64>,
}

pub struct PowerniKeypad {
    cfg: PowerniKeypadConfig,
    re: Patterns,
    with_response: bool,
    units_at: Option<Instant>,
    import_kwh: Option<f64>,
    export_kwh: Option<f64>,
}

impl PowerniKeypad {
    pub fn new(cfg: PowerniKeypadConfig) -> Self {
        Self {
            cfg,
            re: Patterns::new(),
            with_response: false,
            units_at: None,
            import_kwh: None,
            export_kwh: None,
        }
    }

    #[cfg(target_os = "linux")]
    async fn session(&mut self, units: bool) -> Result<Reading> {
        use crate::nrgkick_ble::bluez::Link;
        let link = Link::open(&self.cfg.adapter, &self.cfg.mac).await.map_err(|e| {
            Error::Connect(format!(
                "{e}; the keypad must be paired once with its PIN (see the setup notes)"
            ))
        })?;
        let r = self.talk(&link, units).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            let _ = self
                .send(&link, &LEAVE, |b| b.windows(4).any(|w| w == LEAVE_ACK))
                .await;
        })
        .await;
        let _ = link.disconnect().await;
        r
    }

    #[cfg(target_os = "linux")]
    async fn send(
        &self,
        link: &crate::nrgkick_ble::bluez::Link,
        cmd: &[u8],
        done: impl Fn(&[u8]) -> bool,
    ) -> Result<Vec<u8>> {
        tokio::time::sleep(Duration::from_millis(250)).await;
        link.exchange_as(WRITE, NOTIFY, cmd.to_vec(), self.with_response, done)
            .await
    }

    #[cfg(target_os = "linux")]
    async fn key(&self, link: &crate::nrgkick_ble::bluez::Link, key: &[u8], re: &Regex) -> Option<String> {
        let b = self.send(link, key, |b| find(b, re).is_some()).await.ok()?;
        find(&b, re)
    }

    #[cfg(target_os = "linux")]
    async fn clear(&self, link: &crate::nrgkick_ble::bluez::Link) {
        let _ = tokio::time::timeout(
            Duration::from_millis(1500),
            self.key(link, &KEY_RESET, &self.re.reset),
        )
        .await;
    }

    #[cfg(target_os = "linux")]
    async fn talk(&mut self, link: &crate::nrgkick_ble::bluez::Link, units: bool) -> Result<Reading> {
        let entered = |b: &[u8]| b.windows(4).any(|w| w == ENTER_ACK);
        if self.send(link, &ENTER, entered).await.is_err() {
            self.with_response = !self.with_response;
            self.send(link, &ENTER, entered)
                .await
                .map_err(|_| Error::Protocol("Power NI: the keypad did not enter transparent mode".into()))?;
        }
        let mut r = Reading::default();
        self.clear(link).await;
        r.load_kw = self
            .key(link, &KEY_LOAD, &self.re.load)
            .await
            .and_then(|v| v.parse().ok());
        if units {
            let _ = self
                .send(link, &KEEPALIVE, |b| b.windows(4).any(|w| w == KEEPALIVE_ACK))
                .await;
            self.clear(link).await;
            r.import_kwh = self
                .key(link, &KEY_UNITS, &self.re.import)
                .await
                .and_then(|v| v.parse().ok());
            for _ in 0..if r.import_kwh.is_some() { 3 } else { 4 } {
                let Some(line) = self.key(link, &KEY_UNITS, &self.re.step).await else {
                    break;
                };
                if let Some(c) = self.re.export.captures(&line) {
                    r.export_kwh = c[1].parse().ok();
                    break;
                }
                if self.re.import.is_match(&line) && r.import_kwh.is_some() {
                    break;
                }
                if let Some(c) = self.re.import.captures(&line) {
                    r.import_kwh = c[1].parse().ok();
                }
            }
        }
        if r.load_kw.is_none() && r.import_kwh.is_none() {
            return Err(Error::Protocol("Power NI: the keypad showed no readings".into()));
        }
        Ok(r)
    }

    #[cfg(not(target_os = "linux"))]
    async fn session(&mut self, _units: bool) -> Result<Reading> {
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }
}

#[async_trait]
impl Driver for PowerniKeypad {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Power NI".into(),
            model: "Keypad+ prepayment meter".into(),
            serial: Some(self.cfg.mac.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "grid".into(),
                kind: AssetKind::Grid,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::EnergyOut),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(300)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let units = self.units_at.is_none_or(|t| t.elapsed() >= UNITS_EVERY);
        let r = self.session(units).await?;
        if r.import_kwh.is_some() {
            self.units_at = Some(Instant::now());
            self.import_kwh = r.import_kwh;
        }
        if r.export_kwh.is_some() {
            self.export_kwh = r.export_kwh;
        }
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(kw) = r.load_kw {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::Power,
                Value::Power(Power::watts(kw * 1000.0)),
                now,
            ));
        }
        if let Some(k) = self.import_kwh {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(k * 1000.0)),
                now,
            ));
        }
        if let Some(k) = self.export_kwh {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::EnergyOut,
                Value::Energy(Energy::wh(k * 1000.0)),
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

    fn lcd(text: &str) -> Vec<u8> {
        let width = if text.len() <= 9 { 9 } else { 19 };
        let mut p: Vec<u8> = format!("{text:<width$}").bytes().rev().collect();
        p.push(b'\r');
        p
    }

    #[test]
    fn display() {
        let re = Patterns::new();
        let mut b = ENTER_ACK.to_vec();
        b.extend(lcd("KW  LOAD"));
        b.extend(lcd("KW  0.452"));
        assert_eq!(find(&b, &re.load).as_deref(), Some("0.452"));
        // A two-line frame: the second line first.
        let mut pair = lcd("IMP UNITS");
        pair.extend(lcd("12345"));
        assert_eq!(find(&pair, &re.import).as_deref(), Some("12345"));
        assert_eq!(find(&lcd("543 EXP UNITS"), &re.export).as_deref(), Some("543"));
        assert_eq!(lines(&lcd("%%%%%%%%%")), vec!["%%%%%%%%%".to_owned()]);
    }
}
