//! Wallbox Pulsar chargers through their Bluetooth API ("BAPI"), directly over BLE (Linux
//! with BlueZ) or through an ESP32 Wallbox BLE gateway on the network.
//!
//! BLE: service `331a36f5-2459-45ea-9d95-6142f0c4b307`; requests go to
//! `a9da6040-0823-4995-94ec-9ce41ca28833` (write with response), answers come as
//! notifications of `a73e9a10-628f-4494-a099-12efaf72258f`. The link is bonded Just Works;
//! reading the protected characteristic `75a9f022-af03-4e41-b4bc-9de90a47d50b` makes the
//! stack encrypt it. The charger takes one BLE connection at a time.
//!
//! A request is `EaE`, the length of the JSON (one byte below 256, else 0, the length in
//! ASCII digits and 0), the JSON `{"met":..,"par":..,"id":..}` and the low byte of the sum
//! of all bytes before it. The answer is plain JSON over several notifications, the result
//! under `r`. `r_dat` answers `st` (status), `cp` (charging power, kW) and `cur`; `r_sta`
//! `charger_status`; `w_mxI` with a plain number sets the maximum current (A).
//!
//! Gateway: `GET /api/charger` answers `status.r` (the `r_dat` result), `GET /api/status`
//! `car_connected`; `GET /api/command?action=current|start|stop&value=..&owner=..&wait=..`
//! sends commands. Basic authentication when a password is set.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Current, Power};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

pub const WRITE: &str = "a9da6040-0823-4995-94ec-9ce41ca28833";
pub const NOTIFY: &str = "a73e9a10-628f-4494-a099-12efaf72258f";
pub const PROTECTED: &str = "75a9f022-af03-4e41-b4bc-9de90a47d50b";

/// Status codes with a vehicle plugged in.
const PLUGGED: [i64; 10] = [1, 2, 3, 4, 5, 8, 15, 19, 20, 21];

/// A framed request.
pub fn frame(met: &str, par: &str, id: u32) -> Vec<u8> {
    let json = format!(r#"{{"met":"{met}","par":{par},"id":{id}}}"#);
    let mut out = b"EaE".to_vec();
    let n = json.len();
    if n < 256 {
        out.push(n as u8);
    } else {
        out.push(0);
        out.extend_from_slice(n.to_string().as_bytes());
        out.push(0);
    }
    out.extend_from_slice(json.as_bytes());
    let sum = out.iter().fold(0u32, |s, b| s + u32::from(*b));
    out.push((sum & 0xFF) as u8);
    out
}

/// Length of the first complete JSON object in `buf` (from its first `{`).
pub fn complete(buf: &[u8]) -> Option<(usize, usize)> {
    let start = buf.iter().position(|b| *b == b'{')?;
    let (mut depth, mut string, mut escape) = (0i32, false, false);
    for (i, b) in buf.iter().enumerate().skip(start) {
        if escape {
            escape = false;
            continue;
        }
        match b {
            b'\\' if string => escape = true,
            b'"' => string = !string,
            b'{' if !string => depth += 1,
            b'}' if !string => {
                depth -= 1;
                if depth == 0 {
                    return Some((start, i + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// Channel updates from an `r_dat` result and the realtime status code (when known).
pub fn updates(dat: &Json, realtime: Option<i64>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
    if let Some(kw) = dat.get("cp").and_then(Json::as_f64) {
        push(Channel::Power, Value::Power(Power::watts(kw * 1000.0)));
    }
    let st = dat.get("st").and_then(Json::as_i64);
    if let Some(code) = realtime.or(st) {
        push(Channel::VehicleConnected, Value::Bool(PLUGGED.contains(&code)));
        push(Channel::Status, Value::Text(code.to_string()));
    }
    if let Some(s) = st {
        push(Channel::Active, Value::Bool(s == 1));
    }
    out
}

fn amps_of(v: &Value) -> Option<i64> {
    v.as_current().map(|a| a.a().round() as i64)
}

fn describe(model: &str, switch: bool) -> DeviceDescription {
    let mut caps = vec![
        Capability::Reads(Channel::Power),
        Capability::Reads(Channel::VehicleConnected),
        Capability::Reads(Channel::Active),
        Capability::Accepts(Control::CurrentLimit),
    ];
    if switch {
        caps.push(Capability::Accepts(Control::Switch));
    }
    DeviceDescription {
        vendor: "Wallbox".into(),
        model: model.into(),
        serial: None,
        firmware: None,
        assets: vec![AssetDescription {
            key: "charger".into(),
            kind: AssetKind::Wallbox,
            capabilities: caps,
        }],
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WallboxBleConfig {
    pub mac: String,
    #[serde(default = "hci0")]
    pub adapter: String,
}

fn hci0() -> String {
    "hci0".into()
}

pub struct WallboxBle {
    cfg: WallboxBleConfig,
    #[cfg(target_os = "linux")]
    link: Option<crate::nrgkick_ble::bluez::Link>,
    id: u32,
}

impl WallboxBle {
    pub fn new(cfg: WallboxBleConfig) -> Self {
        Self {
            cfg,
            #[cfg(target_os = "linux")]
            link: None,
            id: 0,
        }
    }

    #[cfg(not(target_os = "linux"))]
    async fn request(&mut self, _met: &str, _par: &str) -> Result<Json> {
        let _ = (&self.cfg, self.id);
        Err(Error::Unsupported("Bluetooth needs Linux with BlueZ".into()))
    }

    #[cfg(target_os = "linux")]
    async fn request(&mut self, met: &str, par: &str) -> Result<Json> {
        if self.link.as_ref().is_none() {
            let l = crate::nrgkick_ble::bluez::Link::open(self.cfg.adapter.trim(), &self.cfg.mac).await?;
            // Encrypts the link; an error here only means the bond already holds.
            let _ = l.read(PROTECTED).await;
            self.link = Some(l);
        }
        self.id = self.id.wrapping_add(1) % 1000;
        let link = self.link.as_ref().expect("opened");
        let r = link
            .exchange_as(WRITE, NOTIFY, frame(met, par, self.id), true, |b| {
                complete(b).is_some()
            })
            .await;
        let bytes = match r {
            Ok(b) => b,
            Err(e) => {
                if !link.connected().await {
                    self.link = None;
                }
                return Err(e);
            }
        };
        let (a, b) = complete(&bytes).ok_or_else(|| Error::Protocol("Wallbox: incomplete answer".into()))?;
        let v: Json = serde_json::from_slice(&bytes[a..b]).map_err(|e| Error::Protocol(e.to_string()))?;
        if let Some(e) = v.get("error") {
            return Err(Error::Device(format!("Wallbox {met}: {e}")));
        }
        Ok(v.get("r").cloned().unwrap_or(v))
    }
}

#[async_trait]
impl Driver for WallboxBle {
    fn describe(&self) -> DeviceDescription {
        describe("Pulsar (Bluetooth)", false)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.request("r_dat", "null").await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let dat = self.request("r_dat", "null").await?;
        let rt = self
            .request("r_sta", "null")
            .await
            .ok()
            .and_then(|v| v.get("charger_status").and_then(Json::as_i64));
        Ok(updates(&dat, rt, cx.now()))
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (Control::CurrentLimit, Some(a)) = (c, amps_of(v)) else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        // The charger has no current below 6 A; stopping over BLE is not documented.
        let a = a.clamp(6, 80);
        self.request("w_mxI", &a.to_string()).await?;
        Ok(ApplyOutcome::Applied {
            read_back: Some(Value::Current(Current::amps(a as f64))),
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            self.link = None;
        }
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(15)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WallboxGatewayConfig {
    pub host: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

pub struct WallboxGateway {
    cfg: WallboxGatewayConfig,
}

impl WallboxGateway {
    pub fn new(cfg: WallboxGatewayConfig) -> Self {
        Self { cfg }
    }

    fn get(&self, path: &str) -> Request {
        let h = self.cfg.host.trim().trim_end_matches('/');
        let base = if h.starts_with("http") {
            h.to_owned()
        } else {
            format!("http://{h}")
        };
        let r = Request::get(format!("{base}{path}"));
        match self.cfg.password.as_deref().filter(|p| !p.is_empty()) {
            Some(p) => r.basic(self.cfg.username.as_deref().unwrap_or("admin"), p),
            None => r,
        }
    }

    async fn json(&self, cx: &DriverCx, path: &str) -> Result<Json> {
        let r = cx.http.send(self.get(path)).await?;
        r.check()?;
        Ok(r.json()?)
    }

    async fn command(&self, cx: &DriverCx, action: &str, value: Option<i64>) -> Result<()> {
        let v = value.map(|v| v.to_string());
        let mut q = vec![("action", action), ("owner", "integration"), ("wait", "5000")];
        if let Some(v) = &v {
            q.push(("value", v.as_str()));
        }
        let r = cx
            .http
            .send(self.get("/api/command").query(&q).timeout(Duration::from_secs(9)))
            .await?;
        r.check()?;
        Ok(())
    }
}

#[async_trait]
impl Driver for WallboxGateway {
    fn describe(&self) -> DeviceDescription {
        describe("Pulsar (ESP32 BLE gateway)", true)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.json(cx, "/api/status").await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let ch = self.json(cx, "/api/charger").await?;
        let st = self.json(cx, "/api/status").await?;
        let dat = ch.pointer("/status/r").cloned().unwrap_or(Json::Null);
        let now = cx.now();
        let mut out = updates(&dat, None, now);
        if let Some(c) = st.get("car_connected").and_then(Json::as_bool) {
            out.retain(|u| u.channel != Channel::VehicleConnected);
            out.push(ChannelUpdate::new(
                "charger",
                Channel::VehicleConnected,
                Value::Bool(c),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        match c {
            Control::Switch => {
                let on = v.as_bool().unwrap_or(false);
                self.command(cx, if on { "start" } else { "stop" }, None).await?;
                Ok(ApplyOutcome::Applied { read_back: None })
            }
            Control::CurrentLimit => {
                let a = amps_of(v).unwrap_or(0);
                if a < 6 {
                    self.command(cx, "stop", None).await?;
                    return Ok(ApplyOutcome::Applied { read_back: None });
                }
                self.command(cx, "current", Some(a)).await?;
                Ok(ApplyOutcome::Applied {
                    read_back: Some(Value::Current(Current::amps(a as f64))),
                })
            }
            c => Err(Error::Unsupported(format!("{c}"))),
        }
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_answers() {
        let f = frame("r_dat", "null", 1);
        let json = br#"{"met":"r_dat","par":null,"id":1}"#;
        assert_eq!(&f[..3], b"EaE");
        assert_eq!(f[3] as usize, json.len());
        assert_eq!(&f[4..4 + json.len()], json);
        let sum: u32 = f[..f.len() - 1].iter().map(|b| u32::from(*b)).sum();
        assert_eq!(*f.last().unwrap(), (sum & 0xFF) as u8);
        let long = frame("w_sch", &format!("\"{}\"", "0".repeat(300)), 2);
        assert_eq!(long[3], 0);
        assert!(long[4..].starts_with(b"33"));

        let ans = br#"xx{"met":"r_dat","r":{"st":1,"cp":7.4,"cur":32,"s":"a}b"},"id":1}"#;
        let (a, b) = complete(ans).unwrap();
        assert_eq!(a, 2);
        assert_eq!(b, ans.len());
        assert!(complete(br#"{"r":{"st":1"#).is_none());

        let v: Json = serde_json::from_slice(&ans[a..b]).unwrap();
        let u = updates(&v["r"], None, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(7400.0)));
        assert_eq!(u[1].value, Value::Bool(true));
        // OCPP-locked: basic status 6, realtime 19 (car connected).
        let u = updates(
            &serde_json::json!({"st": 6, "cp": 0}),
            Some(19),
            jiff::Timestamp::UNIX_EPOCH,
        );
        assert_eq!(u[1].value, Value::Bool(true));
        assert_eq!(u[3].value, Value::Bool(false));
    }
}
