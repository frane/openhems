//! Vehicles linked in the Tibber app, through the Tibber Data API (OAuth app of the
//! household: client id, client secret and redirect address).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::{Http, Request};

use super::{CloudVehicle, Cx, VehicleConfig, VehicleStatus, at, num};

const AUTH: &str = "https://thewall.tibber.com/connect/authorize";
const TOKEN: &str = "https://thewall.tibber.com/connect/token";
const API: &str = "https://data-api.tibber.com/v1";
const SCOPES: &str = "openid profile email offline_access data-api-user-read data-api-vehicles-read";

/// The address where the household signs in, and the PKCE verifier for [`exchange`].
pub fn auth_url(cfg: &VehicleConfig) -> (String, String) {
    let (verifier, challenge) = super::web::pkce();
    let mut u = url::Url::parse(AUTH).expect("url");
    u.query_pairs_mut()
        .append_pair("client_id", &cfg.client_id)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", &cfg.redirect_uri)
        .append_pair("scope", SCOPES)
        .append_pair("state", &super::web::random_string(16))
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    (u.into(), verifier)
}

/// Exchanges the code for a refresh token.
pub async fn exchange(http: &dyn Http, cfg: &VehicleConfig, back: &str, verifier: &str) -> Result<String> {
    let code = url::Url::parse(back.trim())
        .ok()
        .and_then(|u| super::web::param(&u, "code"))
        .unwrap_or_else(|| back.trim().to_owned());
    let r = http
        .send(Request::post(TOKEN).form(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &cfg.redirect_uri),
            ("client_id", &cfg.client_id),
            ("client_secret", &cfg.token),
            ("code_verifier", verifier),
        ]))
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    let v: serde_json::Value = serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(e.to_string()))?;
    v["refresh_token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Device(format!("sign-in refused: {}", super::short(&r.text()))))
}

#[derive(Default)]
pub struct Tibber {
    ids: Option<(String, String, String)>,
}

impl Tibber {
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
            return Err(Error::Config("sign in with the browser first".into()));
        }
        let (id, secret) = (cx.cfg.client_id.clone(), cx.cfg.token.clone());
        let v = cx
            .json(Request::post(TOKEN).form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
                ("client_id", &id),
                ("client_secret", &secret),
            ]))
            .await?;
        cx.state.store_tokens(&v, cx.now)
    }
}

fn capability<'a>(d: &'a serde_json::Value, id: &str) -> Option<&'a serde_json::Value> {
    at(d, "capabilities")
        .as_array()?
        .iter()
        .find(|c| at(c, "id").as_str() == Some(id))
}

pub fn parse(d: &serde_json::Value) -> VehicleStatus {
    let val = |id: &str| capability(d, id).map(|c| at(c, "value"));
    let range_km = capability(d, "range.remaining").and_then(|c| {
        let x = num(at(c, "value"))?;
        Some(match at(c, "unit").as_str() {
            Some("m") => x / 1000.0,
            Some("mi" | "mile" | "miles") => x * 1.609344,
            _ => x,
        })
    });
    VehicleStatus {
        soc: val("storage.stateOfCharge").and_then(num),
        limit_soc: val("storage.targetStateOfCharge").and_then(num),
        range_km,
        plugged: val("connector.status")
            .and_then(|v| v.as_str())
            .filter(|s| *s != "unknown")
            .map(|s| s == "connected"),
        charging: val("charging.status")
            .and_then(|v| v.as_str())
            .filter(|s| *s != "unknown")
            .map(|s| s == "charging"),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Tibber {
    fn vendor(&self) -> String {
        "Tibber".into()
    }

    fn model(&self) -> String {
        self.ids
            .as_ref()
            .map(|v| v.2.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Vehicle".into())
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let t = self.token(cx).await?;
        if self.ids.is_none() {
            let homes = cx.json(Request::get(format!("{API}/homes")).bearer(&t)).await?;
            'outer: for h in at(&homes, "homes").as_array().into_iter().flatten() {
                let hid = at(h, "id").as_str().unwrap_or("").to_owned();
                let ds = cx
                    .json(Request::get(format!("{API}/homes/{hid}/devices")).bearer(&t))
                    .await?;
                for d in at(&ds, "devices").as_array().into_iter().flatten() {
                    let ext = at(d, "externalId").as_str().unwrap_or("");
                    if cx.cfg.vin.is_empty() || ext.eq_ignore_ascii_case(&cx.cfg.vin) {
                        let name = at(d, "info/name").as_str().unwrap_or("").to_owned();
                        self.ids = Some((hid.clone(), at(d, "id").as_str().unwrap_or("").to_owned(), name));
                        break 'outer;
                    }
                }
            }
        }
        let (h, d, _) = self
            .ids
            .clone()
            .ok_or_else(|| Error::Config("no vehicle in the Tibber account".into()))?;
        Ok(parse(
            &cx.json(Request::get(format!("{API}/homes/{h}/devices/{d}")).bearer(&t))
                .await?,
        ))
    }
}
