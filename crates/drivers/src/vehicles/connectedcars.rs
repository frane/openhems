//! Vehicles through connectedcars.io (e.g. Volkswagen Australia's GoConnect app), with the
//! device token of the app or the account's e-mail and password
//! (`POST auth-api.<server>/auth/login/deviceToken` or `.../auth/login/email/password`).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

#[derive(Default)]
pub struct ConnectedCars {
    id: Option<String>,
}

impl ConnectedCars {
    fn domain(cx: &Cx<'_>) -> String {
        if cx.cfg.server.is_empty() {
            "au1.connectedcars.io".into()
        } else {
            cx.cfg.server.clone()
        }
    }

    fn namespace(cx: &Cx<'_>) -> String {
        if cx.cfg.account.is_empty() {
            "vwaustralia:app".into()
        } else {
            cx.cfg.account.clone()
        }
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let (d, ns, dt) = (Self::domain(cx), Self::namespace(cx), cx.cfg.token.clone());
        // The device token of the app, or else the account's e-mail and password.
        let (path, body) = if !dt.is_empty() {
            ("deviceToken", serde_json::json!({ "deviceToken": dt }))
        } else if !cx.cfg.user.is_empty() {
            (
                "email/password",
                serde_json::json!({ "email": cx.cfg.user.trim(), "password": cx.cfg.password }),
            )
        } else {
            return Err(Error::Config("device token or e-mail and password needed".into()));
        };
        let v = cx
            .json(
                Request::post(format!("https://auth-api.{d}/auth/login/{path}"))
                    .header("X-Organization-Namespace", ns)
                    .json(&body),
            )
            .await?;
        let t = v["token"]
            .as_str()
            .ok_or_else(|| Error::Device("device token refused".into()))?
            .to_owned();
        cx.state.set("access_token", t.clone());
        cx.state
            .set("expires_at", cx.now + v["expires"].as_i64().unwrap_or(3600));
        cx.state.save();
        Ok(t)
    }

    async fn gql(&mut self, cx: &mut Cx<'_>, q: &str, vars: serde_json::Value) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let (d, ns) = (Self::domain(cx), Self::namespace(cx));
        cx.json(
            Request::post(format!("https://api.{d}/graphql"))
                .bearer(&t)
                .header("X-Organization-Namespace", ns)
                .json(&serde_json::json!({"query": q, "variables": vars})),
        )
        .await
    }
}

#[async_trait]
impl CloudVehicle for ConnectedCars {
    fn vendor(&self) -> String {
        "connectedcars.io".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.id.is_none() {
            let v = self
                .gql(
                    cx,
                    "{ vehicles(first:100) { items { id licensePlate vin } } }",
                    serde_json::json!({}),
                )
                .await?;
            self.id = at(&v, "data/vehicles/items")
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| cx.cfg.vin.is_empty() || at(c, "vin").as_str() == Some(cx.cfg.vin.as_str()))
                .and_then(|c| at(c, "id").as_str().map(str::to_owned));
        }
        let id = self
            .id
            .clone()
            .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
        let v = self
            .gql(
                cx,
                "query($id: ID!) { vehicle(id: $id) { id chargePercentage { pct } odometer { odometer } rangeTotalKm { km } }}",
                serde_json::json!({ "id": id }),
            )
            .await?;
        let car = at(&v, "data/vehicle");
        Ok(VehicleStatus {
            soc: num(at(car, "chargePercentage/pct")),
            range_km: num(at(car, "rangeTotalKm/km")),
            ..Default::default()
        })
    }
}
