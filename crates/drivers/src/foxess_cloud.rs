//! FoxESS inverters (and the same platform as Waaree Digital) through the FoxESS Cloud
//! OpenAPI.
//!
//! Requests carry the headers `token` (API key from the cloud portal), `timestamp` (ms),
//! `signature` = MD5 hex of `path + "\r\n" + token + "\r\n" + timestamp` with a literal
//! backslash-r-backslash-n, and `lang`. Answers are `{errno, result}` (errno 0 for success).
//! `POST /op/v0/device/list` with `{currentPage, pageSize}` lists `data[].deviceSN`; `POST
//! /op/v1/device/real/query` with `{sns: [..]}` answers `[{deviceSN, datas[] {variable,
//! value, unit}}]` with `pvPower`, `feedinPower`, `gridConsumptionPower`, `batChargePower`,
//! `batDischargePower` (magnitudes, kW), `invBatPower` (kW, negative while charging) and
//! `SoC` (%). The quota is 1440 calls a day per inverter and one call per second per
//! interface.

use async_trait::async_trait;
use md5::{Digest, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FoxessCloudConfig {
    pub api_key: String,
    /// Inverter serial number; the first inverter of the account when empty.
    #[serde(default)]
    pub serial: Option<String>,
    /// API server (`https://www.foxesscloud.com`, Waaree: `https://digital.waaree.com`).
    #[serde(default = "server")]
    pub server: String,
}

fn server() -> String {
    "https://www.foxesscloud.com".into()
}

/// The `signature` header.
pub fn signature(path: &str, token: &str, ts: i64) -> String {
    Md5::digest(format!("{path}\\r\\n{token}\\r\\n{ts}").as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A variable in W (kW values converted) from a real-time answer.
pub fn var_w(datas: &Json, name: &str) -> Option<f64> {
    let d = datas
        .as_array()?
        .iter()
        .find(|d| d.get("variable").and_then(Json::as_str) == Some(name))?;
    let v = d.get("value").and_then(crate::vehicles::num)?;
    let unit = d.get("unit").and_then(Json::as_str).unwrap_or("kW");
    Some(match unit.trim() {
        "W" | "w" => v,
        "%" => v,
        _ => v * 1000.0,
    })
}

pub struct FoxessCloud {
    cfg: FoxessCloudConfig,
    sn: Option<String>,
    battery: bool,
    grid: bool,
}

impl FoxessCloud {
    pub fn new(cfg: FoxessCloudConfig) -> Self {
        Self {
            cfg,
            sn: None,
            battery: false,
            grid: false,
        }
    }

    async fn call(&self, cx: &DriverCx, path: &str, body: Json) -> Result<Json> {
        let ts = cx.now().as_millisecond();
        let token = self.cfg.api_key.trim();
        let base = self.cfg.server.trim().trim_end_matches('/');
        let r = cx
            .http
            .send(
                Request::post(format!("{base}{path}"))
                    .header("token", token)
                    .header("timestamp", ts.to_string())
                    .header("signature", signature(path, token, ts))
                    .header("lang", "en")
                    .json(&body),
            )
            .await?;
        let v: Json = r.json()?;
        match v.get("errno").and_then(Json::as_i64) {
            Some(0) => Ok(v.get("result").cloned().unwrap_or(Json::Null)),
            Some(e) => Err(Error::Device(format!(
                "FoxESS Cloud: errno {e} {}",
                v.get("msg").and_then(Json::as_str).unwrap_or_default()
            ))),
            None => Err(Error::Protocol("FoxESS Cloud: no errno".into())),
        }
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(s) = &self.sn {
            return Ok(s.clone());
        }
        let sn = match self
            .cfg
            .serial
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => s.to_owned(),
            None => self
                .call(
                    cx,
                    "/op/v0/device/list",
                    json!({"currentPage": 1, "pageSize": 50}),
                )
                .await?
                .pointer("/data/0/deviceSN")
                .and_then(Json::as_str)
                .map(str::to_owned)
                .ok_or_else(|| Error::Config("no inverter in the FoxESS account".into()))?,
        };
        self.sn = Some(sn.clone());
        Ok(sn)
    }

    async fn real(&mut self, cx: &DriverCx) -> Result<Json> {
        let sn = self.find(cx).await?;
        let r = self
            .call(cx, "/op/v1/device/real/query", json!({"sns": [sn]}))
            .await?;
        Ok(r.as_array()
            .and_then(|a| {
                a.iter()
                    .find(|d| d.get("deviceSN").and_then(Json::as_str) == Some(sn.as_str()))
            })
            .and_then(|d| d.get("datas").cloned())
            .unwrap_or(Json::Null))
    }
}

#[async_trait]
impl Driver for FoxessCloud {
    fn describe(&self) -> DeviceDescription {
        let mut assets = vec![AssetDescription {
            key: "pv".into(),
            kind: AssetKind::Pv,
            capabilities: vec![Capability::Reads(Channel::Power)],
        }];
        if self.grid {
            assets.push(AssetDescription {
                key: "grid".into(),
                kind: AssetKind::Grid,
                capabilities: vec![Capability::Reads(Channel::Power)],
            });
        }
        if self.battery {
            assets.push(AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
            });
        }
        DeviceDescription {
            vendor: "FoxESS".into(),
            model: "FoxESS Cloud".into(),
            serial: self.sn.clone(),
            firmware: None,
            assets,
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(300)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let d = self.real(cx).await?;
        self.grid = var_w(&d, "gridConsumptionPower").is_some() && var_w(&d, "feedinPower").is_some();
        self.battery = var_w(&d, "SoC").is_some();
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self.real(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        let mut push = |a: &str, c: Channel, x: Value| out.push(ChannelUpdate::new(a, c, x, now));
        if let Some(w) = var_w(&d, "pvPower") {
            push("pv", Channel::Power, Value::Power(Power::watts(-w.abs())));
        }
        if self.grid
            && let (Some(i), Some(e)) = (var_w(&d, "gridConsumptionPower"), var_w(&d, "feedinPower"))
        {
            push(
                "grid",
                Channel::Power,
                Value::Power(Power::watts(i.abs() - e.abs())),
            );
        }
        if self.battery {
            let w = match (var_w(&d, "batChargePower"), var_w(&d, "batDischargePower")) {
                (Some(c), Some(dc)) => Some(c.abs() - dc.abs()),
                _ => var_w(&d, "invBatPower").map(|w| -w),
            };
            if let Some(w) = w {
                push("battery", Channel::Power, Value::Power(Power::watts(w)));
            }
            if let Some(s) = var_w(&d, "SoC") {
                push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
            }
        }
        Ok(out)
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
    fn parts() {
        let expect: String = Md5::digest(b"/op/v0/device/list\\r\\nkey\\r\\n123")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(signature("/op/v0/device/list", "key", 123), expect);
        let d = json!([{"variable": "pvPower", "value": 2.5, "unit": "kW"}, {"variable": "SoC", "value": 64, "unit": "%"}]);
        assert_eq!(var_w(&d, "pvPower"), Some(2500.0));
        assert_eq!(var_w(&d, "SoC"), Some(64.0));
    }
}
