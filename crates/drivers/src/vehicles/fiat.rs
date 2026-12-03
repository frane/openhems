//! Fiat, Jeep and Alfa Romeo through the Uconnect cloud (Europe). Requests are signed
//! with temporary cloud credentials (signature version 4).

use std::collections::BTreeMap;

use async_trait::async_trait;
use hmac::Mac;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use sha2::Digest;

use super::{CloudVehicle, Cx, VehicleStatus, at, num, web};

const API: &str = "https://channels.sdpr-01.fcagcv.com";
const API_KEY: &str = "3_mOx_J2dRgjXYCdyhchv3b5lhi54eBcdCTX4BI8MORqmZCoQWhA0mV2PTlptLGUQI";
const X_API_KEY: &str = "qLYupk65UU1tw2Ih1cJhs4izijgRDbir2UFHA3Je";
const LOGIN: &str = "https://loginmyuconnect.fiat.com";
const TOKEN: &str = "https://authz.sdpr-01.fcagcv.com/v2/cognito/identity/token";
const COGNITO: &str = "https://cognito-identity.eu-west-1.amazonaws.com/";
const REGION: &str = "eu-west-1";

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn hmac256(key: &[u8], s: &str) -> Vec<u8> {
    let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(key).expect("hmac");
    m.update(s.as_bytes());
    m.finalize().into_bytes().to_vec()
}

/// Signature version 4 headers for a request (`X-Amz-Date`, token, `Authorization`).
pub fn sign_v4(req: Request, key_id: &str, secret: &str, token: &str, amz_date: &str) -> Request {
    sign_v4_in(req, key_id, secret, token, amz_date, REGION, "execute-api")
}

/// As [`sign_v4`] for any region and service.
pub fn sign_v4_in(
    req: Request,
    key_id: &str,
    secret: &str,
    token: &str,
    amz_date: &str,
    region: &str,
    service: &str,
) -> Request {
    let url = url::Url::parse(&req.url).expect("url");
    let date = &amz_date[..8];
    let mut req = req.header("X-Amz-Date", amz_date.to_owned());
    if !token.is_empty() {
        req = req.header("X-Amz-Security-Token", token.to_owned());
    }
    let mut h: BTreeMap<String, String> = BTreeMap::new();
    h.insert("host".into(), url.host_str().unwrap_or("").to_owned());
    if let Some(b) = req.body.as_ref().filter(|b| !b.is_empty()) {
        h.insert("content-length".into(), b.len().to_string());
    }
    for (k, v) in &req.headers {
        let lk = k.to_ascii_lowercase();
        if ["authorization", "user-agent", "content-length"].contains(&lk.as_str()) {
            continue;
        }
        h.insert(lk, v.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    let canonical_headers: String = h.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed = h.keys().cloned().collect::<Vec<_>>().join(";");
    let mut q: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    q.sort();
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(q)
        .finish()
        .replace('+', "%20");
    let payload = hex(&sha2::Sha256::digest(req.body.as_deref().unwrap_or(&[])));
    let path = if url.path().is_empty() { "/" } else { url.path() };
    let method = format!("{:?}", req.method).to_ascii_uppercase();
    let canonical = format!("{method}\n{path}\n{query}\n{canonical_headers}\n{signed}\n{payload}");
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&sha2::Sha256::digest(canonical.as_bytes()))
    );
    let mut k = format!("AWS4{secret}").into_bytes();
    for s in [date, region, service, "aws4_request"] {
        k = hmac256(&k, s);
    }
    let sig = hex(&hmac256(&k, &to_sign));
    req.header(
        "Authorization",
        format!("AWS4-HMAC-SHA256 Credential={key_id}/{scope}, SignedHeaders={signed}, Signature={sig}"),
    )
}

#[derive(Default)]
pub struct Fiat {
    vin: Option<String>,
}

impl Fiat {
    async fn login(&mut self, cx: &mut Cx<'_>) -> Result<()> {
        cx.session.clear_cookies();
        let gigya = |q: &[(&str, &str)]| {
            let mut all = vec![
                ("APIKey", API_KEY),
                ("sdk", "js_latest"),
                ("sdkBuild", "12234"),
                ("format", "json"),
            ];
            all.extend_from_slice(q);
            all.into_iter()
                .map(|(a, b)| (a.to_owned(), b.to_owned()))
                .collect::<Vec<_>>()
        };
        let boot = gigya(&[("pageURL", "https://myuconnect.fiat.com/de/de/vehicle-services")]);
        let pairs: Vec<(&str, &str)> = boot.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        cx.session
            .send(Request::get(format!("{LOGIN}/accounts.webSdkBootstrap")).query(&pairs))
            .await?;
        let (u, p) = (cx.cfg.user.clone(), cx.cfg.password.clone());
        let form = gigya(&[
            ("loginID", &u),
            ("password", &p),
            ("sessionExpiration", "7776000"),
            ("pageURL", "https://myuconnect.fiat.com/de/de/login"),
            ("targetEnv", "jssdk"),
            ("include", "profile,data,emails"),
            ("includeUserInfo", "true"),
            ("loginMode", "standard"),
            ("lang", "de0de"),
            ("source", "showScreenSet"),
            ("authMode", "cookie"),
        ]);
        let pairs: Vec<(&str, &str)> = form.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let l = cx
            .json(Request::post(format!("{LOGIN}/accounts.login")).form(&pairs))
            .await?;
        if num(&l["errorCode"]).unwrap_or(0.0) != 0.0 {
            return Err(Error::Device(format!(
                "sign-in refused: {}",
                l["errorMessage"].as_str().unwrap_or("")
            )));
        }
        let uid = l["UID"].as_str().unwrap_or("").to_owned();
        let lt = at(&l, "sessionInfo/login_token")
            .as_str()
            .unwrap_or("")
            .to_owned();
        let q = gigya(&[
            (
                "fields",
                "profile.firstName,profile.lastName,profile.email,country,locale,data.disclaimerCodeGSDP",
            ),
            ("pageURL", "https://myuconnect.fiat.com/de/de/dashboard"),
            ("login_token", &lt),
            ("authMode", "cookie"),
        ]);
        let pairs: Vec<(&str, &str)> = q.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let j = cx
            .json(Request::get(format!("{LOGIN}/accounts.getJWT")).query(&pairs))
            .await?;
        let id_token = j["id_token"]
            .as_str()
            .ok_or_else(|| Error::Device("no token after sign-in".into()))?;
        let ident = cx
            .json(
                Request::post(TOKEN)
                    .header("X-Clientapp-Version", "1.0")
                    .header("ClientRequestId", web::random_string(16))
                    .header("X-Api-Key", X_API_KEY)
                    .header("X-Originator-Type", "web")
                    .json(&serde_json::json!({ "gigya_token": id_token })),
            )
            .await?;
        let mut req = Request::post(COGNITO)
            .header(
                "X-Amz-Target",
                "AWSCognitoIdentityService.GetCredentialsForIdentity",
            )
            .json(&serde_json::json!({
                "IdentityId": ident["IdentityId"],
                "Logins": { "cognito-identity.amazonaws.com": ident["Token"] },
            }));
        req.headers
            .retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
        let c = cx
            .json(req.header("Content-Type", "application/x-amz-json-1.1"))
            .await?;
        let cr = &c["Credentials"];
        cx.state.set("uid", uid);
        cx.state.set("key_id", cr["AccessKeyId"].clone());
        cx.state.set("secret", cr["SecretKey"].clone());
        cx.state.set("session", cr["SessionToken"].clone());
        cx.state.set(
            "expires_at",
            num(&cr["Expiration"]).unwrap_or((cx.now + 3600) as f64) as i64,
        );
        Ok(())
    }

    async fn get(&mut self, cx: &mut Cx<'_>, path: &str) -> Result<serde_json::Value> {
        if cx.state.i64("expires_at").unwrap_or(0) < cx.now + 60 || cx.state.str("key_id").is_none() {
            self.login(cx).await?;
        }
        let uid = cx.state.str("uid").unwrap_or("").to_owned();
        let req = Request::get(format!("{API}{}", path.replace("{uid}", &uid)))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("X-Clientapp-Version", "1.0")
            .header("ClientrequestId", web::random_string(16))
            .header("X-Api-Key", X_API_KEY)
            .header("X-Originator-Type", "web")
            .header("locale", "de_de");
        let ts = jiff::Timestamp::from_second(cx.now).unwrap_or_else(|_| jiff::Timestamp::now());
        let amz = ts.strftime("%Y%m%dT%H%M%SZ").to_string();
        let req = sign_v4(
            req,
            cx.state.str("key_id").unwrap_or(""),
            cx.state.str("secret").unwrap_or(""),
            cx.state.str("session").unwrap_or(""),
            &amz,
        );
        let r = cx.json(req).await;
        if r.is_err() {
            cx.state.remove("expires_at");
        }
        r
    }
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let b = at(v, "evInfo/battery");
    let plugged = at(b, "plugInStatus").as_bool();
    let unit_mi = at(b, "distanceToEmpty/unit")
        .as_str()
        .is_some_and(|u| u.starts_with("mi"));
    VehicleStatus {
        soc: num(at(b, "stateOfCharge")),
        range_km: num(at(b, "distanceToEmpty/value")).map(|r| if unit_mi { r * 1.609344 } else { r }),
        plugged,
        charging: at(b, "chargingStatus").as_str().map(|s| s == "CHARGING"),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Fiat {
    fn vendor(&self) -> String {
        "Fiat".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vin.is_none() {
            let v = self.get(cx, "/v4/accounts/{uid}/vehicles?stage=ALL").await?;
            let vins: Vec<String> = at(&v, "vehicles")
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
        let mut s = parse(
            &self
                .get(cx, &format!("/v2/accounts/{{uid}}/vehicles/{vin}/status"))
                .await?,
        );
        if cx.cfg.home.is_some()
            && let Ok(l) = self
                .get(
                    cx,
                    &format!("/v1/accounts/{{uid}}/vehicles/{vin}/location/lastknown"),
                )
                .await
        {
            s.position = num(at(&l, "latitude")).zip(num(at(&l, "longitude")));
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_v4_reference() {
        // The documented example request of the signature version 4 test suite.
        let r = Request::get("https://example.amazonaws.com/?Param2=value2&Param1=value1");
        let r = sign_v4(
            r,
            "AKIDEXAMPLE",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "",
            "20150830T123600Z",
        );
        let auth = r
            .headers
            .iter()
            .find(|(k, _)| k == "Authorization")
            .unwrap()
            .1
            .clone();
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/eu-west-1/execute-api/aws4_request, SignedHeaders=host;x-amz-date, Signature="));
        assert!(
            auth.ends_with("Signature=9ca01aded9e34b5ce774163f08ccd01daee402787b14c80243cb33e56042d506"),
            "{auth}"
        );
    }
}
