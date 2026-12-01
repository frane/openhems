//! KACO blueplanet hybrid NH3 through its Wi-Fi stick.
//!
//! The stick offers Modbus TCP (unit 3) for measurements, but refuses writes to the
//! battery working mode. Those go as raw Modbus RTU frames through the stick's debug
//! endpoint on its local HTTP server (port 8484). Charging from the grid also needs the
//! stick's schedule to allow grid power (`Pin`), which is changed through the same server.
//! The schedule found at the first control is kept and written back on release.

use async_trait::async_trait;
use openhems_driver::modbus::{Bus, crc16_modbus};
use openhems_driver::profile::{Profile, ProfileDriver};
use openhems_driver::{ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, Capability, Channel, Control, Value};
use openhems_units::Energy;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Modbus RTU unit of the inverter behind the stick.
const UNIT: u8 = 3;
/// Holding register of the battery working mode (41104).
const MODE: u16 = 1103;
/// Holding register of the battery power in custom mode, W, negative charges (41153).
const SETPOINT: u16 = 1152;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
enum WorkMode {
    /// The inverter's own self-consumption.
    Normal = 2,
    /// Keeps the battery's energy in reserve: no discharging.
    Reserve = 3,
    /// Follows the power in [`SETPOINT`].
    Custom = 4,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KacoNh3Config {
    pub host: String,
    /// Battery 1 or 2 (second battery stack on its own BMS).
    #[serde(default = "one")]
    pub battery: u8,
    /// Serial number of the inverter: enables battery energy counters.
    #[serde(default)]
    pub serial: Option<String>,
    /// Grid power the stick's schedule allows while we control the battery, W.
    #[serde(default = "charge_w")]
    pub charge_w: f64,
}

fn one() -> u8 {
    1
}

fn charge_w() -> f64 {
    5000.0
}

/// One Modbus RTU "write single register" frame as the debug endpoint takes it.
pub fn frame(register: u16, value: i16) -> String {
    let mut b = vec![UNIT, 6];
    b.extend_from_slice(&register.to_be_bytes());
    b.extend_from_slice(&value.to_be_bytes());
    let crc = crc16_modbus(&b);
    b.extend_from_slice(&crc.to_le_bytes());
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The measurement profile, pointed at the chosen battery.
fn profile(battery: u8) -> Result<Profile> {
    let text = crate::MODBUS_PROFILES
        .iter()
        .find(|(id, _)| *id == "kaco-nh3")
        .map(|(_, t)| *t)
        .ok_or_else(|| Error::Config("profile kaco-nh3 missing".into()))?;
    let text = if battery == 2 {
        text.replace("address = 1618", "address = 1751")
            .replace("address = 1621", "address = 1754")
    } else {
        text.to_owned()
    };
    Profile::parse(&text).map_err(|e| Error::Config(e.to_string()))
}

pub struct KacoNh3 {
    cfg: KacoNh3Config,
    inner: ProfileDriver,
    /// The stick's schedule as found before our first change.
    schedule: Option<serde_json::Value>,
    /// Whether our grid allowance is in the schedule now.
    allowance: Option<f64>,
}

impl KacoNh3 {
    pub fn new(cfg: KacoNh3Config, bus: Box<dyn Bus>) -> Result<Self> {
        let inner = ProfileDriver::new(profile(cfg.battery)?, bus, Some(UNIT));
        Ok(Self {
            cfg,
            inner,
            schedule: None,
            allowance: None,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}:8484{path}", self.cfg.host)
    }

    async fn debug_write(&mut self, cx: &DriverCx, register: u16, value: i16) -> Result<()> {
        let data = frame(register, value);
        tracing::debug!(register, value, frame = %data, "kaco nh3: debug write");
        let r = cx
            .http
            .send(
                Request::post(self.url("/fdbg.cgi"))
                    .json(&serde_json::json!({ "data": data }))
                    .timeout(Duration::from_secs(20)),
            )
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        if !r.is_success() {
            return Err(Error::Device(format!("debug write refused: HTTP {}", r.status)));
        }
        Ok(())
    }

    async fn mode(&mut self, cx: &DriverCx, m: WorkMode) -> Result<()> {
        self.debug_write(cx, MODE, m as i16).await
    }

    async fn read_schedule(&mut self, cx: &DriverCx) -> Result<serde_json::Value> {
        let r = cx
            .http
            .send(Request::get(self.url("/getdefine.cgi")).timeout(Duration::from_secs(20)))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let v: serde_json::Value = r.json().map_err(|e| Error::Protocol(e.to_string()))?;
        if v.get("Pin").is_none() {
            return Err(Error::Protocol("stick schedule has no Pin field".into()));
        }
        Ok(v)
    }

    async fn write_schedule(&mut self, cx: &DriverCx, schedule: &serde_json::Value) -> Result<()> {
        let r = cx
            .http
            .send(
                Request::post(self.url("/setting.cgi"))
                    .json(&serde_json::json!({
                        "value": schedule,
                        "device": 4,
                        "action": "setdefine",
                    }))
                    .timeout(Duration::from_secs(20)),
            )
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        if !r.is_success() {
            return Err(Error::Device(format!("schedule refused: HTTP {}", r.status)));
        }
        Ok(())
    }

    /// Lets the schedule take `w` from the grid for charging.
    async fn allow_grid(&mut self, cx: &DriverCx, w: f64) -> Result<()> {
        let w = w.round().max(0.0);
        if self.allowance == Some(w) {
            return Ok(());
        }
        let mut s = self.read_schedule(cx).await?;
        if self.schedule.is_none() {
            self.schedule = Some(s.clone());
        }
        s["Pin"] = serde_json::json!(w as i64);
        self.write_schedule(cx, &s).await?;
        self.allowance = Some(w);
        Ok(())
    }

    async fn energy(&mut self, cx: &DriverCx) -> Vec<ChannelUpdate> {
        let Some(sn) = self.cfg.serial.as_deref().filter(|s| !s.is_empty()) else {
            return Vec::new();
        };
        let r = cx
            .http
            .send(Request::get(self.url("/getdevdata.cgi")).query(&[("device", "4"), ("sn", sn)]))
            .await;
        let Ok(v) = r.and_then(|r| r.json::<serde_json::Value>()) else {
            tracing::debug!("kaco nh3: battery counters unavailable");
            return Vec::new();
        };
        let now = cx.now();
        let kwh = |k: &str| v.get(k).and_then(serde_json::Value::as_f64).map(|x| x / 10.0);
        let mut out = Vec::new();
        if let Some(x) = kwh("ebi") {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::EnergyIn,
                Value::Energy(Energy::kwh(x)),
                now,
            ));
        }
        if let Some(x) = kwh("ebo") {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::EnergyOut,
                Value::Energy(Energy::kwh(x)),
                now,
            ));
        }
        out
    }
}

#[async_trait]
impl Driver for KacoNh3 {
    fn describe(&self) -> DeviceDescription {
        let mut d = self.inner.describe();
        if let Some(b) = d.assets.iter_mut().find(|a| a.key == "battery") {
            for c in [Control::PowerSetpoint, Control::Mode] {
                b.capabilities.push(Capability::Accepts(c));
            }
            if self.cfg.serial.is_some() {
                b.capabilities.push(Capability::Reads(Channel::EnergyIn));
                b.capabilities.push(Capability::Reads(Channel::EnergyOut));
            }
        }
        d
    }

    fn poll_interval(&self) -> Duration {
        self.inner.poll_interval()
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.inner.connect(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let mut out = self.inner.poll(cx).await?;
        out.extend(self.energy(cx).await);
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if asset != "battery" {
            return self.inner.apply(cx, asset, control, value).await;
        }
        match control {
            Control::Mode => {
                match value {
                    Value::Text(t) if t == "self_consumption" => {
                        self.mode(cx, WorkMode::Normal).await?;
                        self.restore(cx).await?;
                    }
                    Value::Text(t) if t == "hold" => {
                        self.allow_grid(cx, self.cfg.charge_w).await?;
                        self.mode(cx, WorkMode::Reserve).await?;
                    }
                    Value::Text(t) if t == "charge" => {
                        self.allow_grid(cx, self.cfg.charge_w).await?;
                        self.mode(cx, WorkMode::Custom).await?;
                        self.debug_write(cx, SETPOINT, -(self.cfg.charge_w.round() as i16))
                            .await?;
                    }
                    _ => return Err(Error::Unsupported(format!("mode {value}"))),
                }
                Ok(outcome(value, None, 0.0))
            }
            Control::PowerSetpoint => {
                let w = value
                    .as_power()
                    .ok_or_else(|| Error::Unsupported(format!("{value}")))?
                    .w();
                let w = w.clamp(-f64::from(i16::MAX), f64::from(i16::MAX));
                self.allow_grid(cx, w.max(self.cfg.charge_w)).await?;
                self.mode(cx, WorkMode::Custom).await?;
                // The inverter counts charging negative.
                self.debug_write(cx, SETPOINT, -(w.round() as i16)).await?;
                Ok(outcome(value, None, 50.0))
            }
            _ => Err(Error::Unsupported(format!("{asset}: {control}"))),
        }
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.allowance.is_none() && self.schedule.is_none() {
            return self.inner.release(cx).await;
        }
        self.mode(cx, WorkMode::Normal).await?;
        self.restore(cx).await?;
        self.inner.release(cx).await
    }
}

impl KacoNh3 {
    async fn restore(&mut self, cx: &DriverCx) -> Result<()> {
        if let Some(s) = self.schedule.take() {
            self.write_schedule(cx, &s).await?;
        }
        self.allowance = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_driver::modbus::Bank;
    use openhems_http::{Response, ScriptedHttp};
    use openhems_units::Power;
    use std::sync::Arc;

    #[test]
    fn frames_carry_the_rtu_checksum() {
        assert_eq!(frame(MODE, 2), "0306044f0002390e");
        assert_eq!(frame(MODE, 3), "0306044f0003f8ce");
        assert_eq!(frame(MODE, 4), "0306044f0004b90c");
        assert_eq!(frame(SETPOINT, 0), "03060480000088f0");
        assert_eq!(frame(SETPOINT, -5000), "03060480ec78c412");
    }

    #[test]
    fn config_from_the_settings_form() {
        let c: crate::DriverConfig = serde_json::from_value(serde_json::json!({
            "driver": "kaco_nh3", "host": "10.0.0.9", "battery": 2, "charge_w": 4000
        }))
        .unwrap();
        let crate::DriverConfig::KacoNh3 { cfg } = c else {
            panic!("{c:?}")
        };
        assert_eq!((cfg.battery, cfg.charge_w), (2, 4000.0));
        let t = toml::to_string(&crate::DriverConfig::KacoNh3 { cfg }).unwrap();
        assert!(toml::from_str::<crate::DriverConfig>(&t).is_ok(), "{t}");
        assert!(profile(2).unwrap().read.iter().any(|r| r.reg.address == 1754));
    }

    #[tokio::test]
    async fn charges_and_restores_the_schedule() {
        struct C;
        impl openhems_driver::Clock for C {
            fn now(&self) -> jiff::Timestamp {
                "2026-12-01T10:00:00Z".parse().unwrap()
            }
        }
        let http = Arc::new(ScriptedHttp::new());
        http.on("getdefine.cgi", Response::ok(r#"{"Pin":0,"Time":"0000-2359"}"#));
        for _ in 0..2 {
            http.on("setting.cgi", Response::ok("{}"));
        }
        for _ in 0..3 {
            http.on("fdbg.cgi", Response::ok("{}"));
        }
        let cx = DriverCx::new(Arc::new(C), http.clone());
        let bank = Bank::new();
        let mut d = KacoNh3::new(
            KacoNh3Config {
                host: "10.0.0.9".into(),
                battery: 1,
                serial: None,
                charge_w: 4000.0,
            },
            Box::new(bank.client()),
        )
        .unwrap();
        assert!(d.describe().assets.iter().any(|a| {
            a.key == "battery"
                && a.capabilities
                    .contains(&Capability::Accepts(Control::PowerSetpoint))
        }));

        let r = d
            .apply(
                &cx,
                "battery",
                Control::PowerSetpoint,
                &Value::Power(Power::watts(3000.0)),
            )
            .await
            .unwrap();
        assert!(r.is_applied());
        let bodies: Vec<String> = http
            .sent()
            .iter()
            .filter_map(|q| q.body.as_ref().map(|b| String::from_utf8_lossy(b).into_owned()))
            .collect();
        assert!(bodies[0].contains(r#""Pin":4000"#), "{bodies:?}");
        assert!(bodies[0].contains(r#""Time":"0000-2359""#));
        assert!(bodies[1].contains(&frame(MODE, 4)));
        assert!(bodies[2].contains(&frame(SETPOINT, -3000)));

        d.release(&cx).await.unwrap();
        let bodies: Vec<String> = http
            .sent()
            .iter()
            .filter_map(|q| q.body.as_ref().map(|b| String::from_utf8_lossy(b).into_owned()))
            .collect();
        assert!(bodies[3].contains(&frame(MODE, 2)));
        assert!(bodies[4].contains(r#""Pin":0"#), "{bodies:?}");
    }
}
