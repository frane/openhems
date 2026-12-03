//! SAJ inverters and H1 storage through the eSolar web portal (`fop.saj-electric.com`;
//! resellers such as Greenheiss run the same portal under their own host).
//!
//! `POST https://<host>/saj/login` as a form (`lang`, `username`, `password`,
//! `rememberMe`) sets the session cookies. Form posts with `X-Requested-With:
//! XMLHttpRequest` then answer JSON: `monitor/site/getUserPlantList` lists
//! `plantList[].plantuid`; `monitor/site/getPlantDetailInfo` (`plantuid`, `clientDate`)
//! answers `plantDetail.nowPower` (W) and `plantDetail.snList`;
//! `cloudMonitor/device/findDevicePageList` lists `list[] {devicesn, type}` (2 battery);
//! `monitor/site/getStoreOrAcDevicePowerInfo?devicesn=<sn>` answers `storeDevicePower`
//! with `batEnergyPercent` (%), `batteryPower` and `gridPower` (W) and their directions:
//! `batteryDirection` 1 discharging, -1 charging, 0 standby; `gridDirection` 1 exporting,
//! -1 importing.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SajEsolarConfig {
    pub username: String,
    pub password: String,
    /// Plant UID; the first plant of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
    /// Portal host and path.
    #[serde(default = "server")]
    pub server: String,
}

fn server() -> String {
    "fop.saj-electric.com/saj".into()
}

/// Signed battery (W, positive while charging) and grid (W, positive while importing)
/// power from `storeDevicePower`.
pub fn storage(s: &Json) -> (Option<f64>, Option<f64>) {
    let n = |k: &str| s.get(k).and_then(crate::vehicles::num);
    let signed = |p: Option<f64>, d: Option<f64>| match (p, d) {
        (Some(_), Some(0.0)) => Some(0.0),
        (Some(p), Some(d)) => Some(-p.abs() * d.signum()),
        _ => None,
    };
    let bat = signed(n("batteryPower"), n("batteryDirection"));
    let grid = signed(n("gridPower"), n("gridDirection"));
    (bat, grid)
}

fn cookies(r: &Response) -> Vec<String> {
    r.headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .filter_map(|(_, v)| v.split(';').next().map(|c| c.trim().to_owned()))
        .filter(|c| c.contains('='))
        .collect()
}

pub struct SajEsolar {
    cfg: SajEsolarConfig,
    cookie: Option<String>,
    plant: Option<String>,
    battery_sn: Option<String>,
}

impl SajEsolar {
    pub fn new(cfg: SajEsolarConfig) -> Self {
        Self {
            cfg,
            cookie: None,
            plant: None,
            battery_sn: None,
        }
    }

    fn base(&self) -> String {
        format!("https://{}", self.cfg.server.trim().trim_end_matches('/'))
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let mut jar = vec![
            "org.springframework.web.servlet.i18n.CookieLocaleResolver.LOCALE=en".to_owned(),
            "op_esolar_lang=en".to_owned(),
        ];
        let r = cx
            .http
            .send(
                Request::post(format!("{}/login", self.base()))
                    .no_redirect()
                    .header("Cookie", jar.join("; "))
                    .form(&[
                        ("lang", "en"),
                        ("username", self.cfg.username.trim()),
                        ("password", &self.cfg.password),
                        ("rememberMe", "true"),
                    ]),
            )
            .await?;
        if r.status >= 400 {
            return Err(Error::Device(format!(
                "eSolar sign-in failed (HTTP {})",
                r.status
            )));
        }
        jar.extend(cookies(&r));
        let c = jar.join("; ");
        self.cookie = Some(c.clone());
        Ok(c)
    }

    async fn post(&mut self, cx: &DriverCx, path: &str, form: &[(&str, &str)]) -> Result<Json> {
        for attempt in 0..2 {
            let c = match self.cookie.clone() {
                Some(c) => c,
                None => self.login(cx).await?,
            };
            let r = cx
                .http
                .send(
                    Request::post(format!("{}/{path}", self.base()))
                        .no_redirect()
                        .header("Cookie", c)
                        .header("X-Requested-With", "XMLHttpRequest")
                        .header("Accept", "application/json, text/javascript, */*; q=0.01")
                        .form(form),
                )
                .await?;
            // An ended session answers with the login page or a redirect to it.
            let json = r.is_success() && r.body.first().is_some_and(|b| *b == b'{' || *b == b'[');
            if !json && attempt == 0 {
                self.cookie = None;
                continue;
            }
            return Ok(r.json()?);
        }
        Err(Error::Device("eSolar session refused".into()))
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(p) = &self.plant {
            return Ok(p.clone());
        }
        let today = cx.now().strftime("%Y-%m-%d").to_string();
        let p = match self
            .cfg
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) => p.to_owned(),
            None => self
                .post(
                    cx,
                    "monitor/site/getUserPlantList",
                    &[
                        ("pageNo", ""),
                        ("pageSize", ""),
                        ("clientDate", &today),
                        ("selectInputType", "1"),
                    ],
                )
                .await?
                .pointer("/plantList/0/plantuid")
                .and_then(Json::as_str)
                .map(str::to_owned)
                .ok_or_else(|| Error::Config("no plant in the eSolar account".into()))?,
        };
        let list = self
            .post(
                cx,
                "cloudMonitor/device/findDevicePageList",
                &[("plantuid", &p), ("orderName", "1"), ("orderType", "2")],
            )
            .await
            .unwrap_or(Json::Null);
        self.battery_sn = list
            .get("list")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .find(|d| d.get("type").and_then(Json::as_i64) == Some(2))
            .and_then(|d| d.get("devicesn").and_then(Json::as_str))
            .map(str::to_owned);
        self.plant = Some(p.clone());
        Ok(p)
    }
}

#[async_trait]
impl Driver for SajEsolar {
    fn describe(&self) -> DeviceDescription {
        let mut assets = vec![AssetDescription {
            key: "pv".into(),
            kind: AssetKind::Pv,
            capabilities: vec![Capability::Reads(Channel::Power)],
        }];
        if self.battery_sn.is_some() {
            assets.push(AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            });
            assets.push(AssetDescription {
                key: "grid".into(),
                kind: AssetKind::Grid,
                capabilities: vec![Capability::Reads(Channel::Power)],
            });
        }
        DeviceDescription {
            vendor: "SAJ".into(),
            model: "eSolar portal (cloud)".into(),
            serial: self.plant.clone(),
            firmware: None,
            assets,
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(300)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.find(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let plant = self.find(cx).await?;
        let today = cx.now().strftime("%Y-%m-%d").to_string();
        let d = self
            .post(
                cx,
                "monitor/site/getPlantDetailInfo",
                &[("plantuid", &plant), ("clientDate", &today)],
            )
            .await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(w) = d.pointer("/plantDetail/nowPower").and_then(crate::vehicles::num) {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-w.abs())),
                now,
            ));
        }
        if let Some(sn) = self.battery_sn.clone() {
            let ms = now.as_millisecond().to_string();
            let s = self
                .post(
                    cx,
                    &format!("monitor/site/getStoreOrAcDevicePowerInfo?plantuid=&devicesn={sn}&_={ms}"),
                    &[],
                )
                .await?;
            let st = s.get("storeDevicePower").cloned().unwrap_or(Json::Null);
            let (bat, grid) = storage(&st);
            if let Some(w) = bat {
                out.push(ChannelUpdate::new(
                    "battery",
                    Channel::Power,
                    Value::Power(Power::watts(w)),
                    now,
                ));
            }
            if let Some(p) = st.get("batEnergyPercent").and_then(crate::vehicles::num) {
                out.push(ChannelUpdate::new(
                    "battery",
                    Channel::Soc,
                    Value::Soc(Soc::percent(p)),
                    now,
                ));
            }
            if let Some(w) = grid {
                out.push(ChannelUpdate::new(
                    "grid",
                    Channel::Power,
                    Value::Power(Power::watts(w)),
                    now,
                ));
            }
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
    use serde_json::json;

    #[test]
    fn directions() {
        let s = json!({"batteryPower": 800, "batteryDirection": -1, "gridPower": 300, "gridDirection": 1});
        assert_eq!(storage(&s), (Some(800.0), Some(-300.0)));
        let s = json!({"batteryPower": 500, "batteryDirection": 1, "gridPower": 200, "gridDirection": -1});
        assert_eq!(storage(&s), (Some(-500.0), Some(200.0)));
        assert_eq!(
            storage(&json!({"batteryPower": 0, "batteryDirection": 0})).0,
            Some(0.0)
        );
    }
}
