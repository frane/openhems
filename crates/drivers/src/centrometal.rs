//! Centrometal boilers (PelTec, BioTec, BioTec Plus, CM Pelet-set, EKO-CK P with CM WiFi
//! box) through the web-boiler portal (`https://www.web-boiler.com`).
//!
//! Sign-in as in a browser: `GET /login` sets the session cookie and carries the form field
//! `_csrf_token`; `POST /login_check` (form `_csrf_token`, `_username`, `_password`,
//! `submit`) answers a new session cookie. `POST /data/autocomplete/installation` (`{}`)
//! lists `installations[] {value: id, label: serial}`; `POST /api/inst/control/multiple`
//! with `{messages: {<id>: {REFRESH: 0}}}` asks the box to send fresh values; `POST
//! /wdata/data/installation-status-all` (`{installations: [ids]}`) answers per ID
//! `params.<name>.v`: `B_Tk1` boiler, `B_Tptv1` hot water, `B_Tak1_1` buffer top, `B_Tva1`
//! outdoor temperature, `B_STATE` the state. `POST /api/inst/control/<id>` with `{"cmd-name":
//! "CMD", "cmd-value": 1 or 0}` switches the boiler on or off.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const ROOT: &str = "https://www.web-boiler.com";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CentrometalConfig {
    pub username: String,
    pub password: String,
    /// Serial of the boiler; the first one of the account when empty.
    #[serde(default)]
    pub serial: Option<String>,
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

/// The CSRF token of the login page.
pub fn csrf(page: &str) -> Option<String> {
    let i = page.find("name=\"_csrf_token\"")?;
    let tag_start = page[..i].rfind('<')?;
    let tag_end = i + page[i..].find('>')?;
    let tag = &page[tag_start..tag_end];
    let v = tag.find("value=\"")? + 7;
    Some(tag[v..v + tag[v..].find('"')?].to_owned())
}

/// Temperatures and state of one installation in the status answer.
pub fn params(status: &Json, id: &str) -> Vec<(String, f64)> {
    status
        .pointer(&format!("/{id}/params"))
        .and_then(Json::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| {
                    let x = v.get("v")?;
                    let n = x.as_f64().or_else(|| x.as_str()?.trim().parse().ok())?;
                    Some((k.clone(), n))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub struct Centrometal {
    cfg: CentrometalConfig,
    jar: Vec<(String, String)>,
    id: Option<String>,
}

impl Centrometal {
    pub fn new(cfg: CentrometalConfig) -> Self {
        Self {
            cfg,
            jar: Vec::new(),
            id: None,
        }
    }

    fn cookie(&self) -> String {
        self.jar
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn browser(&self, r: Request) -> Request {
        r.header("Origin", ROOT)
            .header("Referer", format!("{ROOT}/"))
            .header("Cookie", self.cookie())
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        self.jar.clear();
        let r = cx
            .http
            .send(Request::get(format!("{ROOT}/login")).no_redirect())
            .await?;
        set_cookies(&r, &mut self.jar);
        let token = csrf(&String::from_utf8_lossy(&r.body))
            .ok_or_else(|| Error::Protocol("web-boiler: no login form".into()))?;
        let r = cx
            .http
            .send(
                self.browser(Request::post(format!("{ROOT}/login_check")))
                    .form(&[
                        ("_csrf_token", token.as_str()),
                        ("_username", self.cfg.username.trim()),
                        ("_password", &self.cfg.password),
                        ("submit", "Log In"),
                    ])
                    .no_redirect(),
            )
            .await?;
        set_cookies(&r, &mut self.jar);
        let to = r.header("location").unwrap_or_default();
        if to.contains("login") {
            return Err(Error::Config("web-boiler refused the sign-in".into()));
        }
        Ok(())
    }

    async fn post(&mut self, cx: &DriverCx, path: &str, body: Json) -> Result<Json> {
        for attempt in 0..2 {
            if self.jar.is_empty() || attempt == 1 {
                self.login(cx).await?;
            }
            let r = cx
                .http
                .send(
                    self.browser(Request::post(format!("{ROOT}{path}")).json(&body))
                        .no_redirect(),
                )
                .await?;
            if r.status == 200
                && let Ok(v) = r.json::<Json>()
            {
                return Ok(v);
            }
        }
        Err(Error::Device(format!("web-boiler: {path} failed")))
    }

    async fn installation(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(i) = &self.id {
            return Ok(i.clone());
        }
        let v = self
            .post(cx, "/data/autocomplete/installation", json!({}))
            .await?;
        let want = self.cfg.serial.clone().unwrap_or_default();
        let i = v
            .get("installations")
            .and_then(Json::as_array)
            .and_then(|a| {
                a.iter().find(|d| {
                    want.trim().is_empty()
                        || d.get("label")
                            .map(|l| l.to_string().trim_matches('"').to_owned())
                            .as_deref()
                            == Some(want.trim())
                })
            })
            .and_then(|d| d.get("value"))
            .map(|x| x.to_string().trim_matches('"').to_owned())
            .ok_or_else(|| Error::Config("no boiler in the web-boiler account".into()))?;
        self.id = Some(i.clone());
        Ok(i)
    }
}

#[async_trait]
impl Driver for Centrometal {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Centrometal".into(),
            model: "Boiler (web-boiler)".into(),
            serial: self.cfg.serial.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "boiler".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Temperature(TempRole::Flow)),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Reads(Channel::Temperature(TempRole::Buffer)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.installation(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let id = self.installation(cx).await?;
        let _ = self
            .post(
                cx,
                "/api/inst/control/multiple",
                json!({"messages": {id.clone(): {"REFRESH": 0}}}),
            )
            .await;
        let v = self
            .post(
                cx,
                "/wdata/data/installation-status-all",
                json!({"installations": [id.clone()]}),
            )
            .await?;
        let now = cx.now();
        let mut out = Vec::new();
        for (k, x) in params(&v, &id) {
            let role = match k.as_str() {
                "B_Tk1" => TempRole::Flow,
                "B_Tptv1" => TempRole::HotWater,
                "B_Tak1_1" => TempRole::Buffer,
                "B_Tva1" => TempRole::Outdoor,
                _ => continue,
            };
            out.push(ChannelUpdate::new(
                "boiler",
                Channel::Temperature(role),
                Value::Temperature(Temperature::celsius(x)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let id = self.installation(cx).await?;
        let on = v.as_bool().unwrap_or(false);
        let r = self
            .post(
                cx,
                &format!("/api/inst/control/{id}"),
                json!({"cmd-name": "CMD", "cmd-value": i32::from(on)}),
            )
            .await?;
        if r.get("status").and_then(Json::as_str) != Some("success") {
            return Err(Error::Device("web-boiler refused the command".into()));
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
    fn page_and_status() {
        let p =
            r#"<form><input type="hidden" name="_csrf_token" value="abc123"><input name="_username"></form>"#;
        assert_eq!(csrf(p).as_deref(), Some("abc123"));
        let s = json!({"42": {"installation": {}, "params": {"B_Tk1": {"v": "65", "ut": 1}, "B_Tva1": {"v": -3.5}}}});
        let mut ps = params(&s, "42");
        ps.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            ps,
            vec![("B_Tk1".to_string(), 65.0), ("B_Tva1".to_string(), -3.5)]
        );
    }
}
