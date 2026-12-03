//! Smart PV-Router (Smart Electromation) solar diverters over their local HTTP API
//! (firmware V12_36 and later).
//!
//! `GET /getjson` answers `PIN` (grid, W, positive while importing), `PROD` (solar, W),
//! `POUT` (power diverted to both outputs, W), `BATT` (battery measured by the router, W,
//! positive while charging) or `HIBAT_OK`, `HIBAT_P` and `HIBAT_SOC` (external battery),
//! `MODEINFO` (output 2 × 10 + output 1; 0 stop, 1 auto, 2 forced, 3 dimmer, 4 manual
//! dimmer). `GET /get?Out<n>_mode=<m>` sets an output's mode, which the router stores, so it
//! is changed once and not in a loop. `POST /rest/api` with `{"DIMMER<n>": 0..100}` sets the
//! manual modulation of output n; the router answers 503 with `Retry-After` while busy.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const MANUAL_DIMMER: i64 = 4;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SmartPvRouterConfig {
    pub host: String,
    /// Output the HEMS controls (1 or 2).
    #[serde(default = "one")]
    pub outlet: u8,
    /// Rated power of the load on that output (W), to turn power into modulation.
    #[serde(default)]
    pub rated_power: Option<f64>,
}

fn one() -> u8 {
    1
}

fn num(v: &Json, k: &str) -> Option<f64> {
    v.get(k).and_then(crate::vehicles::num)
}

/// Mode of output n from `MODEINFO`.
pub fn output_mode(modeinfo: i64, n: u8) -> i64 {
    if n == 2 { modeinfo / 10 } else { modeinfo % 10 }
}

/// Battery (W, positive while charging; SoC %) from a reading.
pub fn battery(v: &Json) -> Option<(f64, Option<f64>)> {
    if v.get("HIBAT_OK").is_some() {
        let ok = num(v, "HIBAT_OK").unwrap_or(0.0) != 0.0 || v.get("HIBAT_OK") == Some(&Json::Bool(true));
        if !ok {
            return None;
        }
        return Some((num(v, "HIBAT_P")?, num(v, "HIBAT_SOC")));
    }
    Some((num(v, "BATT")?, None))
}

pub struct SmartPvRouter {
    cfg: SmartPvRouterConfig,
    pv: bool,
    bat: bool,
    /// Mode of the output before the HEMS took it over.
    restore: Option<i64>,
}

impl SmartPvRouter {
    pub fn new(cfg: SmartPvRouterConfig) -> Self {
        Self {
            cfg,
            pv: false,
            bat: false,
            restore: None,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.cfg.host.trim().trim_end_matches('/'))
    }

    fn n(&self) -> u8 {
        if self.cfg.outlet == 2 { 2 } else { 1 }
    }

    async fn read(&self, cx: &DriverCx) -> Result<Json> {
        let r = cx
            .http
            .send(Request::get(self.url("/getjson")).timeout(Duration::from_secs(10)))
            .await?;
        Ok(r.json()?)
    }

    async fn set_mode(&self, cx: &DriverCx, mode: i64) -> Result<()> {
        let n = self.n();
        let mode = mode.to_string();
        cx.http
            .send(Request::get(self.url("/get")).query(&[(&format!("Out{n}_mode"), &mode)]))
            .await?
            .check()?;
        Ok(())
    }

    async fn dimmer(&self, cx: &DriverCx, pct: f64) -> Result<()> {
        let body = json!({ format!("DIMMER{}", self.n()): (pct.clamp(0.0, 100.0) * 10.0).round() / 10.0 });
        for _ in 0..3 {
            let r = cx
                .http
                .send(Request::post(self.url("/rest/api")).json(&body))
                .await?;
            if r.status == 503 {
                let wait = r
                    .header("retry-after")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(1u64);
                tokio::time::sleep(Duration::from_secs(wait.min(5))).await;
                continue;
            }
            r.check()?;
            return Ok(());
        }
        Err(Error::Device("the router stayed busy".into()))
    }

    async fn take_over(&mut self, cx: &DriverCx) -> Result<()> {
        let v = self.read(cx).await?;
        let mode = num(&v, "MODEINFO").map(|m| output_mode(m as i64, self.n()));
        if mode != Some(MANUAL_DIMMER) {
            if self.restore.is_none() {
                self.restore = Some(mode.unwrap_or(1));
            }
            self.set_mode(cx, MANUAL_DIMMER).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl Driver for SmartPvRouter {
    fn describe(&self) -> DeviceDescription {
        let mut out_caps = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::ControlMode),
            Capability::Accepts(Control::Switch),
        ];
        if self.cfg.rated_power.is_some() {
            out_caps.push(Capability::Accepts(Control::PowerSetpoint));
        }
        let mut assets = vec![
            AssetDescription {
                key: "grid".into(),
                kind: AssetKind::Grid,
                capabilities: vec![Capability::Reads(Channel::Power)],
            },
            AssetDescription {
                key: "output".into(),
                kind: AssetKind::HeatingRod,
                capabilities: out_caps,
            },
        ];
        if self.pv {
            assets.push(AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![Capability::Reads(Channel::Power)],
            });
        }
        if self.bat {
            assets.push(AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            });
        }
        DeviceDescription {
            vendor: "Smart Electromation".into(),
            model: "Smart PV-Router".into(),
            serial: None,
            firmware: None,
            assets,
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let v = self.read(cx).await?;
        if v.get("PIN").is_none() {
            return Err(Error::Protocol("no grid reading (PIN) in /getjson".into()));
        }
        self.pv = v.get("PROD").is_some();
        self.bat = battery(&v).is_some();
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = self.read(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        let mut push = |a: &str, c: Channel, x: Value| out.push(ChannelUpdate::new(a, c, x, now));
        if let Some(w) = num(&v, "PIN") {
            push("grid", Channel::Power, Value::Power(Power::watts(w)));
        }
        if let Some(w) = num(&v, "POUT") {
            push("output", Channel::Power, Value::Power(Power::watts(w.max(0.0))));
        }
        if let Some(m) = num(&v, "MODEINFO") {
            let name = match output_mode(m as i64, self.n()) {
                0 => "stop",
                1 => "auto",
                2 => "forced",
                3 => "dimmer",
                4 => "manual_dimmer",
                _ => "test",
            };
            push("output", Channel::ControlMode, Value::Text(name.into()));
        }
        if self.pv
            && let Some(w) = num(&v, "PROD")
        {
            push("pv", Channel::Power, Value::Power(Power::watts(-w.abs())));
        }
        if self.bat
            && let Some((w, soc)) = battery(&v)
        {
            push("battery", Channel::Power, Value::Power(Power::watts(w)));
            if let Some(s) = soc {
                push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let pct = match c {
            Control::Switch => {
                if v.as_bool().unwrap_or(false) {
                    100.0
                } else {
                    0.0
                }
            }
            Control::PowerSetpoint => {
                let rated = self
                    .cfg
                    .rated_power
                    .filter(|r| *r > 0.0)
                    .ok_or_else(|| Error::Config("rated power of the load missing".into()))?;
                let w = v
                    .as_power()
                    .map(|p| p.w())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                w / rated * 100.0
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.take_over(cx).await?;
        self.dimmer(cx, pct).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if let Some(m) = self.restore.take() {
            self.dimmer(cx, 0.0).await?;
            self.set_mode(cx, m).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings() {
        assert_eq!(output_mode(41, 1), 1);
        assert_eq!(output_mode(41, 2), 4);
        assert_eq!(battery(&json!({"BATT": -250})), Some((-250.0, None)));
        assert_eq!(
            battery(&json!({"HIBAT_OK": 1, "HIBAT_P": 300, "HIBAT_SOC": 80})),
            Some((300.0, Some(80.0)))
        );
        assert_eq!(battery(&json!({"HIBAT_OK": 0, "HIBAT_P": 300})), None);
        assert_eq!(battery(&json!({"PIN": 1})), None);
    }
}
