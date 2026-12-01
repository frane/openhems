//! Škoda through the MyŠkoda app cloud (e-mail and password).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use openhems_model::Control;

use super::{CloudVehicle, Cx, VehicleStatus, at, num, vwid};

const API: &str = "https://mysmob.api.connect.skoda-auto.cz/api";
const GENS: &str = "connectivityGenerations=MOD1&connectivityGenerations=MOD2&connectivityGenerations=MOD3&connectivityGenerations=MOD4";
const REDIRECT: &str = "myskoda://redirect/login/";

#[derive(Default)]
pub struct Skoda {
    vin: Option<String>,
    name: Option<String>,
}

impl Skoda {
    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        if let Some(r) = cx.state.str("refresh_token").map(str::to_owned)
            && let Ok(v) = cx
                .json(
                    Request::post(format!("{API}/v1/authentication/refresh-token?tokenType=CONNECT"))
                        .json(&serde_json::json!({ "token": r })),
                )
                .await
            && v["accessToken"].as_str().is_some()
        {
            return cx.state.store_tokens(&v, cx.now);
        }
        let (user, pw) = (cx.cfg.user.clone(), cx.cfg.password.clone());
        let o = vwid::login(
            cx.session,
            vwid::AUTHORIZE,
            &[
                ("response_type", "code"),
                ("client_id", "7f045eee-7003-4379-9968-9355ed2adb06@apps_vw-dilab_com"),
                ("redirect_uri", REDIRECT),
                (
                    "scope",
                    "address badge birthdate cars driversLicense dealers email mileage mbb nationalIdentifier openid phone profession profile vin",
                ),
            ],
            &user,
            &pw,
        )
        .await?;
        let code = o
            .get("code")
            .ok_or_else(|| Error::Protocol("no code after sign-in".into()))?
            .to_owned();
        let v = cx
            .json(
                Request::post(format!(
                    "{API}/v1/authentication/exchange-authorization-code?tokenType=CONNECT"
                ))
                .json(&serde_json::json!({
                    "code": code,
                    "redirectUri": REDIRECT,
                    "verifier": o.verifier.unwrap_or_default(),
                })),
            )
            .await?;
        cx.state.store_tokens(&v, cx.now)
    }

    async fn get(&mut self, cx: &mut Cx<'_>, path: &str) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let r = cx.json(Request::get(format!("{API}{path}")).bearer(&t)).await;
        if r.is_err() {
            cx.state.remove("access_token");
        }
        r
    }
}

#[async_trait]
impl CloudVehicle for Skoda {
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
        if self.vin.is_none() {
            let g = self.get(cx, &format!("/v2/garage?{GENS}")).await?;
            let car = at(&g, "vehicles")
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| cx.cfg.vin.is_empty() || at(c, "vin").as_str() == Some(cx.cfg.vin.as_str()))
                .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
            self.vin = at(car, "vin").as_str().map(str::to_owned);
            self.name = at(car, "name").as_str().map(str::to_owned);
        }
        let vin = self.vin.clone().unwrap_or_default();
        let c = self.get(cx, &format!("/v1/charging/{vin}")).await?;
        let mut s = VehicleStatus {
            soc: num(at(&c, "status/battery/stateOfChargeInPercent")),
            range_km: num(at(&c, "status/battery/remainingCruisingRangeInMeters")).map(|m| m / 1000.0),
            charging: at(&c, "status/state").as_str().map(|s| s == "CHARGING"),
            limit_soc: num(at(&c, "settings/targetStateOfChargeInPercent")),
            status: at(&c, "status/state").as_str().map(str::to_owned),
            ..Default::default()
        };
        if let Ok(a) = self.get(cx, &format!("/v2/air-conditioning/{vin}")).await {
            s.plugged = at(&a, "chargerConnectionState")
                .as_str()
                .map(|x| x == "CONNECTED");
            s.climate = at(&a, "state")
                .as_str()
                .map(|x| ["COOLING", "HEATING", "HEATING_AUXILIARY", "VENTILATION", "ON"].contains(&x));
        }
        Ok(s)
    }

    async fn charge(&mut self, cx: &mut Cx<'_>, on: bool) -> Result<()> {
        let vin = self.vin.clone().unwrap_or_else(|| cx.cfg.vin.clone());
        let t = self.token(cx).await?;
        let a = if on { "start" } else { "stop" };
        cx.json(
            Request::post(format!("{API}/v1/charging/{vin}/{a}"))
                .bearer(&t)
                .header("Content-Type", "application/json"),
        )
        .await
        .map(|_| ())
    }
}
