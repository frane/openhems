//! Porsche through My Porsche (Porsche Connect).
//!
//! The sign-in service sometimes asks for a captcha; then signing in once in the My
//! Porsche app or website usually lets the next attempt through.

use async_trait::async_trait;
use base64::Engine;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use url::Url;

use super::{CloudVehicle, Cx, VehicleStatus, at, num, web};

const API: &str = "https://api.ppa.porsche.com/app";
const AUTH: &str = "https://identity.porsche.com";
const AUDIENCE: &str = "https://api.porsche.com";
const CLIENT_ID: &str = "XhygisuebbrqQ80byOuU5VncxLIm8E6H";
const X_CLIENT_ID: &str = "41843fb4-691d-4970-85c7-2673e8ecef40";
const REDIRECT: &str = "https://security.porsche.com/auth/en-GB/app/callback";
const UA: &str = "de.porsche.one/21.26.46-row+195601 (android)";
const SCOPES: &str = "openid profile email offline_access mbb ssodb badge vin dealers cars charging manageCharging plugAndCharge climatisation manageClimatisation";
const MEASUREMENTS: &[&str] = &[
    "BATTERY_LEVEL",
    "E_RANGE",
    "RANGE",
    "CHARGING_SUMMARY",
    "CHARGING_RATE",
    "HVAC_SUMMARY",
    "MILEAGE",
    "GPS_LOCATION",
];

#[derive(Default)]
pub struct Porsche {
    vin: Option<String>,
    model: Option<String>,
}

fn h(r: Request) -> Request {
    r.header("User-Agent", UA).header("X-Client-ID", X_CLIENT_ID)
}

fn has_code(u: &Url) -> bool {
    web::param(u, "code").is_some()
}

impl Porsche {
    async fn post(cx: &mut Cx<'_>, url: &str, form: &[(&str, &str)]) -> Result<openhems_http::Response> {
        cx.session.send(h(Request::post(url.to_owned())).form(form)).await
    }

    /// Follows the sign-in after the password until the callback with the code.
    async fn resume(cx: &mut Cx<'_>, mut uri: Url) -> Result<String> {
        for _ in 0..10 {
            if let Some(c) = web::param(&uri, "code") {
                return Ok(c);
            }
            let r = cx.session.send(h(Request::get(uri.to_string()))).await?;
            if (300..400).contains(&r.status)
                && let Some(l) = r.header("location")
            {
                uri = uri.join(l).map_err(|e| Error::Protocol(e.to_string()))?;
                continue;
            }
            if r.status == 200 && uri.path().starts_with("/u/passkey-enrollment") {
                // Decline the offer to set up a passkey.
                let html = r.text();
                let re = regex::Regex::new(r#"atob\("([A-Za-z0-9+/=]+)""#).expect("regex");
                let ctx = re
                    .captures(&html)
                    .and_then(|c| base64::engine::general_purpose::STANDARD.decode(&c[1]).ok())
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .ok_or_else(|| Error::Protocol("passkey page without context".into()))?;
                let mut form: Vec<(String, String)> = ctx["untrustedData"]["submittedFormData"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
                        )
                    })
                    .collect();
                form.retain(|(k, _)| k != "state" && k != "action");
                form.push((
                    "state".into(),
                    ctx["transaction"]["state"].as_str().unwrap_or("").into(),
                ));
                form.push(("action".into(), "abort-passkey-enrollment".into()));
                form.push(("acul-sdk".into(), "@auth0/auth0-acul-js@1.2.0".into()));
                let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                let r = Self::post(cx, uri.as_str(), &pairs).await?;
                let l = r
                    .header("location")
                    .ok_or_else(|| Error::Device("declining the passkey failed".into()))?;
                uri = uri.join(l).map_err(|e| Error::Protocol(e.to_string()))?;
                continue;
            }
            return Err(Error::Device(format!(
                "sign-in stopped at {} (HTTP {})",
                uri.path(),
                r.status
            )));
        }
        Err(Error::Protocol("too many redirects".into()))
    }

    async fn login(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        cx.session.clear_cookies();
        let (verifier, challenge) = web::pkce();
        let mut u = Url::parse(&format!("{AUTH}/authorize")).expect("url");
        u.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", CLIENT_ID)
            .append_pair("redirect_uri", REDIRECT)
            .append_pair("audience", AUDIENCE)
            .append_pair("scope", SCOPES)
            .append_pair("state", "openhems")
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        let r = cx.session.send(h(Request::get(u.to_string()))).await?;
        let loc = r
            .header("location")
            .and_then(|l| u.join(l).ok())
            .ok_or_else(|| Error::Protocol("no redirect from authorize".into()))?;
        let code = if has_code(&loc) {
            web::param(&loc, "code").unwrap_or_default()
        } else {
            let state =
                web::param(&loc, "state").ok_or_else(|| Error::Protocol("no sign-in state".into()))?;
            let (user, pw) = (cx.cfg.user.clone(), cx.cfg.password.clone());
            let r = Self::post(
                cx,
                &format!("{AUTH}/u/login/identifier?state={state}"),
                &[
                    ("state", &state),
                    ("username", &user),
                    ("js-available", "true"),
                    ("webauthn-available", "false"),
                    ("is-brave", "false"),
                    ("webauthn-platform-available", "false"),
                    ("action", "default"),
                ],
            )
            .await?;
            match r.status {
                401 => return Err(Error::Device("sign-in refused: wrong e-mail".into())),
                400 => {
                    return Err(Error::Device(
                        "the sign-in asks for a captcha: sign in once in the My Porsche app, then try again"
                            .into(),
                    ));
                }
                _ => {}
            }
            let r = Self::post(
                cx,
                &format!("{AUTH}/u/login/password?state={state}"),
                &[
                    ("state", &state),
                    ("username", &user),
                    ("password", &pw),
                    ("action", "default"),
                ],
            )
            .await?;
            if r.status == 400 {
                return Err(Error::Device("sign-in refused: wrong password".into()));
            }
            let l = r.header("location").ok_or_else(|| {
                Error::Device(format!("no redirect after the password (HTTP {})", r.status))
            })?;
            let next = Url::parse(AUTH)
                .expect("url")
                .join(l)
                .map_err(|e| Error::Protocol(e.to_string()))?;
            Self::resume(cx, next).await?
        };
        let v = cx
            .json(h(Request::post(format!("{AUTH}/oauth/token"))).form(&[
                ("grant_type", "authorization_code"),
                ("client_id", CLIENT_ID),
                ("code", &code),
                ("redirect_uri", REDIRECT),
                ("code_verifier", &verifier),
            ]))
            .await?;
        cx.state.store_tokens(&v, cx.now)
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        if let Some(r) = cx.state.str("refresh_token").map(str::to_owned)
            && let Ok(v) = cx
                .json(h(Request::post(format!("{AUTH}/oauth/token"))).form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", CLIENT_ID),
                    ("refresh_token", &r),
                ]))
                .await
            && v["access_token"].as_str().is_some()
        {
            return cx.state.store_tokens(&v, cx.now);
        }
        self.login(cx).await
    }

    async fn get(&mut self, cx: &mut Cx<'_>, url: String) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let r = cx.json(h(Request::get(url)).bearer(&t)).await;
        if r.is_err() {
            cx.state.remove("access_token");
        }
        r
    }
}

fn measurement<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    at(v, "measurements")
        .as_array()?
        .iter()
        .find(|m| at(m, "key").as_str() == Some(key) && at(m, "status/isEnabled").as_bool() == Some(true))
        .map(|m| at(m, "value"))
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let status = measurement(v, "CHARGING_SUMMARY")
        .and_then(|s| at(s, "status").as_str())
        .map(str::to_owned);
    let power = measurement(v, "CHARGING_RATE").and_then(|r| num(at(r, "chargingPower")));
    let charging = status
        .as_deref()
        .map(|s| s == "CHARGING" || power.unwrap_or(0.0) > 0.0);
    let unplugged = status
        .as_deref()
        .map(|s| s.contains("NOT_PLUGGED") || s.contains("UNPLUGGED") || s.contains("DISCONNECTED"));
    let gps = measurement(v, "GPS_LOCATION").and_then(|g| at(g, "location").as_str());
    VehicleStatus {
        soc: measurement(v, "BATTERY_LEVEL").and_then(|b| num(at(b, "percent"))),
        range_km: measurement(v, "E_RANGE").and_then(|r| num(at(r, "kilometers"))),
        plugged: unplugged.map(|u| !u),
        charging,
        climate: measurement(v, "HVAC_SUMMARY")
            .and_then(|c| at(c, "status").as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s != "OFF"),
        limit_soc: measurement(v, "CHARGING_SUMMARY")
            .and_then(|s| num(at(s, "targetSoC")))
            .filter(|t| *t > 0.0),
        position: gps.and_then(|g| {
            let (a, b) = g.split_once(',')?;
            Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
        }),
        status,
    }
}

#[async_trait]
impl CloudVehicle for Porsche {
    fn vendor(&self) -> String {
        "Porsche".into()
    }

    fn model(&self) -> String {
        self.model.clone().unwrap_or_else(|| "Vehicle".into())
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vin.is_none() {
            let v = self.get(cx, format!("{API}/connect/v1/vehicles")).await?;
            let car = v
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| cx.cfg.vin.is_empty() || at(c, "vin").as_str() == Some(cx.cfg.vin.as_str()))
                .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
            self.vin = at(car, "vin").as_str().map(str::to_owned);
            self.model = at(car, "modelName").as_str().map(str::to_owned);
        }
        let vin = self.vin.clone().unwrap_or_default();
        let mf = MEASUREMENTS
            .iter()
            .map(|m| format!("mf={m}"))
            .collect::<Vec<_>>()
            .join("&");
        Ok(parse(
            &self
                .get(cx, format!("{API}/connect/v1/vehicles/{vin}?{mf}"))
                .await?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measurements() {
        let v = serde_json::json!({"measurements": [
            {"key": "BATTERY_LEVEL", "status": {"isEnabled": true}, "value": {"percent": 80}},
            {"key": "CHARGING_SUMMARY", "status": {"isEnabled": true}, "value": {"status": "CHARGING_COMPLETED", "targetSoC": 85}},
            {"key": "E_RANGE", "status": {"isEnabled": false}, "value": {"kilometers": 300}}]});
        let s = parse(&v);
        assert_eq!(
            (s.soc, s.plugged, s.charging, s.limit_soc, s.range_km),
            (Some(80.0), Some(true), Some(false), Some(85.0), None)
        );
    }
}
