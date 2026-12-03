//! Naturela pellet burner controllers (BurnerTouch NPBC_V6T_2, NPBC-V3C-1) through
//! `https://iot.naturela-bg.com`.
//!
//! Sign-in as in a browser: `GET /account/login` sets the session cookie and carries the
//! form field `__RequestVerificationToken`; `POST /account/login` (form `Email`, `Password`,
//! `rememberMe=true`, `__RequestVerificationToken`) redirects away from the login page on
//! success. `GET /api/<controller>/<device id>` (`burnertouch` or `burner`) answers
//! `objectJson`, a JSON string with `DeviceID`, `TempBoiler`, `TempDHW`, `TempFume`,
//! `SetTemp` and `State` (128 on, 0 off). `POST /api/<controller>/setState` with
//! `{deviceId: <DeviceID>, state}` switches the burner and `POST .../setTemperature` with
//! `{deviceId, temperature}` sets the boiler temperature.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const ROOT: &str = "https://iot.naturela-bg.com";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NaturelaConfig {
    pub username: String,
    pub password: String,
    /// Device ID as in the address of the device page.
    pub device_id: String,
    /// `burnertouch` (NPBC_V6T_2) or `burner` (NPBC-V3C-1).
    #[serde(default = "burnertouch")]
    pub controller: String,
}

fn burnertouch() -> String {
    "burnertouch".into()
}

fn set_cookies(r: &Response, jar: &mut Vec<(String, String)>) {
    for (k, v) in &r.headers {
        if !k.eq_ignore_ascii_case("set-cookie") {
            continue;
        }
        if let Some((n, val)) = v.split(';').next().and_then(|c| c.trim().split_once('=')) {
            jar.retain(|(a, _)| a != n);
            jar.push((n.to_owned(), val.to_owned()));
        }
    }
}

/// The anti-forgery token of the login page.
pub fn token(page: &str) -> Option<String> {
    let i = page.find("name=\"__RequestVerificationToken\"")?;
    let v = i + page[i..].find("value=\"")? + 7;
    Some(page[v..v + page[v..].find('"')?].to_owned())
}

/// The device values inside the `objectJson` string.
pub fn values(v: &Json) -> Option<Json> {
    serde_json::from_str(v.get("objectJson")?.as_str()?).ok()
}

fn num(v: &Json, k: &str) -> Option<f64> {
    let x = v.get(k)?;
    x.as_f64().or_else(|| x.as_str()?.trim().parse().ok())
}

pub struct Naturela {
    cfg: NaturelaConfig,
    jar: Vec<(String, String)>,
    serial: Option<String>,
}

impl Naturela {
    pub fn new(cfg: NaturelaConfig) -> Self {
        Self {
            cfg,
            jar: Vec::new(),
            serial: None,
        }
    }

    fn controller(&self) -> &str {
        match self.cfg.controller.trim() {
            "" => "burnertouch",
            c => c,
        }
    }

    fn browser(&self, r: Request) -> Request {
        let cookie = self
            .jar
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        r.header("Origin", ROOT)
            .header("Referer", format!("{ROOT}/"))
            .header("Cookie", cookie)
            .no_redirect()
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        self.jar.clear();
        let r = cx
            .http
            .send(Request::get(format!("{ROOT}/account/login")).no_redirect())
            .await?;
        set_cookies(&r, &mut self.jar);
        let t = token(&String::from_utf8_lossy(&r.body))
            .ok_or_else(|| Error::Protocol("Naturela: no login form".into()))?;
        let r = cx
            .http
            .send(
                self.browser(Request::post(format!("{ROOT}/account/login")).form(&[
                    ("Email", self.cfg.username.trim()),
                    ("Password", &self.cfg.password),
                    ("rememberMe", "true"),
                    ("__RequestVerificationToken", t.as_str()),
                ])),
            )
            .await?;
        set_cookies(&r, &mut self.jar);
        let to = r.header("location").unwrap_or_default().to_ascii_lowercase();
        if !(300..400).contains(&r.status) || to.contains("login") {
            self.jar.clear();
            return Err(Error::Config("Naturela refused the sign-in".into()));
        }
        Ok(())
    }

    async fn data(&mut self, cx: &DriverCx) -> Result<Json> {
        for attempt in 0..2 {
            if self.jar.is_empty() || attempt == 1 {
                self.login(cx).await?;
            }
            let url = format!("{ROOT}/api/{}/{}", self.controller(), self.cfg.device_id.trim());
            let r = cx.http.send(self.browser(Request::get(url))).await?;
            if r.status != 200 {
                continue;
            }
            let v = values(&r.json()?).ok_or_else(|| Error::Device("Naturela: no device values".into()))?;
            if let Some(id) = v.get("DeviceID") {
                self.serial = Some(id.to_string().trim_matches('"').to_owned());
            }
            return Ok(v);
        }
        Err(Error::Config("Naturela refused the session".into()))
    }

    async fn command(&mut self, cx: &DriverCx, path: &str, field: &str, value: i64) -> Result<()> {
        if self.serial.is_none() {
            self.data(cx).await?;
        }
        let id = self
            .serial
            .clone()
            .unwrap_or_else(|| self.cfg.device_id.trim().to_owned());
        let body = json!({"deviceId": id, field: value});
        for attempt in 0..2 {
            if attempt == 1 {
                self.login(cx).await?;
            }
            let url = format!("{ROOT}/api/{}/{path}", self.controller());
            let r = cx.http.send(self.browser(Request::post(url).json(&body))).await?;
            match r.status {
                200 => return Ok(()),
                301 | 302 | 401 | 403 => continue,
                s => return Err(Error::Device(format!("Naturela: {path} answered {s}"))),
            }
        }
        Err(Error::Config("Naturela refused the session".into()))
    }
}

#[async_trait]
impl Driver for Naturela {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Naturela".into(),
            model: match self.controller() {
                "burner" => "NPBC-V3C-1".into(),
                _ => "BurnerTouch NPBC_V6T_2".into(),
            },
            serial: self.serial.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "burner".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Flow)),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Reads(Channel::Temperature(TempRole::Device)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Flow)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.data(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = self.data(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(s) = num(&v, "State") {
            out.push(ChannelUpdate::new(
                "burner",
                Channel::Active,
                Value::Bool(s as i64 == 128),
                now,
            ));
        }
        for (k, role) in [
            ("TempBoiler", TempRole::Flow),
            ("TempDHW", TempRole::HotWater),
            ("TempFume", TempRole::Device),
        ] {
            if let Some(t) = num(&v, k) {
                out.push(ChannelUpdate::new(
                    "burner",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        match c {
            Control::Switch => {
                let on = v.as_bool().unwrap_or(false);
                self.command(cx, "setState", "state", if on { 128 } else { 0 })
                    .await?;
            }
            Control::TemperatureSetpoint(TempRole::Flow) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                self.command(cx, "setTemperature", "temperature", t as i64)
                    .await?;
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_page_and_values() {
        let page = r#"<form><input name="__RequestVerificationToken" type="hidden" value="AbC-1" /></form>"#;
        assert_eq!(token(page).as_deref(), Some("AbC-1"));
        let v = json!({"objectJson": "{\"DeviceID\": 1234, \"TempBoiler\": 61, \"State\": 128}"});
        let d = values(&v).unwrap();
        assert_eq!(num(&d, "TempBoiler"), Some(61.0));
        assert_eq!(num(&d, "State"), Some(128.0));
    }
}
