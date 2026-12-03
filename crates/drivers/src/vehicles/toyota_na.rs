//! Toyota and Lexus in North America through the Toyota / Lexus app account.
//!
//! Sign-in runs through the callbacks of `login.toyotadriverslogin.com/json/realms/root/
//! realms/tmna-native/authenticate` (user name, password, and a one-time password sent by
//! e-mail or text message, which the household enters as the code). The `tokenId` goes as
//! cookie `iPlanetDirectoryPro` to `.../oauth2/realms/root/realms/tmna-native/authorize`
//! (client `oneappsdkclient`, `code_challenge=plain`); the code from the redirect to
//! `com.toyota.oneapp:/oauth2Callback` is exchanged at `.../access_token`. The user's GUID
//! is the `sub` of the ID token.
//!
//! `GET onecdn.telematicsct.com/oneapi/v2/vehicle/guid` lists the vehicles
//! (`payload[].vin`), `.../v2/electric/status` with the `VIN` header answers
//! `vehicleInfo.chargeInfo` with `chargeRemainingAmount` (%), `evDistance` and
//! `evDistanceUnit`, `plugStatus` and `connectorStatus` (5 when not charging).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num, web};

const LOGIN: &str = "https://login.toyotadriverslogin.com";
const REALM: &str = "oauth2/realms/root/realms/tmna-native";
const CLIENT: &str = "oneappsdkclient";
const REDIRECT: &str = "com.toyota.oneapp:/oauth2Callback";
const API: &str = "https://onecdn.telematicsct.com/oneapi";
const API_KEY: &str = "pypIHG015k4ABHWbcI4G0a94F7cC0JDo1OynpAsG";
const AGENT: &str = "ToyotaOneApp/3.10.0 (com.toyota.oneapp; build:3100; Android 14) okhttp/4.12.0";
/// How long a started sign-in waits for its one-time password.
const OTP_VALID_S: i64 = 600;

pub struct ToyotaNa {
    brand: &'static str,
    vin: Option<String>,
}

impl ToyotaNa {
    pub fn new(lexus: bool) -> Self {
        Self {
            brand: if lexus { "L" } else { "T" },
            vin: None,
        }
    }
}

/// Fills the callbacks of one sign-in step; false when a one-time password is asked for
/// and none is given.
pub fn fill(step: &mut serde_json::Value, user: &str, password: &str, otp: Option<&str>) -> bool {
    for cb in step["callbacks"].as_array_mut().into_iter().flatten() {
        let prompt = cb["output"][0]["value"].as_str().unwrap_or("").to_owned();
        match cb["type"].as_str() {
            Some("NameCallback") if prompt == "User Name" => cb["input"][0]["value"] = user.into(),
            Some("NameCallback") if prompt == "ui_locales" => cb["input"][0]["value"] = "en-US".into(),
            Some("PasswordCallback") if prompt == "One Time Password" => match otp {
                Some(o) => cb["input"][0]["value"] = o.into(),
                None => return false,
            },
            Some("PasswordCallback") => cb["input"][0]["value"] = password.into(),
            // Sign-in method: the account's own; one-time password: verify.
            Some("ChoiceCallback") | Some("ConfirmationCallback") => cb["input"][0]["value"] = 0.into(),
            _ => {}
        }
    }
    true
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let c = at(v, "vehicleInfo/chargeInfo");
    let miles = at(c, "evDistanceUnit")
        .as_str()
        .is_some_and(|u| u.to_ascii_lowercase().starts_with("mi"));
    let connector = num(at(c, "connectorStatus"));
    VehicleStatus {
        soc: num(at(c, "chargeRemainingAmount")),
        range_km: num(at(c, "evDistance")).map(|d| if miles { d * 1.609_344 } else { d }),
        charging: connector.map(|s| s != 5.0),
        status: connector.map(|s| format!("connector {s}")),
        ..Default::default()
    }
}

impl ToyotaNa {
    async fn login(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        let url = format!("{LOGIN}/json/realms/root/realms/tmna-native/authenticate");
        let api = |r: Request| r.header("Accept-API-Version", "resource=2.1, protocol=1.0");
        let code = cx.cfg.code.trim().to_owned();
        let waiting = cx
            .state
            .i64("otp_since")
            .is_some_and(|s| cx.now - s < OTP_VALID_S);
        let mut step = match cx.state.data.get("otp_step").cloned() {
            Some(s) if waiting && !code.is_empty() && cx.state.str("otp_used") != Some(code.as_str()) => {
                cx.state.set("otp_used", code.clone());
                s
            }
            _ => {
                cx.session.clear_cookies();
                serde_json::json!({})
            }
        };
        let mut token_id = None;
        for _ in 0..15 {
            if let Some(t) = step["tokenId"].as_str() {
                token_id = Some(t.to_owned());
                break;
            }
            let otp = (!code.is_empty() && waiting).then_some(code.as_str());
            if !fill(&mut step, &cx.cfg.user, &cx.cfg.password, otp) {
                cx.state.set("otp_step", step);
                cx.state.set("otp_since", cx.now);
                cx.state.save();
                return Err(Error::Config(
                    "enter the one-time password Toyota sent you as the code".into(),
                ));
            }
            step = cx.json(api(Request::post(url.clone()).json(&step))).await?;
            if step["callbacks"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| c["type"] == "TextOutputCallback" && c["output"][0]["value"] == "Invalid OTP")
            {
                return Err(Error::Config(
                    "Toyota did not accept the one-time password".into(),
                ));
            }
        }
        cx.state.remove("otp_step");
        cx.state.remove("otp_since");
        let tid = token_id.ok_or_else(|| Error::Device("sign-in did not complete".into()))?;
        let done = cx
            .session
            .follow(
                Request::get(format!(
                    "{LOGIN}/{REALM}/authorize?client_id={CLIENT}&scope=openid+profile+write&response_type=code&redirect_uri={REDIRECT}&code_challenge=plain&code_challenge_method=plain"
                ))
                .header("Cookie", format!("iPlanetDirectoryPro={tid}")),
                |u| web::param(u, "code").is_some(),
            )
            .await?;
        let code =
            web::param(&done.url, "code").ok_or_else(|| Error::Device("no code after sign-in".into()))?;
        let v = cx
            .json(Request::post(format!("{LOGIN}/{REALM}/access_token")).form(&[
                ("client_id", CLIENT),
                ("redirect_uri", REDIRECT),
                ("grant_type", "authorization_code"),
                ("code_verifier", "plain"),
                ("code", &code),
            ]))
            .await?;
        Self::store(cx, &v)
    }

    fn store(cx: &mut Cx<'_>, v: &serde_json::Value) -> Result<String> {
        if let Some(g) = v["id_token"]
            .as_str()
            .and_then(web::jwt_claims)
            .and_then(|c| c["sub"].as_str().map(str::to_owned))
        {
            cx.state.set("guid", g);
        }
        cx.state.store_tokens(v, cx.now)
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        if let Some(r) = cx.state.str("refresh_token").map(str::to_owned)
            && let Ok(v) = cx
                .json(Request::post(format!("{LOGIN}/{REALM}/access_token")).form(&[
                    ("client_id", CLIENT),
                    ("redirect_uri", REDIRECT),
                    ("grant_type", "refresh_token"),
                    ("code_verifier", "plain"),
                    ("refresh_token", &r),
                ]))
                .await
            && v["access_token"].as_str().is_some()
        {
            return Self::store(cx, &v);
        }
        self.login(cx).await
    }

    async fn get(&mut self, cx: &mut Cx<'_>, path: &str, vin: Option<&str>) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let guid = cx.state.str("guid").unwrap_or("").to_owned();
        let mut r = Request::get(format!("{API}/{path}"))
            .header("Authorization", format!("Bearer {t}"))
            .header("X-API-KEY", API_KEY)
            .header("X-GUID", guid)
            .header("X-CHANNEL", "ONEAPP")
            .header("X-BRAND", self.brand)
            .header("x-region", "US")
            .header("X-APPVERSION", "3.4.0")
            .header("X-LOCALE", "en-US")
            .header("User-Agent", AGENT)
            .header("Accept", "application/json");
        if let Some(v) = vin {
            r = r.header("VIN", v.to_owned());
        }
        let res = cx.json(r).await;
        if res.is_err() {
            cx.state.remove("access_token");
        }
        res
    }
}

#[async_trait]
impl CloudVehicle for ToyotaNa {
    fn vendor(&self) -> String {
        if self.brand == "L" { "Lexus" } else { "Toyota" }.into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vin.is_none() {
            self.vin = Some(if cx.cfg.vin.trim().is_empty() {
                let v = self.get(cx, "v2/vehicle/guid", None).await?;
                at(&v, "payload/0/vin")
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| Error::Config("no vehicle in the account".into()))?
            } else {
                cx.cfg.vin.trim().to_owned()
            });
        }
        let vin = self.vin.clone().unwrap_or_default();
        Ok(parse(&self.get(cx, "v2/electric/status", Some(&vin)).await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callbacks_and_status() {
        let mut step = serde_json::json!({"authId": "x", "callbacks": [
            {"type": "NameCallback", "output": [{"name": "prompt", "value": "User Name"}], "input": [{"value": ""}]},
            {"type": "PasswordCallback", "output": [{"name": "prompt", "value": "Password"}], "input": [{"value": ""}]}
        ]});
        assert!(fill(&mut step, "a@b.c", "pw", None));
        assert_eq!(step["callbacks"][0]["input"][0]["value"], "a@b.c");
        assert_eq!(step["callbacks"][1]["input"][0]["value"], "pw");
        let mut otp = serde_json::json!({"callbacks": [
            {"type": "PasswordCallback", "output": [{"name": "prompt", "value": "One Time Password"}], "input": [{"value": ""}]}
        ]});
        assert!(!fill(&mut otp.clone(), "a", "b", None));
        assert!(fill(&mut otp, "a", "b", Some("123456")));
        assert_eq!(otp["callbacks"][0]["input"][0]["value"], "123456");

        let v = serde_json::json!({"vehicleInfo": {"chargeInfo": {"chargeRemainingAmount": 77,
            "evDistance": 100, "evDistanceUnit": "mi", "plugStatus": 12, "connectorStatus": 5}}});
        let s = parse(&v);
        assert_eq!(s.soc, Some(77.0));
        assert!((s.range_km.unwrap() - 160.9344).abs() < 1e-9);
        assert_eq!(s.charging, Some(false));
    }
}
