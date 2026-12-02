//! Homevolt batteries (Tibber) on the local network; the local API has to be enabled by
//! Tibber support. HTTP basic authentication with the user `admin` when a password is set.
//!
//! `GET /ems.json`: `ems[0].ems_data.power` (W, negative while charging) and
//! `ems[0].ems_data.soc_avg` (0.01 %); `sensors[]` of type `grid` carry the grid meter's
//! `energy_imported` and `energy_exported` (kWh). The battery is controlled in local mode
//! (`POST /params.json` with `k=settings_local&v=true&store=0`) through the console
//! (`POST /console.json` with `cmd=sched_set <mode>`: 0 idle, 1 charge through the
//! inverter); leaving local mode hands it back to Tibber's schedule.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HomevoltConfig {
    pub host: String,
    #[serde(default)]
    pub password: String,
}

pub struct Homevolt {
    cfg: HomevoltConfig,
}

/// Channel updates from an ems.json answer.
pub fn updates(d: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    if let Some(p) = d.pointer("/ems/0/ems_data/power").and_then(Json::as_f64) {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(-p)),
            now,
        ));
    }
    if let Some(s) = d.pointer("/ems/0/ems_data/soc_avg").and_then(Json::as_f64) {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Soc,
            Value::Soc(Soc::percent(s / 100.0)),
            now,
        ));
    }
    let grid = d.get("sensors").and_then(Json::as_array).and_then(|a| {
        a.iter().find(|s| {
            s.get("available").and_then(Json::as_bool) != Some(false)
                && (s.get("type").and_then(Json::as_str) == Some("grid")
                    || s.get("function").and_then(Json::as_str) == Some("grid"))
        })
    });
    if let Some(g) = grid {
        if let Some(e) = g.get("energy_imported").and_then(Json::as_f64) {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(e * 1000.0)),
                now,
            ));
        }
        if let Some(e) = g.get("energy_exported").and_then(Json::as_f64) {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::EnergyOut,
                Value::Energy(Energy::wh(e * 1000.0)),
                now,
            ));
        }
    }
    out
}

impl Homevolt {
    pub fn new(cfg: HomevoltConfig) -> Self {
        Self { cfg }
    }

    fn url(&self, path: &str) -> String {
        let h = self.cfg.host.trim_end_matches('/');
        if h.starts_with("http") {
            format!("{h}{path}")
        } else {
            format!("http://{h}{path}")
        }
    }

    fn auth(&self, r: Request) -> Request {
        if self.cfg.password.is_empty() {
            r
        } else {
            r.basic("admin", &self.cfg.password)
        }
    }

    async fn post(&self, cx: &DriverCx, path: &str, form: &[(&str, &str)]) -> Result<String> {
        let r = cx
            .http
            .send(self.auth(Request::post(self.url(path)).form(form)))
            .await?;
        if r.status == 401 {
            return Err(Error::Device("Homevolt: password not accepted".into()));
        }
        r.check()?;
        let t = r.text();
        let l = t.trim().to_lowercase();
        if l.starts_with("error") || l.starts_with("failed") || l.contains("unknown command") {
            return Err(Error::Device(format!("Homevolt: {}", t.trim())));
        }
        Ok(t)
    }

    async fn local(&self, cx: &DriverCx, on: bool) -> Result<()> {
        let v = if on { "true" } else { "false" };
        self.post(
            cx,
            "/params.json",
            &[("k", "settings_local"), ("v", v), ("store", "0")],
        )
        .await
        .map(|_| ())
    }
}

#[async_trait]
impl Driver for Homevolt {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Homevolt".into(),
            model: "Battery (local API)".into(),
            serial: None,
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
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![
                        Capability::Reads(Channel::EnergyIn),
                        Capability::Reads(Channel::EnergyOut),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = cx
            .http
            .send(self.auth(Request::get(self.url("/ems.json"))))
            .await?;
        if r.status == 401 {
            return Err(Error::Device("Homevolt: password not accepted".into()));
        }
        r.check()?;
        let d: Json = r.json()?;
        Ok(updates(&d, cx.now()))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let mode = match (control, value) {
            (Control::Mode, Value::Text(t)) => t.as_str(),
            (c, v) => return Err(Error::Unsupported(format!("{c} {v:?}"))),
        };
        match mode {
            "normal" => self.local(cx, false).await?,
            "hold" | "charge" => {
                self.local(cx, true).await?;
                let cmd = if mode == "hold" {
                    "sched_set 0"
                } else {
                    "sched_set 1"
                };
                self.post(cx, "/console.json", &[("cmd", cmd)]).await?;
            }
            m => return Err(Error::Unsupported(format!("mode {m}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.local(cx, false).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ems() {
        let d = serde_json::json!({
            "ems": [{"ems_data": {"power": -1500, "soc_avg": 9170}}],
            "sensors": [{"type": "grid", "available": true, "energy_imported": 308.1, "energy_exported": 272.4}]
        });
        let u = updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert!(
            u.iter()
                .any(|x| x.asset == "battery" && x.value == Value::Power(Power::watts(1500.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Soc && x.value == Value::Soc(Soc::percent(91.7)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::EnergyIn && x.asset == "grid")
        );
    }
}
