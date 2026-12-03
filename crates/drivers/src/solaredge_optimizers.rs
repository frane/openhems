//! SolarEdge power optimizers (panel level) through the SolarEdge monitoring portal, with
//! the portal account (basic authentication).
//!
//! `GET https://monitoring.solaredge.com/solaredge-apigw/api/sites/<site>/layout/logical`
//! answers the site tree `logicalTree {children[] {data {id, name}, children}}`: the
//! inverters (one level further down below a node named "Production Meter"), under each
//! inverter its strings (nodes named "String …", or one level further down), and under each
//! string its optimizers. `GET https://monitoringpublic.solaredge.com/
//! solaredge-web/p/publicSystemData?reporterId=<optimizer>&type=panel&activeTab=0&
//! fieldId=<site>&isPublic=true&locale=en_US` answers a page with a JSON object holding
//! `lastMeasurementDate` (empty for an optimizer without data) and `measurements` with
//! `"Power [W]"`, `"Voltage [V]"`, `"Current [A]"`. The driver reports the sum of the
//! optimizers' power as the PV power.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolaredgeOptimizersConfig {
    pub username: String,
    pub password: String,
    /// Site ID (in the portal address).
    pub site_id: String,
}

/// IDs of the optimizers in a logical layout.
pub fn optimizers(layout: &Json) -> Vec<String> {
    let kids = |n: &Json| -> Vec<Json> {
        n.get("children")
            .and_then(Json::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let name = |n: &Json| {
        n.pointer("/data/name")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_ascii_uppercase()
    };
    let id = |n: &Json| {
        n.pointer("/data/id")
            .map(|v| v.to_string().trim_matches('"').to_owned())
    };
    let Some(tree) = layout.get("logicalTree") else {
        return Vec::new();
    };
    let mut inverters = Vec::new();
    for c in kids(tree) {
        if name(&c).contains("PRODUCTION METER") {
            inverters.extend(kids(&c));
        } else {
            inverters.push(c);
        }
    }
    let mut out = Vec::new();
    for inv in inverters {
        for c in kids(&inv) {
            let strings = if name(&c).contains("STRING") {
                vec![c]
            } else {
                kids(&c)
            };
            for st in strings {
                out.extend(kids(&st).iter().filter_map(id));
            }
        }
    }
    out
}

/// The first JSON object in a page.
pub fn first_object(page: &str) -> Option<Json> {
    let mut from = 0;
    while let Some(i) = page[from..].find('{') {
        let start = from + i;
        let mut de = serde_json::Deserializer::from_str(&page[start..]).into_iter::<Json>();
        if let Some(Ok(v @ Json::Object(_))) = de.next() {
            return Some(v);
        }
        from = start + 1;
    }
    None
}

/// Power of one optimizer (W), `None` without a measurement.
pub fn optimizer_power(data: &Json) -> Option<f64> {
    if data
        .get("lastMeasurementDate")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .is_empty()
    {
        return None;
    }
    data.pointer("/measurements/Power [W]")
        .and_then(crate::vehicles::num)
}

pub struct SolaredgeOptimizers {
    cfg: SolaredgeOptimizersConfig,
    ids: Vec<String>,
}

impl SolaredgeOptimizers {
    pub fn new(cfg: SolaredgeOptimizersConfig) -> Self {
        Self { cfg, ids: Vec::new() }
    }

    fn auth(&self, r: Request) -> Request {
        r.basic(self.cfg.username.trim(), &self.cfg.password)
    }
}

#[async_trait]
impl Driver for SolaredgeOptimizers {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "SolarEdge".into(),
            model: format!("Power optimizers ({})", self.ids.len()),
            serial: Some(self.cfg.site_id.trim().to_owned()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(300)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let site = self.cfg.site_id.trim();
        let r = cx
            .http
            .send(self.auth(Request::get(format!(
                "https://monitoring.solaredge.com/solaredge-apigw/api/sites/{site}/layout/logical"
            ))))
            .await?;
        if r.status == 401 || r.status == 403 {
            return Err(Error::Config("SolarEdge refused the portal account".into()));
        }
        self.ids = optimizers(&r.json()?);
        if self.ids.is_empty() {
            return Err(Error::Config("no optimizers in this site's layout".into()));
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let site = self.cfg.site_id.trim().to_owned();
        let mut total = 0.0;
        let mut any = false;
        for id in self.ids.clone() {
            let r = cx
                .http
                .send(self.auth(Request::get(format!(
                    "https://monitoringpublic.solaredge.com/solaredge-web/p/publicSystemData?reporterId={id}&type=panel&activeTab=0&fieldId={site}&isPublic=true&locale=en_US"
                ))))
                .await?;
            r.check()?;
            if let Some(w) = first_object(&String::from_utf8_lossy(&r.body))
                .as_ref()
                .and_then(optimizer_power)
            {
                total += w;
                any = true;
            }
        }
        if !any {
            return Ok(Vec::new());
        }
        Ok(vec![ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-total.abs())),
            cx.now(),
        )])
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
    use serde_json::json;

    #[test]
    fn layout_and_page() {
        let l = json!({"siteId": 1, "logicalTree": {"children": [
            {"data": {"id": 10, "name": "Inverter 1", "type": "INVERTER"}, "children": [
                {"data": {"id": 20, "name": "String 1.1", "type": "STRING"}, "children": [
                    {"data": {"id": 31, "name": "1.1.1"}, "children": []},
                    {"data": {"id": 32, "name": "1.1.2"}, "children": []}]}]}]}});
        assert_eq!(optimizers(&l), vec!["31".to_string(), "32".to_string()]);
        let page = r#"<script>var x = 1; SED.data = {"serialNumber":"A","lastMeasurementDate":"Tue Dec 01 12:00:00 GMT 2026","measurements":{"Power [W]":"231.5","Voltage [V]":"36"}};</script>"#;
        assert_eq!(first_object(page).as_ref().and_then(optimizer_power), Some(231.5));
        assert_eq!(optimizer_power(&json!({"lastMeasurementDate": ""})), None);
    }
}
