//! Samsung SDI home storage (ESS) through its local web interface.
//!
//! `GET http://<host>/R3EMSAPP_REAL.ems?file=ESSRealtimeStatus.json` answers
//! `ESSRealtimeStatus` with `PvPw` (kW), `GridPw` (kW, direction in `GridStusCd`: 0 drawn
//! from the grid, 1 fed in), `PcsPw` (W, direction in `BtStusCd`: 0 discharging,
//! 1 charging, 2 idle), `ConsPw` and `BtSoc` (%).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SamsungEssConfig {
    pub host: String,
}

pub struct SamsungEss {
    cfg: SamsungEssConfig,
}

fn num(v: &Json) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Channel updates from the realtime status answer.
pub fn updates(v: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let s = &v["ESSRealtimeStatus"];
    let mut out = Vec::new();
    let mut push = |a: &str, c: Channel, v: Value| out.push(ChannelUpdate::new(a, c, v, now));
    if let Some(kw) = num(&s["PvPw"]) {
        push("pv", Channel::Power, Value::Power(Power::watts(-kw * 1000.0)));
    }
    if let (Some(kw), Some(dir)) = (num(&s["GridPw"]), num(&s["GridStusCd"])) {
        let w = match dir as i64 {
            0 => Some(kw * 1000.0),
            1 => Some(-kw * 1000.0),
            _ => None,
        };
        if let Some(w) = w {
            push("grid", Channel::Power, Value::Power(Power::watts(w)));
        }
    }
    if let (Some(w), Some(dir)) = (num(&s["PcsPw"]), num(&s["BtStusCd"])) {
        let w = match dir as i64 {
            0 => Some(-w),
            1 => Some(w),
            2 => Some(0.0),
            _ => None,
        };
        if let Some(w) = w {
            push("battery", Channel::Power, Value::Power(Power::watts(w)));
        }
    }
    if let Some(soc) = num(&s["BtSoc"]).filter(|s| (0.0..=100.0).contains(s)) {
        push("battery", Channel::Soc, Value::Soc(Soc::percent(soc)));
    }
    out
}

impl SamsungEss {
    pub fn new(cfg: SamsungEssConfig) -> Self {
        Self { cfg }
    }
}

#[async_trait]
impl Driver for SamsungEss {
    fn describe(&self) -> DeviceDescription {
        let power = || vec![Capability::Reads(Channel::Power)];
        DeviceDescription {
            vendor: "Samsung SDI".into(),
            model: "Home storage (ESS)".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: power(),
                },
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: power(),
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.poll(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let url = format!(
            "http://{}/R3EMSAPP_REAL.ems?file=ESSRealtimeStatus.json",
            self.cfg.host.trim()
        );
        let r = cx.http.send(Request::get(url)).await?;
        r.check()?;
        let v: Json = r.json()?;
        if v.get("ESSRealtimeStatus").is_none() {
            return Err(Error::Protocol(
                "Samsung ESS: no realtime status in the answer".into(),
            ));
        }
        Ok(updates(&v, cx.now()))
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
    fn realtime_status() {
        let v = serde_json::json!({"ESSRealtimeStatus": {"PvPw": 3.2, "GridPw": 0.8, "GridStusCd": 1,
            "PcsPw": 1500, "BtStusCd": 1, "ConsPw": 0.9, "BtSoc": 55}});
        let u = updates(&v, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-3200.0)));
        assert_eq!(u[1].value, Value::Power(Power::watts(-800.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(1500.0)));
        assert_eq!(u[3].value, Value::Soc(Soc::percent(55.0)));
    }
}
