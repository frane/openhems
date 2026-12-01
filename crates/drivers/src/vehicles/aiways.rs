//! Aiways U5 and U6 through the Aiways app cloud.

use async_trait::async_trait;
use md5::Digest;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const API: &str = "https://coiapp-api-eu.ai-ways.com:10443";

#[derive(Default)]
pub struct Aiways {
    session: Option<(String, i64)>,
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let vc = at(v, "data/vc");
    let sts = num(at(vc, "chargeSts"));
    VehicleStatus {
        soc: num(at(vc, "soc")),
        range_km: num(at(vc, "drivingRange")),
        plugged: sts.map(|s| s == 1.0 || s == 4.0),
        charging: sts.map(|s| s == 1.0),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Aiways {
    fn vendor(&self) -> String {
        "Aiways".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if cx.cfg.vin.is_empty() {
            return Err(Error::Config("VIN missing".into()));
        }
        if self.session.is_none() {
            let hash: String = md5::Md5::digest(cx.cfg.password.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let v = cx
                .json(
                    Request::post(format!("{API}/aiways-passport-service/passport/login/password"))
                        .json(&serde_json::json!({"account": cx.cfg.user, "password": hash})),
                )
                .await?;
            let d = at(&v, "data");
            let token = d["token"].as_str().ok_or_else(|| {
                Error::Device(at(&v, "message").as_str().unwrap_or("sign-in refused").to_owned())
            })?;
            self.session = Some((token.to_owned(), num(&d["userId"]).unwrap_or(0.0) as i64));
        }
        let (token, user) = self.session.clone().unwrap_or_default();
        let r = cx
            .json(
                Request::post(format!("{API}/app/vc/getCondition"))
                    .header("Token", token)
                    .header("Accept", "application/json")
                    .json(&serde_json::json!({"userId": user, "vin": cx.cfg.vin})),
            )
            .await;
        match r {
            Ok(v) if !at(&v, "data").is_null() => Ok(parse(&v)),
            Ok(v) => {
                self.session = None;
                Err(Error::Device(
                    at(&v, "message").as_str().unwrap_or("no data").to_owned(),
                ))
            }
            Err(e) => {
                self.session = None;
                Err(e)
            }
        }
    }
}
