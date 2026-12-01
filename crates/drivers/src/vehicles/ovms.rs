//! Vehicles with an Open Vehicle Monitoring System module, through an OVMS server.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

#[derive(Default)]
pub struct Ovms {
    logged_in: bool,
}

impl Ovms {
    fn base(cx: &Cx<'_>) -> String {
        let host = if cx.cfg.server.is_empty() {
            "api.openvehicles.com"
        } else {
            cx.cfg.server.as_str()
        };
        format!("https://{host}:6869/api")
    }

    async fn get(&mut self, cx: &mut Cx<'_>, part: &str) -> Result<serde_json::Value> {
        let base = Self::base(cx);
        if !self.logged_in {
            let (u, p) = (cx.cfg.user.clone(), cx.cfg.password.clone());
            let r = cx
                .session
                .send(
                    Request::get(format!("{base}/cookie"))
                        .query(&[("username", u.as_str()), ("password", p.as_str())]),
                )
                .await?;
            if !r.is_success() {
                return Err(Error::Device(format!("sign-in refused, HTTP {}", r.status)));
            }
            self.logged_in = true;
        }
        let url = format!("{base}/{part}/{}", cx.cfg.vin);
        match cx.json(Request::get(url)).await {
            Ok(v) => Ok(v),
            Err(e) => {
                self.logged_in = false;
                Err(e)
            }
        }
    }
}

pub fn parse(c: &serde_json::Value) -> VehicleStatus {
    let miles = at(c, "units").as_str() == Some("M");
    let state = at(c, "chargestate").as_str().map(str::to_owned);
    VehicleStatus {
        soc: num(at(c, "soc")),
        range_km: num(at(c, "estimatedrange")).map(|r| if miles { r * 1.609344 } else { r }),
        plugged: num(at(c, "cp_dooropen")).map(|d| d > 0.0),
        charging: state.as_deref().map(|s| s == "charging"),
        status: state,
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Ovms {
    fn vendor(&self) -> String {
        "OVMS".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if cx.cfg.vin.is_empty() {
            return Err(Error::Config("vehicle id missing".into()));
        }
        let c = self.get(cx, "charge").await?;
        let mut s = parse(&c);
        if cx.cfg.home.is_some()
            && let Ok(l) = self.get(cx, "location").await
        {
            s.position = num(at(&l, "latitude")).zip(num(at(&l, "longitude")));
        }
        Ok(s)
    }
}
