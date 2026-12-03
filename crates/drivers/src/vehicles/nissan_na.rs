//! Nissan in Canada through the MyNISSAN app's account (NissanConnect, North American
//! platform).
//!
//! Sign-in: `login.nissan.ca/oauth2/authorize` shows a form with `sessionDataKey`; the
//! user name goes in as `NISNCIVCS/<e-mail>` (and `userName`), with `password`,
//! `regionCode` `NISNCIVCS`. The redirects end at the app's redirect URI with the code in
//! the query or behind `?` in the fragment. `POST services.nissanusa.com/token` with the
//! app's client as basic authentication exchanges it for `access_token` and `id_token`.
//!
//! `POST api-ccs.na.nissancloud.com/iotmw-hades-ccs/graphql` with headers `Brand: Nissan`,
//! `country: CA`, the access token as bearer and `id-token` answers
//! `vehicle(vin) { ... on BaseElectricVehicle { batteryStatus { level isPluggedIn
//! isCharging remainingMileage(unit: KILOMETER) { value } } } }`.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use url::Url;

use super::{CloudVehicle, Cx, VehicleStatus, at, num, web};

const AUTHORIZE: &str = "https://login.nissan.ca/oauth2/authorize";
const TOKEN: &str = "https://services.nissanusa.com/token";
const CLIENT_ID: &str = "v9no_nW7GqHYsfAKkki6_N5AFVIa";
const CLIENT_SECRET: &str = "Ynn56ncVx0yVffnDHIIMTWVYiuAa";
const REDIRECT: &str = "https://canada.nissanconnect.com/oneid-migration/#/oneapp-nissan-android-home-fr";
const REGION: &str = "NISNCIVCS";
const GRAPHQL: &str = "https://api-ccs.na.nissancloud.com/iotmw-hades-ccs/graphql";
const AGENT: &str = "MyNISSAN/9.9.91 (Android)";

const QUERY: &str = "query VehicleDynamicData($vin: String!, $unit: DistanceUnit) { vehicle(vin: $vin) { __typename ... on BaseElectricVehicle { batteryStatus { __typename level isPluggedIn isCharging remainingMileage(unit: $unit) { unit value } } } } }";

#[derive(Default)]
pub struct NissanNa;

/// The authorization code of the address the sign-in ended on.
pub fn code_of(url: &Url) -> Option<String> {
    web::param(url, "code").or_else(|| {
        let frag = url.fragment()?;
        let q = frag.split_once('?')?.1;
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.into_owned())
    })
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let b = at(v, "data/vehicle/batteryStatus");
    VehicleStatus {
        soc: num(at(b, "level")),
        range_km: num(at(b, "remainingMileage/value")),
        plugged: at(b, "isPluggedIn").as_bool(),
        charging: at(b, "isCharging").as_bool(),
        ..Default::default()
    }
}

impl NissanNa {
    async fn tokens(&mut self, cx: &mut Cx<'_>) -> Result<(String, String)> {
        if let (Some(a), Some(i)) = (cx.state.access_token(cx.now), cx.state.str("id_token")) {
            return Ok((a, i.to_owned()));
        }
        cx.session.clear_cookies();
        let scope = format!("openid device_{}", web::random_string(32));
        let mut u = Url::parse(AUTHORIZE).expect("url");
        u.query_pairs_mut()
            .append_pair("prompt", "login")
            .append_pair("client_id", CLIENT_ID)
            .append_pair("redirect_uri", REDIRECT)
            .append_pair("brand", "Nissan")
            .append_pair("language", "fr-CA")
            .append_pair("response_type", "code")
            .append_pair("state", &web::random_string(16))
            .append_pair("scope", &scope)
            .append_pair("viewer", "browser");
        let app = |u: &Url| u.as_str().contains("oneapp-nissan-android-home");
        let page = cx.session.follow(Request::get(u.to_string()), app).await?;
        let html = page.response.text();
        let mut f = html
            .match_indices("<form")
            .find_map(|(i, _)| web::form(&html[i..], "").filter(|f| f.get("sessionDataKey").is_some()))
            .ok_or_else(|| Error::Protocol("sign-in form not found".into()))?;
        let user = cx.cfg.user.trim().to_owned();
        f.set("username", &format!("{REGION}/{user}"));
        f.set("userName", &user);
        f.set("password", &cx.cfg.password);
        f.set("regionCode", REGION);
        f.set("chkRemember", "on");
        let done = cx.session.follow(f.request(&page.url)?, app).await?;
        let code = code_of(&done.url)
            .filter(|_| done.stopped)
            .ok_or_else(|| Error::Device("sign-in refused: check e-mail and password".into()))?;
        let v = cx
            .json(
                Request::post(TOKEN)
                    .basic(CLIENT_ID, CLIENT_SECRET)
                    .header("User-Agent", AGENT)
                    .form(&[
                        ("grant_type", "authorization_code"),
                        ("code", &code),
                        ("redirect_uri", REDIRECT),
                        ("scope", &scope),
                    ]),
            )
            .await?;
        let access = cx.state.store_tokens(&v, cx.now)?;
        let id = cx
            .state
            .str("id_token")
            .map(str::to_owned)
            .ok_or_else(|| Error::Device("sign-in answered no ID token".into()))?;
        Ok((access, id))
    }
}

#[async_trait]
impl CloudVehicle for NissanNa {
    fn vendor(&self) -> String {
        "Nissan".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let vin = cx.cfg.vin.trim().to_owned();
        if vin.is_empty() {
            return Err(Error::Config("VIN needed".into()));
        }
        let (access, id) = self.tokens(cx).await?;
        let v = cx
            .json(
                Request::post(GRAPHQL)
                    .bearer(&access)
                    .header("id-token", id)
                    .header("Brand", "Nissan")
                    .header("country", "CA")
                    .header("Accept-Language", "fr-CA")
                    .header("x-correlation-id", web::random_string(32))
                    .header("User-Agent", AGENT)
                    .json(&serde_json::json!({
                        "operationName": "VehicleDynamicData",
                        "query": QUERY,
                        "variables": {"vin": vin, "unit": "KILOMETER"},
                    })),
            )
            .await?;
        if let Some(e) = at(&v, "errors/0/message").as_str() {
            return Err(Error::Device(format!("Nissan: {e}")));
        }
        Ok(parse(&v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_and_status() {
        let u = Url::parse(
            "https://canada.nissanconnect.com/oneid-migration/#/oneapp-nissan-android-home-fr?code=abc&state=x",
        )
        .unwrap();
        assert_eq!(code_of(&u).as_deref(), Some("abc"));
        let v = serde_json::json!({"data": {"vehicle": {"__typename": "ElectricVehicle", "batteryStatus": {
            "level": 64, "isPluggedIn": true, "isCharging": false, "remainingMileage": {"unit": "KILOMETER", "value": 251}}}}});
        let s = parse(&v);
        assert_eq!(s.soc, Some(64.0));
        assert_eq!(s.range_km, Some(251.0));
        assert_eq!(s.plugged, Some(true));
    }
}
