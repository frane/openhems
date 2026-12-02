//! AC Heating heat pumps with the XCC controller and its photovoltaics manager, through
//! the controller's web interface.
//!
//! `GET /LOGIN.XML` sets the `SoftPLC` session cookie; `POST /RPC/WEBSES/create.asp` with
//! `USER` and `PASS` = SHA-1 hex of the session id followed by the password signs the
//! session in (built-in user `xcc`, password `xcc`). Data pages answer
//! `<INPUT P="<name>" NAME="..." VALUE="<value>"/>` lines; an expired session answers the
//! `<LOGIN>` page instead.
//!
//! `FVE4.XML`: `FVEG-SIT` grid power (W, negative while feeding in), `FVEG-PANEL` PV power,
//! `FVEG-BATERKA` battery power (positive while charging), `FVEG-DUM` house consumption.
//! `FVEINV10.XML`: `FVESTATS-MENIC-BATTERY-SOC` battery state of charge (%).
//! `STAVJED1.XML`: `SVENKU` outdoor temperature (°C).

use std::sync::Arc;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::{Power, Soc, Temperature};
use serde::{Deserialize, Serialize};
use sha1::Digest;

use crate::vehicles::web::Session;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XccConfig {
    pub host: String,
    #[serde(default = "xcc")]
    pub username: String,
    #[serde(default = "xcc")]
    pub password: String,
}

fn xcc() -> String {
    "xcc".into()
}

pub struct Xcc {
    cfg: XccConfig,
    session: Option<Session>,
}

/// The value of input `name` on a data page.
pub fn input(page: &str, name: &str) -> Option<f64> {
    let key = format!("P=\"{name}\"");
    let at = page.find(&key)?;
    let rest = &page[at..];
    let end = rest.find('>')?;
    let tag = &rest[..end];
    let v = tag.split("VALUE=\"").nth(1)?.split('"').next()?;
    v.trim().parse().ok()
}

/// Channel updates from the FVE, FVEINV and STAVJED pages.
pub fn updates(fve: &str, inv: &str, unit: &str, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |a: &str, c: Channel, v: Value| out.push(ChannelUpdate::new(a, c, v, now));
    for (asset, name) in [
        ("grid", "FVEG-SIT"),
        ("pv", "FVEG-PANEL"),
        ("battery", "FVEG-BATERKA"),
    ] {
        if let Some(w) = input(fve, name) {
            push(asset, Channel::Power, Value::Power(Power::watts(w)));
        }
    }
    if let Some(s) = input(inv, "FVESTATS-MENIC-BATTERY-SOC").filter(|s| *s <= 100.0) {
        push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
    }
    if let Some(t) = input(unit, "SVENKU") {
        push(
            "heat_pump",
            Channel::Temperature(TempRole::Outdoor),
            Value::Temperature(Temperature::celsius(t)),
        );
    }
    out
}

fn login_page(text: &str) -> bool {
    text.contains("<LOGIN>")
}

impl Xcc {
    pub fn new(cfg: XccConfig) -> Self {
        Self { cfg, session: None }
    }

    fn url(&self, page: &str) -> String {
        format!("http://{}/{page}", self.cfg.host.trim())
    }

    async fn login(&mut self, http: Arc<dyn Http>) -> Result<()> {
        let mut s = Session::new(http);
        s.send(Request::get(self.url("LOGIN.XML"))).await?;
        let id = s
            .cookie("SoftPLC")
            .ok_or_else(|| Error::Protocol("XCC: no session cookie".into()))?
            .to_owned();
        let hash: String = sha1::Sha1::digest(format!("{id}{}", self.cfg.password).as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let r = s
            .send(
                Request::post(self.url("RPC/WEBSES/create.asp"))
                    .form(&[("USER", self.cfg.username.as_str()), ("PASS", hash.as_str())]),
            )
            .await?;
        if r.status != 200 || login_page(&r.text()) {
            return Err(Error::Config("XCC: user or password refused".into()));
        }
        self.session = Some(s);
        Ok(())
    }

    async fn page(&mut self, http: Arc<dyn Http>, page: &str) -> Result<String> {
        for _ in 0..2 {
            if self.session.is_none() {
                self.login(http.clone()).await?;
            }
            let url = self.url(page);
            let s = self.session.as_mut().expect("signed in");
            let r = s.send(Request::get(url)).await?;
            let t = String::from_utf8_lossy(&r.body).into_owned();
            if r.status == 200 && !login_page(&t) {
                return Ok(t);
            }
            self.session = None;
        }
        Err(Error::Config("XCC: sign-in refused".into()))
    }
}

#[async_trait]
impl Driver for Xcc {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "AC Heating".into(),
            model: "XCC controller".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                },
                AssetDescription {
                    key: "heat_pump".into(),
                    kind: AssetKind::HeatPump,
                    capabilities: vec![Capability::Reads(Channel::Temperature(TempRole::Outdoor))],
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.login(cx.http.clone()).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let fve = self.page(cx.http.clone(), "FVE4.XML").await?;
        let inv = self
            .page(cx.http.clone(), "FVEINV10.XML")
            .await
            .unwrap_or_default();
        let unit = self
            .page(cx.http.clone(), "STAVJED1.XML")
            .await
            .unwrap_or_default();
        Ok(updates(&fve, &inv, &unit, cx.now()))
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
    fn reads_pages() {
        let fve = r#"<INPUT P="FVEG-SIT" NAME="__R18737_REAL_.1f" VALUE="-3677.0"/>
<INPUT P="FVEG-PANEL" NAME="__R20950_REAL_.1f" VALUE="5212.0"/>
<INPUT P="FVEG-BATERKA" NAME="__R18849_REAL_.1f" VALUE="1205.0"/>
<INPUT P="FVEG-DUM" NAME="__R18741_REAL_.1f" VALUE="330.0"/>"#;
        let inv = r#"<INPUT P="FVESTATS-MENIC-BATTERY-SOC" NAME="__R19777_USINT_u" VALUE="95"/>
<INPUT P="FVESTATS-MENIC-BATTERY2-SOC" NAME="__R19813_USINT_u" VALUE="0"/>"#;
        let unit = r#"<INPUT P="SVENKU" NAME="__R3269_REAL_.1f" VALUE="22.0"/>"#;
        let u = updates(fve, inv, unit, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-3677.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(1205.0)));
        assert_eq!(u[3].value, Value::Soc(Soc::percent(95.0)));
        assert_eq!(u[4].value, Value::Temperature(Temperature::celsius(22.0)));
        assert!(login_page("<LOGIN>\n  <USER VALUE=\"\"/>"));
    }
}
