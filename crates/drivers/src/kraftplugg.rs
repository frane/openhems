//! Haugaland Kraft KraftPlugg HAN readers through the Mitt Hjem cloud.
//!
//! Sign-in by SMS: `POST https://access.api.hkraft.no/api/Account/CheckPhone?key=<app key>`
//! with `providerId` 2 and the eight-digit `PhoneNumber` sends a code and answers
//! `responseCode` 100 and `userId`; `Account/VerifySms` with `Id`, `Code`, `PhoneNumber` and
//! `createRefreshToken` answers `accessToken` and the refresh token (cookie
//! `__Host-__refresh_token_app_hkraft__`, or `refreshToken`). `Account/Refresh` with that
//! cookie renews the access token. `GET https://myhome.api.hkraft.no/v1/actors` lists
//! `actors[].locations[] {meterID, locationID}`; `GET https://stromme.hkraft.run/v1/power`
//! with `meterid`, `from`, `resolution=Minute` and the header `MeterPointID` answers
//! `readings[] {readTime, powerValues.activeImport (W)}`. The readers report import only.

use std::path::PathBuf;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::vehicles::State;

const ACCESS: &str = "https://access.api.hkraft.no/api";
const MY_HOME: &str = "https://myhome.api.hkraft.no";
const STROMME: &str = "https://stromme.hkraft.run";
/// Public key of the Mitt Hjem app.
const KEY: &str = "AIzaSyBx0UsO89VrVJ7hvp87OFNZ-QGrtVJsMc4";
const COOKIE: &str = "__Host-__refresh_token_app_hkraft__";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KraftPluggConfig {
    /// Mobile number of the Mitt Hjem account.
    pub phone: String,
    /// The SMS code, after the first attempt has sent it.
    #[serde(default)]
    pub sms_code: String,
    /// Meter ID, when the account has several meters.
    #[serde(default)]
    pub device_id: Option<String>,
}

/// The eight-digit subscriber number.
pub fn subscriber(phone: &str) -> Option<String> {
    let mut v: String = phone.chars().filter(char::is_ascii_digit).collect();
    if let Some(s) = v.strip_prefix("0047") {
        v = s.into();
    } else if v.len() == 10
        && let Some(s) = v.strip_prefix("47")
    {
        v = s.into();
    }
    (v.len() == 8).then_some(v)
}

/// Latest import power (W) of a power answer.
pub fn latest(v: &Json) -> Option<f64> {
    v.get("readings")?
        .as_array()?
        .iter()
        .filter_map(|r| {
            let t = r.get("readTime").and_then(Json::as_str)?;
            let w = r
                .pointer("/powerValues/activeImport")
                .and_then(crate::vehicles::num)?;
            Some((t.to_owned(), w))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, w)| w)
}

fn cookie(r: &Response) -> Option<String> {
    r.headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .find_map(|(_, v)| {
            v.split(';')
                .next()?
                .trim()
                .strip_prefix(&format!("{COOKIE}="))
                .map(str::to_owned)
        })
}

fn app(r: Request) -> Request {
    r.query(&[("key", KEY)])
        .header("HKOSType", "android")
        .header("HKSource", "app")
}

pub struct KraftPlugg {
    cfg: KraftPluggConfig,
    state: State,
    meter: Option<(String, String)>,
}

impl KraftPlugg {
    pub fn new(cfg: KraftPluggConfig, state_dir: Option<PathBuf>) -> Self {
        let name = format!("kraftplugg-{}", subscriber(&cfg.phone).unwrap_or_default());
        Self {
            state: State::load(state_dir, &name),
            cfg,
            meter: None,
        }
    }

    async fn sign_in(&mut self, cx: &DriverCx) -> Result<()> {
        let phone =
            subscriber(&self.cfg.phone).ok_or_else(|| Error::Config("phone number: eight digits".into()))?;
        let code = self.cfg.sms_code.trim().to_owned();
        let now = cx.now().as_second();
        let fresh = self.state.i64("sms_since").is_some_and(|s| now - s < 600);
        if !code.is_empty() && fresh && self.state.str("sms_used") != Some(code.as_str()) {
            let user = self.state.data.get("sms_user").cloned().unwrap_or(Json::Null);
            self.state.set("sms_used", code.clone());
            let r = cx
                .http
                .send(app(Request::post(format!("{ACCESS}/Account/VerifySms"))).json(&json!({
                    "providerId": 2, "Id": user, "Code": code, "PhoneNumber": phone,
                    "createRefreshToken": true, "refreshTokenInCookie": true, "tokenLifetime": "Long_Lifetime",
                })))
                .await?;
            if !r.is_success() {
                self.state.save();
                return Err(Error::Config("Mitt Hjem did not accept the SMS code".into()));
            }
            self.store(&r)?;
            return Ok(());
        }
        let r = cx
            .http
            .send(
                app(Request::post(format!("{ACCESS}/Account/CheckPhone"))).json(&json!({
                    "providerId": 2, "PhoneNumber": phone,
                })),
            )
            .await?;
        let v: Json = r.json().unwrap_or(Json::Null);
        if v.get("responseCode").and_then(Json::as_i64) != Some(100) || v.get("userId").is_none() {
            return Err(Error::Device("Mitt Hjem did not accept the phone number".into()));
        }
        self.state.set("sms_user", v["userId"].clone());
        self.state.set("sms_since", now);
        self.state.save();
        Err(Error::Config(
            "enter the code Mitt Hjem sent by SMS as the SMS code".into(),
        ))
    }

    fn store(&mut self, r: &Response) -> Result<()> {
        let v: Json = r.json()?;
        let access = v
            .get("accessToken")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("Mitt Hjem: no access token".into()))?;
        self.state.set("access_token", access);
        if let Some(c) = cookie(r).or_else(|| v.get("refreshToken").and_then(Json::as_str).map(str::to_owned))
        {
            self.state.set("refresh_token", c);
        }
        for k in ["sms_user", "sms_since"] {
            self.state.remove(k);
        }
        self.state.save();
        Ok(())
    }

    /// Renews the access token; false when the refresh token is refused.
    async fn refresh(&mut self, cx: &DriverCx) -> Result<bool> {
        let (Some(a), Some(rt)) = (
            self.state.str("access_token").map(str::to_owned),
            self.state.str("refresh_token").map(str::to_owned),
        ) else {
            return Ok(false);
        };
        let r = cx
            .http
            .send(
                app(Request::post(format!("{ACCESS}/Account/Refresh")))
                    .bearer(&a)
                    .header("Cookie", format!("{COOKIE}={rt}"))
                    .json(&json!({"refreshTokenInCookie": true})),
            )
            .await?;
        if !r.is_success() {
            self.state.remove("access_token");
            self.state.remove("refresh_token");
            self.state.save();
            return Ok(false);
        }
        self.store(&r)?;
        Ok(true)
    }

    async fn get(
        &mut self,
        cx: &DriverCx,
        url: &str,
        query: &[(&str, &str)],
        meter_point: Option<&str>,
    ) -> Result<Json> {
        for attempt in 0..2 {
            if self.state.str("access_token").is_none() {
                self.sign_in(cx).await?;
            }
            let t = self.state.str("access_token").unwrap_or_default().to_owned();
            let mut req = app(Request::get(url)).query(query).bearer(&t);
            if let Some(m) = meter_point {
                req = req.header("MeterPointID", m);
            }
            let r = cx.http.send(req).await?;
            if r.status == 401 && attempt == 0 {
                if !self.refresh(cx).await? {
                    self.sign_in(cx).await?;
                }
                continue;
            }
            return Ok(r.json()?);
        }
        Err(Error::Device("Mitt Hjem session refused".into()))
    }

    async fn find_meter(&mut self, cx: &DriverCx) -> Result<(String, String)> {
        if let Some(m) = &self.meter {
            return Ok(m.clone());
        }
        let v = self.get(cx, &format!("{MY_HOME}/v1/actors"), &[], None).await?;
        let want = self
            .cfg
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let found = v
            .get("actors")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .flat_map(|a| {
                a.get("locations")
                    .and_then(Json::as_array)
                    .cloned()
                    .unwrap_or_default()
            })
            .filter_map(|l| {
                let id = |k: &str| match l.get(k)? {
                    Json::String(s) if !s.is_empty() => Some(s.clone()),
                    Json::Number(n) => Some(n.to_string()),
                    _ => None,
                };
                Some((id("meterID")?, id("locationID")?))
            })
            .find(|(m, _)| want.is_none_or(|w| w == m))
            .ok_or_else(|| Error::Config("no KraftPlugg meter in the account".into()))?;
        self.meter = Some(found.clone());
        Ok(found)
    }
}

#[async_trait]
impl Driver for KraftPlugg {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Haugaland Kraft".into(),
            model: "KraftPlugg (cloud)".into(),
            serial: self.meter.as_ref().map(|m| m.0.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.find_meter(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (meter, point) = self.find_meter(cx).await?;
        let from = (cx.now() - jiff::SignedDuration::from_mins(10))
            .strftime("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
        let v = self
            .get(
                cx,
                &format!("{STROMME}/v1/power"),
                &[
                    ("meterid", &meter),
                    ("from", &from),
                    ("resolution", "Minute"),
                    ("maxvalues", "10"),
                ],
                Some(&point),
            )
            .await?;
        Ok(latest(&v)
            .map(|w| {
                vec![ChannelUpdate::new(
                    "meter",
                    Channel::Power,
                    Value::Power(Power::watts(w)),
                    cx.now(),
                )]
            })
            .unwrap_or_default())
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(subscriber("+47 912 34 567").as_deref(), Some("91234567"));
        assert_eq!(subscriber("004791234567").as_deref(), Some("91234567"));
        assert_eq!(subscriber("1234"), None);
        let v = json!({"readings": [
            {"readTime": "2026-12-03T10:01:00Z", "powerValues": {"activeImport": 1500}},
            {"readTime": "2026-12-03T10:02:00Z", "powerValues": {"activeImport": 1720}}]});
        assert_eq!(latest(&v), Some(1720.0));
    }
}
