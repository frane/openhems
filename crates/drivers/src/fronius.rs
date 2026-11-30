//! Fronius Solar API v1 (read-only power flow of Symo/Primo/GEN24 systems).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power, Soc};
use serde_json::Value as Json;

pub struct Fronius {
    base: String,
}

impl Fronius {
    pub fn new(host: &str) -> Self {
        let base = if host.starts_with("http") {
            host.trim_end_matches('/').to_owned()
        } else {
            format!("http://{host}")
        };
        Self { base }
    }
}

pub fn updates(v: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let site = v.pointer("/Body/Data/Site");
    let g = |k: &str| site.and_then(|s| s.get(k)).and_then(Json::as_f64);
    let mut out = Vec::new();
    // P_Grid: + from grid. P_PV: + production. P_Akku: + discharging.
    if let Some(p) = g("P_Grid") {
        out.push(ChannelUpdate::new(
            "grid",
            Channel::Power,
            Value::Power(Power::watts(p)),
            now,
        ));
    }
    out.push(ChannelUpdate::new(
        "pv",
        Channel::Power,
        Value::Power(Power::watts(-g("P_PV").unwrap_or(0.0))),
        now,
    ));
    if let Some(p) = g("P_Akku") {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(-p)),
            now,
        ));
    }
    if let Some(e) = g("E_Total") {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::EnergyOut,
            Value::Energy(Energy::wh(e)),
            now,
        ));
    }
    let soc = v
        .pointer("/Body/Data/Inverters")
        .and_then(Json::as_object)
        .and_then(|m| m.values().find_map(|i| i.get("SOC").and_then(Json::as_f64)));
    if let Some(s) = soc {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Soc,
            Value::Soc(Soc::percent(s)),
            now,
        ));
    }
    out
}

#[async_trait]
impl Driver for Fronius {
    fn describe(&self) -> DeviceDescription {
        let caps = |c: &[Channel]| c.iter().map(|x| Capability::Reads(*x)).collect();
        DeviceDescription {
            vendor: "Fronius".into(),
            model: "Solar API".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: caps(&[Channel::Power]),
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: caps(&[Channel::Power, Channel::EnergyOut]),
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: caps(&[Channel::Power, Channel::Soc]),
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.poll(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = cx
            .http
            .send(Request::get(format!(
                "{}/solar_api/v1/GetPowerFlowRealtimeData.fcgi",
                self.base
            )))
            .await?;
        Ok(updates(&r.json()?, cx.now()))
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}: use SunSpec for control")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let v: Json = serde_json::from_str(
            r#"{"Body":{"Data":{"Inverters":{"1":{"DT":1,"P":3000,"SOC":64.5}},
            "Site":{"E_Total":9876543,"P_Akku":-1500,"P_Grid":-200,"P_Load":-1300,"P_PV":3000}}}}"#,
        )
        .unwrap();
        let u = updates(&v, "2026-11-30T10:00:00Z".parse().unwrap());
        assert!(
            u.iter()
                .any(|x| x.asset == "battery" && x.value == Value::Power(Power::watts(1500.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.asset == "battery" && x.value == Value::Soc(Soc::percent(64.5)))
        );
        assert!(
            u.iter()
                .any(|x| x.asset == "pv" && x.value == Value::Power(Power::watts(-3000.0)))
        );
    }
}
