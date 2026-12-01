//! Vehicles of many makers through TRONITY (API client id and secret).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use openhems_model::Control;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const API: &str = "https://api.tronity.tech";

#[derive(Default)]
pub struct Tronity {
    vehicle: Option<(String, String, Vec<String>)>,
}

impl Tronity {
    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let v = cx
            .json(
                Request::post(format!("{API}/authentication")).json(&serde_json::json!({
                    "client_id": cx.cfg.client_id,
                    "client_secret": cx.cfg.token,
                    "grant_type": "app",
                })),
            )
            .await?;
        cx.state.store_tokens(&v, cx.now)
    }
}

#[async_trait]
impl CloudVehicle for Tronity {
    fn vendor(&self) -> String {
        "TRONITY".into()
    }

    fn model(&self) -> String {
        self.vehicle
            .as_ref()
            .map(|v| v.1.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Vehicle".into())
    }

    fn controls(&self) -> Vec<Control> {
        if self
            .vehicle
            .as_ref()
            .is_none_or(|v| v.2.iter().any(|s| s == "tronity_control_charging"))
        {
            vec![Control::Start]
        } else {
            Vec::new()
        }
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let t = self.token(cx).await?;
        if self.vehicle.is_none() {
            let v = cx
                .json(Request::get(format!("{API}/tronity/vehicles")).bearer(&t))
                .await?;
            let car = at(&v, "data")
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| cx.cfg.vin.is_empty() || at(c, "vin").as_str() == Some(cx.cfg.vin.as_str()))
                .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
            let scopes = at(car, "scopes")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect();
            self.vehicle = Some((
                at(car, "id").as_str().unwrap_or("").to_owned(),
                at(car, "displayName").as_str().unwrap_or("").to_owned(),
                scopes,
            ));
        }
        let id = self.vehicle.as_ref().map(|v| v.0.clone()).unwrap_or_default();
        let b = cx
            .json(Request::get(format!("{API}/tronity/vehicles/{id}/last_record")).bearer(&t))
            .await?;
        let charging = at(&b, "charging").as_str().map(|c| c == "Charging");
        Ok(VehicleStatus {
            soc: num(at(&b, "level")),
            range_km: num(at(&b, "range")),
            plugged: at(&b, "plugged").as_bool(),
            charging,
            position: num(at(&b, "latitude")).zip(num(at(&b, "longitude"))),
            ..Default::default()
        })
    }

    async fn charge(&mut self, cx: &mut Cx<'_>, on: bool) -> Result<()> {
        let t = self.token(cx).await?;
        let id = self.vehicle.as_ref().map(|v| v.0.clone()).unwrap_or_default();
        let a = if on { "start_charging" } else { "stop_charging" };
        let r = cx
            .session
            .send(Request::post(format!("{API}/tronity/vehicles/{id}/{a}")).bearer(&t))
            .await?;
        // 405: the car is already in that state.
        if r.is_success() || r.status == 405 {
            Ok(())
        } else {
            Err(Error::Device(format!("HTTP {}", r.status)))
        }
    }
}
