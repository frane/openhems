//! Nissan through NissanConnect (Leaf from 2019 with the v1 battery interface, Ariya and
//! Micra with v3).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use url::Url;

use super::web;
use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const AUTH: &str = "https://login.mynissan-account.com";
const CLIENT_ID: &str = "ZM3WK7ax1OtQKYQ8Qqzcv5VgiA8a";
const REDIRECT: &str = "com://wso2.service.nci";
const SCOPE: &str = "openid name profile email offline_access";
const CAR: &str = "https://alliance-platform-caradapter-prod.apps.eu2.kamereon.io/car-adapter";
const USERS: &str = "https://alliance-platform-usersadapter-prod.apps.eu2.kamereon.io/user-adapter";
const BFF: &str = "https://nci-bff-web-prod.apps.eu2.kamereon.io/bff-web";

pub struct Nissan {
    /// Battery interface: `v1` (Leaf) or `v3` (Ariya, Micra).
    version: &'static str,
    car: Option<(String, String)>,
}

impl Nissan {
    pub fn new(version: &'static str) -> Self {
        Self { version, car: None }
    }

    async fn kamereon(
        &mut self,
        cx: &mut Cx<'_>,
        path: &str,
        auth: &str,
        body: Option<serde_json::Value>,
    ) -> Result<String> {
        let mut r = Request::post(format!("{BFF}{path}?platform=Android"))
            .header("Authorization", auth.to_owned())
            .header("Accept", "application/json");
        if let Some(b) = body {
            r = r.json(&b);
        }
        r.headers
            .retain(|(k, v)| !(k.eq_ignore_ascii_case("content-type") && v == "application/json"));
        let r = r.header("Content-Type", "application/vnd.api+json");
        let v = cx.json(r).await?;
        cx.state.store_tokens(&v, cx.now)
    }

    async fn login(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        cx.session.clear_cookies();
        let (verifier, challenge) = web::pkce();
        let state = web::random_string(32);
        let mut u = Url::parse(&format!("{AUTH}/oauth2/authorize")).expect("url");
        u.query_pairs_mut()
            .append_pair("client_id", CLIENT_ID)
            .append_pair("redirect_uri", REDIRECT)
            .append_pair("response_type", "code")
            .append_pair("scope", SCOPE)
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("locale", "en_GB")
            .append_pair("brand", "Nissan")
            .append_pair("client", "mynissanapp");
        let not_auth = |u: &Url| u.host_str() != Some("login.mynissan-account.com");
        let page = cx
            .session
            .follow(
                Request::get(u.to_string()).header("Accept", "text/html"),
                not_auth,
            )
            .await?;
        let html = page.response.text();
        let mut f = web::form(&html, "")
            .filter(|f| f.get("sessionDataKey").is_some())
            .or_else(|| {
                // The sign-in page may hold several forms; take the one with the session key.
                html.match_indices("<form").find_map(|(i, _)| {
                    web::form(&html[i..], "").filter(|f| f.get("sessionDataKey").is_some())
                })
            })
            .ok_or_else(|| Error::Protocol("sign-in form not found".into()))?;
        let user = match f.get("regionCode").filter(|r| !r.is_empty()) {
            Some(r) => format!("{r}/{}", cx.cfg.user),
            None => cx.cfg.user.clone(),
        };
        f.set("userName", &cx.cfg.user);
        f.set("username", &user);
        f.set("password", &cx.cfg.password);
        let done = cx.session.follow(f.request(&page.url)?, not_auth).await?;
        if !done.stopped {
            return Err(Error::Device(
                "sign-in refused: check e-mail and password, or confirm pending terms in the MyNISSAN app"
                    .into(),
            ));
        }
        if web::param(&done.url, "state").as_deref() != Some(state.as_str()) {
            return Err(Error::Protocol("sign-in state mismatch".into()));
        }
        let code = web::param(&done.url, "code").ok_or_else(|| Error::Device("sign-in refused".into()))?;
        let t = cx
            .json(Request::post(format!("{AUTH}/oauth2/token")).form(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", REDIRECT),
                ("client_id", CLIENT_ID),
                ("code_verifier", &verifier),
                ("scope", SCOPE),
            ]))
            .await?;
        let id = t["id_token"]
            .as_str()
            .ok_or_else(|| Error::Protocol("no id token".into()))?
            .to_owned();
        self.kamereon(cx, "/v1/oauth2/access_token", &id, None).await
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        if let Some(r) = cx.state.str("refresh_token").map(str::to_owned)
            && let Ok(t) = self
                .kamereon(
                    cx,
                    "/v1/oauth2/refresh-token",
                    &r,
                    Some(serde_json::json!({"scope": "openid profile vehicles"})),
                )
                .await
        {
            return Ok(t);
        }
        self.login(cx).await
    }
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let a = if at(v, "data/attributes").is_null() {
        v
    } else {
        at(v, "data/attributes")
    };
    VehicleStatus {
        soc: num(at(a, "batteryLevel")),
        range_km: num(at(a, "rangeHvacOff")).or_else(|| num(at(a, "batteryAutonomy"))),
        plugged: num(at(a, "plugStatus")).map(|p| p > 0.0),
        charging: num(at(a, "chargingStatus"))
            .or_else(|| num(at(a, "chargeStatus")))
            .map(|c| c > 0.0),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Nissan {
    fn vendor(&self) -> String {
        "Nissan".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let t = self.token(cx).await?;
        if self.car.is_none() {
            let u = cx
                .json(Request::get(format!("{USERS}/v1/users/current")).bearer(&t))
                .await?;
            let uid = at(&u, "userId").as_str().unwrap_or("").to_owned();
            let cars = cx
                .json(Request::get(format!("{BFF}/v5/users/{uid}/cars")).bearer(&t))
                .await?;
            let car = at(&cars, "data")
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| cx.cfg.vin.is_empty() || at(c, "vin").as_str() == Some(cx.cfg.vin.as_str()))
                .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
            let can_gen = match at(car, "canGeneration") {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Null => String::new(),
                x => x.to_string(),
            };
            self.car = Some((at(car, "vin").as_str().unwrap_or("").to_owned(), can_gen));
        }
        let (vin, can_gen) = self.car.clone().unwrap_or_default();
        let url = if self.version == "v3" {
            format!("{BFF}/v3/cars/{vin}/battery-status?canGen={can_gen}")
        } else {
            format!("{CAR}/{}/cars/{vin}/battery-status", self.version)
        };
        let r = cx.json(Request::get(url).bearer(&t)).await;
        if r.is_err() {
            cx.state.remove("access_token");
        }
        Ok(parse(&r?))
    }
}
