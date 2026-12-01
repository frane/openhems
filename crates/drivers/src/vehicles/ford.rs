//! Ford through FordConnect Query, the official API (application of the household:
//! client id, client secret, redirect address), and the older FordConnect API.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, OAuthApp, VehicleStatus, at, num};

pub const QUERY: OAuthApp = OAuthApp {
    auth: "https://api.vehicle.ford.com/fcon-public/v1/auth/init",
    token: "https://api.vehicle.ford.com/dah2vb2cprod.onmicrosoft.com/oauth2/v2.0/token?p=B2C_1A_FCON_AUTHORIZE",
    scopes: "openid offline_access",
    basic: false,
};

pub const CONNECT: OAuthApp = OAuthApp {
    auth: "https://dah2vb2cprod.b2clogin.com/914d88b1-3523-4bf6-9be4-1b96b4f6f919/oauth2/v2.0/token?p=B2C_1A_signup_signin_common",
    token: "https://dah2vb2cprod.b2clogin.com/914d88b1-3523-4bf6-9be4-1b96b4f6f919/oauth2/v2.0/token?p=B2C_1A_signup_signin_common",
    scopes: "openid offline_access",
    basic: false,
};

const QUERY_API: &str = "https://api.vehicle.ford.com/fcon-query";
const CONNECT_API: &str = "https://api.mps.ford.com/api/fordconnect";
const APPLICATION_ID: &str = "AFDC085B-377A-4351-B23E-5E1D35FB3700";

pub struct Ford {
    query: bool,
    vin: Option<String>,
}

impl Ford {
    pub fn new(query: bool) -> Self {
        Self { query, vin: None }
    }
}

pub fn parse_query(t: &serde_json::Value) -> VehicleStatus {
    let m = at(t, "metrics");
    let plug = at(m, "xevPlugChargerStatus/value").as_str();
    VehicleStatus {
        soc: num(at(m, "xevBatteryStateOfCharge/value")),
        range_km: num(at(m, "xevBatteryRange/value")),
        plugged: plug.map(|p| p == "CONNECTED" || p == "CHARGING"),
        charging: plug.map(|p| p == "CHARGING"),
        position: num(at(m, "position/value/location/lat")).zip(num(at(m, "position/value/location/lon"))),
        status: plug.map(str::to_owned),
        ..Default::default()
    }
}

pub fn parse_connect(v: &serde_json::Value) -> VehicleStatus {
    let car = at(v, "vehicle");
    let plugged = at(car, "vehicleStatus/plugStatus/value").as_bool();
    VehicleStatus {
        soc: num(at(car, "vehicleDetails/batteryChargeLevel/value")),
        range_km: num(at(car, "vehicleDetails/batteryChargeLevel/distanceToEmpty")),
        plugged,
        charging: plugged
            .map(|p| p && at(car, "vehicleStatus/chargingStatus/value").as_str() == Some("Charging")),
        position: num(at(car, "vehicleLocation/latitude")).zip(num(at(car, "vehicleLocation/longitude"))),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Ford {
    fn vendor(&self) -> String {
        "Ford".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let (id, secret) = (cx.cfg.client_id.clone(), cx.cfg.token.clone());
        if self.query {
            let t = QUERY.access(cx, &id, &secret).await?;
            let v = cx
                .json(Request::get(format!("{QUERY_API}/v1/telemetry")).bearer(&t))
                .await?;
            return Ok(parse_query(&v));
        }
        let t = CONNECT.access(cx, &id, &secret).await?;
        if self.vin.is_none() {
            let v = cx
                .json(
                    Request::get(format!("{CONNECT_API}/v3/vehicles"))
                        .bearer(&t)
                        .header("Application-Id", APPLICATION_ID),
                )
                .await?;
            self.vin = at(&v, "vehicles")
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| cx.cfg.vin.is_empty() || at(c, "vin").as_str() == Some(cx.cfg.vin.as_str()))
                .and_then(|c| at(c, "vehicleId").as_str().map(str::to_owned));
        }
        let vid = self
            .vin
            .clone()
            .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
        let v = cx
            .json(
                Request::get(format!("{CONNECT_API}/v3/vehicles/{vid}"))
                    .bearer(&t)
                    .header("Application-Id", APPLICATION_ID),
            )
            .await?;
        Ok(parse_connect(&v))
    }
}
