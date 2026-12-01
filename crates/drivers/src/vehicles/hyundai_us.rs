//! Hyundai in the United States through Bluelink.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::bluelink;
use super::{CloudVehicle, Cx, VehicleStatus, at};

const BASE: &str = "https://api.telematics.hyundaiusa.com";
const CLIENT_ID: &str = "m66129Bb-em93-SPAHYN-bZ91-am4540zp19920";
const CLIENT_SECRET: &str = "v558o935-6nne-423i-baa8";

#[derive(Default)]
pub struct HyundaiUs {
    car: Option<(String, String, String)>,
}

fn base(r: Request) -> Request {
    r.header("Content-Type", "application/json;charset=UTF-8")
        .header("accept", "application/json, text/plain, */*")
        .header("from", "SPA")
        .header("to", "ISS")
        .header("language", "0")
        .header("offset", "0")
        .header("brandIndicator", "H")
        .header("client_id", CLIENT_ID)
        .header("clientSecret", CLIENT_SECRET)
        .header("refresh", "false")
}

impl HyundaiUs {
    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let v = cx
            .json(
                base(Request::post(format!("{BASE}/v2/ac/oauth/token"))).json(&serde_json::json!({
                    "username": cx.cfg.user,
                    "password": cx.cfg.password,
                })),
            )
            .await?;
        cx.state.store_tokens(&v, cx.now)
    }

    async fn get(&mut self, cx: &mut Cx<'_>, path: &str, car: bool) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let mut r = base(Request::get(format!("{BASE}/ac/v2/{path}")))
            .header("username", cx.cfg.user.clone())
            .header("accessToken", t);
        if car && let Some((vin, reg, generation)) = &self.car {
            r = r
                .header("vin", vin.clone())
                .header("registrationId", reg.clone())
                .header("gen", generation.clone());
            if !cx.cfg.pin.is_empty() {
                r = r.header("blueLinkServicePin", cx.cfg.pin.clone());
            }
        }
        let v = cx.json(r).await;
        if v.is_err() {
            cx.state.remove("access_token");
        }
        v
    }
}

#[async_trait]
impl CloudVehicle for HyundaiUs {
    fn vendor(&self) -> String {
        "Hyundai".into()
    }

    fn model(&self) -> String {
        "Bluelink (United States)".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.car.is_none() {
            let user = cx.cfg.user.clone();
            let v = self.get(cx, &format!("enrollment/details/{user}"), false).await?;
            let car = at(&v, "enrolledVehicleDetails")
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| at(c, "vehicleDetails"))
                .find(|c| cx.cfg.vin.is_empty() || at(c, "vin").as_str() == Some(cx.cfg.vin.as_str()))
                .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
            let s = |k: &str| at(car, k).as_str().unwrap_or("").to_owned();
            self.car = Some((s("vin"), s("regid"), s("vehicleGeneration")));
        }
        let v = self.get(cx, "rcs/rvs/vehicleStatus", true).await?;
        // The same layout as Kia and Hyundai in Europe, without the envelope.
        let wrapped =
            serde_json::json!({"resMsg": {"vehicleStatusInfo": {"vehicleStatus": v["vehicleStatus"]}}});
        Ok(bluelink::parse_status(&wrapped))
    }
}
