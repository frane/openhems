//! Canadian Solar EP Cube home batteries through the EP Cube cloud (the app's API).
//!
//! The app's sign-in uses a picture puzzle, which openHEMS does not solve; the access token
//! is entered in the settings and sent as bearer token. Clouds: Europe
//! `https://monitoring-eu.epcube.com/api`, Japan `https://monitoring-jp.epcube.com/api`,
//! North America `https://epcube-monitoring.com/app-api`.
//!
//! `GET /device/homeDeviceInfo?sgSn=<gateway serial>` answers `data` with `devId`,
//! `batterySoc` (%) and powers in 0.01 kW: `solarPower`, `gridPower` (positive while
//! drawing), `backUpPower`, `nonBackUpPower`, `evPower`. Battery power follows from the
//! balance (PV + grid - loads, positive while charging).
//!
//! `GET /device/getSwitchMode?devId=` answers the operating mode (`workStatus` 1
//! self-consumption, 2 time of use, 3 backup), the reserves (`selfConsumptioinReserveSoc`,
//! `backupPowerReserveSoc`), `allowChargingXiaGrid` and the time-of-use lists.
//! `POST /device/switchMode` takes the whole set back (day lists as text, `touType` as
//! number, `weatherWatch` and `onlySave` "0"). Backup mode with a reserve of 100 % and grid
//! charging allowed charges from the grid and holds there. For holding, the driver writes
//! self-consumption with the reserve at the present state of charge. Release writes the
//! settings read before the first change back.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EpCubeConfig {
    /// `eu`, `jp` or `us`.
    #[serde(default = "eu")]
    pub region: String,
    /// Serial number of the gateway (21 digits).
    pub sg_sn: String,
    /// Access token of the app.
    pub token: String,
}

fn eu() -> String {
    "eu".into()
}

pub struct EpCube {
    cfg: EpCubeConfig,
    dev_id: String,
    soc: Option<f64>,
    baseline: Option<Map<String, Json>>,
}

fn num(v: Option<&Json>) -> Option<f64> {
    match v? {
        Json::Number(n) => n.as_f64(),
        Json::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Channel updates from a homeDeviceInfo `data` object.
pub fn updates(d: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let w = |k: &str| num(d.get(k)).map(|c| c * 10.0);
    let mut push = |a: &str, c: Channel, v: Value| out.push(ChannelUpdate::new(a, c, v, now));
    let (pv, grid) = (w("solarPower"), w("gridPower"));
    if let Some(p) = pv {
        push("pv", Channel::Power, Value::Power(Power::watts(-p)));
    }
    if let Some(g) = grid {
        push("grid", Channel::Power, Value::Power(Power::watts(g)));
    }
    let loads = ["backUpPower", "nonBackUpPower", "evPower"]
        .iter()
        .map(|k| w(k).unwrap_or(0.0))
        .sum::<f64>();
    if let (Some(p), Some(g)) = (pv, grid) {
        push(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(p + g - loads)),
        );
    }
    if let Some(s) = num(d.get("batterySoc")) {
        push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
    }
    out
}

/// The switchMode body from a getSwitchMode answer with the given changes.
pub fn switch_body(dev_id: &str, read: &Map<String, Json>, changes: &[(&str, &str)]) -> Json {
    let text = |k: &str, d: &str| match read.get(k) {
        Some(Json::String(s)) => s.clone(),
        Some(Json::Number(n)) => n.to_string(),
        _ => d.to_owned(),
    };
    let list = |k: &str| match read.get(k) {
        Some(Json::Array(a)) => Json::Array(
            a.iter()
                .map(|v| match v {
                    Json::String(s) => Json::String(s.clone()),
                    other => Json::String(other.to_string()),
                })
                .collect(),
        ),
        _ => Json::Array(Vec::new()),
    };
    let days = |k: &str, fallback: &str, d: &[&str]| {
        let l = list(k);
        let l = if l.as_array().is_some_and(|a| !a.is_empty()) {
            l
        } else {
            list(fallback)
        };
        if l.as_array().is_some_and(|a| !a.is_empty()) {
            l
        } else {
            Json::Array(d.iter().map(|s| Json::String((*s).into())).collect())
        }
    };
    let mut b = Map::new();
    b.insert("devId".into(), dev_id.into());
    b.insert("workStatus".into(), text("workStatus", "1").into());
    b.insert(
        "allowChargingXiaGrid".into(),
        text("allowChargingXiaGrid", "1").into(),
    );
    b.insert("weatherWatch".into(), "0".into());
    b.insert("onlySave".into(), "0".into());
    b.insert(
        "selfConsumptioinReserveSoc".into(),
        text("selfConsumptioinReserveSoc", "20").into(),
    );
    b.insert(
        "backupPowerReserveSoc".into(),
        text("backupPowerReserveSoc", "100").into(),
    );
    b.insert(
        "touType".into(),
        text("touType", "0").parse::<i64>().unwrap_or(0).into(),
    );
    b.insert(
        "dayLightSavingTime".into(),
        matches!(read.get("dayLightSavingTime"), Some(Json::Bool(true))).into(),
    );
    for k in [
        "peakTimeList",
        "midPeakTimeList",
        "offPeakTimeList",
        "peakTimeListNonWorkDay",
        "midPeakTimeListNonWorkDay",
        "offPeakTimeListNonWorkDay",
        "dayLightPeakTimeList",
        "dayLightMidPeakTimeList",
        "dayLightOffPeakTimeList",
        "dayLightPeakTimeListNonWorkDay",
        "dayLightMidPeakTimeListNonWorkDay",
        "dayLightOffPeakTimeListNonWorkDay",
    ] {
        b.insert(k.into(), list(k));
    }
    b.insert(
        "activeWeek".into(),
        days("activeWeek", "activeWeek", &["1", "2", "3", "4", "5"]),
    );
    b.insert(
        "activeWeekNonWorkDay".into(),
        days("activeWeekNonWorkDay", "activeWeekNonWorkDay", &["6", "7"]),
    );
    b.insert(
        "dayLightActiveWeek".into(),
        days("dayLightActiveWeek", "activeWeek", &["1", "2", "3", "4", "5"]),
    );
    b.insert(
        "dayLightActiveWeekNonWorkDay".into(),
        days(
            "dayLightActiveWeekNonWorkDay",
            "activeWeekNonWorkDay",
            &["6", "7"],
        ),
    );
    for k in ["dynamicChargePrice", "dynamicDischargePrice"] {
        if let Some(p) = num(read.get(k)) {
            b.insert(k.into(), p.into());
        }
    }
    for (k, v) in changes {
        b.insert((*k).into(), (*v).into());
    }
    Json::Object(b)
}

impl EpCube {
    pub fn new(cfg: EpCubeConfig) -> Self {
        Self {
            cfg,
            dev_id: String::new(),
            soc: None,
            baseline: None,
        }
    }

    fn base(&self) -> String {
        match self.cfg.region.trim().to_ascii_lowercase().as_str() {
            "us" | "na" => "https://epcube-monitoring.com/app-api".into(),
            r => format!(
                "https://monitoring-{}.epcube.com/api",
                if r.is_empty() { "eu" } else { r }
            ),
        }
    }

    async fn call(&self, cx: &DriverCx, r: Request) -> Result<Json> {
        let r = cx
            .http
            .send(r.bearer(self.cfg.token.trim()).header("Accept", "*/*"))
            .await?;
        if r.status == 401 || r.status == 403 {
            return Err(Error::Config(
                "EP Cube: the access token was refused; enter a new one from the app".into(),
            ));
        }
        r.check()?;
        let v: Json = r.json()?;
        if let Some(c) = v.get("status").and_then(Json::as_i64)
            && c != 200
            && c != 0
            && v.get("data").is_none()
        {
            return Err(Error::Device(format!(
                "EP Cube: {}",
                v["message"].as_str().unwrap_or("")
            )));
        }
        Ok(v.get("data").cloned().unwrap_or(Json::Null))
    }

    async fn info(&mut self, cx: &DriverCx) -> Result<Json> {
        let url = format!(
            "{}/device/homeDeviceInfo?sgSn={}&dayMonthYearFormat=YYYY-MM-DD",
            self.base(),
            self.cfg.sg_sn.trim()
        );
        let d = self.call(cx, Request::get(url)).await?;
        if let Some(id) = d.get("devId") {
            self.dev_id = id.as_str().map_or_else(|| id.to_string(), str::to_owned);
        }
        self.soc = num(d.get("batterySoc"));
        Ok(d)
    }

    async fn mode(&self, cx: &DriverCx) -> Result<Map<String, Json>> {
        let url = format!("{}/device/getSwitchMode?devId={}", self.base(), self.dev_id);
        match self.call(cx, Request::get(url)).await? {
            Json::Object(m) => Ok(m),
            _ => Err(Error::Protocol("EP Cube: no operating mode in the answer".into())),
        }
    }

    async fn write(&self, cx: &DriverCx, body: &Json) -> Result<()> {
        let url = format!("{}/device/switchMode", self.base());
        self.call(cx, Request::post(url).json(body)).await.map(|_| ())
    }
}

#[async_trait]
impl Driver for EpCube {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Canadian Solar".into(),
            model: "EP Cube (EP Cube cloud)".into(),
            serial: Some(self.cfg.sg_sn.clone()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::Soc),
                        Capability::Accepts(Control::Mode),
                    ],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.info(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self.info(cx).await?;
        Ok(updates(&d, cx.now()))
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (Control::Mode, Value::Text(t)) = (c, v) else {
            return Err(Error::Unsupported(format!("{c} {v:?}")));
        };
        if self.dev_id.is_empty() {
            self.info(cx).await?;
        }
        let read = self.mode(cx).await?;
        let base = self.baseline.get_or_insert_with(|| read.clone()).clone();
        let reserve = self.soc.map_or(100.0, |s| s.ceil().clamp(0.0, 100.0)).to_string();
        let body = match t.as_str() {
            "charge" => switch_body(
                &self.dev_id,
                &base,
                &[
                    ("workStatus", "3"),
                    ("backupPowerReserveSoc", "100"),
                    ("allowChargingXiaGrid", "1"),
                ],
            ),
            "hold" => switch_body(
                &self.dev_id,
                &base,
                &[
                    ("workStatus", "1"),
                    ("selfConsumptioinReserveSoc", reserve.as_str()),
                ],
            ),
            "self_consumption" => switch_body(&self.dev_id, &base, &[("workStatus", "1")]),
            m => return Err(Error::Unsupported(format!("mode {m}"))),
        };
        self.write(cx, &body).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if let Some(b) = self.baseline.take() {
            self.write(cx, &switch_body(&self.dev_id, &b, &[])).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_and_writes() {
        let d = json!({"devId": 77, "solarPower": 320, "gridPower": -17, "backUpPower": 50,
            "nonBackUpPower": 20, "evPower": 0, "batterySoc": 64});
        let u = updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-3200.0)));
        assert_eq!(u[1].value, Value::Power(Power::watts(-170.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(2330.0)));
        assert_eq!(u[3].value, Value::Soc(Soc::percent(64.0)));
        let read = json!({"workStatus": "2", "touType": 0, "activeWeek": [1, 2, 3, 4, 5],
            "peakTimeList": ["17:00_20:00_0.40"], "selfConsumptioinReserveSoc": "10"});
        let b = switch_body("77", read.as_object().unwrap(), &[("workStatus", "3")]);
        assert_eq!(b["workStatus"], "3");
        assert_eq!(b["touType"], 0);
        assert_eq!(b["activeWeek"][0], "1");
        assert_eq!(b["dayLightActiveWeek"][4], "5");
        assert_eq!(b["peakTimeList"][0], "17:00_20:00_0.40");
        assert_eq!(b["weatherWatch"], "0");
        assert_eq!(b["selfConsumptioinReserveSoc"], "10");
    }
}
