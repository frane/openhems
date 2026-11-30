//! OpenDTU gateways for microinverters: live data and non-persistent power limits.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Direction, Value};
use openhems_units::{Energy, Power};
use serde_json::Value as Json;

pub struct OpenDtu {
    base: String,
    user: String,
    password: Option<String>,
    serials: Vec<String>,
}

impl OpenDtu {
    pub fn new(host: &str, password: Option<String>) -> Self {
        let base = if host.starts_with("http") {
            host.trim_end_matches('/').to_owned()
        } else {
            format!("http://{host}")
        };
        Self {
            base,
            user: "admin".into(),
            password,
            serials: Vec::new(),
        }
    }
}

pub fn updates(v: &Json, now: jiff::Timestamp) -> (Vec<ChannelUpdate>, Vec<String>) {
    let mut out = Vec::new();
    if let Some(p) = v.pointer("/total/Power/v").and_then(Json::as_f64) {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-p)),
            now,
        ));
    }
    if let Some(e) = v.pointer("/total/YieldTotal/v").and_then(Json::as_f64) {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::EnergyOut,
            Value::Energy(Energy::kwh(e)),
            now,
        ));
    }
    let serials = v
        .get("inverters")
        .and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|i| i.get("serial").and_then(Json::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    (out, serials)
}

#[async_trait]
impl Driver for OpenDtu {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "OpenDTU".into(),
            model: "DTU".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyOut),
                    Capability::Accepts(Control::PowerLimit(Direction::Out)),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.poll(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = cx
            .http
            .send(Request::get(format!("{}/api/livedata/status", self.base)))
            .await?;
        let (u, s) = updates(&r.json()?, cx.now());
        self.serials = s;
        Ok(u)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::PowerLimit(Direction::Out) {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let pw = self
            .password
            .clone()
            .ok_or_else(|| Error::Config("OpenDTU admin password needed for limits".into()))?;
        let total = v
            .as_power()
            .ok_or_else(|| Error::Unsupported(format!("{v}")))?
            .w()
            .max(0.0);
        let n = self.serials.len().max(1) as f64;
        for s in self.serials.clone() {
            // limit_type 0: absolute, not persistent.
            let data =
                serde_json::json!({ "serial": s, "limit_type": 0, "limit_value": (total / n).round() })
                    .to_string();
            let req = Request::post(format!("{}/api/limit/config", self.base))
                .basic(&self.user, &pw)
                .form(&[("data", data.as_str())]);
            cx.http.send(req).await?.check()?;
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        let Some(pw) = self.password.clone() else {
            return Ok(());
        };
        for s in self.serials.clone() {
            // 100 % relative, not persistent.
            let data = serde_json::json!({ "serial": s, "limit_type": 1, "limit_value": 100 }).to_string();
            let req = Request::post(format!("{}/api/limit/config", self.base))
                .basic(&self.user, &pw)
                .form(&[("data", data.as_str())]);
            cx.http.send(req).await?.check()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let v: Json = serde_json::from_str(
            r#"{"inverters":[{"serial":"114182000001","name":"Roof"}],"total":{"Power":{"v":612.4,"u":"W","d":1},"YieldTotal":{"v":1234.5,"u":"kWh","d":3}}}"#,
        )
        .unwrap();
        let (u, s) = updates(&v, "2026-11-30T10:00:00Z".parse().unwrap());
        assert_eq!(s, vec!["114182000001".to_string()]);
        assert_eq!(u[1].value, Value::Energy(Energy::kwh(1234.5)));
    }
}
