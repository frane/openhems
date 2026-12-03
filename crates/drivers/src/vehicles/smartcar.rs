//! Vehicles of many makes through Smartcar (vehicle API v3), with the household's own
//! Smartcar application (client id and secret from the Smartcar dashboard).
//!
//! The browser sign-in at `connect.smartcar.com/oauth/authorize` ends with a code for
//! `iam.smartcar.com/oauth2/token`. `GET /connections` lists the connected vehicles with
//! their user (`data[].relationships.{vehicle,user}.data.id`); requests about a vehicle
//! carry the user in `sc-user-id`. `GET /vehicles/<id>/signals` answers
//! `data[].attributes {code, body, status}`: `tractionbattery-stateofcharge` (percent),
//! `tractionbattery-range` (km or miles), `charge-ischargingcableconnected`,
//! `charge-ischarging`, `charge-chargelimits` (`values[{type, limit}]`) and
//! `charge-detailedchargingstatus`. Commands: `POST /vehicles/<id>/commands/charge/start`,
//! `.../charge/stop`, `.../charge/set-limit` with `{"data":{"attributes":{"percent":..}}}`.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use openhems_model::Control;

use super::{CloudVehicle, Cx, OAuthApp, VehicleStatus, at, num};

pub const APP: OAuthApp = OAuthApp {
    auth: "https://connect.smartcar.com/oauth/authorize",
    token: "https://iam.smartcar.com/oauth2/token",
    scopes: "read_vehicle_info read_vin read_battery read_charge read_location control_charge",
    basic: false,
};

const API: &str = "https://vehicle.api.smartcar.com/v3";

#[derive(Default)]
pub struct Smartcar {
    /// (vehicle id, user id)
    vehicle: Option<(String, String)>,
}

/// The vehicle (matching `vin` against the vehicle id when given) and its user.
pub fn connection(v: &serde_json::Value, want: &str) -> Option<(String, String)> {
    at(v, "data").as_array()?.iter().find_map(|c| {
        let car = at(c, "relationships/vehicle/data/id").as_str()?;
        let user = at(c, "relationships/user/data/id").as_str()?;
        (want.is_empty() || car == want).then(|| (car.to_owned(), user.to_owned()))
    })
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let mut s = VehicleStatus::default();
    for sig in at(v, "data").as_array().into_iter().flatten() {
        let a = at(sig, "attributes");
        if at(a, "status/value").as_str() == Some("ERROR") {
            continue;
        }
        let body = at(a, "body");
        let value = at(body, "value");
        match at(a, "code").as_str().unwrap_or("") {
            "tractionbattery-stateofcharge" => s.soc = num(value),
            "tractionbattery-range" => {
                let miles = at(body, "unit").as_str() == Some("miles");
                s.range_km = num(value).map(|r| if miles { r * 1.609_344 } else { r });
            }
            "charge-ischargingcableconnected" => s.plugged = value.as_bool(),
            "charge-ischarging" => s.charging = value.as_bool(),
            "charge-detailedchargingstatus" => s.status = value.as_str().map(str::to_owned),
            "charge-chargelimits" => {
                s.limit_soc = at(body, "values")
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|l| at(l, "type").as_str() == Some("global"))
                    .and_then(|l| num(at(l, "limit")));
            }
            "location-preciselocation" => {
                s.position = num(at(body, "latitude")).zip(num(at(body, "longitude")));
            }
            _ => {}
        }
    }
    s
}

impl Smartcar {
    async fn ids(&mut self, cx: &mut Cx<'_>, t: &str) -> Result<(String, String)> {
        if let Some(v) = &self.vehicle {
            return Ok(v.clone());
        }
        let v = cx
            .json(Request::get(format!("{API}/connections")).bearer(t))
            .await?;
        let found = connection(&v, cx.cfg.vin.trim())
            .ok_or_else(|| Error::Config("vehicle not found in the Smartcar connections".into()))?;
        self.vehicle = Some(found.clone());
        Ok(found)
    }

    async fn command(&mut self, cx: &mut Cx<'_>, path: &str, body: Option<serde_json::Value>) -> Result<()> {
        let (id, secret) = (cx.cfg.client_id.clone(), cx.cfg.token.clone());
        let t = APP.access(cx, &id, &secret).await?;
        let (car, user) = self.ids(cx, &t).await?;
        let mut r = Request::post(format!("{API}/vehicles/{car}/commands/{path}"))
            .bearer(&t)
            .header("sc-user-id", user);
        if let Some(b) = body {
            r = r.json(&b);
        }
        cx.json(r).await.map(|_| ())
    }
}

#[async_trait]
impl CloudVehicle for Smartcar {
    fn vendor(&self) -> String {
        "Smartcar".into()
    }

    fn controls(&self) -> Vec<Control> {
        vec![Control::Start, Control::TargetSoc]
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let (id, secret) = (cx.cfg.client_id.clone(), cx.cfg.token.clone());
        let t = APP.access(cx, &id, &secret).await?;
        let (car, user) = self.ids(cx, &t).await?;
        let v = cx
            .json(
                Request::get(format!("{API}/vehicles/{car}/signals"))
                    .bearer(&t)
                    .header("sc-user-id", user),
            )
            .await?;
        Ok(parse(&v))
    }

    async fn charge(&mut self, cx: &mut Cx<'_>, on: bool) -> Result<()> {
        self.command(cx, if on { "charge/start" } else { "charge/stop" }, None)
            .await
    }

    async fn set_limit(&mut self, cx: &mut Cx<'_>, soc: f64) -> Result<()> {
        let body = serde_json::json!({"data": {"attributes": {"percent": soc.clamp(50.0, 100.0)}}});
        self.command(cx, "charge/set-limit", Some(body)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals() {
        let c = serde_json::json!({"data": [{"relationships": {
            "vehicle": {"data": {"id": "v-1"}}, "user": {"data": {"id": "u-1"}}}}]});
        assert_eq!(connection(&c, ""), Some(("v-1".into(), "u-1".into())));
        assert_eq!(connection(&c, "v-2"), None);
        let v = serde_json::json!({"data": [
            {"attributes": {"code": "tractionbattery-stateofcharge", "body": {"value": 63, "unit": "percent"}}},
            {"attributes": {"code": "tractionbattery-range", "body": {"value": 100, "unit": "miles"}}},
            {"attributes": {"code": "charge-ischargingcableconnected", "body": {"value": true}}},
            {"attributes": {"code": "charge-ischarging", "body": {"value": false}}},
            {"attributes": {"code": "charge-chargelimits", "body": {"values": [
                {"type": "global", "limit": 80, "condition": null}], "unit": "percent"}}},
            {"attributes": {"code": "charge-ischarging", "status": {"value": "ERROR"}, "body": {}}}
        ]});
        let s = parse(&v);
        assert_eq!(s.soc, Some(63.0));
        assert!((s.range_km.unwrap() - 160.9344).abs() < 1e-9);
        assert_eq!(s.plugged, Some(true));
        assert_eq!(s.charging, Some(false));
        assert_eq!(s.limit_soc, Some(80.0));
    }
}
