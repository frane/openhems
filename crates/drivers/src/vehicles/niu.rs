//! NIU e-scooters through the NIU app cloud (account, password, scooter serial number).

use async_trait::async_trait;
use md5::Digest;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const AUTH: &str = "https://account-fk.niu.com";
const API: &str = "https://app-api-fk.niu.com";

#[derive(Default)]
pub struct Niu;

impl Niu {
    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let hash: String = md5::Md5::digest(cx.cfg.password.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let user = cx.cfg.user.clone();
        let v = cx
            .json(Request::post(format!("{AUTH}/v3/api/oauth2/token")).form(&[
                ("account", user.as_str()),
                ("password", &hash),
                ("grant_type", "password"),
                ("scope", "base"),
                ("app_id", "niu_8xt1afu6"),
            ]))
            .await?;
        let t = at(&v, "data/token");
        let access = t["access_token"]
            .as_str()
            .ok_or_else(|| {
                Error::Device(format!(
                    "sign-in refused: {}",
                    at(&v, "desc").as_str().unwrap_or("")
                ))
            })?
            .to_owned();
        let exp = t["token_expires_in"]
            .as_i64()
            .filter(|e| *e > cx.now)
            .unwrap_or(cx.now + 3600);
        cx.state.set("access_token", access.clone());
        cx.state.set("expires_at", exp);
        cx.state.save();
        Ok(access)
    }
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let d = at(v, "data");
    VehicleStatus {
        soc: num(at(d, "batteries/compartmentA/batteryCharging")),
        range_km: num(at(d, "estimatedMileage")),
        plugged: at(d, "isConnected").as_bool(),
        charging: num(at(d, "isCharging")).map(|c| c > 0.0),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Niu {
    fn vendor(&self) -> String {
        "NIU".into()
    }

    fn model(&self) -> String {
        "E-scooter".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let sn = cx.cfg.vin.to_ascii_uppercase();
        if sn.is_empty() {
            return Err(Error::Config("serial number missing".into()));
        }
        let t = self.token(cx).await?;
        let v = cx
            .json(
                Request::get(format!("{API}/v3/motor_data/index_info?sn={sn}"))
                    .header("token", t)
                    .header("Content-Type", "application/x-www-form-urlencoded"),
            )
            .await;
        if v.is_err() {
            cx.state.remove("access_token");
        }
        Ok(parse(&v?))
    }
}
