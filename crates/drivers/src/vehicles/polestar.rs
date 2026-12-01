//! Polestar through the Polestar Data Portal (machine-to-machine client of the
//! household: client id, client secret, account id), or with e-mail and password of the
//! Polestar app.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const BASE: &str = "https://pc-api.polestar.com/eu-north-1/data-portal/m2m";

const ID: &str = "https://polestarid.eu.polestar.com";
const APP_CLIENT: &str = "lp8dyrd_10";
const APP_REDIRECT: &str = "polestar-explore://explore.polestar.com";
const GRAPHQL: &str = "https://pc-api.polestar.com/eu-north-1/mystar-v2";

#[derive(Default)]
pub struct Polestar {
    vin: Option<String>,
    /// E-mail and password of the app instead of a data portal client.
    app: bool,
}

impl Polestar {
    pub fn app() -> Self {
        Self { vin: None, app: true }
    }

    async fn app_login(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        cx.session.clear_cookies();
        let (verifier, challenge) = super::web::pkce();
        let mut u = url::Url::parse(&format!("{ID}/as/authorization.oauth2")).expect("url");
        u.query_pairs_mut()
            .append_pair("client_id", APP_CLIENT)
            .append_pair("redirect_uri", APP_REDIRECT)
            .append_pair("response_type", "code")
            .append_pair(
                "scope",
                "openid profile email customer:attributes customer:attributes:write",
            )
            .append_pair("state", &super::web::random_string(16))
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        let app_scheme = |u: &url::Url| !u.scheme().starts_with("http");
        let page = cx
            .session
            .follow(
                Request::get(u.to_string()).header("Accept", "text/html"),
                app_scheme,
            )
            .await?;
        let html = page.response.text();
        let re = regex::Regex::new(r#""loginAction":\s*"([^"]+)""#).expect("regex");
        let action = re
            .captures(&html)
            .map(|c| c[1].replace("\\/", "/"))
            .filter(|a| {
                url::Url::parse(a).is_ok_and(|u| {
                    u.scheme() == "https" && u.host_str().is_some_and(|h| h.ends_with(".polestar.com"))
                })
            })
            .ok_or_else(|| Error::Protocol("sign-in form not found".into()))?;
        let (user, pw) = (cx.cfg.user.clone(), cx.cfg.password.clone());
        let done = cx
            .session
            .follow(
                Request::post(action).form(&[
                    ("username", user.as_str()),
                    ("password", pw.as_str()),
                    ("credentialId", ""),
                ]),
                app_scheme,
            )
            .await?;
        let code = super::web::param(&done.url, "code").ok_or_else(|| {
            if done.response.text().contains("Invalid username or password") {
                Error::Device("sign-in refused: wrong e-mail or password".into())
            } else {
                Error::Device("sign-in needs another step: sign in once at polestar.com".into())
            }
        })?;
        let v = cx
            .json(Request::post(format!("{ID}/as/token.oauth2")).form(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", APP_REDIRECT),
                ("client_id", APP_CLIENT),
                ("code_verifier", &verifier),
            ]))
            .await?;
        cx.state.store_tokens(&v, cx.now)
    }

    async fn app_token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        if let Some(r) = cx.state.str("refresh_token").map(str::to_owned)
            && let Ok(v) = cx
                .json(Request::post(format!("{ID}/as/token.oauth2")).form(&[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", &r),
                    ("client_id", APP_CLIENT),
                ]))
                .await
            && v["access_token"].as_str().is_some()
        {
            return cx.state.store_tokens(&v, cx.now);
        }
        self.app_login(cx).await
    }

    async fn gql(
        &mut self,
        cx: &mut Cx<'_>,
        query: &str,
        vars: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let t = self.app_token(cx).await?;
        let v = cx
            .json(
                Request::post(GRAPHQL)
                    .bearer(&t)
                    .json(&serde_json::json!({"query": query, "variables": vars})),
            )
            .await;
        if v.is_err() {
            cx.state.remove("access_token");
        }
        let v = v?;
        if let Some(e) = v["errors"].as_array().and_then(|e| e.first()) {
            return Err(Error::Device(e["message"].as_str().unwrap_or("error").to_owned()));
        }
        Ok(v["data"].clone())
    }

    async fn app_status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vin.is_none() {
            let d = self
                .gql(
                    cx,
                    "query getCars { getConsumerCarsV2 { vin internalVehicleIdentifier } }",
                    serde_json::json!({}),
                )
                .await?;
            let vins: Vec<String> = at(&d, "getConsumerCarsV2")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| at(c, "vin").as_str().map(str::to_owned))
                .collect();
            self.vin = Some(if cx.cfg.vin.is_empty() {
                vins.first()
                    .cloned()
                    .ok_or_else(|| Error::Config("no vehicle in the account".into()))?
            } else {
                cx.cfg.vin.clone()
            });
        }
        let vin = self.vin.clone().unwrap_or_default();
        let d = self
            .gql(
                cx,
                "query($vins: [String!]!) { carTelematicsV2(vins: $vins) { battery { vin batteryChargeLevelPercentage chargingStatus estimatedChargingTimeToFullMinutes estimatedDistanceToEmptyKm } } }",
                serde_json::json!({ "vins": [vin] }),
            )
            .await?;
        let b = at(&d, "carTelematicsV2/battery/0");
        let cs = at(b, "chargingStatus").as_str();
        Ok(VehicleStatus {
            soc: num(at(b, "batteryChargeLevelPercentage")),
            range_km: num(at(b, "estimatedDistanceToEmptyKm")),
            plugged: cs
                .map(|s| s == "CHARGER_CONNECTION_STATUS_CONNECTED" || s == "CHARGING_STATUS_CHARGING"),
            charging: cs.map(|s| s == "CHARGING_STATUS_CHARGING"),
            status: cs.map(str::to_owned),
            ..Default::default()
        })
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let v = cx
            .json(Request::post(format!("{BASE}/token")).json(&serde_json::json!({
                "clientId": cx.cfg.client_id,
                "clientSecret": cx.cfg.token,
                "scope": "pdp-telemetry/battery pdp-telemetry/odometer pdp-charging/targetSoc",
            })))
            .await?;
        cx.state.store_tokens(&v, cx.now)
    }

    async fn get(&mut self, cx: &mut Cx<'_>, path: &str) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let account = cx.cfg.account.clone();
        cx.json(
            Request::get(format!("{BASE}{path}"))
                .bearer(&t)
                .header("x-client-id", account),
        )
        .await
    }
}

pub fn parse(b: &serde_json::Value) -> VehicleStatus {
    let cs = at(b, "chargingStatusV2").as_str();
    let charging = cs.map(|s| s == "CHARGING_STATUS_CHARGING" || s == "CHARGING_STATUS_SMART_CHARGING");
    VehicleStatus {
        soc: num(at(b, "batteryChargeLevelPercentage")),
        range_km: num(at(b, "estimatedDistanceToEmptyKm")),
        plugged: at(b, "chargerConnectionStatus")
            .as_str()
            .map(|s| s == "CHARGER_CONNECTION_STATUS_CONNECTED")
            .map(|p| p || charging == Some(true)),
        charging,
        status: cs.map(str::to_owned),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Polestar {
    fn vendor(&self) -> String {
        "Polestar".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.app {
            return self.app_status(cx).await;
        }
        if self.vin.is_none() {
            let v = self.get(cx, "/v1/vehicles").await?;
            let vins: Vec<String> = at(&v, "data")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect();
            self.vin = Some(if cx.cfg.vin.is_empty() {
                vins.first()
                    .cloned()
                    .ok_or_else(|| Error::Config("no vehicle shared with the data portal client".into()))?
            } else {
                cx.cfg.vin.clone()
            });
        }
        let vin = self.vin.clone().unwrap_or_default();
        let b = self
            .get(cx, &format!("/v1/vehicles/{vin}/telemetry/battery"))
            .await?;
        let mut s = parse(at(&b, "data"));
        if let Ok(t) = self
            .get(cx, &format!("/v1/vehicles/{vin}/charging/target-soc"))
            .await
        {
            s.limit_soc = num(at(&t, "data/targetSoc/batteryChargeTargetLevel"));
        }
        Ok(s)
    }
}
