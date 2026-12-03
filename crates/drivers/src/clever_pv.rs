//! clever-PV: the site's figures are posted to the user's clever-PV push address; with
//! remote control on, the answer may ask the batteries not to discharge or to charge from
//! the grid.
//!
//! Each post carries `watt` (grid power, W, positive importing), `producingWatt` (PV, W),
//! `soc` (%), `chargingPower` (battery discharge power, W) with `powerStorageState`
//! (0 idle, 1 for a negative value, 3 for a positive value, 2 without a battery) and
//! `currentData` (`sumGridActivePower`, `productionActivePower`, `sumEssSoc`,
//! `sumEssDischargePower`). With remote control, `availableControlModes.ess` lists
//! `{mode: "NO_DISCHARGE"}` and `{mode: "CHARGE_FROM_GRID", maxChargePower}`, and
//! `activeControlModes.ess` the mode in force. The answer
//! `activateControlModes.ess = {mode, chargePower}` is reported as the control mode of
//! this device (`off`, `no_discharge`, `charge_from_grid`) with the charge power as its
//! power limit; the controller applies it to every battery.

use async_trait::async_trait;
use openhems_driver::site::Snapshot;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CleverPvConfig {
    /// The personal push address from the clever-PV portal.
    pub url: String,
    /// Let clever-PV hold or charge the batteries.
    #[serde(default)]
    pub remote_control: bool,
    /// Highest grid charging power offered (W); the batteries' reported maximum otherwise.
    #[serde(default)]
    pub max_charge_power: Option<f64>,
}

const FRESH_S: i64 = 120;

/// Site figures in the service's terms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Figures {
    pub grid: Option<f64>,
    pub production: Option<f64>,
    pub soc: Option<f64>,
    pub discharge: Option<f64>,
    pub max_charge: Option<f64>,
}

pub fn figures(s: &Snapshot, now: jiff::Timestamp) -> Figures {
    let socs: Vec<f64> = s
        .assets(AssetKind::Battery)
        .into_iter()
        .filter_map(|a| s.latest(&a.0, Channel::Soc))
        .filter(|(_, at)| now.as_second() - at.as_second() <= FRESH_S)
        .filter_map(|(v, _)| v.as_f64())
        .collect();
    Figures {
        grid: s.total(AssetKind::Grid, Channel::Power, now, FRESH_S),
        production: s.total(AssetKind::Pv, Channel::Power, now, FRESH_S).map(|w| -w),
        soc: (!socs.is_empty()).then(|| socs.iter().sum::<f64>() / socs.len() as f64),
        discharge: s
            .total(AssetKind::Battery, Channel::Power, now, FRESH_S)
            .map(|w| -w),
        max_charge: s.total(AssetKind::Battery, Channel::MaxChargePower, now, FRESH_S),
    }
}

fn int(x: Option<f64>) -> Json {
    x.map_or(Json::Null, |v| json!(v.round() as i64))
}

/// The posted body; `active` is the mode in force (`None` without remote control).
pub fn body(f: &Figures, max_charge: Option<f64>, active: Option<(&str, Option<f64>)>) -> Json {
    let state = match f.discharge {
        None => 2,
        Some(p) if p > 0.0 => 3,
        Some(p) if p < 0.0 => 1,
        Some(_) => 0,
    };
    let mut b = json!({
        "watt": int(f.grid),
        "producingWatt": int(f.production),
        "soc": int(f.soc),
        "powerStorageState": state,
        "chargingPower": int(f.discharge),
        "currentData": {
            "sumGridActivePower": int(f.grid),
            "productionActivePower": int(f.production),
            "sumEssSoc": int(f.soc),
            "sumEssDischargePower": int(f.discharge),
        },
    });
    if let Some((mode, charge)) = active {
        let mut ess = vec![json!({"mode": "NO_DISCHARGE"})];
        if let Some(m) = max_charge.filter(|m| *m > 0.0) {
            ess.push(json!({"mode": "CHARGE_FROM_GRID", "maxChargePower": m.round() as i64}));
        }
        b["availableControlModes"] = json!({"ess": ess});
        let mut cur = json!({"mode": mode});
        if let Some(c) = charge {
            cur["chargePower"] = json!(c.round() as i64);
        }
        b["activeControlModes"] = json!({"ess": cur});
    }
    b
}

/// The requested mode (`OFF`, `NO_DISCHARGE`, `CHARGE_FROM_GRID`) and charge power.
pub fn answer(v: &Json) -> (String, Option<f64>) {
    let ess = v.pointer("/activateControlModes/ess");
    let mode = ess
        .and_then(|e| e.get("mode"))
        .and_then(Json::as_str)
        .unwrap_or("OFF")
        .to_owned();
    let charge = ess.and_then(|e| e.get("chargePower")).and_then(Json::as_f64);
    (mode, charge)
}

pub struct CleverPv {
    cfg: CleverPvConfig,
    mode: String,
    charge: Option<f64>,
}

impl CleverPv {
    pub fn new(cfg: CleverPvConfig) -> Self {
        Self {
            cfg,
            mode: "OFF".into(),
            charge: None,
        }
    }
}

#[async_trait]
impl Driver for CleverPv {
    fn describe(&self) -> DeviceDescription {
        let mut capabilities = vec![];
        if self.cfg.remote_control {
            capabilities.push(Capability::Reads(Channel::ControlMode));
            capabilities.push(Capability::Reads(Channel::PowerLimit));
        }
        DeviceDescription {
            vendor: "clever-PV".into(),
            model: "Push and remote control".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "clever_pv".into(),
                kind: AssetKind::ControlInput,
                capabilities,
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(5)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if !self.cfg.url.trim().starts_with("http") {
            return Err(Error::Config("enter the clever-PV push address".into()));
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let f = figures(&cx.site(), now);
        let max = self.cfg.max_charge_power.or(f.max_charge);
        let active = self.cfg.remote_control.then(|| (self.mode.as_str(), self.charge));
        let r = cx
            .http
            .send(Request::post(self.cfg.url.trim()).json(&body(&f, max, active)))
            .await?;
        r.check()?;
        if !self.cfg.remote_control {
            return Ok(Vec::new());
        }
        let (mode, charge) = answer(&r.json().unwrap_or(Json::Null));
        self.charge = match (charge, max) {
            (Some(c), Some(m)) => Some(c.abs().min(m)),
            (c, _) => c.map(f64::abs),
        };
        self.mode = mode;
        let text = match self.mode.as_str() {
            "NO_DISCHARGE" => "no_discharge",
            "CHARGE_FROM_GRID" => "charge_from_grid",
            _ => "off",
        };
        let mut out = vec![ChannelUpdate::new(
            "clever_pv",
            Channel::ControlMode,
            Value::Text(text.into()),
            now,
        )];
        if let Some(c) = self.charge {
            out.push(ChannelUpdate::new(
                "clever_pv",
                Channel::PowerLimit,
                Value::Power(Power::watts(c)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.mode = "OFF".into();
        self.charge = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_driver::site::SiteView;
    use openhems_model::AssetId;

    #[test]
    fn payload_and_answer() {
        let v = SiteView::new();
        v.set_kinds([
            (AssetId::new("grid"), AssetKind::Grid),
            (AssetId::new("pv"), AssetKind::Pv),
            (AssetId::new("bat"), AssetKind::Battery),
        ]);
        let t = jiff::Timestamp::from_second(1_000_000).unwrap();
        v.record(
            &AssetId::new("grid"),
            Channel::Power,
            Value::Power(Power::watts(-1200.0)),
            t,
        );
        v.record(
            &AssetId::new("pv"),
            Channel::Power,
            Value::Power(Power::watts(-4000.0)),
            t,
        );
        v.record(
            &AssetId::new("bat"),
            Channel::Power,
            Value::Power(Power::watts(2000.0)),
            t,
        );
        v.record(&AssetId::new("bat"), Channel::Soc, Value::Number(55.0), t);
        let f = figures(&v.snapshot(), t);
        assert_eq!(f.production, Some(4000.0));
        assert_eq!(f.discharge, Some(-2000.0));
        let b = body(&f, Some(5000.0), Some(("OFF", None)));
        assert_eq!(b["watt"], json!(-1200));
        assert_eq!(b["powerStorageState"], json!(1));
        assert_eq!(b["currentData"]["sumEssSoc"], json!(55));
        assert_eq!(
            b["availableControlModes"]["ess"][1]["maxChargePower"],
            json!(5000)
        );
        let a = answer(
            &json!({"activateControlModes": {"ess": {"mode": "CHARGE_FROM_GRID", "chargePower": 3000}}}),
        );
        assert_eq!(a, ("CHARGE_FROM_GRID".to_string(), Some(3000.0)));
        assert_eq!(answer(&json!({})).0, "OFF");
    }
}
