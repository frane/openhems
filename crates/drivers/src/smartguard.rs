//! Meier Tobler SmartGuard 2.0 heat pump controllers through their local API.
//!
//! `GET /api/v1/system/device/identity` answers `serialNumber`; datapoints are at
//! `/api/v1/1001/<serial>[/<group>/<unit>]/datapoints/<id>` and answer `{"value": ..}`.
//! Datapoints: 1115 outdoor temperature, 2703 Smart Grid status, heat pump 101001 source
//! inlet, 101008/101009 condenser inlet/outlet; heating circuit HK60 (1/2) 1001 flow
//! temperature, 5004 selected mode (written with `POST {"value": ..}`); buffer (2/1) 1001
//! temperature and 3191 heater on; hot water (3/1) 1001 temperature and 4191 heater on.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SmartGuardConfig {
    pub host: String,
}

/// (path below the device, channel).
const POINTS: [(&str, TempRole); 5] = [
    ("datapoints/1115", TempRole::Outdoor),
    ("1/2/datapoints/1001", TempRole::Flow),
    ("datapoints/101009", TempRole::Device),
    ("2/1/datapoints/1001", TempRole::Buffer),
    ("3/1/datapoints/1001", TempRole::HotWater),
];

pub struct SmartGuard {
    cfg: SmartGuardConfig,
    serial: Option<String>,
}

impl SmartGuard {
    pub fn new(cfg: SmartGuardConfig) -> Self {
        Self { cfg, serial: None }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.cfg.host.trim().trim_end_matches('/'))
    }

    async fn get(&self, cx: &DriverCx, path: &str) -> Result<Json> {
        let r = cx
            .http
            .send(Request::get(self.url(path)).header("Accept", "application/json"))
            .await?;
        r.check()?;
        Ok(r.json()?)
    }

    async fn serial(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(s) = &self.serial {
            return Ok(s.clone());
        }
        let v = self.get(cx, "/api/v1/system/device/identity").await?;
        let s = match v.get("serialNumber") {
            Some(Json::String(s)) => s.clone(),
            Some(Json::Number(n)) => n.to_string(),
            _ => return Err(Error::Protocol("SmartGuard: no serial number".into())),
        };
        self.serial = Some(s.clone());
        Ok(s)
    }
}

#[async_trait]
impl Driver for SmartGuard {
    fn describe(&self) -> DeviceDescription {
        let mut caps: Vec<Capability> = POINTS
            .iter()
            .map(|(_, r)| Capability::Reads(Channel::Temperature(*r)))
            .collect();
        caps.push(Capability::Reads(Channel::Status));
        DeviceDescription {
            vendor: "Meier Tobler".into(),
            model: "SmartGuard 2.0".into(),
            serial: self.serial.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: caps,
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.serial(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.serial(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        for (p, role) in POINTS {
            // Modules that are not installed answer an error; they are left out.
            let Ok(v) = self.get(cx, &format!("/api/v1/1001/{s}/{p}")).await else {
                continue;
            };
            if let Some(t) = v
                .get("value")
                .and_then(Json::as_f64)
                .filter(|t| (-50.0..=125.0).contains(t))
            {
                out.push(ChannelUpdate::new(
                    "heat_pump",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
        }
        if let Ok(v) = self.get(cx, &format!("/api/v1/1001/{s}/datapoints/2703")).await
            && let Some(sg) = v.get("value").and_then(Json::as_i64)
        {
            out.push(ChannelUpdate::new(
                "heat_pump",
                Channel::Status,
                Value::Text(format!("Smart Grid {sg}")),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }
}
