//! Hinen inverters and batteries through the Hinen Open API (celinksmart.com). The
//! household registers its own app in the Hinen developer portal (client ID, client secret,
//! redirect address) and signs in once in the browser.
//!
//! Sign-in: the browser opens `https://global.knowledge.celinksmart.com/#/auth` with
//! `key=<client id>`, `redirectUrl`, `state` and `language`, and comes back with `code` and
//! `regionCode`. Tokens come from a GET on the token address with query parameters:
//! `clientSecret`, `grantType` (1 code, 2 refresh), `authorizationCode` or `refreshToken`,
//! `regionCode`. The answer's `data` carries `accessToken`, `refreshToken`, `expiresIn` and
//! `host`, the regional API address.
//!
//! API (header `Authorization: <access token>`, success when `code` is `"00000"`):
//! `GET /iot-device/open-api/devices`, `GET /iot-device/open-api/devices/info/<id>` with
//! `properties[] {identifier, value}`, `PUT /iot-device/open-api/devices/property_set` with
//! `{deviceId, map}`.
//!
//! Power flows are reported as separate non-negative values (W): `PvToGridPower`,
//! `BatteryToGridPower`, `GridToLoadPower`, `GridToBatteryPower`, `PvToBatteryPower`,
//! `BatteryToLoadPower`; PV `GenerationPower` (W), `SOC` (%), lifetime counters
//! `CumulativeEnergyPurchased`, `CumulativeGridFeedIn`, `CumulativeProductionActive` (kWh).
//! `WorkModeSetting`: 10 self-use, 11 battery priority, 12 feed-in priority, 13 time of
//! use, 14 power saving.

use std::collections::HashMap;
use std::path::PathBuf;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::Digest;

const AUTHORIZE: &str = "https://global.knowledge.celinksmart.com/#/auth";
const TOKEN: &str = "https://global.iot-api.celinksmart.com/iot-global/open-platforms/auth/token";

pub const MODES: [(&str, i64); 5] = [
    ("self_consumption", 10),
    ("battery_priority", 11),
    ("grid_priority", 12),
    ("time_period", 13),
    ("power_keeping", 14),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HinenConfig {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
    /// `<region code> <refresh token>`, written by the sign-in.
    #[serde(default)]
    pub credentials: String,
    /// Device ID; empty takes the first device of the account.
    #[serde(default)]
    pub device_id: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Tokens {
    region: String,
    refresh: String,
    access: String,
    host: String,
    expires_at: i64,
}

pub struct Hinen {
    cfg: HinenConfig,
    token_file: PathBuf,
    tokens: Tokens,
    device: String,
    mode_before: Option<i64>,
}

/// The address the browser opens to sign in.
pub fn authorize_url(client_id: &str, redirect_uri: &str, state: &str) -> String {
    format!("{AUTHORIZE}?state={state}&language=en_US&key={client_id}&redirectUrl={redirect_uri}")
}

async fn token(
    http: &dyn Http,
    secret: &str,
    region: &str,
    grant: &str,
    key: &str,
    value: &str,
) -> Result<Json> {
    let r = http
        .send(Request::get(TOKEN).query(&[
            ("clientSecret", secret),
            ("grantType", grant),
            (key, value),
            ("regionCode", region),
        ]))
        .await?;
    if r.status >= 400 {
        return Err(Error::Config("Hinen refused the sign-in; sign in again".into()));
    }
    let v: Json = r.json()?;
    v.get("data")
        .filter(|d| d.get("accessToken").is_some())
        .cloned()
        .ok_or_else(|| {
            Error::Config(format!(
                "Hinen sign-in: {}",
                v.get("msg").and_then(Json::as_str).unwrap_or("refused")
            ))
        })
}

/// Exchanges the address the browser came back to for `<region code> <refresh token>`.
pub async fn sign_in(client_secret: &str, returned: &str) -> std::result::Result<String, String> {
    let u = url::Url::parse(returned.trim()).map_err(|e| e.to_string())?;
    let code = crate::vehicles::web::param(&u, "code").ok_or("no code in the address")?;
    let region = crate::vehicles::web::param(&u, "regionCode").unwrap_or_default();
    let http = openhems_http::Client::new();
    let d = token(&http, client_secret, &region, "1", "authorizationCode", &code)
        .await
        .map_err(|e| e.to_string())?;
    let rt = d
        .get("refreshToken")
        .and_then(Json::as_str)
        .ok_or("no refresh token")?;
    Ok(format!("{region} {rt}"))
}

/// Property values of a device answer, by identifier.
pub fn properties(info: &Json) -> HashMap<String, f64> {
    info.get("properties")
        .and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let id = p.get("identifier")?.as_str()?;
                    let v = match p.get("value")? {
                        Json::Number(n) => n.as_f64()?,
                        Json::String(s) => s.trim().parse().ok()?,
                        _ => return None,
                    };
                    Some((id.to_string(), v))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Channel updates from the device's properties.
pub fn updates(p: &HashMap<String, f64>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let get = |k: &str| p.get(k).copied();
    let sum = |ks: &[&str]| -> Option<f64> {
        let v: Vec<f64> = ks.iter().filter_map(|k| get(k)).collect();
        (v.len() == ks.len()).then(|| v.iter().sum())
    };
    let mut out = Vec::new();
    let mut push = |asset: &str, ch: Channel, v: Value| out.push(ChannelUpdate::new(asset, ch, v, now));
    if let Some(w) = get("GenerationPower") {
        push("pv", Channel::Power, Value::Power(Power::watts(-w)));
    }
    if let (Some(i), Some(e)) = (
        sum(&["GridToLoadPower", "GridToBatteryPower"]),
        sum(&["PvToGridPower", "BatteryToGridPower"]),
    ) {
        push("grid", Channel::Power, Value::Power(Power::watts(i - e)));
    }
    if let (Some(c), Some(d)) = (
        sum(&["PvToBatteryPower", "GridToBatteryPower"]),
        sum(&["BatteryToLoadPower", "BatteryToGridPower"]),
    ) {
        push("battery", Channel::Power, Value::Power(Power::watts(c - d)));
    }
    if let Some(s) = get("SOC") {
        push("battery", Channel::Soc, Value::Soc(Soc::percent(s)));
    }
    for (k, asset, ch) in [
        ("CumulativeEnergyPurchased", "grid", Channel::EnergyIn),
        ("CumulativeGridFeedIn", "grid", Channel::EnergyOut),
        ("CumulativeProductionActive", "pv", Channel::EnergyOut),
    ] {
        if let Some(kwh) = get(k) {
            push(asset, ch, Value::Energy(Energy::wh(kwh * 1000.0)));
        }
    }
    out
}

impl Hinen {
    pub fn new(cfg: HinenConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = sha2::Sha256::digest(cfg.credentials.as_bytes())[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let token_file = state_dir
            .unwrap_or_else(|| PathBuf::from("."))
            .join(format!("hinen-{tag}.json"));
        Self {
            cfg,
            token_file,
            tokens: Tokens::default(),
            device: String::new(),
            mode_before: None,
        }
    }

    async fn access(&mut self, cx: &DriverCx) -> Result<String> {
        let now = cx.now().as_second();
        if !self.tokens.access.is_empty() && now < self.tokens.expires_at - 60 {
            return Ok(self.tokens.access.clone());
        }
        if self.tokens.refresh.is_empty() {
            if let Some(t) = std::fs::read(&self.token_file)
                .ok()
                .and_then(|b| serde_json::from_slice::<Tokens>(&b).ok())
            {
                self.tokens = t;
            } else {
                let (region, rt) =
                    self.cfg.credentials.trim().split_once(' ').ok_or_else(|| {
                        Error::Config("Hinen: sign in to the account first (settings)".into())
                    })?;
                self.tokens.region = region.to_string();
                self.tokens.refresh = rt.to_string();
            }
        }
        let d = token(
            cx.http.as_ref(),
            &self.cfg.client_secret,
            &self.tokens.region,
            "2",
            "refreshToken",
            &self.tokens.refresh,
        )
        .await?;
        let s = |k: &str| d.get(k).and_then(Json::as_str).unwrap_or_default().to_string();
        self.tokens.access = s("accessToken");
        if !s("refreshToken").is_empty() {
            self.tokens.refresh = s("refreshToken");
        }
        if !s("host").is_empty() {
            self.tokens.host = s("host");
        }
        self.tokens.expires_at = now + d.get("expiresIn").and_then(Json::as_i64).unwrap_or(3600);
        // The refresh token rotates: keep the new one, readable by the owner only.
        if let Ok(b) = serde_json::to_vec(&self.tokens) {
            if let Some(dir) = self.token_file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::write(&self.token_file, b).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&self.token_file, std::fs::Permissions::from_mode(0o600));
                }
            }
        }
        Ok(self.tokens.access.clone())
    }

    async fn call(&mut self, cx: &DriverCx, r: Request) -> Result<Json> {
        let t = self.access(cx).await?;
        let mut r = r.header("Authorization", t);
        r.url = format!("{}{}", self.tokens.host.trim_end_matches('/'), r.url);
        let v: Json = cx.http.send(r).await?.json()?;
        if v.get("code").and_then(Json::as_str) != Some("00000") {
            // The next request signs in again.
            self.tokens.access.clear();
            return Err(Error::Device(format!(
                "Hinen: {}",
                v.get("msg").and_then(Json::as_str).unwrap_or("request refused")
            )));
        }
        Ok(v.get("data").cloned().unwrap_or(Json::Null))
    }

    async fn info(&mut self, cx: &DriverCx) -> Result<HashMap<String, f64>> {
        let d = self
            .call(
                cx,
                Request::get(format!("/iot-device/open-api/devices/info/{}", self.device)),
            )
            .await?;
        Ok(properties(&d))
    }

    async fn set(&mut self, cx: &DriverCx, key: &str, v: i64) -> Result<()> {
        let mut m = serde_json::Map::new();
        m.insert(key.into(), v.into());
        self.call(
            cx,
            Request::put("/iot-device/open-api/devices/property_set")
                .json(&json!({"deviceId": self.device, "map": m})),
        )
        .await
        .map(|_| ())
    }
}

#[async_trait]
impl Driver for Hinen {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Hinen".into(),
            model: "Inverter (Hinen Open API)".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyOut),
                    ],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::Soc),
                        Capability::Accepts(Control::Mode),
                    ],
                },
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyIn),
                        Capability::Reads(Channel::EnergyOut),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.device = self.cfg.device_id.trim().to_string();
        if self.device.is_empty() {
            let d = self
                .call(cx, Request::get("/iot-device/open-api/devices"))
                .await?;
            self.device = match d.pointer("/0/id") {
                Some(Json::Number(n)) => n.to_string(),
                Some(Json::String(s)) => s.clone(),
                _ => return Err(Error::Config("Hinen: no device in this account".into())),
            };
        }
        self.mode_before = self.info(cx).await?.get("WorkModeSetting").map(|m| *m as i64);
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let p = self.info(cx).await?;
        Ok(updates(&p, cx.now()))
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let (Control::Mode, Value::Text(t)) = (c, v) else {
            return Err(Error::Unsupported(format!("{c} {v:?}")));
        };
        let m = MODES
            .iter()
            .find(|(n, _)| *n == t.as_str())
            .map(|(_, m)| *m)
            .ok_or_else(|| Error::Unsupported(format!("mode {t}")))?;
        self.set(cx, "WorkModeSetting", m).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        match self.mode_before {
            Some(m) => self.set(cx, "WorkModeSetting", m).await,
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_power_flows() {
        let info = json!({"properties": [
            {"identifier": "GenerationPower", "value": 3200},
            {"identifier": "PvToGridPower", "value": 900},
            {"identifier": "BatteryToGridPower", "value": 0},
            {"identifier": "GridToLoadPower", "value": 0},
            {"identifier": "GridToBatteryPower", "value": 0},
            {"identifier": "PvToBatteryPower", "value": "1500"},
            {"identifier": "BatteryToLoadPower", "value": 0},
            {"identifier": "SOC", "value": 55},
            {"identifier": "CumulativeGridFeedIn", "value": 12.5}
        ]});
        let u = updates(&properties(&info), jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(-3200.0)));
        assert_eq!(u[1].value, Value::Power(Power::watts(-900.0)));
        assert_eq!(u[2].value, Value::Power(Power::watts(1500.0)));
        assert_eq!(u[3].value, Value::Soc(Soc::percent(55.0)));
        assert_eq!(u[4].value, Value::Energy(Energy::wh(12_500.0)));
    }

    #[test]
    fn sign_in_address() {
        let u = authorize_url("abc", "https://h/cb", "s1");
        assert!(u.starts_with("https://global.knowledge.celinksmart.com/#/auth?state=s1"));
        assert!(u.contains("&key=abc&redirectUrl=https://h/cb"));
    }
}
