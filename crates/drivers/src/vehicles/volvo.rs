//! Volvo through the official Connected Vehicle and Energy APIs (developer application
//! of the household: client id, client secret, VCC API key, redirect address).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, OAuthApp, VehicleStatus, at, num};

const API: &str = "https://api.volvocars.com";

pub const APP: OAuthApp = OAuthApp {
    auth: "https://auth.volvocars.com/realms/volvocars/protocol/openid-connect/auth",
    token: "https://auth.volvocars.com/realms/volvocars/protocol/openid-connect/token",
    scopes: "openid conve:vehicle_relation energy:state:read conve:odometer_status",
    basic: true,
};

/// Applications created before Volvo's change of sign-in service (until 31 January 2027).
pub const LEGACY: OAuthApp = OAuthApp {
    auth: "https://volvoid.eu.volvocars.com/as/authorization.oauth2",
    token: "https://volvoid.eu.volvocars.com/as/token.oauth2",
    scopes: "openid conve:vehicle_relation energy:state:read conve:odometer_status",
    basic: true,
};

pub fn app(client_id: &str) -> &'static OAuthApp {
    if client_id.starts_with("dc-") {
        &LEGACY
    } else {
        &APP
    }
}

#[derive(Default)]
pub struct Volvo {
    vin: Option<String>,
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let val = |k: &str| at(v, &format!("{k}/value")).clone();
    let conn = val("chargerConnectionStatus");
    VehicleStatus {
        soc: num(&val("batteryChargeLevel")),
        range_km: num(&val("electricRange")),
        limit_soc: num(&val("targetBatteryChargeLevel")),
        plugged: conn.as_str().filter(|s| *s != "FAULT").map(|s| s == "CONNECTED"),
        charging: val("chargingStatus").as_str().map(|s| s == "CHARGING"),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Volvo {
    fn vendor(&self) -> String {
        "Volvo".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let (id, secret, key) = (
            cx.cfg.client_id.clone(),
            cx.cfg.token.clone(),
            cx.cfg.api_key.clone(),
        );
        let t = app(&id).access(cx, &id, &secret).await?;
        if self.vin.is_none() {
            let v = cx
                .json(
                    Request::get(format!("{API}/connected-vehicle/v2/vehicles"))
                        .bearer(&t)
                        .header("vcc-api-key", key.clone()),
                )
                .await?;
            let vins: Vec<String> = at(&v, "data")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| at(c, "vin").as_str().map(str::to_owned))
                .collect();
            self.vin = Some(if cx.cfg.vin.is_empty() {
                vins.first()
                    .cloned()
                    .ok_or_else(|| Error::Config("no vehicle in the Volvo account".into()))?
            } else {
                cx.cfg.vin.clone()
            });
        }
        let vin = self.vin.clone().unwrap_or_default();
        let v = cx
            .json(
                Request::get(format!("{API}/energy/v2/vehicles/{vin}/state"))
                    .bearer(&t)
                    .header("vcc-api-key", key),
            )
            .await?;
        Ok(parse(&v))
    }
}
