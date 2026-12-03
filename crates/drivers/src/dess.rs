//! Inverters with an Eybond or similar data collector through the DESS Monitor cloud
//! (`https://api.dessmonitor.com/public/`) or SmartESS/ShineMonitor
//! (`https://ios.shinemonitor.com/public/`).
//!
//! Every request is a GET of `<base>?sign=<s>&salt=<ms>[&token=<t>]&action=<a>&<params>`
//! with the parameters form-encoded. The sign-in (`authSource` on DESS Monitor, `auth` on
//! ShineMonitor, with `usr`, `company-key`, `source` and app fields) is signed with
//! SHA-1(salt + SHA-1(password) + the action text) and answers `dat.token`, `dat.secret`
//! and `dat.expire` (seconds); later requests are signed with SHA-1(salt + secret + token +
//! the action text). `err` other than 0 is an error.
//!
//! `queryPlants` lists `dat.plant[].pid`; `webQueryCollectorsEs` (pid, page, pagesize) lists
//! `dat.collector[].pn`; `queryCollectorDevices` (pn) lists `dat.dev[]` with `sn`, `devcode`
//! and `devaddr`; `queryDeviceLastData` (pn, devcode, devaddr, sn) answers `dat[]` with
//! `title`, `val` and `unit`. The titles depend on the collector: PV power appears as a
//! total ("Total PV Power", "Solar total panel power", "DC Input Power", ...) or per input,
//! the state of charge as "Battery SOC", "Battery Capacity", "BMS SOC" and similar, the load
//! as "Load active power" or "AC output active power". Battery power follows from "Battery
//! voltage" and the separate "Battery charging current" and "Battery discharge current".
//! The collectors report no power drawn from or fed into the grid.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use sha1::Digest;

const COMPANY_KEY: &str = "bnrl_frRFjEz8Mkn";

const PV_TOTAL: &[&str] = &[
    "total pv power",
    "solar total panel power",
    "dc input power",
    "dc output power",
    "pv total power",
    "total pv charging power",
];
const PV_PART: &[&str] = &[
    "pv1 charging power",
    "pv1 input power",
    "pv1 power",
    "solar panel 1 power",
    "pv2 charging power",
    "pv2 input power",
    "pv2 power",
    "solar panel 2 power",
    "pv charging power",
    "pv input power",
    "mppt1 input power",
    "mppt2 input power",
    "mppt3 input power",
    "mppt4 input power",
    "dc input 1 power",
    "dc input 2 power",
];
const BAT_V: &[&str] = &["battery voltage"];
const BAT_CHARGE: &[&str] = &["battery charging current"];
const BAT_DISCHARGE: &[&str] = &["battery discharge current", "battery discharging current"];
const SOC: &[&str] = &[
    "battery soc",
    "bms soc",
    "bms lithium battery capacity soc",
    "battery capacity",
    "battery level soc",
    "battery percentage",
];
const LOAD: &[&str] = &[
    "load active power",
    "ac output active power",
    "total output active power",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DessConfig {
    pub username: String,
    pub password: String,
    /// `dessmonitor` or `shinemonitor`.
    #[serde(default = "dess")]
    pub service: String,
    /// Serial number of the inverter; empty takes the first device of the account.
    #[serde(default)]
    pub serial: String,
}

fn dess() -> String {
    "dessmonitor".into()
}

#[derive(Clone, Debug, Default)]
struct Device {
    pn: String,
    sn: String,
    devcode: String,
    devaddr: String,
}

pub struct Dess {
    cfg: DessConfig,
    token: String,
    secret: String,
    expires: i64,
    device: Option<Device>,
}

fn sha1_hex(s: &str) -> String {
    sha1::Sha1::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn text(v: &Json) -> String {
    match v {
        Json::String(s) => s.clone(),
        Json::Null => String::new(),
        other => other.to_string(),
    }
}

/// The action text of a request (signed and sent as it is).
pub fn action_text(action: &str, params: &[(&str, String)]) -> String {
    let mut s = format!("&action={action}");
    for (k, v) in params {
        s.push('&');
        s.push_str(k);
        s.push('=');
        s.extend(url::form_urlencoded::byte_serialize(v.as_bytes()));
    }
    s
}

/// Channel updates from a queryDeviceLastData `dat` list.
pub fn updates(points: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let all: Vec<(String, f64, String)> = points
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let title = p["title"].as_str()?.trim().to_ascii_lowercase();
            let v: f64 = text(&p["val"]).trim().parse().ok()?;
            Some((title, v, p["unit"].as_str().unwrap_or("").trim().to_owned()))
        })
        .collect();
    let watts = |v: f64, unit: &str| {
        if unit.eq_ignore_ascii_case("kw") {
            v * 1000.0
        } else {
            v
        }
    };
    let find = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| all.iter().find(|(t, _, _)| t == n))
            .map(|(_, v, u)| (*v, u.clone()))
    };
    let mut out = Vec::new();
    let pv = find(PV_TOTAL).map(|(v, u)| watts(v, &u)).or_else(|| {
        let parts: Vec<f64> = all
            .iter()
            .filter(|(t, _, _)| PV_PART.contains(&t.as_str()))
            .map(|(_, v, u)| watts(*v, u))
            .collect();
        (!parts.is_empty()).then(|| parts.iter().sum())
    });
    if let Some(w) = pv {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        ));
    }
    if let (Some((v, _)), Some((c, _))) = (find(BAT_V), find(BAT_CHARGE)) {
        let d = find(BAT_DISCHARGE).map_or(0.0, |(d, _)| d);
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Power,
            Value::Power(Power::watts((v * (c - d) * 10.0).round() / 10.0)),
            now,
        ));
    }
    if let Some((s, _)) = find(SOC).filter(|(s, _)| (0.0..=100.0).contains(s)) {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Soc,
            Value::Soc(Soc::percent(s)),
            now,
        ));
    }
    if let Some((v, u)) = find(LOAD) {
        out.push(ChannelUpdate::new(
            "load",
            Channel::Power,
            Value::Power(Power::watts(watts(v, &u))),
            now,
        ));
    }
    out
}

impl Dess {
    pub fn new(cfg: DessConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
            secret: String::new(),
            expires: 0,
            device: None,
        }
    }

    fn shine(&self) -> bool {
        self.cfg.service.trim().eq_ignore_ascii_case("shinemonitor")
    }

    fn base(&self) -> &'static str {
        if self.shine() {
            "https://ios.shinemonitor.com/public/"
        } else {
            "https://api.dessmonitor.com/public/"
        }
    }

    async fn get(&self, cx: &DriverCx, url: String) -> Result<Json> {
        let r = cx.http.send(Request::get(url)).await?;
        r.check()?;
        let v: Json = r.json()?;
        match v["err"].as_i64() {
            Some(0) | None => Ok(v["dat"].clone()),
            Some(e) => Err(Error::Device(format!(
                "DESS: error {e}: {}",
                v["desc"].as_str().unwrap_or("")
            ))),
        }
    }

    async fn sign_in(&mut self, cx: &DriverCx) -> Result<()> {
        let action = if self.shine() { "auth" } else { "authSource" };
        let params = [
            ("usr", self.cfg.username.trim().to_owned()),
            ("company-key", COMPANY_KEY.to_owned()),
            ("source", if self.shine() { "0" } else { "1" }.to_owned()),
            ("_app_client_", "web".to_owned()),
            ("_app_id_", "openhems".to_owned()),
            ("_app_version_", env!("CARGO_PKG_VERSION").to_owned()),
        ];
        let at = action_text(action, &params);
        let salt = cx.now().as_millisecond().to_string();
        let sign = sha1_hex(&format!("{salt}{}{at}", sha1_hex(&self.cfg.password)));
        let d = self
            .get(cx, format!("{}?sign={sign}&salt={salt}{at}", self.base()))
            .await
            .map_err(|e| match e {
                Error::Device(m) => Error::Config(format!("{m} (user name or password)")),
                other => other,
            })?;
        self.token = text(&d["token"]);
        self.secret = text(&d["secret"]);
        self.expires = cx.now().as_second() + d["expire"].as_i64().unwrap_or(3600);
        if self.token.is_empty() || self.secret.is_empty() {
            return Err(Error::Protocol("DESS: no token in the answer".into()));
        }
        Ok(())
    }

    async fn call(&mut self, cx: &DriverCx, action: &str, params: &[(&str, String)]) -> Result<Json> {
        if self.token.is_empty() || cx.now().as_second() > self.expires - 60 {
            self.sign_in(cx).await?;
        }
        let at = action_text(action, params);
        let salt = cx.now().as_millisecond().to_string();
        let sign = sha1_hex(&format!("{salt}{}{}{at}", self.secret, self.token));
        let url = format!("{}?sign={sign}&salt={salt}&token={}{at}", self.base(), self.token);
        self.get(cx, url).await
    }

    async fn discover(&mut self, cx: &DriverCx) -> Result<Device> {
        let plants = self.call(cx, "queryPlants", &[("pagesize", "50".into())]).await?;
        let want = self.cfg.serial.trim().to_owned();
        for p in plants["plant"].as_array().into_iter().flatten() {
            let pid = text(&p["pid"]);
            let c = self
                .call(
                    cx,
                    "webQueryCollectorsEs",
                    &[("pid", pid), ("page", "0".into()), ("pagesize", "50".into())],
                )
                .await?;
            for col in c["collector"].as_array().into_iter().flatten() {
                let pn = text(&col["pn"]);
                let d = self
                    .call(cx, "queryCollectorDevices", &[("pn", pn.clone())])
                    .await?;
                for dev in d["dev"].as_array().into_iter().flatten() {
                    let sn = text(&dev["sn"]);
                    if want.is_empty() || sn == want {
                        return Ok(Device {
                            pn: pn.clone(),
                            sn,
                            devcode: text(&dev["devcode"]),
                            devaddr: text(&dev["devaddr"]),
                        });
                    }
                }
            }
        }
        Err(Error::Config("DESS: no matching device in the account".into()))
    }
}

#[async_trait]
impl Driver for Dess {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "DESS Monitor".into(),
            model: "Inverter (DESS Monitor / SmartESS cloud)".into(),
            serial: (!self.cfg.serial.is_empty()).then(|| self.cfg.serial.clone()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Soc), Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "load".into(),
                    kind: AssetKind::Load,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.device = Some(self.discover(cx).await?);
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.device.is_none() {
            self.device = Some(self.discover(cx).await?);
        }
        let d = self.device.clone().unwrap_or_default();
        let points = self
            .call(
                cx,
                "queryDeviceLastData",
                &[
                    ("pn", d.pn),
                    ("devcode", d.devcode),
                    ("devaddr", d.devaddr),
                    ("sn", d.sn),
                    ("i18n", "en".into()),
                ],
            )
            .await?;
        Ok(updates(&points, cx.now()))
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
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
    use serde_json::json;

    #[test]
    fn titles_and_signing() {
        let p = json!([
            {"title": "PV Charging power", "val": "820", "unit": "W"},
            {"title": "PV2 Charging power", "val": "0.41", "unit": "kW"},
            {"title": "Battery Capacity", "val": "57", "unit": "%"},
            {"title": "AC output active power", "val": "1310", "unit": "W"},
            {"title": "Battery voltage", "val": "52.4", "unit": "V"},
            {"title": "Battery charging current", "val": "0", "unit": "A"},
            {"title": "Battery discharge current", "val": "12", "unit": "A"}
        ]);
        let u = updates(&p, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-1230.0)));
        assert_eq!(u[1].value, Value::Power(Power::watts(-628.8)));
        assert_eq!(u[2].value, Value::Soc(Soc::percent(57.0)));
        assert_eq!(u[3].value, Value::Power(Power::watts(1310.0)));
        let p = json!([{"title": "Total PV Power", "val": "2000", "unit": "W"},
            {"title": "PV1 Power", "val": "1000", "unit": "W"}]);
        assert_eq!(
            updates(&p, jiff::Timestamp::UNIX_EPOCH)[0].value,
            Value::Power(Power::watts(-2000.0))
        );
        assert_eq!(
            action_text("queryCollectorDevices", &[("pn", "W0 1/2".into())]),
            "&action=queryCollectorDevices&pn=W0+1%2F2"
        );
        assert_eq!(sha1_hex("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }
}
