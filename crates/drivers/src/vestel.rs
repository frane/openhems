//! Vestel air conditioners on the Akıllı Yaşam / Evin Aklı app (homevsmart cloud).
//!
//! Sign-in at AWS Cognito (eu-west-1, `InitiateAuth` USER_PASSWORD_AUTH with the app's
//! client and SECRET_HASH = base64(HMAC-SHA256(secret, user + client))); requests to
//! `https://sh-native-api.homevsmart.com/v1.0` carry the ID token in `Token`. `GET /homes`,
//! `GET /homes/<id>/devices` (`items.homeappliances[]`: `deviceId`, `deviceType`, `oemBrand`,
//! `wifiCardType`), `GET /device/discovery?uuid=` (the register layout: `settings[]` with
//! `key`, `commandName`, `position`, `length`, `values[] {value, commandValue}`), `GET
//! /homeappliances/legacy/status?uuid=` (`data`: registers as decimal text, `ACROOTE` the
//! room temperature). `POST /customer/devices/<id>/legacy/command` with `{brand,
//! device_type, wifi_card_type, message: {"cmd": "c:<id>,<REGISTER><5 digits>"}}` writes a
//! register. Mode `PowerOff` switches the unit off; the set point is stored − 16.

use std::collections::BTreeMap;

use async_trait::async_trait;
use base64::Engine;
use hmac::{Hmac, Mac};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const COGNITO: &str = "https://cognito-idp.eu-west-1.amazonaws.com/";
const API: &str = "https://sh-native-api.homevsmart.com/v1.0";
const CLIENT_ID: &str = "6tl8koi5fis9j7i3u3jnv15vr7";
const CLIENT_SECRET: &str = "mc4j2r13mctk8u46poaic9snm83khk458c8a1uupk6sqoqar90c";
const UA: &str =
    "AkilliYasam Production/4.2401.39 (com.vestel.SmartHome; build:2; iOS 26.5.0) Alamofire/5.12.0";
const MODE: &str = "Climate.AirConditioner.Setting.Mode";
const TEMP: &str = "Climate.AirConditioner.Setting.Temperature";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VestelConfig {
    pub username: String,
    pub password: String,
}

/// A setting's place in a register.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub command: String,
    pub position: u32,
    pub length: u32,
    pub values: BTreeMap<String, i64>,
}

impl Field {
    fn mask(&self) -> i64 {
        (1i64 << self.length) - 1
    }
    pub fn decode(&self, regs: &BTreeMap<String, String>) -> Option<i64> {
        let raw: i64 = regs.get(&self.command)?.trim().parse().ok()?;
        Some((raw >> self.position) & self.mask())
    }
    pub fn encode(&self, regs: &BTreeMap<String, String>, value: i64) -> String {
        let cur: i64 = regs
            .get(&self.command)
            .and_then(|r| r.trim().parse().ok())
            .unwrap_or(0);
        let v = (cur & !(self.mask() << self.position)) | ((value & self.mask()) << self.position);
        format!("{}{v:05}", self.command)
    }
}

pub fn schema(discovery: &Json) -> BTreeMap<String, Field> {
    discovery
        .get("settings")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let key = s.get("key")?.as_str()?.to_owned();
            let command = s.get("commandName")?.as_str()?.to_owned();
            let values = s
                .get("values")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| {
                    let name = v.get("value")?.as_str()?.rsplit('.').next()?.to_owned();
                    Some((name, v.get("commandValue")?.as_i64()?))
                })
                .collect();
            let n = |k: &str, d: u32| s.get(k).and_then(Json::as_u64).map_or(d, |x| x as u32);
            Some((
                key,
                Field {
                    command,
                    position: n("position", 0),
                    length: n("length", 1),
                    values,
                },
            ))
        })
        .collect()
}

fn secret_hash(user: &str) -> String {
    let mut m = Hmac::<sha2::Sha256>::new_from_slice(CLIENT_SECRET.as_bytes()).expect("hmac key");
    m.update(format!("{user}{CLIENT_ID}").as_bytes());
    base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
}

pub struct Vestel {
    cfg: VestelConfig,
    token: String,
    refresh: String,
    until: i64,
    device: Option<Json>,
    fields: BTreeMap<String, Field>,
    regs: BTreeMap<String, String>,
    last_mode: Option<String>,
}

impl Vestel {
    pub fn new(cfg: VestelConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
            refresh: String::new(),
            until: 0,
            device: None,
            fields: BTreeMap::new(),
            regs: BTreeMap::new(),
            last_mode: None,
        }
    }

    async fn cognito(&self, cx: &DriverCx, target: &str, body: Json) -> Result<Option<Json>> {
        let r = cx
            .http
            .send(
                Request::post(COGNITO)
                    .header("Content-Type", "application/x-amz-json-1.1")
                    .header(
                        "X-Amz-Target",
                        format!("AWSCognitoIdentityProviderService.{target}"),
                    )
                    .json(&body),
            )
            .await?;
        if r.status != 200 {
            return Ok(None);
        }
        let v: Json = r.json()?;
        Ok(v.get("AuthenticationResult").cloned())
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        let now = cx.now().as_second();
        if !self.token.is_empty() && now < self.until - 120 {
            return Ok(self.token.clone());
        }
        let mut res = None;
        if !self.refresh.is_empty() {
            res = self
                .cognito(
                    cx,
                    "GetTokensFromRefreshToken",
                    json!({"ClientMetadata": {}, "ClientSecret": CLIENT_SECRET, "ClientId": CLIENT_ID,
                        "RefreshToken": self.refresh}),
                )
                .await?;
        }
        if res.is_none() {
            let user = self.cfg.username.trim().to_owned();
            res = self
                .cognito(
                    cx,
                    "InitiateAuth",
                    json!({"AuthFlow": "USER_PASSWORD_AUTH", "ClientId": CLIENT_ID, "AuthParameters": {
                        "USERNAME": user, "PASSWORD": self.cfg.password, "SECRET_HASH": secret_hash(&user)}}),
                )
                .await?;
        }
        let r = res.ok_or_else(|| Error::Config("Vestel refused the sign-in".into()))?;
        self.token = r
            .get("IdToken")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned();
        if let Some(rt) = r.get("RefreshToken").and_then(Json::as_str) {
            self.refresh = rt.to_owned();
        }
        self.until = now + r.get("ExpiresIn").and_then(Json::as_i64).unwrap_or(3600);
        Ok(self.token.clone())
    }

    async fn call(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<Json> {
        for attempt in 0..2 {
            let t = self.token(cx).await?;
            let r = cx
                .http
                .send(
                    make()
                        .header("Accept", "application/json")
                        .header("User-Agent", UA)
                        .header("Token", t),
                )
                .await?;
            if (r.status == 401 || r.status == 403) && attempt == 0 {
                self.until = 0;
                continue;
            }
            r.check()?;
            return Ok(r.json()?);
        }
        Err(Error::Config("Vestel refused the session".into()))
    }

    async fn device(&mut self, cx: &DriverCx) -> Result<(String, Json)> {
        if let Some(d) = &self.device {
            let id = d
                .get("deviceId")
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_owned();
            return Ok((id, d.clone()));
        }
        let homes = self.call(cx, || Request::get(format!("{API}/homes"))).await?;
        let list = homes
            .get("items")
            .or_else(|| homes.get("data"))
            .cloned()
            .unwrap_or(homes);
        let list = list.get("homes").cloned().unwrap_or(list);
        let ids: Vec<String> = list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|h| {
                h.get("homeId")
                    .map(|x| x.to_string().trim_matches('"').to_owned())
            })
            .collect();
        for home in ids {
            let v = self
                .call(cx, || Request::get(format!("{API}/homes/{home}/devices")))
                .await?;
            if let Some(d) = v
                .pointer("/items/homeappliances")
                .and_then(Json::as_array)
                .and_then(|a| {
                    a.iter()
                        .find(|d| d.get("deviceType").and_then(Json::as_str) == Some("AC"))
                })
            {
                let id = d
                    .get("deviceId")
                    .and_then(Json::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let disc = self
                    .call(cx, || {
                        Request::get(format!("{API}/device/discovery")).query(&[("uuid", id.as_str())])
                    })
                    .await?;
                self.fields = schema(disc.get("data").unwrap_or(&Json::Null));
                self.device = Some(d.clone());
                return Ok((id, d.clone()));
            }
        }
        Err(Error::Config("no air conditioner in the Vestel account".into()))
    }

    async fn status(&mut self, cx: &DriverCx) -> Result<()> {
        let (id, _) = self.device(cx).await?;
        let v = self
            .call(cx, || {
                Request::get(format!("{API}/homeappliances/legacy/status")).query(&[("uuid", id.as_str())])
            })
            .await?;
        self.regs = v
            .get("data")
            .and_then(Json::as_object)
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_owned)))
            .collect();
        if let Some(m) = self.mode().filter(|m| m != "PowerOff") {
            self.last_mode = Some(m);
        }
        Ok(())
    }

    fn mode(&self) -> Option<String> {
        let f = self.fields.get(MODE)?;
        let v = f.decode(&self.regs)?;
        f.values.iter().find(|(_, c)| **c == v).map(|(n, _)| n.clone())
    }

    async fn send(&mut self, cx: &DriverCx, command: String) -> Result<()> {
        let (id, d) = self.device(cx).await?;
        let s = |k: &str, def: &str| d.get(k).and_then(Json::as_str).unwrap_or(def).to_owned();
        let brand = {
            let b = s("oemBrand", "Vestel").to_lowercase();
            let mut c = b.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        };
        let body = json!({"brand": brand, "device_type": s("deviceType", "AC"), "wifi_card_type": s("wifiCardType", ""),
            "message": json!({"cmd": format!("c:{id},{command}")}).to_string()});
        let r = self
            .call(cx, || {
                Request::post(format!("{API}/customer/devices/{id}/legacy/command")).json(&body)
            })
            .await?;
        if !r
            .get("message")
            .and_then(Json::as_str)
            .is_some_and(|m| m.eq_ignore_ascii_case("success"))
        {
            return Err(Error::Device("Vestel refused the command".into()));
        }
        Ok(())
    }
}

#[async_trait]
impl Driver for Vestel {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Vestel".into(),
            model: "Air conditioner".into(),
            serial: None,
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
        self.status(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.status(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(m) = self.mode() {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::SwitchState,
                Value::Bool(m != "PowerOff"),
                now,
            ));
        }
        if let Some(t) = self
            .regs
            .get("ACROOTE")
            .and_then(|t| t.trim().parse::<f64>().ok())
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
        self.status(cx).await?;
        let cmd = match c {
            Control::Switch => {
                let f = self
                    .fields
                    .get(MODE)
                    .ok_or_else(|| Error::Unsupported("no mode register".into()))?;
                let name = if v.as_bool().unwrap_or(false) {
                    self.last_mode.clone().unwrap_or_else(|| "Cooling".into())
                } else {
                    "PowerOff".into()
                };
                let code = *f
                    .values
                    .get(&name)
                    .ok_or_else(|| Error::Unsupported(format!("mode {name}")))?;
                f.encode(&self.regs, code)
            }
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                let f = self
                    .fields
                    .get(TEMP)
                    .ok_or_else(|| Error::Unsupported("no set point register".into()))?;
                f.encode(&self.regs, t.round() as i64 - 16)
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.send(cx, cmd).await?;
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
    fn registers() {
        let d = json!({"settings": [{"key": MODE, "commandName": "ACGENSI", "position": 4, "length": 3,
            "values": [{"value": "Climate.AirConditioner.Setting.Mode.PowerOff", "commandValue": 0},
                       {"value": "Climate.AirConditioner.Setting.Mode.Cool", "commandValue": 1}]}]});
        let s = schema(&d);
        let f = &s[MODE];
        let mut regs = BTreeMap::new();
        regs.insert("ACGENSI".to_owned(), "00019".to_owned());
        assert_eq!(f.decode(&regs), Some(1));
        assert_eq!(f.encode(&regs, 0), "ACGENSI00003");
        assert_eq!(f.values["Cool"], 1);
    }
}
