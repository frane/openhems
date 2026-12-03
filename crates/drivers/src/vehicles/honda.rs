//! Honda (HondaLink) and Acura (AcuraLink) vehicles in North America, through the apps'
//! cloud.
//!
//! The app registers itself (`POST https://identity.services.honda.com/hidas/rs/client/register`
//! with its client id and secret, answering `clientregistrationkey.client_reg_key`) and
//! signs in (`POST .../hidas/rs/token/generate` with `username`, `password`,
//! `description` and `client_reg_key`), answering `token.access_token`, `token.expires_in`
//! and `user.hidas_ident`, `user.country_code`, `user.language_code`. API requests to
//! `https://wsc.hondaweb.com` carry the bearer token and `hondaHeaderType.*` headers
//! (version, message id, site id = client_reg_key, business and system id of the app,
//! timestamps, device and session id, country and language, user id).
//!
//! `GET /REST/NGT/MyVehicle/1.0` lists the vehicles; `POST /REST/NGT/CIG/dbd/latest/<vin>`
//! with `{fromDate: "", toDate: ""}` answers the last vehicle report under `responseBody`:
//! `fuelLevel.currentLevel.value` (%), `fuelLevel.driveRange.value` (miles),
//! `odometer.value` (miles), `gpsData.coordinate.latitude/longitude` (degrees, or
//! "degrees,minutes,seconds").

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use openhems_model::Control;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const IDENTITY: &str = "https://identity.services.honda.com";
const API: &str = "https://wsc.hondaweb.com";

struct App {
    make: &'static str,
    client_id: &'static str,
    client_secret: &'static str,
    user_agent: &'static str,
    business_id: &'static str,
    system_id: &'static str,
}

const HONDA: App = App {
    make: "Honda",
    client_id: "HondaLinkAndroidApp0074",
    client_secret: "rETFrZcLyUycsSblksCP",
    user_agent: "HondaLink/5.0.51 (Android)",
    business_id: "HONDALINK CONNECT",
    system_id: "com.honda.hondalink.cv_android",
};

const ACURA: App = App {
    make: "Acura",
    client_id: "AcuraLinkAndroidApp2366",
    client_secret: "IkikWOxSbDhYJKrbfdOA",
    user_agent: "AcuraLink/5.5.2 (Android)",
    business_id: "ACURALINK CONNECT",
    system_id: "com.acura.acuralink.cv_android",
};

/// Degrees from decimal text or "degrees,minutes,seconds".
pub fn degrees(v: &serde_json::Value) -> Option<f64> {
    let s = match v {
        serde_json::Value::Number(n) => return n.as_f64(),
        serde_json::Value::String(s) => s.trim(),
        _ => return None,
    };
    if !s.contains(',') {
        return s.parse().ok();
    }
    let p: Vec<f64> = s
        .split(',')
        .map(|x| x.trim().parse().ok())
        .collect::<Option<_>>()?;
    let [d, m, sec] = p[..] else { return None };
    Some(d.signum() * (d.abs() + m / 60.0 + sec / 3600.0))
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let b = at(v, "responseBody");
    let lat = degrees(at(b, "gpsData/coordinate/latitude"));
    let lon = degrees(at(b, "gpsData/coordinate/longitude"));
    VehicleStatus {
        range_km: num(at(b, "fuelLevel/driveRange/value")).map(|mi| (mi * 1.609_344 * 10.0).round() / 10.0),
        position: lat.zip(lon),
        status: num(at(b, "fuelLevel/currentLevel/value")).map(|f| format!("fuel {f:.0} %")),
        ..Default::default()
    }
}

pub struct Honda {
    app: &'static App,
    vin: Option<String>,
    device: String,
}

impl Honda {
    pub fn hondalink() -> Self {
        Self::new(&HONDA)
    }

    pub fn acura() -> Self {
        Self::new(&ACURA)
    }

    fn new(app: &'static App) -> Self {
        let b: [u8; 16] = rand::random();
        Self {
            app,
            vin: None,
            device: b.iter().map(|x| format!("{x:02x}")).collect(),
        }
    }

    fn identity(&self, path: &str, form: &[(&str, &str)]) -> Request {
        Request::post(format!("{IDENTITY}{path}"))
            .header("Accept", "application/json")
            .header("User-Agent", self.app.user_agent)
            .form(form)
    }

    async fn sign_in(&self, cx: &mut Cx<'_>) -> Result<()> {
        let key = match cx.state.str("client_reg_key") {
            Some(k) => k.to_owned(),
            None => {
                let v = cx
                    .json(self.identity(
                        "/hidas/rs/client/register",
                        &[
                            ("client_id", self.app.client_id),
                            ("client_secret", self.app.client_secret),
                        ],
                    ))
                    .await?;
                let k = at(&v, "clientregistrationkey/client_reg_key")
                    .as_str()
                    .ok_or_else(|| Error::Device("client registration refused".into()))?
                    .to_owned();
                cx.state.set("client_reg_key", k.clone());
                k
            }
        };
        let v = cx
            .json(self.identity(
                "/hidas/rs/token/generate",
                &[
                    ("username", cx.cfg.user.trim()),
                    ("password", cx.cfg.password.as_str()),
                    ("description", "Android"),
                    ("client_reg_key", key.as_str()),
                ],
            ))
            .await?;
        if v["request_status"].as_str() != Some("success") {
            return Err(Error::Config("e-mail or password refused".into()));
        }
        let t = at(&v, "token");
        let access = t["access_token"]
            .as_str()
            .ok_or_else(|| Error::Device("no access token".into()))?;
        cx.state.set("access_token", access);
        cx.state.set(
            "expires_at",
            cx.now
                + t["expires_in"]
                    .as_i64()
                    .unwrap_or(3600)
                    .saturating_sub(300)
                    .max(60),
        );
        let u = at(&v, "user");
        for k in ["hidas_ident", "country_code", "language_code"] {
            if let Some(s) = u[k].as_str() {
                cx.state.set(k, s);
            }
        }
        cx.state.save();
        Ok(())
    }

    async fn api(&self, cx: &mut Cx<'_>, post: bool, path: &str) -> Result<serde_json::Value> {
        for attempt in 0..2 {
            if cx.state.access_token(cx.now).is_none() || cx.state.str("hidas_ident").is_none() {
                self.sign_in(cx).await?;
            }
            let token = cx.state.str("access_token").unwrap_or_default().to_owned();
            let get = |k: &str, d: &str| cx.state.str(k).unwrap_or(d).to_owned();
            let ts = jiff::Timestamp::from_second(cx.now)
                .map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
                .unwrap_or_default();
            let country = if cx.cfg.region.is_empty() {
                get("country_code", "US")
            } else {
                cx.cfg.region.to_uppercase()
            };
            let ident = get("hidas_ident", "");
            let url = format!("{API}{path}");
            let mut r = if post {
                Request::post(url).json(&serde_json::json!({"fromDate": "", "toDate": ""}))
            } else {
                Request::get(url)
            };
            r = r
                .bearer(&token)
                .header("Accept", "application/json")
                .header("User-Agent", self.app.user_agent)
                .header("hondaHeaderType.version", "1.0")
                .header("hondaHeaderType.messageId", format!("{}-{}", self.device, cx.now))
                .header("hondaHeaderType.siteId", get("client_reg_key", ""))
                .header("hondaHeaderType.businessId", self.app.business_id)
                .header("hondaHeaderType.systemId", self.app.system_id)
                .header("hondaHeaderType.collectedTimestamp", ts.clone())
                .header("hondaHeaderType.collectedTimeStamp", ts)
                .header("hondaHeaderType.clientType", "Mobile")
                .header("hondaHeaderType.deviceID", self.device.clone())
                .header("hondaHeaderType.sessionID", self.device.clone())
                .header("hondaHeaderType.country_code", country)
                .header("hondaHeaderType.language_code", get("language_code", "en"))
                .header("hondaHeaderType.userId", ident.clone())
                .header("hondaHeaderType.hidasId", ident);
            if self.app.make == "Acura" {
                r = r.header("bearerToken", token.clone());
            }
            let v = match cx.json(r).await {
                Err(Error::Device(m)) if attempt == 0 && m.contains("sign-in refused") => {
                    cx.state.remove("access_token");
                    continue;
                }
                other => other?,
            };
            let code = match at(&v, "Header/ErrorCode") {
                serde_json::Value::String(c) => c.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            if attempt == 0 && code == "401" {
                cx.state.remove("access_token");
                continue;
            }
            return Ok(v);
        }
        Err(Error::Config("sign-in expired".into()))
    }

    async fn vin(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(v) = &self.vin {
            return Ok(v.clone());
        }
        let vin = if cx.cfg.vin.is_empty() {
            let l = self.api(cx, false, "/REST/NGT/MyVehicle/1.0").await?;
            first_vin(&l).ok_or_else(|| Error::Config("no vehicle in the account".into()))?
        } else {
            cx.cfg.vin.clone()
        };
        self.vin = Some(vin.clone());
        Ok(vin)
    }
}

/// The first VIN of a MyVehicle answer, wherever the list sits.
pub fn first_vin(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m {
                if k.eq_ignore_ascii_case("vin")
                    && let Some(s) = x.as_str()
                    && s.len() == 17
                {
                    return Some(s.to_owned());
                }
            }
            m.values().find_map(first_vin)
        }
        serde_json::Value::Array(a) => a.iter().find_map(first_vin),
        _ => None,
    }
}

#[async_trait]
impl CloudVehicle for Honda {
    fn vendor(&self) -> String {
        self.app.make.into()
    }

    fn controls(&self) -> Vec<Control> {
        Vec::new()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let vin = self.vin(cx).await?;
        let v = self
            .api(cx, true, &format!("/REST/NGT/CIG/dbd/latest/{vin}"))
            .await?;
        if v["status"].as_str().map(str::to_ascii_lowercase).as_deref() != Some("success") {
            return Err(Error::Device(format!(
                "vehicle report refused: {}",
                super::short(&v.to_string())
            )));
        }
        Ok(parse(&v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn report_and_vin() {
        let v = json!({"status": "success", "responseBody": {
            "fuelLevel": {"currentLevel": {"value": "62"}, "driveRange": {"value": "250"}},
            "gpsData": {"coordinate": {"latitude": "37,46,30", "longitude": "-122.42"}}
        }});
        let s = parse(&v);
        assert_eq!(s.range_km, Some(402.3));
        let (lat, lon) = s.position.unwrap();
        assert!((lat - 37.775).abs() < 1e-9 && (lon + 122.42).abs() < 1e-9);
        assert_eq!(s.status.as_deref(), Some("fuel 62 %"));
        let l = json!({"vehicleInfo": [{"VIN": "1HGCV1F30LA000001", "nickname": "x"}]});
        assert_eq!(first_vin(&l).as_deref(), Some("1HGCV1F30LA000001"));
    }
}
