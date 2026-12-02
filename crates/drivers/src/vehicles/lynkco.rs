//! Lynk & Co through the app's cloud (`https://agw.mobile-app.lynkco.biz`).
//!
//! The sign-in runs in the household's browser (Azure AD B2C with an SMS code). The page
//! ends on an `msauth://` address the browser cannot open; that address (from the
//! developer tools, the `Location` header of the last redirect) carries the code, which
//! the token endpoint trades for a refresh token. Requests carry the access token twice
//! (`Authorization`, `X-Auth-Token`), a random device id, the customer number and id from
//! the token, a nonce and `X-SIGNATURE` = SHA-256 of customer id, nonce and path (below
//! `love/v1` and `love-remote-command/v1` the path after that prefix, elsewhere the full
//! path).
//!
//! The account keeps one device session: when the phone app signs in, the API answers 403
//! until `POST /mobile-app/iamservice/v1/validate-session` claims the session back, which
//! signs the phone app out.
//!
//! `GET .../love/v1/list/vehicles` lists `listOfVehicles[].vehicle.vin`;
//! `GET .../love/v1/vehicle/<vin>/charge_state` answers `batteryState` with
//! `stateOfCharge` (0..1), `remainingRange` (km), `chargeLimit.value` (%) and `status`
//! (`CHARGING`, `FAST_CHARGING`, `DISCONNECTED`, ...). Commands are posted to
//! `.../love-remote-command/v1/vehicle/<vin>/command/charge_start|charge_stop` and
//! `set_charge_limit?percent=`.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use openhems_model::Control;
use sha2::Digest;

use super::{CloudVehicle, Cx, VehicleStatus, at, num, short, web};

pub const CLIENT_ID: &str = "c3e13a0c-8ba7-4ea5-9a21-ecd75830b9e9";
const LOGIN: &str = "https://login.lynkco.com/lynkcoprod.onmicrosoft.com/b2c_1a_signin_mfa/oauth2/v2.0";
const SCOPE: &str = "https://lynkcoprod.onmicrosoft.com/mobile-app-web-api/mobile.read https://lynkcoprod.onmicrosoft.com/mobile-app-web-api/mobile.write profile offline_access";
const REDIRECT: &str = "msauth://prod.lynkco.app.crisp.prod/2jmj7l5rSw0yVb%2FvlWAYkK%2FYBwk%3D";
const API: &str = "https://agw.mobile-app.lynkco.biz/mobile-app";
const LOVE: &str = "/love/v1";
const COMMAND: &str = "/love-remote-command/v1";

/// The sign-in address and the PKCE verifier.
pub fn auth_url() -> (String, String) {
    let (verifier, challenge) = web::pkce();
    let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    (
        format!(
            "{LOGIN}/authorize?response_type=code&client_id={CLIENT_ID}&scope={}&code_challenge={challenge}&code_challenge_method=S256&redirect_uri={}",
            enc(SCOPE),
            enc(REDIRECT)
        ),
        verifier,
    )
}

/// The code from the pasted `msauth://` address (or a bare code).
pub fn code(back: &str) -> Option<String> {
    let re = regex::Regex::new(r"[?&]code=([^&\s]+)").ok()?;
    let raw = match re.captures(back) {
        Some(c) => c.get(1)?.as_str().to_owned(),
        None => back
            .trim()
            .strip_prefix("code=")
            .unwrap_or(back.trim())
            .to_owned(),
    };
    (!raw.is_empty() && !raw.contains("://")).then(|| {
        url::form_urlencoded::parse(format!("c={raw}").as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .unwrap_or(raw)
    })
}

fn token_request(form: &[(&str, &str)]) -> Request {
    let mut f: Vec<(&str, &str)> = vec![
        ("client_id", CLIENT_ID),
        ("scope", SCOPE),
        ("redirect_uri", REDIRECT),
    ];
    f.extend_from_slice(form);
    Request::post(format!("{LOGIN}/token"))
        .header("Accept", "application/json")
        .form(&f)
}

/// Trades the address the browser ended on for a refresh token.
pub async fn exchange(http: &dyn openhems_http::Http, back: &str, verifier: &str) -> Result<String> {
    let c = code(back).ok_or_else(|| Error::Config("no code in the pasted address".into()))?;
    let r = http
        .send(token_request(&[
            ("grant_type", "authorization_code"),
            ("code", &c),
            ("code_verifier", verifier),
            ("client_info", "1"),
        ]))
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap_or_default();
    v["refresh_token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Device(format!("sign-in refused: {}", short(&r.text()))))
}

/// The signature of a request path.
pub fn signature(customer_id: &str, nonce: &str, path: &str) -> String {
    hexs(&sha2::Sha256::digest(
        format!("{customer_id}{nonce}{path}").as_bytes(),
    ))
}

fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let b = at(v, "batteryState");
    let status = at(b, "status").as_str().map(str::to_ascii_uppercase);
    VehicleStatus {
        soc: num(at(b, "stateOfCharge")).map(|s| (s * 1000.0).round() / 10.0),
        range_km: num(at(b, "remainingRange")),
        limit_soc: num(at(b, "chargeLimit/value")),
        plugged: status
            .as_deref()
            .filter(|s| *s != "ERROR")
            .map(|s| s != "DISCONNECTED"),
        charging: status.as_deref().map(|s| s == "CHARGING" || s == "FAST_CHARGING"),
        status: status.map(|s| s.to_ascii_lowercase()),
        ..Default::default()
    }
}

#[derive(Default)]
pub struct LynkCo {
    vin: Option<String>,
    claimed: bool,
}

fn uuid4() -> String {
    let b: [u8; 16] = rand::random();
    let h = hexs(&b);
    format!(
        "{}-{}-4{}-a{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    )
}

impl LynkCo {
    async fn access(&self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let refresh = cx
            .state
            .str("refresh_token")
            .map(str::to_owned)
            .unwrap_or_else(|| cx.cfg.refresh_token.clone());
        if refresh.is_empty() {
            return Err(Error::Config("sign in with the browser first".into()));
        }
        let v = cx
            .json(token_request(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
            ]))
            .await?;
        cx.state.store_tokens(&v, cx.now)
    }

    fn device(cx: &mut Cx<'_>) -> String {
        if let Some(d) = cx.state.str("device_id") {
            return d.to_owned();
        }
        let d = uuid4();
        cx.state.set("device_id", d.clone());
        cx.state.save();
        d
    }

    async fn request(&self, cx: &mut Cx<'_>, post: bool, path: &str) -> Result<Request> {
        let t = self.access(cx).await?;
        let claims = web::jwt_claims(&t).unwrap_or_default();
        let customer = claims["snowflakeId"].as_str().unwrap_or_default().to_owned();
        let number = claims["customerNumber"].as_str().unwrap_or_default().to_owned();
        let device = Self::device(cx);
        let nonce = uuid4();
        // The signed path leaves out the service prefix and the query.
        let bare = path.split_once('?').map_or(path, |(p, _)| p);
        let signed = match [LOVE, COMMAND].iter().find_map(|s| bare.strip_prefix(s)) {
            Some(rest) => rest.to_owned(),
            None => format!("/mobile-app{bare}"),
        };
        let url = format!("{API}{path}");
        let r = if post {
            Request::post(url)
        } else {
            Request::get(url)
        };
        Ok(r.bearer(&t)
            .header("X-Auth-Token", t.clone())
            .header("X-DeviceId", device)
            .header("X-CustomerNumber", number)
            .header("X-CustomerId", customer.clone())
            .header("User-Agent", "Android")
            .header("api-version", "1")
            .header("X-NONCE", nonce.clone())
            .header("X-SIGNATURE-VERSION", "v2")
            .header("X-SIGNATURE", signature(&customer, &nonce, &signed))
            .header("X-App-Name", "Lynk&Co")
            .header("Content-Type", "application/json"))
    }

    async fn claim(&mut self, cx: &mut Cx<'_>) -> Result<()> {
        let device = Self::device(cx);
        let r = self
            .request(cx, true, "/iamservice/v1/validate-session")
            .await?
            .json(&serde_json::json!({"deviceUuid": device, "isLogin": true}));
        cx.session.send(r).await?;
        self.claimed = true;
        Ok(())
    }

    async fn call(&mut self, cx: &mut Cx<'_>, post: bool, path: &str) -> Result<serde_json::Value> {
        if !self.claimed {
            self.claim(cx).await?;
        }
        let r = self.request(cx, post, path).await?;
        match cx.json(r).await {
            Err(Error::Device(m)) if m.contains("HTTP 403") => {
                self.claim(cx).await?;
                let r = self.request(cx, post, path).await?;
                cx.json(r).await
            }
            Err(Error::Device(m)) if m.contains("HTTP 401") => {
                cx.state.remove("access_token");
                let r = self.request(cx, post, path).await?;
                cx.json(r).await
            }
            other => other,
        }
    }

    async fn vin(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(v) = &self.vin {
            return Ok(v.clone());
        }
        let vin = if cx.cfg.vin.is_empty() {
            let l = self.call(cx, false, &format!("{LOVE}/list/vehicles")).await?;
            at(&l, "listOfVehicles/0/vehicle/vin")
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| Error::Config("no vehicle in the Lynk & Co account".into()))?
        } else {
            cx.cfg.vin.clone()
        };
        self.vin = Some(vin.clone());
        Ok(vin)
    }
}

#[async_trait]
impl CloudVehicle for LynkCo {
    fn vendor(&self) -> String {
        "Lynk & Co".into()
    }

    fn controls(&self) -> Vec<Control> {
        vec![Control::Switch, Control::TargetSoc]
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let vin = self.vin(cx).await?;
        let v = self
            .call(cx, false, &format!("{LOVE}/vehicle/{vin}/charge_state"))
            .await?;
        Ok(parse(&v))
    }

    async fn charge(&mut self, cx: &mut Cx<'_>, on: bool) -> Result<()> {
        let vin = self.vin(cx).await?;
        let c = if on { "charge_start" } else { "charge_stop" };
        self.call(cx, true, &format!("{COMMAND}/vehicle/{vin}/command/{c}"))
            .await
            .map(|_| ())
    }

    async fn set_limit(&mut self, cx: &mut Cx<'_>, soc: f64) -> Result<()> {
        let vin = self.vin(cx).await?;
        let p = soc.round().clamp(50.0, 100.0) as i64;
        self.call(
            cx,
            true,
            &format!("{COMMAND}/vehicle/{vin}/command/set_charge_limit?percent={p}"),
        )
        .await
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_and_status() {
        assert_eq!(
            code("Location: msauth://prod.lynkco.app.crisp.prod/x?code=ab%2Bc&state=1\r\nX: y").as_deref(),
            Some("ab+c")
        );
        assert_eq!(code("eyJraWQ").as_deref(), Some("eyJraWQ"));
        let s = parse(&serde_json::json!({"batteryState": {
            "stateOfCharge": 0.734, "remainingRange": 212, "status": "CHARGING",
            "chargeLimit": {"value": 90}
        }}));
        assert_eq!(s.soc, Some(73.4));
        assert_eq!(s.plugged, Some(true));
        assert_eq!(s.charging, Some(true));
        assert_eq!(s.limit_soc, Some(90.0));
        assert_eq!(signature("1", "n", "/list/vehicles").len(), 64);
        let (u, _) = auth_url();
        assert!(u.contains("redirect_uri=msauth%3A%2F%2Fprod.lynkco"));
    }
}
