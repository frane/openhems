//! Hyundai, Kia and Genesis through the official PLEOS vehicle data API (personal API
//! key: client id and client secret).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const API: &str = "https://api.pleos.ai/v1";

pub struct Pleos {
    brand: &'static str,
    vin: Option<String>,
}

impl Pleos {
    pub fn new(brand: &'static str) -> Self {
        Self { brand, vin: None }
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let v = cx
            .json(
                Request::post(format!("{API}/auth/personal-token"))
                    .header("Brand", self.brand)
                    .json(&serde_json::json!({"clientId": cx.cfg.client_id, "clientSecret": cx.cfg.token})),
            )
            .await?;
        cx.state.store_tokens(&v["data"], cx.now)
    }

    async fn get(&mut self, cx: &mut Cx<'_>, path: &str) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let r = cx
            .json(
                Request::get(format!("{API}/vehicles/{path}"))
                    .bearer(&t)
                    .header("Brand", self.brand),
            )
            .await;
        if r.is_err() {
            cx.state.remove("access_token");
        }
        Ok(r?["data"].clone())
    }
}

fn km(v: f64, unit: &str) -> f64 {
    match unit {
        "mile" | "miles" => v * 1.609344,
        "meter" => v / 1000.0,
        "feet" => v * 0.0003048,
        _ => v,
    }
}

#[async_trait]
impl CloudVehicle for Pleos {
    fn vendor(&self) -> String {
        match self.brand {
            "kia" => "Kia",
            "genesis" => "Genesis",
            _ => "Hyundai",
        }
        .into()
    }

    fn model(&self) -> String {
        "PLEOS".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vin.is_none() {
            let v = self.get(cx, "consent").await?;
            let vins: Vec<String> = at(&v, "vehicles")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| at(c, "vin").as_str().map(str::to_owned))
                .collect();
            self.vin = Some(if cx.cfg.vin.is_empty() {
                vins.first()
                    .cloned()
                    .ok_or_else(|| Error::Config("no vehicle shared with the API key".into()))?
            } else {
                cx.cfg.vin.clone()
            });
        }
        let vin = self.vin.clone().unwrap_or_default();
        let b = self.get(cx, &format!("{vin}/batteries")).await?;
        let c = at(&b, "charge");
        let st = at(c, "status").as_str().unwrap_or("");
        let charging = at(c, "charging").as_bool().unwrap_or(false)
            || ["charging", "fastCharging", "wirelessCharging"].contains(&st);
        let plug = at(c, "plugin").as_str().filter(|p| *p != "invalid");
        let mut s = VehicleStatus {
            soc: num(at(c, "stateOfCharge")),
            plugged: plug.map(|p| p == "connected" || charging),
            charging: Some(charging),
            limit_soc: num(at(c, "targetStateOfCharge/standard")).filter(|x| *x > 0.0),
            status: (!st.is_empty()).then(|| st.to_owned()),
            ..Default::default()
        };
        if let Ok(p) = self.get(cx, &format!("{vin}/powertrains")).await {
            s.range_km = at(&p, "distanceToEmpties")
                .as_array()
                .into_iter()
                .flatten()
                .find(|d| at(d, "type").as_str() == Some("EV"))
                .and_then(|d| Some(km(num(at(d, "value"))?, at(d, "unit").as_str().unwrap_or("km"))));
        }
        if let Ok(st) = self.get(cx, &format!("{vin}/status")).await {
            s.climate = at(&st, "climateControl/status").as_str().map(|x| x == "on");
        }
        if cx.cfg.home.is_some()
            && let Ok(l) = self.get(cx, &format!("{vin}/locations")).await
        {
            s.position = num(at(&l, "location/latitude")).zip(num(at(&l, "location/longitude")));
        }
        Ok(s)
    }
}
