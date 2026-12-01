//! LiveWire electric motorcycles through the LiveWire app cloud.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num, web};

const API: &str = "https://mobileapi.livewire.com/api";
const GIGYA: &str = "https://accounts.us1.gigya.com";
const GIGYA_KEY: &str = "4_6aX8cf8RFVt6F3JQQZaF3A";

#[derive(Default)]
pub struct LiveWire {
    bike: Option<String>,
}

impl LiveWire {
    fn device(cx: &mut Cx<'_>) -> String {
        if let Some(d) = cx.state.str("device_id") {
            return d.to_owned();
        }
        let d = web::random_string(32);
        cx.state.set("device_id", d.clone());
        cx.state.save();
        d
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.str("jwt") {
            return Ok(t.to_owned());
        }
        let (u, p) = (cx.cfg.user.clone(), cx.cfg.password.clone());
        let l = cx
            .json(Request::post(format!("{GIGYA}/accounts.login")).form(&[
                ("apiKey", GIGYA_KEY),
                ("loginID", u.as_str()),
                ("password", p.as_str()),
                ("include", "profile,data"),
                ("format", "json"),
            ]))
            .await?;
        if num(&l["errorCode"]).unwrap_or(0.0) != 0.0 {
            return Err(Error::Device(format!(
                "sign-in refused: {}",
                l["errorMessage"].as_str().unwrap_or("")
            )));
        }
        let uid = l["UID"]
            .as_str()
            .ok_or_else(|| Error::Device("no account id".into()))?;
        let dev = Self::device(cx);
        let s = cx
            .json(
                Request::post(format!("{API}/session"))
                    .header("User-Agent", "Android")
                    .header("Accept-Language", "en-US")
                    .header("model", "Pixel 8")
                    .header("osVersion", "34")
                    .json(&serde_json::json!({"UID": uid, "deviceUUID": dev, "dataCenter": "us1"})),
            )
            .await?;
        let jwt = s["jwt"]
            .as_str()
            .ok_or_else(|| Error::Device("no session".into()))?
            .to_owned();
        cx.state.set("jwt", jwt.clone());
        cx.state.save();
        Ok(jwt)
    }

    async fn get(&mut self, cx: &mut Cx<'_>, url: String) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let r = cx
            .json(Request::get(url).query(&[("brand", "LiveWire")]).bearer(&t))
            .await;
        if r.is_err() {
            cx.state.remove("jwt");
        }
        r
    }
}

#[async_trait]
impl CloudVehicle for LiveWire {
    fn vendor(&self) -> String {
        "LiveWire".into()
    }

    fn model(&self) -> String {
        "Motorcycle".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.bike.is_none() {
            let dev = Self::device(cx);
            let v = self
                .get(cx, format!("{API}/getAllbikes/pairingStatus?deviceUUID={dev}"))
                .await?;
            self.bike = at(&v, "bikes")
                .as_array()
                .into_iter()
                .flatten()
                .find(|b| cx.cfg.vin.is_empty() || at(b, "vin").as_str() == Some(cx.cfg.vin.as_str()))
                .and_then(|b| at(b, "id").as_str().map(str::to_owned));
        }
        let id = self
            .bike
            .clone()
            .ok_or_else(|| Error::Config("no motorcycle paired with the account".into()))?;
        let v = self.get(cx, format!("{API}/bikes/{id}/charging/status")).await?;
        let c = at(&v, "bikeChargingData");
        Ok(VehicleStatus {
            soc: num(at(c, "batteryPercentage")),
            range_km: num(at(c, "range")).map(|mi| mi * 1.609344),
            plugged: at(c, "pluggedIn").as_bool(),
            charging: at(c, "chargingStatus").as_bool(),
            limit_soc: num(at(c, "maxLimit")).filter(|x| *x > 0.0),
            ..Default::default()
        })
    }
}
