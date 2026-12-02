//! myenergi zappi chargers through the myenergi cloud. The hub's serial number and its API
//! key sign in with HTTP digest authentication at `director.myenergi.net`, which names
//! the server of the account in the `X_MYENERGI-asn` header. The zappi decides the current
//! itself; openHEMS starts it in Fast mode and stops it.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MyenergiConfig {
    /// Serial number of the hub (the user name of the API).
    pub hub: String,
    /// API key from the myenergi account.
    pub api_key: String,
    /// Serial number of the zappi.
    pub zappi: String,
}

const DIRECTOR: &str = "https://director.myenergi.net";

pub struct Myenergi {
    cfg: MyenergiConfig,
    /// `https://s18.myenergi.net` or whichever server the director names.
    base: Option<String>,
}

/// Charge modes of the zappi in its API.
const FAST: u8 = 1;
const STOP: u8 = 4;

/// Channel updates from one zappi record.
pub fn updates(z: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
    if let Some(w) = z.get("div").and_then(Json::as_f64) {
        push(Channel::Power, Value::Power(Power::watts(w)));
    }
    // Plug state: A no car, B1/B2 connected, C1/C2 charging, F fault.
    if let Some(p) = z.get("pst").and_then(Json::as_str) {
        push(
            Channel::VehicleConnected,
            Value::Bool(p.starts_with('B') || p.starts_with('C')),
        );
        push(Channel::Active, Value::Bool(p == "C2"));
    }
    out
}

impl Myenergi {
    pub fn new(cfg: MyenergiConfig) -> Self {
        Self { cfg, base: None }
    }

    /// GET with digest authentication; returns the response.
    async fn get(&self, cx: &DriverCx, url: &str) -> Result<openhems_http::Response> {
        let first = cx.http.send(Request::get(url)).await?;
        if first.status != 401 {
            return Ok(first);
        }
        let c = first
            .header("www-authenticate")
            .and_then(openhems_driver::digest::parse)
            .ok_or_else(|| Error::Device("no digest challenge".into()))?;
        let path = url.split_once("://").map_or(url, |(_, r)| r);
        let path = path.find('/').map_or("/", |i| &path[i..]);
        let cnonce = format!("{:016x}", jiff::Timestamp::now().as_nanosecond() as u64);
        let auth = openhems_driver::digest::authorization(
            &c,
            "GET",
            path,
            &self.cfg.hub,
            &self.cfg.api_key,
            &cnonce,
        );
        let r = cx
            .http
            .send(Request::get(url).header("Authorization", auth))
            .await?;
        if r.status == 401 {
            return Err(Error::Device(
                "myenergi: hub serial or API key not accepted".into(),
            ));
        }
        Ok(r)
    }

    async fn base(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(b) = &self.base {
            return Ok(b.clone());
        }
        let r = self.get(cx, &format!("{DIRECTOR}/cgi-jstatus-E")).await?;
        let b = r
            .header("x_myenergi-asn")
            .filter(|h| !h.is_empty() && *h != "undefined")
            .map_or_else(|| DIRECTOR.to_owned(), |h| format!("https://{h}"));
        self.base = Some(b.clone());
        Ok(b)
    }

    async fn zappi(&mut self, cx: &DriverCx) -> Result<Json> {
        let base = self.base(cx).await?;
        let r = self
            .get(cx, &format!("{base}/cgi-jstatus-Z{}", self.cfg.zappi))
            .await?;
        r.check()?;
        let v: Json = r.json()?;
        v.get("zappi")
            .and_then(|z| z.get(0))
            .cloned()
            .ok_or_else(|| Error::Protocol("no zappi in the answer".into()))
    }

    async fn mode(&mut self, cx: &DriverCx, mode: u8) -> Result<()> {
        let base = self.base(cx).await?;
        self.get(
            cx,
            &format!("{base}/cgi-zappi-mode-Z{}-{mode}-0-0-0000", self.cfg.zappi),
        )
        .await?
        .check()?;
        Ok(())
    }
}

#[async_trait]
impl Driver for Myenergi {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "myenergi".into(),
            model: "zappi".into(),
            serial: Some(self.cfg.zappi.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::CurrentLimit),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.zappi(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        Ok(updates(&self.zappi(cx).await?, cx.now()))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let on = match control {
            Control::Switch => value.as_bool().unwrap_or(false),
            // The zappi sets the current itself: any limit of 6 A or more charges.
            Control::CurrentLimit => value.as_current().is_some_and(|a| a.a() >= 6.0),
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.mode(cx, if on { FAST } else { STOP }).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        // Back to the zappi's own surplus mode (Eco+).
        self.mode(cx, 3).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_charging_zappi() {
        let z: Json =
            serde_json::from_str(r#"{"sno":12345678,"div":7200,"pst":"C2","zmo":1,"che":4.5}"#).unwrap();
        let u = updates(&z, jiff::Timestamp::UNIX_EPOCH);
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(7200.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Active && x.value == Value::Bool(true))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::VehicleConnected && x.value == Value::Bool(true))
        );
    }
}
