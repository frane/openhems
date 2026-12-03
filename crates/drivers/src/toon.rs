//! Eneco Toon thermostats with a meter adapter, through their local Z-Wave device list.
//!
//! `GET /hdrv_zwave?action=getDevices.json` answers an object of devices (`dev_<n>`,
//! `dev_<n>.<m>`) with `type`, `CurrentElectricityFlow` (W) and
//! `CurrentElectricityQuantity` (Wh). The meter channels are told apart by type:
//! `elec_delivered_lt/nt` and `elec_received_lt/nt`; `HAE_METER_v2_3/5` import and
//! `_4/6` export; `HAE_METER_v3_*` and `_v4_*`: 3 solar, 4/6 import, 5/7 export; `elec_solar`.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToonConfig {
    pub host: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Role {
    Import,
    Export,
    Solar,
}

pub fn role(ty: &str) -> Option<Role> {
    let t = ty.to_ascii_lowercase();
    if t.contains("elec_delivered") {
        return Some(Role::Import);
    }
    if t.contains("elec_received") {
        return Some(Role::Export);
    }
    if t == "elec_solar" {
        return Some(Role::Solar);
    }
    let p: Vec<&str> = t.split('_').collect();
    if p.len() < 4 || p[0] != "hae" || p[1] != "meter" {
        return None;
    }
    match (p[2], p[p.len() - 1]) {
        ("v2", "3" | "5") => Some(Role::Import),
        ("v2", "4" | "6") => Some(Role::Export),
        ("v3" | "v4", "3") => Some(Role::Solar),
        ("v3" | "v4", "4" | "6") => Some(Role::Import),
        ("v3" | "v4", "5" | "7") => Some(Role::Export),
        _ => None,
    }
}

fn num(v: &Json) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|x: &f64| x.is_finite())
}

/// Sums per role: (flow W, quantity Wh).
pub fn sums(devices: &Json) -> [(Option<f64>, Option<f64>); 3] {
    let mut out = [(None, None); 3];
    for d in devices.as_object().into_iter().flat_map(|m| m.values()) {
        let Some(r) = d.get("type").and_then(Json::as_str).and_then(role) else {
            continue;
        };
        let i = r as usize;
        if let Some(f) = d.get("CurrentElectricityFlow").and_then(num) {
            out[i].0 = Some(out[i].0.unwrap_or(0.0) + f);
        }
        if let Some(q) = d.get("CurrentElectricityQuantity").and_then(num) {
            out[i].1 = Some(out[i].1.unwrap_or(0.0) + q);
        }
    }
    out
}

pub fn updates(devices: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let [imp, exp, solar] = sums(devices);
    let mut out = Vec::new();
    let mut push = |a: &str, c: Channel, v: Value| out.push(ChannelUpdate::new(a, c, v, now));
    if imp.0.is_some() || exp.0.is_some() {
        let w = imp.0.unwrap_or(0.0) - exp.0.unwrap_or(0.0);
        push("grid", Channel::Power, Value::Power(Power::watts(w)));
    }
    if let Some(q) = imp.1 {
        push("grid", Channel::EnergyIn, Value::Energy(Energy::wh(q)));
    }
    if let Some(q) = exp.1 {
        push("grid", Channel::EnergyOut, Value::Energy(Energy::wh(q)));
    }
    if let Some(f) = solar.0 {
        push("pv", Channel::Power, Value::Power(Power::watts(-f.abs())));
    }
    if let Some(q) = solar.1 {
        push("pv", Channel::EnergyOut, Value::Energy(Energy::wh(q)));
    }
    out
}

pub struct Toon {
    cfg: ToonConfig,
}

impl Toon {
    pub fn new(cfg: ToonConfig) -> Self {
        Self { cfg }
    }

    async fn devices(&self, cx: &DriverCx) -> Result<Json> {
        let h = self.cfg.host.trim().trim_end_matches('/');
        let base = if h.starts_with("http") {
            h.to_owned()
        } else {
            format!("http://{h}")
        };
        let r = cx
            .http
            .send(Request::get(format!("{base}/hdrv_zwave?action=getDevices.json")))
            .await?;
        r.check()?;
        let v: Json = r.json()?;
        if !v.is_object() {
            return Err(Error::Protocol("Toon: unexpected answer".into()));
        }
        Ok(v)
    }
}

#[async_trait]
impl Driver for Toon {
    fn describe(&self) -> DeviceDescription {
        let caps = || {
            vec![
                Capability::Reads(Channel::Power),
                Capability::Reads(Channel::EnergyIn),
                Capability::Reads(Channel::EnergyOut),
            ]
        };
        DeviceDescription {
            vendor: "Eneco".into(),
            model: "Toon meter adapter".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: caps(),
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyOut),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.devices(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self.devices(cx).await?;
        Ok(updates(&d, cx.now()))
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meters() {
        let d = serde_json::json!({
            "dev_4": {"type": "HAE_METER_v4", "name": "HAE"},
            "dev_4.3": {"type": "HAE_METER_v4_3", "CurrentElectricityFlow": "1500", "CurrentElectricityQuantity": "120000"},
            "dev_4.4": {"type": "HAE_METER_v4_4", "CurrentElectricityFlow": "200", "CurrentElectricityQuantity": "5000"},
            "dev_4.6": {"type": "HAE_METER_v4_6", "CurrentElectricityFlow": "100", "CurrentElectricityQuantity": "3000"},
            "dev_4.5": {"type": "HAE_METER_v4_5", "CurrentElectricityFlow": "0", "CurrentElectricityQuantity": "9000"},
            "dev_4.7": {"type": "HAE_METER_v4_7", "CurrentElectricityFlow": "NaN"}
        });
        let u = updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(300.0)));
        assert_eq!(u[1].value, Value::Energy(Energy::wh(8000.0)));
        assert_eq!(u[2].value, Value::Energy(Energy::wh(9000.0)));
        assert_eq!(u[3].value, Value::Power(Power::watts(-1500.0)));
        assert_eq!(role("HAE_METER_v2_4"), Some(Role::Export));
        assert_eq!(role("elec_delivered_nt"), Some(Role::Import));
    }
}
