//! BMW and Mini through BMW CarData, the official customer data interface.
//!
//! The household creates a CarData client in the BMW or Mini customer portal and signs
//! in with the device flow ([`device_start`], [`device_finish`]). Values arrive on a
//! streaming connection as the car sends them; the REST interface, which BMW limits to
//! 50 requests a day, fills in at most every 30 minutes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use openhems_driver::mqtt::{Broker, Connection};
use openhems_driver::{Error, Result};
use openhems_http::{Http, Request};

use super::{CloudVehicle, Cx, VehicleConfig, VehicleStatus};

const API: &str = "https://api-cardata.bmwgroup.com";
const DEVICE: &str = "https://customer.bmwgroup.com/gcdm/oauth/device/code";
const TOKEN: &str = "https://customer.bmwgroup.com/gcdm/oauth/token";
const SCOPES: &str = "authenticate_user openid cardata:streaming:read cardata:api:read";
const CONTAINER: &str = "openHEMS";
const VERSION: &str = "v1";
/// Minimum seconds between REST reads (BMW allows 50 a day).
const REST_EVERY: i64 = 1800;

const KEYS: &[&str] = &[
    "vehicle.body.chargingPort.status",
    "vehicle.body.chargingPort.combinedStatus",
    "vehicle.cabin.infotainment.navigation.currentLocation.latitude",
    "vehicle.cabin.infotainment.navigation.currentLocation.longitude",
    "vehicle.cabin.hvac.preconditioning.status.comfortState",
    "vehicle.drivetrain.batteryManagement.header",
    "vehicle.drivetrain.electricEngine.charging.hvStatus",
    "vehicle.drivetrain.electricEngine.charging.status",
    "vehicle.drivetrain.electricEngine.charging.timeRemaining",
    "vehicle.drivetrain.electricEngine.kombiRemainingElectricRange",
    "vehicle.drivetrain.electricEngine.remainingElectricRange",
    "vehicle.drivetrain.lastRemainingRange",
    "vehicle.powertrain.electric.battery.stateOfCharge.displayed",
    "vehicle.powertrain.electric.battery.stateOfCharge.target",
    "vehicle.trip.segment.end.drivetrain.batteryManagement.hvSoc",
    "vehicle.trip.segment.end.travelledDistance",
    "vehicle.vehicle.preConditioning.activity",
    "vehicle.vehicle.travelledDistance",
];

/// Starts the device sign-in: the address to open (with the code filled in) and the
/// device code for [`device_finish`].
pub async fn device_start(http: &dyn Http, cfg: &VehicleConfig) -> Result<(String, String)> {
    let (verifier, challenge) = super::web::pkce();
    let r = http
        .send(Request::post(DEVICE).form(&[
            ("client_id", cfg.client_id.as_str()),
            ("response_type", "device_code"),
            ("scope", SCOPES),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]))
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    let v: serde_json::Value = serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(e.to_string()))?;
    let code = v["device_code"]
        .as_str()
        .ok_or_else(|| Error::Device(format!("device sign-in refused: {}", super::short(&r.text()))))?;
    let url = v["verification_uri_complete"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "{}?user_code={}",
                v["verification_uri"].as_str().unwrap_or(""),
                v["user_code"].as_str().unwrap_or("")
            )
        });
    Ok((url, format!("{code} {verifier}")))
}

/// Finishes the device sign-in once the household has confirmed it in the browser;
/// returns the refresh token.
pub async fn device_finish(http: &dyn Http, cfg: &VehicleConfig, pending: &str) -> Result<String> {
    let (code, verifier) = pending.split_once(' ').unwrap_or((pending, ""));
    let r = http
        .send(Request::post(TOKEN).form(&[
            ("client_id", cfg.client_id.as_str()),
            ("device_code", code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("code_verifier", verifier),
        ]))
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    let v: serde_json::Value = serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(e.to_string()))?;
    v["refresh_token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Device(format!("not confirmed yet: {}", super::short(&r.text()))))
}

type Values = Arc<Mutex<BTreeMap<String, (serde_json::Value, String)>>>;

#[derive(Default)]
pub struct Cardata {
    vin: Option<String>,
    container: Option<String>,
    rest_at: i64,
    values: Values,
    stream: Option<(Connection, String)>,
}

impl Cardata {
    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let refresh = cx
            .state
            .str("refresh_token")
            .map(str::to_owned)
            .unwrap_or_else(|| cx.cfg.refresh_token.clone());
        if refresh.is_empty() {
            return Err(Error::Config("sign in with the device flow first".into()));
        }
        let id = cx.cfg.client_id.clone();
        let v = cx
            .json(Request::post(TOKEN).form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
                ("client_id", &id),
            ]))
            .await?;
        if let Some(g) = v["gcid"].as_str() {
            cx.state.set("gcid", g.to_owned());
        }
        cx.state.store_tokens(&v, cx.now)
    }

    async fn api(&mut self, cx: &mut Cx<'_>, req: Request) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        cx.json(
            req.bearer(&t)
                .header("x-version", "v1")
                .header("Accept", "application/json"),
        )
        .await
    }

    fn put(values: &Values, key: &str, v: serde_json::Value, ts: &str) {
        let mut m = values.lock().expect("lock");
        if m.get(key).is_none_or(|(_, t)| t.as_str() <= ts || ts.is_empty()) {
            m.insert(key.to_owned(), (v, ts.to_owned()));
        }
    }

    fn get(&self, key: &str) -> Option<serde_json::Value> {
        self.values.lock().expect("lock").get(key).map(|(v, _)| v.clone())
    }

    fn f(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(|v| super::num(&v))
    }

    fn s(&self, key: &str) -> Option<String> {
        self.get(key).and_then(|v| v.as_str().map(str::to_owned))
    }

    /// (Re)connects the stream when there is none or the id token changed.
    fn stream(&mut self, cx: &Cx<'_>) {
        let (Some(gcid), Some(id)) = (cx.state.str("gcid"), cx.state.str("id_token")) else {
            return;
        };
        if self.stream.as_ref().is_some_and(|(_, t)| t == id) {
            return;
        }
        let vin = self.vin.clone().unwrap_or_default();
        let values = self.values.clone();
        let on: openhems_driver::mqtt::OnMessage = Arc::new(move |_t, payload| {
            let Ok(m) = serde_json::from_slice::<serde_json::Value>(payload) else {
                return;
            };
            if super::at(&m, "vin").as_str().is_some_and(|v| v != vin) {
                return;
            }
            for (k, d) in super::at(&m, "data").as_object().into_iter().flatten() {
                Cardata::put(
                    &values,
                    k,
                    super::at(d, "value").clone(),
                    super::at(d, "timestamp").as_str().unwrap_or(""),
                );
            }
        });
        let b = Broker {
            host: "customer.streaming-cardata.bmwgroup.com".into(),
            port: 9000,
            username: Some(gcid.to_owned()),
            password: Some(id.to_owned()),
            client_id: gcid.to_owned(),
            tls: true,
            insecure: false,
        };
        let c = Connection::start_with(&b, vec![format!("{gcid}/+")], Some(on));
        self.stream = Some((c, id.to_owned()));
    }

    pub fn status_now(&self) -> VehicleStatus {
        let soc = self
            .f("vehicle.drivetrain.batteryManagement.header")
            .or_else(|| self.f("vehicle.powertrain.electric.battery.stateOfCharge.displayed"))
            .or_else(|| self.f("vehicle.trip.segment.end.drivetrain.batteryManagement.hvSoc"));
        let cs = self
            .s("vehicle.drivetrain.electricEngine.charging.status")
            .or_else(|| self.s("vehicle.drivetrain.electricEngine.charging.hvStatus"));
        let port = self
            .s("vehicle.body.chargingPort.status")
            .or_else(|| self.s("vehicle.body.chargingPort.combinedStatus"));
        let (plugged, charging) = match cs.as_deref() {
            Some("CHARGINGACTIVE" | "CHARGING") => (Some(true), Some(true)),
            Some(
                "INITIALIZATION"
                | "CHARGINGPAUSED"
                | "CHARGINGENDED"
                | "WAITING_FOR_CHARGING"
                | "FINISHED_FULLY_CHARGED"
                | "FINISHED_NOT_FULL",
            ) => (Some(true), Some(false)),
            _ => (
                port.as_deref().map(|p| p == "CONNECTED"),
                port.as_ref().map(|_| false),
            ),
        };
        let active = ["HEATING", "COOLING", "VENTILATION", "DEFROST"];
        let climate = self
            .s("vehicle.cabin.hvac.preconditioning.status.comfortState")
            .map(|s| active.contains(&s.to_ascii_uppercase().trim_start_matches("COMFORT_")))
            .or_else(|| {
                self.s("vehicle.vehicle.preConditioning.activity")
                    .map(|s| active.contains(&s.to_ascii_uppercase().as_str()))
            });
        VehicleStatus {
            soc,
            range_km: self
                .f("vehicle.drivetrain.electricEngine.kombiRemainingElectricRange")
                .or_else(|| self.f("vehicle.drivetrain.lastRemainingRange"))
                .or_else(|| self.f("vehicle.drivetrain.electricEngine.remainingElectricRange")),
            plugged,
            charging,
            climate,
            limit_soc: self.f("vehicle.powertrain.electric.battery.stateOfCharge.target"),
            position: self
                .f("vehicle.cabin.infotainment.navigation.currentLocation.latitude")
                .zip(self.f("vehicle.cabin.infotainment.navigation.currentLocation.longitude")),
            status: cs,
        }
    }
}

#[async_trait]
impl CloudVehicle for Cardata {
    fn vendor(&self) -> String {
        "BMW / Mini".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vin.is_none() {
            let m = self
                .api(cx, Request::get(format!("{API}/customers/vehicles/mappings")))
                .await?;
            let vins: Vec<String> = m
                .as_array()
                .into_iter()
                .flatten()
                .filter(|x| x["mappingType"].as_str() == Some("PRIMARY"))
                .filter_map(|x| x["vin"].as_str().map(str::to_owned))
                .collect();
            self.vin = Some(if cx.cfg.vin.is_empty() {
                vins.first()
                    .cloned()
                    .ok_or_else(|| Error::Config("no vehicle mapped to the CarData client".into()))?
            } else {
                cx.cfg.vin.clone()
            });
        }
        if self.container.is_none() {
            let c = self
                .api(cx, Request::get(format!("{API}/customers/containers")))
                .await?;
            let found = c["containers"].as_array().into_iter().flatten().find(|x| {
                x["state"].as_str() == Some("ACTIVE")
                    && x["name"].as_str() == Some(CONTAINER)
                    && x["purpose"].as_str() == Some(VERSION)
            });
            self.container = match found {
                Some(x) => x["containerId"].as_str().map(str::to_owned),
                None => {
                    let n = self
                        .api(
                            cx,
                            Request::post(format!("{API}/customers/containers")).json(&serde_json::json!({
                                "name": CONTAINER, "purpose": VERSION, "technicalDescriptors": KEYS,
                            })),
                        )
                        .await?;
                    n["containerId"].as_str().map(str::to_owned)
                }
            };
        }
        self.token(cx).await?;
        self.stream(cx);
        if cx.now - self.rest_at >= REST_EVERY {
            self.rest_at = cx.now;
            let vin = self.vin.clone().unwrap_or_default();
            let cid = self.container.clone().unwrap_or_default();
            let t = self
                .api(
                    cx,
                    Request::get(format!(
                        "{API}/customers/vehicles/{vin}/telematicData?containerId={cid}"
                    )),
                )
                .await?;
            for (k, d) in super::at(&t, "telematicData").as_object().into_iter().flatten() {
                let v = super::at(d, "value");
                if !v.is_null() {
                    Self::put(
                        &self.values,
                        k,
                        v.clone(),
                        super::at(d, "timestamp").as_str().unwrap_or(""),
                    );
                }
            }
        }
        Ok(self.status_now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_values_newest_wins() {
        let c = Cardata::default();
        Cardata::put(
            &c.values,
            "vehicle.drivetrain.batteryManagement.header",
            55.into(),
            "2026-12-01T10:00:00Z",
        );
        Cardata::put(
            &c.values,
            "vehicle.drivetrain.batteryManagement.header",
            50.into(),
            "2026-12-01T09:00:00Z",
        );
        Cardata::put(
            &c.values,
            "vehicle.drivetrain.electricEngine.charging.status",
            "CHARGINGACTIVE".into(),
            "2026-12-01T10:00:00Z",
        );
        let s = c.status_now();
        assert_eq!(
            (s.soc, s.plugged, s.charging),
            (Some(55.0), Some(true), Some(true))
        );
    }
}
