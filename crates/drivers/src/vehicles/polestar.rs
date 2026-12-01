//! Polestar through the Polestar Data Portal (machine-to-machine client of the
//! household: client id, client secret, account id).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const BASE: &str = "https://pc-api.polestar.com/eu-north-1/data-portal/m2m";

#[derive(Default)]
pub struct Polestar {
    vin: Option<String>,
}

impl Polestar {
    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let v = cx
            .json(Request::post(format!("{BASE}/token")).json(&serde_json::json!({
                "clientId": cx.cfg.client_id,
                "clientSecret": cx.cfg.token,
                "scope": "pdp-telemetry/battery pdp-telemetry/odometer pdp-charging/targetSoc",
            })))
            .await?;
        cx.state.store_tokens(&v, cx.now)
    }

    async fn get(&mut self, cx: &mut Cx<'_>, path: &str) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let account = cx.cfg.account.clone();
        cx.json(
            Request::get(format!("{BASE}{path}"))
                .bearer(&t)
                .header("x-client-id", account),
        )
        .await
    }
}

pub fn parse(b: &serde_json::Value) -> VehicleStatus {
    let cs = at(b, "chargingStatusV2").as_str();
    let charging = cs.map(|s| s == "CHARGING_STATUS_CHARGING" || s == "CHARGING_STATUS_SMART_CHARGING");
    VehicleStatus {
        soc: num(at(b, "batteryChargeLevelPercentage")),
        range_km: num(at(b, "estimatedDistanceToEmptyKm")),
        plugged: at(b, "chargerConnectionStatus")
            .as_str()
            .map(|s| s == "CHARGER_CONNECTION_STATUS_CONNECTED")
            .map(|p| p || charging == Some(true)),
        charging,
        status: cs.map(str::to_owned),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Polestar {
    fn vendor(&self) -> String {
        "Polestar".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vin.is_none() {
            let v = self.get(cx, "/v1/vehicles").await?;
            let vins: Vec<String> = at(&v, "data")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect();
            self.vin = Some(if cx.cfg.vin.is_empty() {
                vins.first()
                    .cloned()
                    .ok_or_else(|| Error::Config("no vehicle shared with the data portal client".into()))?
            } else {
                cx.cfg.vin.clone()
            });
        }
        let vin = self.vin.clone().unwrap_or_default();
        let b = self
            .get(cx, &format!("/v1/vehicles/{vin}/telemetry/battery"))
            .await?;
        let mut s = parse(at(&b, "data"));
        if let Ok(t) = self
            .get(cx, &format!("/v1/vehicles/{vin}/charging/target-soc"))
            .await
        {
            s.limit_soc = num(at(&t, "data/targetSoc/batteryChargeTargetLevel"));
        }
        Ok(s)
    }
}
