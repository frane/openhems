//! Waterkotte heat pumps (EcoTouch controller, from 2020) through the controller's web
//! interface.
//!
//! `GET /cgi/login?username=<user>&password=<password>` answers `#S_OK` and sets the session
//! cookie (the built-in user is `waterkotte`). `GET /cgi/readTags?n=<count>&t1=<tag>&...`
//! answers, per tag, a line `#<tag>\t<status>` followed by `<code>\t<value>`; `#E_NEED_LOGIN`
//! asks for a new login. Analog tags hold ten times the value: `A25` electrical power (kW),
//! `A1` outdoor temperature, `A19` hot water temperature (°C).

use std::sync::Arc;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::{Power, Temperature};
use serde::{Deserialize, Serialize};

use crate::vehicles::web::Session;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WaterkotteConfig {
    pub host: String,
    #[serde(default = "user")]
    pub username: String,
    #[serde(default = "user")]
    pub password: String,
}

fn user() -> String {
    "waterkotte".into()
}

pub struct Waterkotte {
    cfg: WaterkotteConfig,
    session: Option<Session>,
}

/// The raw value of `tag` in a readTags answer.
pub fn tag_value(text: &str, tag: &str) -> Option<f64> {
    let re = regex::Regex::new(&format!(r"#{tag}\tS_OK\r?\n\d+\t([-+]?\d*\.?\d+)")).ok()?;
    re.captures(text)?.get(1)?.as_str().parse().ok()
}

/// Channel updates from a readTags answer for A25, A1 and A19.
pub fn updates(text: &str, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    if let Some(v) = tag_value(text, "A25") {
        out.push(ChannelUpdate::new(
            "heat_pump",
            Channel::Power,
            Value::Power(Power::watts(v / 10.0 * 1000.0)),
            now,
        ));
    }
    for (tag, role) in [("A1", TempRole::Outdoor), ("A19", TempRole::HotWater)] {
        if let Some(v) = tag_value(text, tag) {
            out.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Temperature(role),
                Value::Temperature(Temperature::celsius(v / 10.0)),
                now,
            ));
        }
    }
    out
}

impl Waterkotte {
    pub fn new(cfg: WaterkotteConfig) -> Self {
        Self { cfg, session: None }
    }

    async fn login(&mut self, http: Arc<dyn Http>) -> Result<()> {
        let mut s = Session::new(http);
        let r = s
            .send(
                Request::get(format!("http://{}/cgi/login", self.cfg.host.trim())).query(&[
                    ("username", self.cfg.username.as_str()),
                    ("password", self.cfg.password.as_str()),
                ]),
            )
            .await?;
        let t = r.text();
        if t.contains("E_PASS_DONT_MATCH") {
            return Err(Error::Config("Waterkotte: password refused".into()));
        }
        if t.contains("E_TOO_MANY_USERS") {
            return Err(Error::Device("Waterkotte: too many users signed in".into()));
        }
        if !t.contains("#S_OK") {
            return Err(Error::Protocol("Waterkotte: unexpected login answer".into()));
        }
        self.session = Some(s);
        Ok(())
    }
}

#[async_trait]
impl Driver for Waterkotte {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Waterkotte".into(),
            model: "Heat pump (EcoTouch web interface)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.login(cx.http.clone()).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        for attempt in 0..2 {
            if self.session.is_none() {
                self.login(cx.http.clone()).await?;
            }
            let ts = cx.now().as_millisecond().to_string();
            let url = format!("http://{}/cgi/readTags", self.cfg.host.trim());
            let s = self.session.as_mut().expect("signed in");
            let r = s
                .send(Request::get(url).query(&[
                    ("n", "3"),
                    ("t1", "A25"),
                    ("t2", "A1"),
                    ("t3", "A19"),
                    ("_", ts.as_str()),
                ]))
                .await?;
            let t = r.text();
            if t.starts_with("#E_NEED_LOGIN") && attempt == 0 {
                self.session = None;
                continue;
            }
            return Ok(updates(&t, cx.now()));
        }
        Err(Error::Config("Waterkotte: sign-in refused".into()))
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
    fn reads_tags() {
        let t = "#A25\tS_OK\n192\t31\n#A1\tS_OK\n192\t-25\n#A19\tS_OK\n192\t482\n";
        let u = updates(t, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(3100.0)));
        assert_eq!(u[1].value, Value::Temperature(Temperature::celsius(-2.5)));
        assert_eq!(u[2].value, Value::Temperature(Temperature::celsius(48.2)));
    }
}
