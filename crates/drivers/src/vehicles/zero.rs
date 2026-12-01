//! Zero Motorcycles through the Zero cloud (account of the Zero app).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const API: &str = "https://mongol.brono.com/mongol/api.php";

#[derive(Default)]
pub struct Zero {
    unit: Option<String>,
}

pub fn parse(s: &serde_json::Value) -> VehicleStatus {
    VehicleStatus {
        soc: num(at(s, "soc")),
        plugged: num(at(s, "pluggedin")).map(|p| p != 0.0),
        charging: num(at(s, "charging")).map(|c| c != 0.0),
        position: num(at(s, "latitude")).zip(num(at(s, "longitude"))),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Zero {
    fn vendor(&self) -> String {
        "Zero Motorcycles".into()
    }

    fn model(&self) -> String {
        "Motorcycle".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let (u, p) = (cx.cfg.user.clone(), cx.cfg.password.clone());
        if self.unit.is_none() {
            let v = cx
                .json(Request::get(API).query(&[
                    ("user", u.as_str()),
                    ("pass", p.as_str()),
                    ("commandname", "get_units"),
                    ("format", "json"),
                ]))
                .await?;
            let unit = v
                .as_array()
                .into_iter()
                .flatten()
                .find(|x| cx.cfg.vin.is_empty() || at(x, "name").as_str() == Some(cx.cfg.vin.as_str()))
                .and_then(|x| at(x, "unitnumber").as_str().map(str::to_owned))
                .ok_or_else(|| Error::Config("motorcycle not found in the account".into()))?;
            self.unit = Some(unit);
        }
        let unit = self.unit.clone().unwrap_or_default();
        let v = cx
            .json(Request::get(API).query(&[
                ("user", u.as_str()),
                ("pass", p.as_str()),
                ("unitnumber", unit.as_str()),
                ("commandname", "get_last_transmit"),
                ("format", "json"),
            ]))
            .await?;
        let s = v.as_array().and_then(|a| a.first()).cloned().unwrap_or(v);
        Ok(parse(&s))
    }
}
