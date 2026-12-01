//! Škoda through the official MyŠkoda public API (API key from the Škoda developer portal).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use openhems_model::Control;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const API: &str = "https://public.api.connect.skoda-auto.cz/api/v1";

#[derive(Default)]
pub struct MySkoda {
    name: Option<String>,
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let car = at(v, "vehicle");
    let st = at(car, "charging/status");
    let state = at(st, "state").as_str().unwrap_or("");
    let plug = at(st, "plugConnectionState").as_str();
    let (plugged, charging) = match state {
        "CONNECT_CABLE" => (Some(false), Some(false)),
        "READY_FOR_CHARGING" | "CHARGING_INTERRUPTED" | "DISCHARGING" => (Some(true), Some(false)),
        "CHARGING" | "CONSERVING" => (Some(true), Some(true)),
        _ => (plug.map(|p| p == "CONNECTED"), plug.map(|_| false)),
    };
    VehicleStatus {
        soc: num(at(st, "battery/stateOfChargeInPercent")),
        range_km: num(at(st, "battery/remainingCruisingRangeInMeters")).map(|m| m / 1000.0),
        plugged,
        charging,
        climate: at(car, "airConditioning/state")
            .as_str()
            .map(|s| ["COOLING", "HEATING", "HEATING_AUXILIARY", "VENTILATION"].contains(&s)),
        limit_soc: num(at(car, "charging/settings/targetStateOfChargeInPercent")),
        status: (!state.is_empty()).then(|| state.to_owned()),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for MySkoda {
    fn vendor(&self) -> String {
        "Škoda".into()
    }

    fn model(&self) -> String {
        self.name.clone().unwrap_or_else(|| "Vehicle".into())
    }

    fn controls(&self) -> Vec<Control> {
        vec![Control::Start]
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if cx.cfg.vin.is_empty() {
            return Err(Error::Config("VIN missing".into()));
        }
        let key = cx.cfg.token.clone();
        let v = cx
            .json(
                Request::get(format!(
                    "{API}/vehicles/{}?include=charging,chargingProfiles,odometer,airConditioning",
                    cx.cfg.vin
                ))
                .header("X-API-Key", key),
            )
            .await?;
        if let Some(e) = at(&v, "errors").as_array().and_then(|e| e.first()) {
            return Err(Error::Device(
                at(e, "description").as_str().unwrap_or("error").to_owned(),
            ));
        }
        self.name = at(&v, "vehicle/name").as_str().map(str::to_owned);
        Ok(parse(&v))
    }

    async fn charge(&mut self, cx: &mut Cx<'_>, on: bool) -> Result<()> {
        let key = cx.cfg.token.clone();
        let a = if on { "start" } else { "stop" };
        cx.json(
            Request::post(format!("{API}/vehicles/{}/charging/{a}", cx.cfg.vin))
                .header("X-API-Key", key)
                .header("Content-Type", "application/json"),
        )
        .await
        .map(|_| ())
    }
}
