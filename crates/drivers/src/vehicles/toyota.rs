//! Toyota and Lexus through the MyToyota / Lexus Link app cloud (Europe).

use async_trait::async_trait;
use hmac::Mac;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::web;
use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const LOGIN: &str = "https://b2c-login.toyota-europe.com";
const API: &str = "https://ctpa-oneapi.tceu-ctp-prd.toyotaconnectedeurope.io";
const AUTHENTICATE: &str =
    "json/realms/root/realms/tme/authenticate?authIndexType=service&authIndexValue=oneapp";
const AUTHORIZE: &str = "oauth2/realms/root/realms/tme/authorize?client_id=oneapp&scope=openid+profile+write&response_type=code&redirect_uri=com.toyota.oneapp:/oauth2Callback&code_challenge=plain&code_challenge_method=plain";
const TOKEN: &str = "oauth2/realms/root/realms/tme/access_token";
const REDIRECT: &str = "com.toyota.oneapp:/oauth2Callback";
const API_KEY: &str = "tTZipv6liF74PwMfk9Ed68AQ0bISswwf3iHQdqcF";
const CLIENT_REF_KEY: &str = "3e0b15f6c9c87fbd";

pub struct Toyota {
    /// `T` or `L`.
    brand: &'static str,
    vin: Option<String>,
}

impl Toyota {
    pub fn new(lexus: bool) -> Self {
        Self {
            brand: if lexus { "L" } else { "T" },
            vin: None,
        }
    }

    async fn login(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        cx.session.clear_cookies();
        let url = format!("{LOGIN}/{AUTHENTICATE}");
        let mut auth = cx
            .json(
                Request::post(url.clone())
                    .basic("oneapp", "oneapp")
                    .header("Accept", "application/json")
                    .header("X-Brand", self.brand)
                    .header("X-Region", "EU"),
            )
            .await?;
        let mut token_id = None;
        for _ in 0..6 {
            if let Some(t) = auth["tokenId"].as_str() {
                token_id = Some(t.to_owned());
                break;
            }
            let mut a = auth.clone();
            for cb in a["callbacks"].as_array_mut().into_iter().flatten() {
                match cb["type"].as_str() {
                    Some("NameCallback") if cb["output"][0]["value"].as_str() == Some("User Name") => {
                        cb["input"][0]["value"] = cx.cfg.user.clone().into();
                    }
                    Some("PasswordCallback") => cb["input"][0]["value"] = cx.cfg.password.clone().into(),
                    _ => {}
                }
            }
            auth = cx
                .json(Request::post(url.clone()).basic("oneapp", "oneapp").json(&a))
                .await?;
            if let Some(m) = auth["message"]
                .as_str()
                .filter(|_| auth["code"].as_i64().is_some_and(|c| c >= 400))
            {
                return Err(Error::Device(format!("sign-in refused: {m}")));
            }
        }
        let tid = token_id.ok_or_else(|| Error::Device("sign-in did not complete".into()))?;
        let done = cx
            .session
            .follow(
                Request::get(format!("{LOGIN}/{AUTHORIZE}"))
                    .basic("oneapp", "oneapp")
                    .header("Cookie", format!("iPlanetDirectoryPro={tid}")),
                |u| web::param(u, "code").is_some(),
            )
            .await?;
        let code =
            web::param(&done.url, "code").ok_or_else(|| Error::Device("no code after sign-in".into()))?;
        let v = cx
            .json(
                Request::post(format!("{LOGIN}/{TOKEN}"))
                    .basic("oneapp", "oneapp")
                    .form(&[
                        ("client_id", "oneapp"),
                        ("code", &code),
                        ("redirect_uri", REDIRECT),
                        ("grant_type", "authorization_code"),
                        ("code_verifier", "plain"),
                    ]),
            )
            .await?;
        self.store(cx, &v)
    }

    fn store(&mut self, cx: &mut Cx<'_>, v: &serde_json::Value) -> Result<String> {
        if let Some(u) = v["id_token"]
            .as_str()
            .and_then(web::jwt_claims)
            .and_then(|c| c["uuid"].as_str().map(str::to_owned))
        {
            cx.state.set("uuid", u);
        }
        cx.state.store_tokens(v, cx.now)
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        if let Some(r) = cx.state.str("refresh_token").map(str::to_owned)
            && let Ok(v) = cx
                .json(
                    Request::post(format!("{LOGIN}/{TOKEN}"))
                        .basic("oneapp", "oneapp")
                        .form(&[
                            ("client_id", "oneapp"),
                            ("redirect_uri", REDIRECT),
                            ("grant_type", "refresh_token"),
                            ("code_verifier", "plain"),
                            ("refresh_token", &r),
                        ]),
                )
                .await
            && v["access_token"].as_str().is_some()
        {
            return self.store(cx, &v);
        }
        self.login(cx).await
    }

    async fn get(&mut self, cx: &mut Cx<'_>, path: &str, vin: Option<&str>) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let uuid = cx.state.str("uuid").unwrap_or("").to_owned();
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(CLIENT_REF_KEY.as_bytes()).expect("hmac");
        mac.update(uuid.as_bytes());
        let client_ref: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut r = Request::get(format!("{API}/{path}"))
            .bearer(&t)
            .header("Accept", "application/json")
            .header("x-guid", uuid)
            .header("x-api-key", API_KEY)
            .header("x-client-ref", client_ref)
            .header("x-appversion", CLIENT_REF_KEY)
            .header("x-channel", "ONEAPP")
            .header("X-Appbrand", self.brand);
        if let Some(v) = vin {
            r = r.header("vin", v.to_owned());
        }
        let res = cx.json(r).await;
        if res.is_err() {
            cx.state.remove("access_token");
        }
        res
    }
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let p = at(v, "payload");
    let soc = num(at(p, "phevUsableBatteryLevel")).or_else(|| num(at(p, "batteryLevel")));
    let range = |k: &str| {
        let r = at(p, k);
        let x = num(at(r, "value"))?;
        Some(if at(r, "unit").as_str().is_some_and(|u| u.starts_with("mi")) {
            x * 1.609344
        } else {
            x
        })
    };
    let cs = at(p, "chargingStatus").as_str();
    VehicleStatus {
        soc,
        range_km: range("evRangeWithAc").or_else(|| range("evRange")),
        charging: cs.map(|c| c.eq_ignore_ascii_case("charging")),
        status: cs.map(str::to_owned),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Toyota {
    fn vendor(&self) -> String {
        if self.brand == "L" { "Lexus" } else { "Toyota" }.into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vin.is_none() {
            let v = self.get(cx, "v2/vehicle/guid", None).await?;
            let vins: Vec<String> = at(&v, "payload")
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
        Ok(parse(
            &self.get(cx, "v1/vehicle/electric/status", Some(&vin)).await?,
        ))
    }
}
