//! Eleven Energy hybrid inverters through the Eleven Energy cloud API.
//!
//! `https://portal.elevenenergy.co.uk/api/v1/` with an API key from the app (Site & System
//! Settings, Access) as bearer token. `GET site` lists `devices[] {deviceId, type}`
//! (`hybridinverter`); `GET devices/<id>` answers `pv.power` (kW), `battery.stateOfCharge`
//! (%), `operatingMode.workMode`, `status` and `online`. `POST devices/<id>/operatingMode`
//! with `workMode` sets the mode: `selfConsumption`, `forceCharge` (`targetSoc`, `rate` in
//! kW at the battery), `gridExport` (`targetSoc`, `rate` in kW at the grid connection),
//! `pvExportPriority`, `idleBattery` (`allowCharge`, `allowDischarge`), `targetSoc` and
//! `reset`.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const API: &str = "https://portal.elevenenergy.co.uk/api/v1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElevenEnergyConfig {
    pub token: String,
    /// Device ID of the inverter; the site's only inverter when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

/// The request body of a mode (`self_consumption`, `hold`, `charge`, `pv_export`, `reset`).
pub fn mode_body(mode: &str) -> Option<Json> {
    Some(match mode {
        "self_consumption" | "auto" => json!({"workMode": "selfConsumption"}),
        "hold" | "standby" => {
            json!({"workMode": "idleBattery", "allowCharge": false, "allowDischarge": false})
        }
        "charge_only" => json!({"workMode": "idleBattery", "allowCharge": true, "allowDischarge": false}),
        "charge" => json!({"workMode": "forceCharge", "targetSoc": 100}),
        "pv_export" => json!({"workMode": "pvExportPriority"}),
        "reset" => json!({"workMode": "reset"}),
        _ => return None,
    })
}

pub struct ElevenEnergy {
    cfg: ElevenEnergyConfig,
    device: Option<String>,
}

impl ElevenEnergy {
    pub fn new(cfg: ElevenEnergyConfig) -> Self {
        Self { cfg, device: None }
    }

    fn req(&self, r: Request) -> Request {
        r.bearer(self.cfg.token.trim())
            .header("accept", "application/json")
    }

    async fn find(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(d) = &self.device {
            return Ok(d.clone());
        }
        if let Some(d) = self
            .cfg
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.device = Some(d.to_owned());
            return Ok(d.to_owned());
        }
        let r = cx
            .http
            .send(self.req(Request::get(format!("{API}/site"))))
            .await?;
        if matches!(r.status, 401 | 403) {
            return Err(Error::Config("Eleven Energy refused the API key".into()));
        }
        let v: Json = r.json()?;
        let inv: Vec<String> = v
            .get("devices")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter(|d| d.get("type").and_then(Json::as_str) == Some("hybridinverter"))
            .filter_map(|d| d.get("deviceId").and_then(Json::as_str).map(str::to_owned))
            .collect();
        match inv.as_slice() {
            [one] => {
                self.device = Some(one.clone());
                Ok(one.clone())
            }
            [] => Err(Error::Config("no inverter on the Eleven Energy site".into())),
            _ => Err(Error::Config(
                "the site has several inverters, enter the device ID".into(),
            )),
        }
    }
}

#[async_trait]
impl Driver for ElevenEnergy {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Eleven Energy".into(),
            model: "Hybrid inverter (cloud)".into(),
            serial: self.device.clone(),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Soc),
                        Capability::Reads(Channel::ControlMode),
                        Capability::Accepts(Control::Mode),
                    ],
                },
            ],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.find(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let id = self.find(cx).await?;
        let v: Json = cx
            .http
            .send(self.req(Request::get(format!("{API}/devices/{id}"))))
            .await?
            .json()?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(kw) = v.pointer("/pv/power").and_then(crate::vehicles::num) {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-kw.abs() * 1000.0)),
                now,
            ));
        }
        if let Some(s) = v.pointer("/battery/stateOfCharge").and_then(crate::vehicles::num) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(s)),
                now,
            ));
        }
        if let Some(m) = v.pointer("/operatingMode/workMode").and_then(Json::as_str) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::ControlMode,
                Value::Text(m.to_owned()),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Mode {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let mode = match v {
            Value::Text(t) => t.clone(),
            other => other.to_string(),
        };
        let body = mode_body(mode.trim()).ok_or_else(|| Error::Unsupported(format!("mode {mode}")))?;
        let id = self.find(cx).await?;
        let r = cx
            .http
            .send(self.req(Request::post(format!("{API}/devices/{id}/operatingMode")).json(&body)))
            .await?;
        if r.status == 403 {
            return Err(Error::Config("the API key has no control permission".into()));
        }
        r.check()?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.device.is_some() {
            self.apply(cx, "battery", Control::Mode, &Value::Text("reset".into()))
                .await
                .map(|_| ())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        assert_eq!(mode_body("charge").unwrap()["workMode"], "forceCharge");
        assert_eq!(mode_body("hold").unwrap()["allowDischarge"], false);
        assert!(mode_body("bogus").is_none());
    }
}
