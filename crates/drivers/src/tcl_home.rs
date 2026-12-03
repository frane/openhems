//! TCL Smart Home appliances (air conditioners) through the TCL cloud, signed in by
//! scanning a code with the TCL Home app.
//!
//! The account country picks the account centre (`<region>.account.tcl.com`, `pa` for
//! Europe) and the IoT gateway (`<region>-iot-api-prod.tcljd.com`, `io.zx.tcljd.com` in
//! mainland China). Sign-in: `common/getQRCodePic` answers `data.code` and an image of the
//! code to scan; once scanned, `account/checkQRCodeAutor` (mainland China: `auth/common/v2/
//! checkQRCodeAuthor`) answers `data.token` and `data.refreshToken`. The access token is a
//! JWT; `account/refreshToken` renews it with the user name from its claims (mainland China:
//! `auth/auth/refershToken` with the public app secret).
//!
//! `GET /v1/tclplus/user/user_devices/openclaw` lists `deviceId`, `productKey`;
//! `GET /tsl/<productKey>/tsl/openclaw` the thing model (`properties[]` with `identifier`,
//! `accessMode`, `dataType.type`, `dataType.specs`); `POST /v1/thing/status/openclaw`
//! (`{deviceId}`) the values; `POST /v1/control/property/<id>/openclaw` with `{msgId,
//! params: [{identifier: value}], version: "1.0"}` sets them. Air conditioners use
//! `powerSwitch`, `targetTemperature` and `currentTemperature`.

use std::path::PathBuf;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::vehicles::web::jwt_claims;

const OVERSEAS_CLIENT_ID: &str = "52109545";
const CN_APP_ID: &str = "23301773132314850";
const CN_APP_SECRET: &str = "504a9b7062c85d7444e2e60a5cf70775769d14c2eda70cef263719d254359b18";

/// Account country → (account region, time zone).
pub const COUNTRIES: [(&str, &str, &str); 249] = [
    ("AD", "FR", "Europe/Andorra"),
    ("AE", "SG", "Asia/Dubai"),
    ("AF", "SG", "Asia/Kabul"),
    ("AG", "SG", "America/Antigua"),
    ("AI", "SG", "America/Anguilla"),
    ("AL", "FR", "Europe/Tirane"),
    ("AM", "SG", "Asia/Yerevan"),
    ("AO", "SG", "Africa/Luanda"),
    ("AQ", "SG", "Antarctica/Troll"),
    ("AR", "SG", "America/Argentina/Cordoba"),
    ("AS", "SG", "Pacific/Pago_Pago"),
    ("AT", "FR", "Europe/Vienna"),
    ("AU", "SG", "Australia/Sydney"),
    ("AW", "SG", "America/Aruba"),
    ("AX", "FR", "Europe/Mariehamn"),
    ("AZ", "SG", "Asia/Baku"),
    ("BA", "FR", "Europe/Sarajevo"),
    ("BB", "SG", "America/Barbados"),
    ("BD", "SG", "Asia/Dhaka"),
    ("BE", "FR", "Europe/Brussels"),
    ("BF", "SG", "Africa/Ouagadougou"),
    ("BG", "FR", "Europe/Sofia"),
    ("BH", "SG", "Asia/Bahrain"),
    ("BI", "SG", "Africa/Bujumbura"),
    ("BJ", "SG", "Africa/Porto-Novo"),
    ("BL", "SG", "America/St_Barthelemy"),
    ("BM", "SG", "Atlantic/Bermuda"),
    ("BN", "SG", "Asia/Brunei"),
    ("BO", "SG", "America/La_Paz"),
    ("BQ", "SG", "America/Kralendijk"),
    ("BR", "BR", "America/Sao_Paulo"),
    ("BS", "SG", "America/Nassau"),
    ("BT", "SG", "Asia/Thimphu"),
    ("BV", "SG", "Antarctica/Bouvet"),
    ("BW", "SG", "Africa/Gaborone"),
    ("BY", "FR", "Europe/Minsk"),
    ("BZ", "SG", "America/Belize"),
    ("CA", "SG", "America/Toronto"),
    ("CC", "SG", "Indian/Cocos"),
    ("CD", "SG", "Africa/Kinshasa"),
    ("CF", "SG", "Africa/Bangui"),
    ("CG", "SG", "Africa/Brazzaville"),
    ("CH", "FR", "Europe/Zurich"),
    ("CI", "SG", "Africa/Abidjan"),
    ("CK", "SG", "Pacific/Rarotonga"),
    ("CL", "SG", "America/Santiago"),
    ("CM", "SG", "Africa/Douala"),
    ("CN", "CN", "Asia/Shanghai"),
    ("CO", "SG", "America/Bogota"),
    ("CR", "SG", "America/Costa_Rica"),
    ("CU", "FR", "America/Havana"),
    ("CV", "SG", "Atlantic/Cape_Verde"),
    ("CW", "SG", "America/Curacao"),
    ("CX", "SG", "Indian/Christmas"),
    ("CY", "FR", "Asia/Nicosia"),
    ("CZ", "FR", "Europe/Prague"),
    ("DE", "FR", "Europe/Berlin"),
    ("DJ", "SG", "Africa/Djibouti"),
    ("DK", "FR", "Europe/Copenhagen"),
    ("DM", "SG", "America/Dominica"),
    ("DO", "SG", "America/Santo_Domingo"),
    ("DZ", "SG", "Africa/Algiers"),
    ("EC", "SG", "America/Guayaquil"),
    ("EE", "FR", "Europe/Tallinn"),
    ("EG", "SG", "Africa/Cairo"),
    ("EH", "SG", "Africa/El_Aaiun"),
    ("ER", "SG", "Africa/Asmara"),
    ("ES", "FR", "Europe/Madrid"),
    ("ET", "SG", "Africa/Addis_Ababa"),
    ("FI", "FR", "Europe/Helsinki"),
    ("FJ", "SG", "Pacific/Fiji"),
    ("FK", "SG", "Atlantic/Stanley"),
    ("FM", "SG", "Pacific/Chuuk"),
    ("FO", "FR", "Atlantic/Faroe"),
    ("FR", "FR", "Europe/Paris"),
    ("GA", "SG", "Africa/Libreville"),
    ("GB", "FR", "Europe/London"),
    ("GD", "SG", "America/Grenada"),
    ("GE", "SG", "Asia/Tbilisi"),
    ("GF", "SG", "America/Cayenne"),
    ("GG", "FR", "Europe/Guernsey"),
    ("GH", "SG", "Africa/Accra"),
    ("GI", "FR", "Europe/Gibraltar"),
    ("GL", "SG", "America/Nuuk"),
    ("GM", "SG", "Africa/Banjul"),
    ("GN", "SG", "Africa/Conakry"),
    ("GP", "SG", "America/Guadeloupe"),
    ("GQ", "SG", "Africa/Malabo"),
    ("GR", "FR", "Europe/Athens"),
    ("GS", "SG", "Atlantic/South_Georgia"),
    ("GT", "SG", "America/Guatemala"),
    ("GU", "SG", "Pacific/Guam"),
    ("GW", "SG", "Africa/Bissau"),
    ("GY", "SG", "America/Guyana"),
    ("HK", "SG", "Asia/Hong_Kong"),
    ("HM", "SG", "Indian/Heard"),
    ("HN", "SG", "America/Tegucigalpa"),
    ("HR", "FR", "Europe/Zagreb"),
    ("HT", "SG", "America/Port-au-Prince"),
    ("HU", "FR", "Europe/Budapest"),
    ("ID", "SG", "Asia/Jakarta"),
    ("IE", "FR", "Europe/Dublin"),
    ("IL", "SG", "Asia/Jerusalem"),
    ("IM", "FR", "Europe/Isle_of_Man"),
    ("IN", "SG", "Asia/Kolkata"),
    ("IO", "SG", "Indian/Chagos"),
    ("IQ", "SG", "Asia/Baghdad"),
    ("IR", "FR", "Asia/Tehran"),
    ("IS", "FR", "Atlantic/Reykjavik"),
    ("IT", "FR", "Europe/Rome"),
    ("JE", "FR", "Europe/Jersey"),
    ("JM", "SG", "America/Jamaica"),
    ("JO", "SG", "Asia/Amman"),
    ("JP", "SG", "Asia/Tokyo"),
    ("KE", "SG", "Africa/Nairobi"),
    ("KG", "SG", "Asia/Bishkek"),
    ("KH", "SG", "Asia/Phnom_Penh"),
    ("KI", "SG", "Pacific/Tarawa"),
    ("KM", "SG", "Indian/Comoro"),
    ("KN", "SG", "America/St_Kitts"),
    ("KP", "FR", "Asia/Pyongyang"),
    ("KR", "SG", "Asia/Seoul"),
    ("KW", "SG", "Asia/Kuwait"),
    ("KY", "SG", "America/Cayman"),
    ("KZ", "SG", "Asia/Almaty"),
    ("LA", "SG", "Asia/Vientiane"),
    ("LB", "SG", "Asia/Beirut"),
    ("LC", "SG", "America/St_Lucia"),
    ("LI", "FR", "Europe/Vaduz"),
    ("LK", "SG", "Asia/Colombo"),
    ("LR", "SG", "Africa/Monrovia"),
    ("LS", "SG", "Africa/Maseru"),
    ("LT", "FR", "Europe/Vilnius"),
    ("LU", "FR", "Europe/Luxembourg"),
    ("LV", "FR", "Europe/Riga"),
    ("LY", "SG", "Africa/Tripoli"),
    ("MA", "SG", "Africa/Casablanca"),
    ("MC", "FR", "Europe/Monaco"),
    ("MD", "FR", "Europe/Chisinau"),
    ("ME", "FR", "Europe/Podgorica"),
    ("MF", "SG", "America/Marigot"),
    ("MG", "SG", "Africa/Antananarivo"),
    ("MH", "SG", "Pacific/Majuro"),
    ("MK", "FR", "Europe/Skopje"),
    ("ML", "SG", "Africa/Bamako"),
    ("MM", "SG", "Asia/Yangon"),
    ("MN", "SG", "Asia/Ulaanbaatar"),
    ("MO", "SG", "Asia/Macau"),
    ("MP", "SG", "Pacific/Saipan"),
    ("MQ", "SG", "America/Martinique"),
    ("MR", "SG", "Africa/Nouakchott"),
    ("MS", "SG", "America/Montserrat"),
    ("MT", "FR", "Europe/Malta"),
    ("MU", "SG", "Indian/Mauritius"),
    ("MV", "SG", "Indian/Maldives"),
    ("MW", "SG", "Africa/Blantyre"),
    ("MX", "SG", "America/Mexico_City"),
    ("MY", "SG", "Asia/Kuching"),
    ("MZ", "SG", "Africa/Maputo"),
    ("NA", "SG", "Africa/Windhoek"),
    ("NC", "SG", "Pacific/Noumea"),
    ("NE", "SG", "Africa/Niamey"),
    ("NF", "SG", "Pacific/Norfolk"),
    ("NG", "SG", "Africa/Lagos"),
    ("NI", "SG", "America/Managua"),
    ("NL", "FR", "Europe/Amsterdam"),
    ("NO", "FR", "Europe/Oslo"),
    ("NP", "SG", "Asia/Kathmandu"),
    ("NR", "SG", "Pacific/Nauru"),
    ("NU", "SG", "Pacific/Niue"),
    ("NZ", "SG", "Pacific/Auckland"),
    ("OM", "SG", "Asia/Muscat"),
    ("PA", "SG", "America/Panama"),
    ("PE", "SG", "America/Lima"),
    ("PF", "SG", "Pacific/Tahiti"),
    ("PG", "SG", "Pacific/Port_Moresby"),
    ("PH", "SG", "Asia/Manila"),
    ("PK", "SG", "Asia/Karachi"),
    ("PL", "FR", "Europe/Warsaw"),
    ("PM", "SG", "America/Miquelon"),
    ("PN", "SG", "Pacific/Pitcairn"),
    ("PR", "SG", "America/Puerto_Rico"),
    ("PS", "SG", "Asia/Gaza"),
    ("PT", "FR", "Europe/Lisbon"),
    ("PW", "SG", "Pacific/Palau"),
    ("PY", "SG", "America/Asuncion"),
    ("QA", "SG", "Asia/Qatar"),
    ("RE", "SG", "Indian/Reunion"),
    ("RO", "FR", "Europe/Bucharest"),
    ("RS", "FR", "Europe/Belgrade"),
    ("RU", "FR", "Europe/Moscow"),
    ("RW", "SG", "Africa/Kigali"),
    ("SA", "SG", "Asia/Riyadh"),
    ("SB", "SG", "Pacific/Guadalcanal"),
    ("SC", "SG", "Indian/Mahe"),
    ("SD", "SG", "Africa/Khartoum"),
    ("SE", "FR", "Europe/Stockholm"),
    ("SG", "SG", "Asia/Singapore"),
    ("SH", "SG", "Atlantic/St_Helena"),
    ("SI", "FR", "Europe/Ljubljana"),
    ("SJ", "FR", "Arctic/Longyearbyen"),
    ("SK", "FR", "Europe/Bratislava"),
    ("SL", "SG", "Africa/Freetown"),
    ("SM", "FR", "Europe/San_Marino"),
    ("SN", "SG", "Africa/Dakar"),
    ("SO", "SG", "Africa/Mogadishu"),
    ("SR", "SG", "America/Paramaribo"),
    ("SS", "SG", "Africa/Juba"),
    ("ST", "SG", "Africa/Sao_Tome"),
    ("SV", "SG", "America/El_Salvador"),
    ("SX", "SG", "America/Lower_Princes"),
    ("SY", "FR", "Asia/Damascus"),
    ("SZ", "SG", "Africa/Mbabane"),
    ("TC", "SG", "America/Grand_Turk"),
    ("TD", "SG", "Africa/Ndjamena"),
    ("TF", "SG", "Indian/Kerguelen"),
    ("TG", "SG", "Africa/Lome"),
    ("TH", "SG", "Asia/Bangkok"),
    ("TJ", "SG", "Asia/Dushanbe"),
    ("TK", "SG", "Pacific/Fakaofo"),
    ("TL", "SG", "Asia/Dili"),
    ("TM", "SG", "Asia/Ashgabat"),
    ("TN", "SG", "Africa/Tunis"),
    ("TO", "SG", "Pacific/Tongatapu"),
    ("TR", "SG", "Europe/Istanbul"),
    ("TT", "SG", "America/Port_of_Spain"),
    ("TV", "SG", "Pacific/Funafuti"),
    ("TW", "SG", "Asia/Taipei"),
    ("TZ", "SG", "Africa/Dar_es_Salaam"),
    ("UA", "FR", "Europe/Kyiv"),
    ("UG", "SG", "Africa/Kampala"),
    ("UM", "SG", "Pacific/Wake"),
    ("US", "US", "America/New_York"),
    ("UY", "SG", "America/Montevideo"),
    ("UZ", "SG", "Asia/Tashkent"),
    ("VA", "FR", "Europe/Vatican"),
    ("VC", "SG", "America/St_Vincent"),
    ("VE", "SG", "America/Caracas"),
    ("VI", "SG", "America/St_Thomas"),
    ("VN", "SG", "Asia/Ho_Chi_Minh"),
    ("VU", "SG", "Pacific/Efate"),
    ("WF", "SG", "Pacific/Wallis"),
    ("WS", "SG", "Pacific/Apia"),
    ("XK", "FR", "Europe/Belgrade"),
    ("YE", "SG", "Asia/Aden"),
    ("YT", "SG", "Indian/Mayotte"),
    ("ZA", "SG", "Africa/Johannesburg"),
    ("ZM", "SG", "Africa/Lusaka"),
    ("ZW", "SG", "Africa/Harare"),
];

/// Account centre and IoT gateway of an account country.
pub fn route(country: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let c = country.trim().to_ascii_uppercase();
    let (_, region, tz) = COUNTRIES.iter().find(|(code, _, _)| *code == c)?;
    let (auth, iot) = match *region {
        "CN" => ("https://cn.account.tcl.com", "https://io.zx.tcljd.com"),
        "SG" => ("https://sg.account.tcl.com", "https://sgp-iot-api-prod.tcljd.com"),
        "FR" => ("https://pa.account.tcl.com", "https://eu-iot-api-prod.tcljd.com"),
        "US" => ("https://us.account.tcl.com", "https://us-iot-api-prod.tcljd.com"),
        "BR" => ("https://br.account.tcl.com", "https://br-iot-api-prod.tcljd.com"),
        _ => return None,
    };
    Some((auth, iot, tz))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TclHomeConfig {
    /// Country of the TCL account (ISO code, e.g. DE).
    pub country: String,
    /// Set by the sign-in: the tokens from the scanned code.
    #[serde(default)]
    pub credentials: String,
    /// Device ID; the first air conditioner of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

fn ok(v: &Json) -> bool {
    v.get("success") == Some(&json!(true))
        || matches!(v.get("code"), Some(c) if c == &json!(1) || c == &json!("1") || c == &json!(200) || c == &json!("200"))
}

fn token_error(v: &Json) -> bool {
    let code = v
        .get("code")
        .map(|c| c.to_string().trim_matches('"').to_owned())
        .unwrap_or_default();
    let msg = v
        .get("message")
        .or_else(|| v.get("msg"))
        .and_then(Json::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(code.as_str(), "401" | "10020" | "10021") || msg == "token expired"
}

/// Starts the sign-in: the address of the code image and the state for [`sign_in_finish`].
pub async fn sign_in_start(http: &dyn Http, country: &str) -> Result<(String, String)> {
    let (auth, _, _) = route(country).ok_or_else(|| Error::Config(format!("unknown country {country}")))?;
    let cn = auth.contains("cn.account");
    let ms = jiff::Timestamp::now().as_millisecond();
    let mut u = url::Url::parse(&if cn {
        format!("{auth}/auth/common/v2/getQRCodePic")
    } else {
        format!("{auth}/common/getQRCodePic")
    })
    .expect("url");
    u.query_pairs_mut()
        .append_pair(
            if cn { "appId" } else { "clientId" },
            if cn { CN_APP_ID } else { OVERSEAS_CLIENT_ID },
        )
        .append_pair("width", "400")
        .append_pair("height", "400")
        .append_pair("to", "qrlogin")
        .append_pair("deviceName", "openhems")
        .append_pair("from", &format!("openhems_{ms}"));
    let r = http
        .send(Request::get(u.to_string()).header("Accept", "application/json"))
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    let v: Json = r.json().unwrap_or(Json::Null);
    let code = v
        .pointer("/data/code")
        .and_then(|c| {
            c.as_str()
                .map(str::to_owned)
                .or_else(|| c.as_i64().map(|n| n.to_string()))
        })
        .filter(|c| !c.is_empty() && v.get("status") == Some(&json!(1)))
        .ok_or_else(|| Error::Protocol("TCL did not issue a sign-in code".into()))?;
    let image = v
        .pointer("/data/imageUrl")
        .and_then(Json::as_str)
        .filter(|s| s.starts_with(auth))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let mut u = url::Url::parse(&if cn {
                format!("{auth}/auth/common/v2/generateQRCodePic")
            } else {
                format!("{auth}/common/generateQRCodePic")
            })
            .expect("url");
            u.query_pairs_mut().append_pair("code", &code);
            u.to_string()
        });
    Ok((image, format!("{}:{code}", country.trim().to_ascii_uppercase())))
}

/// Finishes the sign-in after the code was scanned: the tokens as credentials.
pub async fn sign_in_finish(http: &dyn Http, state: &str) -> Result<String> {
    let (country, code) = state
        .split_once(':')
        .ok_or_else(|| Error::Config("sign-in state missing".into()))?;
    let (auth, _, _) = route(country).ok_or_else(|| Error::Config(format!("unknown country {country}")))?;
    let req = if auth.contains("cn.account") {
        let mut u = url::Url::parse(&format!("{auth}/auth/common/v2/checkQRCodeAuthor")).expect("url");
        u.query_pairs_mut().append_pair("code", code);
        Request::get(u.to_string())
    } else {
        Request::post(format!(
            "{auth}/account/checkQRCodeAutor?clientId={OVERSEAS_CLIENT_ID}"
        ))
        .json(&json!({"code": code}))
    };
    let r = http
        .send(req.header("Accept", "application/json"))
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    let v: Json = r.json().unwrap_or(Json::Null);
    let token = v
        .pointer("/data/token")
        .or_else(|| v.pointer("/data/accessToken"))
        .and_then(Json::as_str)
        .filter(|_| matches!(v.get("status"), Some(s) if s == &json!(1) || s == &json!("1")));
    match token {
        Some(t) => Ok(json!({"access_token": t,
            "refresh_token": v.pointer("/data/refreshToken").and_then(Json::as_str).unwrap_or_default()})
        .to_string()),
        None => Err(Error::Config(
            "the code has not been scanned and confirmed in the TCL Home app yet (or it expired; start again)".into(),
        )),
    }
}

/// A property of the thing model.
#[derive(Clone, Debug, Default)]
pub struct Prop {
    pub kind: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub writable: bool,
}

pub fn props(model: &Json) -> std::collections::HashMap<String, Prop> {
    model
        .get("properties")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let id = p.get("identifier")?.as_str()?.to_owned();
            let dt = p.get("dataType").unwrap_or(&Json::Null);
            let kind = dt
                .get("type")
                .or_else(|| p.get("type"))
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let specs = dt.get("specs").or_else(|| p.get("specs")).unwrap_or(&Json::Null);
            let num = |k: &str| {
                specs
                    .get(k)
                    .and_then(|x| x.as_f64().or_else(|| x.as_str()?.parse().ok()))
            };
            Some((
                id,
                Prop {
                    kind,
                    min: num("min"),
                    max: num("max"),
                    writable: p
                        .get("accessMode")
                        .and_then(Json::as_str)
                        .is_some_and(|m| m.to_ascii_lowercase().contains('w')),
                },
            ))
        })
        .collect()
}

pub struct TclHome {
    cfg: TclHomeConfig,
    state_file: PathBuf,
    access: String,
    refresh: String,
    device: Option<(String, std::collections::HashMap<String, Prop>)>,
}

impl TclHome {
    pub fn new(cfg: TclHomeConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = cfg.country.chars().filter(char::is_ascii_alphanumeric).collect();
        let sub = serde_json::from_str::<Json>(&cfg.credentials)
            .ok()
            .and_then(|v| v.get("access_token")?.as_str().map(str::to_owned))
            .and_then(|t| {
                jwt_claims(&t)?
                    .get("sub")
                    .map(|s| s.to_string().trim_matches('"').to_owned())
            })
            .unwrap_or_default();
        Self {
            state_file: state_dir
                .unwrap_or_else(|| PathBuf::from("."))
                .join(format!("tcl-home-{tag}-{sub}.json")),
            cfg,
            access: String::new(),
            refresh: String::new(),
            device: None,
        }
    }

    fn keep(&self) {
        if let Some(d) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if std::fs::write(
            &self.state_file,
            json!({"access_token": self.access, "refresh_token": self.refresh}).to_string(),
        )
        .is_ok()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.state_file, std::fs::Permissions::from_mode(0o600));
            }
        }
    }

    fn load(&mut self) -> Result<()> {
        if !self.access.is_empty() {
            return Ok(());
        }
        let saved = std::fs::read(&self.state_file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Json>(&b).ok())
            .or_else(|| serde_json::from_str::<Json>(&self.cfg.credentials).ok())
            .ok_or_else(|| Error::Config("sign in to TCL in the app first".into()))?;
        let get = |k: &str| saved.get(k).and_then(Json::as_str).unwrap_or_default().to_owned();
        self.access = get("access_token");
        self.refresh = get("refresh_token");
        if self.access.is_empty() {
            return Err(Error::Config("sign in to TCL in the app first".into()));
        }
        Ok(())
    }

    fn route(&self) -> Result<(&'static str, &'static str, &'static str)> {
        route(&self.cfg.country).ok_or_else(|| Error::Config(format!("unknown country {}", self.cfg.country)))
    }

    async fn renew(&mut self, cx: &DriverCx) -> Result<()> {
        let (auth, _, _) = self.route()?;
        let refused = || Error::Config("the TCL sign-in has expired: sign in again".into());
        if self.refresh.is_empty() {
            return Err(refused());
        }
        let v: Json = if auth.contains("cn.account") {
            let mut u = url::Url::parse(&format!("{auth}/auth/auth/refershToken")).expect("url");
            u.query_pairs_mut()
                .append_pair("appId", CN_APP_ID)
                .append_pair("appSecret", CN_APP_SECRET)
                .append_pair("tenantId", "tcl");
            let r = cx
                .http
                .send(Request::get(u.to_string()).header("refreshToken", &self.refresh))
                .await?;
            let v: Json = r.json().unwrap_or(Json::Null);
            if !ok(&v) {
                return Err(refused());
            }
            v.get("data").filter(|d| d.is_object()).cloned().unwrap_or(v)
        } else {
            let user = jwt_claims(&self.access)
                .and_then(|c| c.get("username")?.as_str().map(str::to_owned))
                .ok_or_else(refused)?;
            let r = cx
                .http
                .send(
                    Request::post(format!(
                        "{auth}/account/refreshToken?clientId={OVERSEAS_CLIENT_ID}"
                    ))
                    .json(&json!({"refreshToken": self.refresh, "username": user})),
                )
                .await?;
            let v: Json = r.json().unwrap_or(Json::Null);
            if !(matches!(v.get("status"), Some(s) if s == &json!(1) || s == &json!("1")) || ok(&v)) {
                return Err(refused());
            }
            v
        };
        self.access = v
            .get("token")
            .or_else(|| v.get("accessToken"))
            .and_then(Json::as_str)
            .ok_or_else(refused)?
            .to_owned();
        if let Some(r) = v
            .get("refreshtoken")
            .or_else(|| v.get("refreshToken"))
            .and_then(Json::as_str)
        {
            self.refresh = r.to_owned();
        }
        self.keep();
        Ok(())
    }

    async fn call(&mut self, cx: &DriverCx, method: &str, path: &str, body: Option<Json>) -> Result<Json> {
        self.load()?;
        let (_, iot, tz) = self.route()?;
        // Renew a few minutes before the token runs out.
        let exp = jwt_claims(&self.access)
            .and_then(|c| c.get("exp")?.as_i64())
            .unwrap_or(i64::MAX);
        if exp - 300 <= cx.now().as_second() {
            self.renew(cx).await?;
        }
        let cn = iot.contains("io.zx");
        for attempt in 0..2 {
            let url = format!("{iot}{path}");
            let mut req = if method == "GET" {
                Request::get(url)
            } else {
                Request::post(url).json(body.as_ref().unwrap_or(&Json::Null))
            };
            req = req
                .header("Accept", "application/json")
                .header("accessToken", &self.access);
            if cn {
                req = req.header("t-store-uuid", "OPENCLAW");
            } else {
                req = req
                    .header("ssoToken", &self.access)
                    .header("timestamp", cx.now().as_millisecond().to_string())
                    .header("nonce", format!("{:032x}", rand::random::<u128>()))
                    .header("appVersion", "7.4.2")
                    .header("THomeVersion", "7.1.0")
                    .header("countryCode", self.cfg.country.trim().to_ascii_uppercase())
                    .header("Accept-Language", "en")
                    .header("platform", "ios")
                    .header("timeZone", tz);
            }
            let r = cx.http.send(req).await?;
            let v: Json = if r.status == 401 || r.status == 403 {
                json!({"code": 401})
            } else {
                r.json().unwrap_or(Json::Null)
            };
            if token_error(&v) && attempt == 0 {
                self.renew(cx).await?;
                continue;
            }
            if !ok(&v) {
                return Err(Error::Protocol(format!(
                    "TCL: request failed ({})",
                    v.get("code").unwrap_or(&Json::Null)
                )));
            }
            return Ok(v.get("data").cloned().unwrap_or(Json::Null));
        }
        Err(Error::Config("the TCL sign-in has expired: sign in again".into()))
    }

    async fn device(&mut self, cx: &DriverCx) -> Result<(String, std::collections::HashMap<String, Prop>)> {
        if let Some(d) = &self.device {
            return Ok(d.clone());
        }
        let list = self
            .call(cx, "GET", "/v1/tclplus/user/user_devices/openclaw", None)
            .await?;
        let want = self.cfg.device_id.clone().unwrap_or_default();
        for d in list.as_array().into_iter().flatten() {
            let (Some(id), Some(pk)) = (
                d.get("deviceId").and_then(Json::as_str),
                d.get("productKey").and_then(Json::as_str),
            ) else {
                continue;
            };
            if !want.trim().is_empty() && id != want.trim() {
                continue;
            }
            let pk: String = url::form_urlencoded::byte_serialize(pk.as_bytes()).collect();
            let model = self
                .call(cx, "GET", &format!("/tsl/{pk}/tsl/openclaw"), None)
                .await?;
            let p = props(&model);
            if p.contains_key("powerSwitch") && p.contains_key("targetTemperature") {
                let d = (id.to_owned(), p);
                self.device = Some(d.clone());
                return Ok(d);
            }
        }
        Err(Error::Config("no air conditioner in the TCL account".into()))
    }

    async fn status(&mut self, cx: &DriverCx) -> Result<Json> {
        let (id, _) = self.device(cx).await?;
        let v = self
            .call(
                cx,
                "POST",
                "/v1/thing/status/openclaw",
                Some(json!({"deviceId": id})),
            )
            .await?;
        Ok(v.get("status").filter(|s| s.is_object()).cloned().unwrap_or(v))
    }
}

fn num(v: &Json) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_bool().map(f64::from))
        .or_else(|| v.as_str()?.trim().parse().ok())
}

#[async_trait]
impl Driver for TclHome {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "TCL".into(),
            model: "Air conditioner (TCL Home)".into(),
            serial: self.device.as_ref().map(|d| d.0.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "aircon".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.device(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.status(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(p) = s.get("powerSwitch").and_then(num) {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::SwitchState,
                Value::Bool(p != 0.0),
                now,
            ));
        }
        if let Some(t) = s
            .get("currentTemperature")
            .or_else(|| s.get("indoorTemperature"))
            .and_then(num)
        {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::Temperature(TempRole::Room),
                Value::Temperature(Temperature::celsius(t)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (id, props) = self.device(cx).await?;
        let (key, value) = match c {
            Control::Switch => {
                let on = v.as_bool().unwrap_or(false);
                let kind = props
                    .get("powerSwitch")
                    .map(|p| p.kind.clone())
                    .unwrap_or_default();
                let val = if kind.starts_with("bool") {
                    json!(on)
                } else {
                    json!(i32::from(on))
                };
                ("powerSwitch", val)
            }
            Control::TemperatureSetpoint(TempRole::Room) => {
                let p = props.get("targetTemperature").cloned().unwrap_or_default();
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?
                    .clamp(p.min.unwrap_or(16.0), p.max.unwrap_or(32.0));
                let val = if matches!(p.kind.as_str(), "int" | "integer") {
                    json!(t.round() as i64)
                } else {
                    json!(t)
                };
                ("targetTemperature", val)
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        if props.get(key).is_some_and(|p| !p.writable) {
            return Err(Error::Unsupported(format!("{key} is read-only on this unit")));
        }
        let mut param = json!({});
        param[key] = value;
        let eid: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
        self.call(
            cx,
            "POST",
            &format!("/v1/control/property/{eid}/openclaw"),
            Some(json!({"msgId": format!("{:032x}", rand::random::<u128>()), "params": [param], "version": "1.0"})),
        )
        .await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_and_model() {
        let (auth, iot, tz) = route("de").unwrap();
        assert_eq!(auth, "https://pa.account.tcl.com");
        assert_eq!(iot, "https://eu-iot-api-prod.tcljd.com");
        assert_eq!(tz, "Europe/Berlin");
        assert!(route("CN").unwrap().1.contains("io.zx"));
        assert!(route("XX").is_none());
        let m = json!({"properties": [
            {"identifier": "targetTemperature", "accessMode": "rw",
             "dataType": {"type": "int", "specs": {"min": "16", "max": 31, "step": 1}}},
            {"identifier": "currentTemperature", "accessMode": "r", "dataType": {"type": "float"}}]});
        let p = props(&m);
        assert_eq!(p["targetTemperature"].max, Some(31.0));
        assert!(p["targetTemperature"].writable && !p["currentTemperature"].writable);
        assert!(token_error(&json!({"code": "10020"})));
        assert!(ok(&json!({"code": 200})));
    }
}
