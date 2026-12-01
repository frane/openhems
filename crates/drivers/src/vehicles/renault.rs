//! Renault, Dacia and Alpine through the My Renault cloud (Gigya sign-in, Kamereon API).

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use openhems_model::Control;

use super::{CloudVehicle, Cx, VehicleStatus, num};

const KEYS: &str = "https://renault-wrd-prod-1-euw1-myrapp-one.s3-eu-west-1.amazonaws.com/configuration/android/config_{locale}.json";
const GIGYA: &str = "https://accounts.eu1.gigya.com";
const GIGYA_KEY: &str = "3_VgdkgtIRH3AdHvJm-cjV2ug2EFE0lxt0IJzMC4MFqZjFpn_GYFXVdNZ19L7wZX0N";
const KAMEREON: &str = "https://api-wired-prod-1-euw1.wrd-aws.com";
const KAMEREON_KEY: &str = "YjkKtHmGfaceeuExUDKGxrLZGGvtVS0J";

pub struct Renault {
    /// `renault`, `dacia` or `myalpine`: the account type to use.
    brand: &'static str,
    gigya: (String, String),
    kamereon: String,
    token: Option<(String, i64)>,
    account: Option<String>,
    vin: Option<String>,
    model: Option<String>,
}

impl Renault {
    pub fn new(brand: &'static str) -> Self {
        Self {
            brand,
            gigya: (GIGYA.into(), GIGYA_KEY.into()),
            kamereon: KAMEREON.into(),
            token: None,
            account: None,
            vin: None,
            model: None,
        }
    }

    async fn gigya(&self, cx: &mut Cx<'_>, call: &str, q: &[(&str, &str)]) -> Result<serde_json::Value> {
        let mut pairs = vec![("apiKey", self.gigya.1.as_str())];
        pairs.extend_from_slice(q);
        let v = cx
            .json(Request::get(format!("{}/{call}", self.gigya.0)).query(&pairs))
            .await?;
        if v["errorCode"].as_i64().unwrap_or(0) > 0 {
            return Err(Error::Device(format!(
                "{call}: {}",
                v["errorMessage"].as_str().unwrap_or("refused")
            )));
        }
        Ok(v)
    }

    async fn login(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some((t, exp)) = &self.token
            && *exp > cx.now + 60
        {
            return Ok(t.clone());
        }
        // Server addresses and keys of the region; the built-in ones when that fails.
        let locale = if cx.cfg.region.is_empty() {
            "de_DE"
        } else {
            cx.cfg.region.as_str()
        };
        if let Ok(k) = cx.json(Request::get(KEYS.replace("{locale}", locale))).await
            && let (Some(t), Some(a)) = (
                k["servers"]["gigyaProd"]["target"].as_str(),
                k["servers"]["gigyaProd"]["apikey"].as_str(),
            )
        {
            self.gigya = (t.to_owned(), a.to_owned());
            if let Some(w) = k["servers"]["wiredProd"]["target"].as_str() {
                self.kamereon = w.to_owned();
            }
        }
        let (user, pw) = (cx.cfg.user.clone(), cx.cfg.password.clone());
        let s = self
            .gigya(cx, "accounts.login", &[("loginID", &user), ("password", &pw)])
            .await?;
        let cookie = s["sessionInfo"]["cookieValue"]
            .as_str()
            .ok_or_else(|| Error::Protocol("no session".into()))?
            .to_owned();
        let j = self
            .gigya(
                cx,
                "accounts.getJWT",
                &[
                    ("login_token", &cookie),
                    ("fields", "data.personId,data.gigyaDataCenter"),
                    ("expiration", "900"),
                ],
            )
            .await?;
        let token = j["id_token"]
            .as_str()
            .ok_or_else(|| Error::Protocol("no id token".into()))?
            .to_owned();
        self.token = Some((token.clone(), cx.now + 900));
        if self.account.is_none() {
            let a = self
                .gigya(cx, "accounts.getAccountInfo", &[("login_token", &cookie)])
                .await?;
            let person = a["data"]["personId"]
                .as_str()
                .ok_or_else(|| Error::Protocol("no person id".into()))?
                .to_owned();
            let p = self
                .kam_get(cx, &token, &format!("/commerce/v1/persons/{person}"))
                .await?;
            let acc = p["accounts"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|a| {
                    a["accountType"]
                        .as_str()
                        .is_some_and(|t| t.to_ascii_lowercase().contains(self.brand))
                })
                .and_then(|a| a["accountId"].as_str())
                .ok_or_else(|| Error::Config(format!("no {} account", self.brand)))?
                .to_owned();
            let vs = self
                .kam_get(cx, &token, &format!("/commerce/v1/accounts/{acc}/vehicles"))
                .await?;
            let links = vs["vehicleLinks"].as_array().cloned().unwrap_or_default();
            let link = links
                .iter()
                .find(|l| cx.cfg.vin.is_empty() || l["vin"].as_str() == Some(cx.cfg.vin.as_str()))
                .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
            self.vin = link["vin"].as_str().map(str::to_owned);
            self.model = link["vehicleDetails"]["model"]["code"]
                .as_str()
                .map(str::to_owned);
            self.account = Some(acc);
        }
        Ok(token)
    }

    fn kam(&self, token: &str, req: Request) -> Request {
        req.query(&[("country", "DE")])
            .header("Content-Type", "application/vnd.api+json")
            .header("x-gigya-id_token", token)
            .header("apikey", KAMEREON_KEY)
    }

    async fn kam_get(&self, cx: &mut Cx<'_>, token: &str, path: &str) -> Result<serde_json::Value> {
        let r = self.kam(token, Request::get(format!("{}{path}", self.kamereon)));
        cx.json(r).await
    }

    fn car(&self, api: &str, part: &str) -> String {
        format!(
            "/commerce/v1/accounts/{}/kamereon/{api}/{}/{part}",
            self.account.as_deref().unwrap_or(""),
            self.vin.as_deref().unwrap_or("")
        )
    }

    async fn post(&mut self, cx: &mut Cx<'_>, path: String, body: serde_json::Value) -> Result<()> {
        let token = self.login(cx).await?;
        let r = self
            .kam(token.as_str(), Request::post(format!("{}{path}", self.kamereon)))
            .json(&body);
        // The JSON helper sets its own content type; Kamereon wants the API one.
        let mut r = r;
        r.headers
            .retain(|(k, v)| !(k.eq_ignore_ascii_case("content-type") && v == "application/json"));
        cx.json(r).await.map(|_| ())
    }
}

#[async_trait]
impl CloudVehicle for Renault {
    fn vendor(&self) -> String {
        match self.brand {
            "dacia" => "Dacia",
            "myalpine" => "Alpine",
            _ => "Renault",
        }
        .into()
    }

    fn model(&self) -> String {
        self.model.clone().unwrap_or_else(|| "Vehicle".into())
    }

    fn controls(&self) -> Vec<Control> {
        vec![Control::Start]
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let token = match self.login(cx).await {
            Ok(t) => t,
            Err(e) => {
                self.token = None;
                return Err(e);
            }
        };
        let b = self
            .kam_get(cx, &token, &self.car("kca/car-adapter/v2/cars", "battery-status"))
            .await?;
        let a = &b["data"]["attributes"];
        let mut s = VehicleStatus {
            soc: num(&a["batteryLevel"]),
            range_km: num(&a["batteryAutonomy"]),
            plugged: num(&a["plugStatus"]).map(|p| p == 1.0),
            charging: num(&a["chargingStatus"]).map(|c| c >= 1.0),
            ..Default::default()
        };
        // Optional parts: not every model answers them.
        if let Ok(h) = self
            .kam_get(cx, &token, &self.car("kca/car-adapter/v1/cars", "hvac-status"))
            .await
            && let Some(st) = h["data"]["attributes"]["hvacStatus"].as_str()
        {
            let st = st.to_ascii_lowercase();
            if !st.is_empty() {
                s.climate = Some(!["off", "false", "invalid", "error", "unavailable"].contains(&st.as_str()));
            }
        }
        if let Ok(l) = self
            .kam_get(cx, &token, &self.car("kcm/v1/vehicles", "ev/soc-levels"))
            .await
        {
            s.limit_soc = num(&l["socTarget"]);
        }
        if cx.cfg.home.is_some()
            && let Ok(p) = self
                .kam_get(cx, &token, &self.car("kca/car-adapter/v1/cars", "location"))
                .await
        {
            let a = &p["data"]["attributes"];
            s.position = num(&a["gpsLatitude"]).zip(num(&a["gpsLongitude"]));
        }
        Ok(s)
    }

    async fn charge(&mut self, cx: &mut Cx<'_>, on: bool) -> Result<()> {
        self.login(cx).await?;
        let action = if on { "start" } else { "stop" };
        match self.model.as_deref() {
            // Zoe Phase 2: pause and resume.
            Some("XBG1VE") => {
                let a = if on { "resume" } else { "pause" };
                let p = self.car("kcm/v1/vehicles", "charge/pause-resume");
                self.post(
                    cx,
                    p,
                    serde_json::json!({"data": {"type": "ChargePauseResume", "attributes": {"action": a}}}),
                )
                .await
            }
            // Twingo and similar: start only.
            Some("X071VE") => {
                if !on {
                    return Err(Error::Unsupported("stop charging on this model".into()));
                }
                let p = self.car("kcm/v1/vehicles", "charge/start");
                self.post(
                    cx,
                    p,
                    serde_json::json!({"data": {"type": "ChargingStart", "attributes": {"action": "start"}}}),
                )
                .await
            }
            _ => {
                let p = self.car("kca/car-adapter/v1/cars", "actions/charging-start");
                self.post(
                    cx,
                    p,
                    serde_json::json!({"data": {"type": "ChargingStart", "attributes": {"action": action}}}),
                )
                .await
            }
        }
    }
}
