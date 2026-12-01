//! smart #1, #3 and #5 through the Hello smart cloud (e-mail and password of the app).

use async_trait::async_trait;
use base64::Engine;
use hmac::Mac;
use md5::Digest;
use openhems_driver::{Error, Result};
use openhems_http::{Method, Request};

use super::web;
use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const API: &str = "https://api.ecloudeu.com";
const API_V2: &str = "https://apiv2.ecloudeu.com";
const KEY: &str = "3_L94eyQ-wvJhWm7Afp1oBhfTGXZArUfSHHW9p9Pncg513hZELXsxCfMWHrF8f5P5a";
const SECRET: &str = "NzRlNzQ2OWFmZjUwNDJiYmJlZDdiYmIxYjM2YzE1ZTk=";
const UA: &str = "Mozilla/5.0 (Linux; Android 9; ANE-LX1 Build/HUAWEIANE-L21; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/118.0.0.0 Mobile Safari/537.36";
const GMID: &str = "gmid=gmid.ver4.AcbHPqUK5Q.xOaWPhRTb7gy-6-GUW6cxQVf_t7LhbmeabBNXqqqsT6dpLJLOWCGWZM07EkmfM4j.u2AMsCQ9ZsKc6ugOIoVwCgryB2KJNCnbBrlY6pq0W2Ww7sxSkUa9_WTPBIwAufhCQYkb7gA2eUbb6EIZjrl5mQ.sc3; ucid=hPzasmkDyTeHN0DinLRGvw; hasGmid=ver4; gig_bootstrap_3_L94eyQ-wvJhWm7Afp1oBhfTGXZArUfSHHW9p9Pncg513hZELXsxCfMWHrF8f5P5a=auth_ver4";

/// Query string with keys in order, as the signature expects it.
fn encode(params: &[(&str, &str)]) -> String {
    let mut p: Vec<(&str, &str)> = params.to_vec();
    p.sort_by(|a, b| a.0.cmp(b.0));
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(p)
        .finish()
}

/// Signature headers: nonce, timestamp, signature.
pub fn sign(method: &str, path: &str, query: &str, body: Option<&[u8]>, nonce: &str, ts: &str) -> String {
    let md5 = match body {
        Some(b) => base64::engine::general_purpose::STANDARD.encode(md5::Md5::digest(b)),
        None => "1B2M2Y8AsgTpgAmY7PhCfg==".into(),
    };
    let payload = format!(
        "application/json;responseformat=3\nx-api-signature-nonce:{nonce}\nx-api-signature-version:1.0\n\n{query}\n{md5}\n{ts}\n{method}\n{path}"
    );
    let key = base64::engine::general_purpose::STANDARD
        .decode(SECRET)
        .expect("key");
    let mut mac = hmac::Hmac::<sha1::Sha1>::new_from_slice(&key).expect("hmac");
    mac.update(payload.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

#[derive(Default)]
pub struct SmartHello {
    vin: Option<String>,
    v2: bool,
}

impl SmartHello {
    fn device(cx: &mut Cx<'_>) -> String {
        if let Some(d) = cx.state.str("device_id") {
            return d.to_owned();
        }
        let d = web::random_string(16);
        cx.state.set("device_id", d.clone());
        cx.state.save();
        d
    }

    fn signed(
        &self,
        cx: &mut Cx<'_>,
        method: Method,
        path: &str,
        params: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> Request {
        let q = encode(params);
        let base = if self.v2 { API_V2 } else { API };
        let url = format!("{base}{path}?{q}");
        let m = match method {
            Method::Post => "POST",
            Method::Put => "PUT",
            _ => "GET",
        };
        let bytes = body.as_ref().map(|b| serde_json::to_vec(b).expect("json"));
        let nonce = web::random_string(16);
        let ts = (cx.now * 1000).to_string();
        let sig = sign(m, path, &q, bytes.as_deref(), &nonce, &ts);
        let mut r = Request {
            method,
            ..Request::get(url)
        };
        if let Some(b) = bytes {
            r.body = Some(b);
        }
        r.header("Accept", "application/json;responseformat=3")
            .header("Content-Type", "application/json; charset=utf-8")
            .header("X-Api-Signature-Version", "1.0")
            .header("X-Api-Signature-Nonce", nonce)
            .header("X-App-Id", "SmartAPPEU")
            .header("X-Operator-Code", "SMART")
            .header("X-Device-Identifier", Self::device(cx))
            .header("X-Signature", sig)
            .header("X-Timestamp", ts)
    }

    async fn login(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        cx.session.clear_cookies();
        let page = cx
            .session
            .follow(
                Request::get("https://awsapi.future.smart.com/login-app/api/v1/authorize?uiLocales=de-DE&uiLocales=de-DE")
                    .header("User-Agent", UA)
                    .header("x-requested-with", "com.smart.hellosmart"),
                |_| false,
            )
            .await?;
        let context = web::param(&page.url, "context")
            .ok_or_else(|| Error::Protocol("sign-in context missing".into()))?;
        let l = cx
            .json(
                Request::post("https://auth.smart.com/accounts.login")
                    .header("User-Agent", UA)
                    .header("x-requested-with", "com.smart.hellosmart")
                    .header("Cookie", GMID)
                    .form(&[
                        ("loginID", cx.cfg.user.as_str()),
                        ("password", cx.cfg.password.as_str()),
                        ("sessionExpiration", "2592000"),
                        ("targetEnv", "jssdk"),
                        ("include", "profile,data,emails,subscriptions,preferences"),
                        ("includeUserInfo", "true"),
                        ("loginMode", "standard"),
                        ("lang", "de"),
                        ("APIKey", KEY),
                        ("source", "showScreenSet"),
                        ("sdk", "js_latest"),
                        ("authMode", "cookie"),
                        ("pageURL", "https://app.id.smart.com/login?gig_ui_locales=de-DE"),
                        ("sdkBuild", "15482"),
                        ("format", "json"),
                    ]),
            )
            .await?;
        if num(&l["errorCode"]).unwrap_or(0.0) != 0.0 {
            return Err(Error::Device(format!(
                "sign-in refused: {}",
                l["errorMessage"].as_str().unwrap_or("")
            )));
        }
        let lt = at(&l, "sessionInfo/login_token")
            .as_str()
            .unwrap_or("")
            .to_owned();
        let done = cx
            .session
            .follow(
                Request::get(format!(
                    "https://auth.smart.com/oidc/op/v1.0/{KEY}/authorize/continue?context={context}&login_token={lt}"
                ))
                .header("User-Agent", UA)
                .header("x-requested-with", "com.smart.hellosmart")
                .header("Cookie", format!("{GMID};glt_{KEY}={lt}")),
                |u| web::param(u, "access_token").is_some(),
            )
            .await?;
        let access = web::param(&done.url, "access_token")
            .ok_or_else(|| Error::Device("sign-in did not return a token".into()))?;
        let body = serde_json::json!({ "accessToken": access });
        let req = self.signed(
            cx,
            Method::Post,
            "/auth/account/session/secure",
            &[("identity_type", "smart")],
            Some(body),
        );
        let v = cx.json(req).await?;
        if num(&v["code"]) != Some(1000.0) {
            return Err(Error::Device(format!(
                "app token: {}",
                v["message"].as_str().unwrap_or("")
            )));
        }
        let d = &v["data"];
        if let Some(u) = d["userId"].as_str() {
            cx.state.set("user_id", u.to_owned());
        }
        cx.state.store_tokens(d, cx.now)
    }

    async fn call(
        &mut self,
        cx: &mut Cx<'_>,
        method: Method,
        path: &str,
        params: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        for attempt in 0..2 {
            let t = match cx.state.access_token(cx.now) {
                Some(t) if attempt == 0 => t,
                _ => self.login(cx).await?,
            };
            let req = self
                .signed(cx, method, path, params, body.clone())
                .header("authorization", t);
            let v = cx.json(req).await?;
            let code = num(&v["code"])
                .or_else(|| num(&v["error"]["code"]))
                .unwrap_or(1000.0);
            if code == 1402.0 {
                cx.state.remove("access_token");
                continue;
            }
            if code != 1000.0 {
                return Err(Error::Device(format!(
                    "{code}: {}",
                    v["message"].as_str().unwrap_or("")
                )));
            }
            return Ok(v["data"].clone());
        }
        Err(Error::Device("token refused".into()))
    }
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let a = at(v, "vehicleStatus/additionalVehicleStatus");
    let ev = at(a, "electricVehicleStatus");
    let conn = num(at(ev, "statusOfChargerConnection"));
    let pos = at(v, "vehicleStatus/basicVehicleStatus/position");
    let div = 3_600_000.0;
    VehicleStatus {
        soc: num(at(ev, "chargeLevel")),
        range_km: num(at(ev, "distanceToEmptyOnBatteryOnly")),
        plugged: conn.map(|c| c == 1.0 || c == 2.0 || c == 3.0),
        charging: conn.map(|c| c == 2.0),
        climate: match (
            at(a, "climateStatus/preClimateActive").as_bool(),
            at(a, "climateStatus/defrost").as_bool(),
        ) {
            (None, None) => None,
            (p, d) => Some(p.unwrap_or(false) || d.unwrap_or(false)),
        },
        position: num(at(pos, "latitude"))
            .zip(num(at(pos, "longitude")))
            .map(|(a, b)| (a / div, b / div)),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for SmartHello {
    fn vendor(&self) -> String {
        "smart".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vin.is_none() {
            if cx.state.access_token(cx.now).is_none() {
                self.login(cx).await?;
            }
            let uid = cx.state.str("user_id").unwrap_or("").to_owned();
            let d = self
                .call(
                    cx,
                    Method::Get,
                    "/device-platform/user/vehicle/secure",
                    &[("needSharedCar", "1"), ("userId", &uid)],
                    None,
                )
                .await?;
            let car = at(&d, "list")
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| cx.cfg.vin.is_empty() || at(c, "vin").as_str() == Some(cx.cfg.vin.as_str()))
                .cloned()
                .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
            self.v2 = at(&car, "seriesCodeVs")
                .as_str()
                .is_some_and(|s| s.starts_with("HY"));
            let vin = at(&car, "vin").as_str().unwrap_or("").to_owned();
            let t = cx.state.str("access_token").unwrap_or("").to_owned();
            self.call(
                cx,
                Method::Post,
                "/device-platform/user/session/update",
                &[("identity_type", "smart")],
                Some(serde_json::json!({"vin": vin, "sessionToken": t, "language": ""})),
            )
            .await?;
            self.vin = Some(vin);
        }
        let vin = self.vin.clone().unwrap_or_default();
        let uid = cx.state.str("user_id").unwrap_or("").to_owned();
        let v = self
            .call(
                cx,
                Method::Get,
                &format!("/remote-control/vehicle/status/{vin}"),
                &[("latest", "true"), ("target", ""), ("userId", &uid)],
                None,
            )
            .await?;
        let mut s = parse(&v);
        if let Ok(l) = self
            .call(
                cx,
                Method::Get,
                &format!("/remote-control/vehicle/status/soc/{vin}"),
                &[("setting", "charging")],
                None,
            )
            .await
        {
            s.limit_soc = num(at(&l, "soc")).map(|x| x / 10.0);
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_order_and_status() {
        assert_eq!(
            encode(&[("userId", "u"), ("latest", "true"), ("target", "")]),
            "latest=true&target=&userId=u"
        );
        assert_eq!(sign("GET", "/x", "a=1", None, "n", "1").len(), 28);
        let v = serde_json::json!({"vehicleStatus": {"additionalVehicleStatus": {"electricVehicleStatus": {"chargeLevel": "61", "statusOfChargerConnection": "2", "distanceToEmptyOnBatteryOnly": "250"}, "climateStatus": {"preClimateActive": false}}}});
        let s = parse(&v);
        assert_eq!(
            (s.soc, s.plugged, s.charging, s.range_km, s.climate),
            (Some(61.0), Some(true), Some(true), Some(250.0), Some(false))
        );
    }
}
