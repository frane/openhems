//! Wiener Netze smart meters through the Smart Meter web portal (daily meter readings,
//! available the next day).
//!
//! Sign-in at `log.wien` (Keycloak, client `wn-smartmeter`, PKCE, `response_mode=fragment`):
//! the login page posts the user name, the next page the user name and password, and the
//! redirect carries `code` in its fragment for `…/openid-connect/token`. With the bearer
//! token `https://smartmeter-web.wienernetze.at/assets/app-config.json` names the gateway
//! keys `b2cApiKey` and `b2bApiKey` (header `X-Gateway-APIKey`). `GET <b2c>/zaehlpunkte`
//! lists contracts (`geschaeftspartner`, `zaehlpunkte[].zaehlpunktnummer`, `anlage.typ`
//! TAGSTROM for consumption, BEZUG for feed-in); `GET <b2b>/zaehlpunkte/<partner>/<point>/
//! messwerte?datumVon&datumBis&wertetyp=METER_READ` answers `zaehlwerke[]` with `obisCode`
//! (1-1:1.8.0 consumption, 1-1:2.8.0 feed-in), `einheit` and `messwerte[]` (`messwert`,
//! `zeitBis`).

use std::sync::Arc;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Energy;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use url::Url;

use crate::vehicles::web::{self, Session};

const AUTH: &str = "https://log.wien/auth/realms/logwien/protocol/openid-connect/";
const REDIRECT: &str = "https://smartmeter-web.wienernetze.at/";
const CONFIG: &str = "https://smartmeter-web.wienernetze.at/assets/app-config.json";
const B2C: &str = "https://api.wstw.at/gateway/WN_SMART_METER_PORTAL_API_B2C/1.0/";
const B2B: &str = "https://api.wstw.at/gateway/WN_SMART_METER_PORTAL_API_B2B/1.0/";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WienerNetzeConfig {
    pub username: String,
    pub password: String,
    /// Metering point (AT001…); the first one of the account when empty.
    #[serde(default)]
    pub metering_point: Option<String>,
}

/// The latest reading of a `messwerte` answer: (Wh, feed-in).
pub fn latest(v: &Json) -> Option<(f64, bool)> {
    v.get("zaehlwerke")?
        .as_array()?
        .iter()
        .filter_map(|z| {
            let obis = z.get("obisCode").and_then(Json::as_str)?;
            let feed = match obis {
                "1-1:1.8.0" => false,
                "1-1:2.8.0" => true,
                _ => return None,
            };
            let scale = match z.get("einheit").and_then(Json::as_str) {
                Some(u) if u.eq_ignore_ascii_case("KWH") => 1000.0,
                _ => 1.0,
            };
            let last = z
                .get("messwerte")?
                .as_array()?
                .iter()
                .filter(|m| m.get("messwert").is_some_and(|x| x.is_number()))
                .max_by_key(|m| {
                    m.get("zeitBis")
                        .and_then(Json::as_str)
                        .unwrap_or_default()
                        .to_owned()
                })?;
            Some((last.get("messwert")?.as_f64()? * scale, feed))
        })
        .next()
}

pub struct WienerNetze {
    cfg: WienerNetzeConfig,
    point: Option<String>,
}

impl WienerNetze {
    pub fn new(cfg: WienerNetzeConfig) -> Self {
        Self { cfg, point: None }
    }

    async fn token(&self, s: &mut Session) -> Result<String> {
        let (verifier, challenge) = web::pkce();
        let mut auth = Url::parse(&format!("{AUTH}auth")).expect("url");
        auth.query_pairs_mut()
            .append_pair("client_id", "wn-smartmeter")
            .append_pair("redirect_uri", REDIRECT)
            .append_pair("response_mode", "fragment")
            .append_pair("response_type", "code")
            .append_pair("scope", "openid")
            .append_pair("nonce", "")
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        let land = s
            .follow(Request::get(auth.to_string()), |u| {
                u.as_str().starts_with(REDIRECT)
            })
            .await?;
        let page = land.response.text();
        let refused = || Error::Config("Wiener Netze refused the user name or password".into());
        let action = web::form(&page, "")
            .ok_or_else(|| Error::Protocol("Wiener Netze: no login form".into()))?
            .action;
        let mut f = web::Form {
            action,
            fields: Vec::new(),
        };
        f.set("username", self.cfg.username.trim());
        f.set("login", " ");
        let first = f.request(&land.url)?;
        let first_url = Url::parse(&first.url).map_err(|e| Error::Protocol(e.to_string()))?;
        let page2 = s.send(first).await?.text();
        let mut f2 = web::Form {
            action: web::form(&page2, "").ok_or_else(refused)?.action,
            fields: Vec::new(),
        };
        f2.set("username", self.cfg.username.trim());
        f2.set("password", &self.cfg.password);
        let r = s.send(f2.request(&first_url)?).await?;
        let loc = r.header("location").ok_or_else(refused)?;
        let code = Url::parse(loc)
            .ok()
            .and_then(|u| web::param(&u, "code"))
            .ok_or_else(refused)?;
        let t = s
            .send(Request::post(format!("{AUTH}token")).form(&[
                ("grant_type", "authorization_code"),
                ("client_id", "wn-smartmeter"),
                ("redirect_uri", REDIRECT),
                ("code", &code),
                ("code_verifier", &verifier),
            ]))
            .await?;
        t.check()?;
        let v: Json = t.json()?;
        v.get("access_token")
            .and_then(Json::as_str)
            .map(str::to_owned)
            .ok_or_else(|| Error::Protocol("Wiener Netze: no access token".into()))
    }

    async fn read(&mut self, cx: &DriverCx) -> Result<(f64, bool)> {
        let http: Arc<dyn openhems_http::Http> = cx.http.clone();
        let mut s = Session::new(http);
        let token = self.token(&mut s).await?;
        let cfg: Json = cx.http.send(Request::get(CONFIG).bearer(&token)).await?.json()?;
        let key = |k: &str| {
            cfg.get(k)
                .and_then(Json::as_str)
                .map(str::to_owned)
                .ok_or_else(|| Error::Protocol(format!("Wiener Netze: no {k}")))
        };
        let (b2c, b2b) = (key("b2cApiKey")?, key("b2bApiKey")?);
        let api = |base: &str, path: String, k: &str| {
            Request::get(format!("{base}{path}"))
                .bearer(&token)
                .header("X-Gateway-APIKey", k)
                .header("Accept", "application/json")
        };
        let contracts: Json = cx.http.send(api(B2C, "zaehlpunkte".into(), &b2c)).await?.json()?;
        let want = self.cfg.metering_point.clone().unwrap_or_default();
        let mut found = None;
        for c in contracts.as_array().into_iter().flatten() {
            let Some(partner) = c.get("geschaeftspartner").and_then(Json::as_str) else {
                continue;
            };
            for z in c
                .get("zaehlpunkte")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
            {
                let Some(n) = z.get("zaehlpunktnummer").and_then(Json::as_str) else {
                    continue;
                };
                if !want.trim().is_empty() && n != want.trim() {
                    continue;
                }
                let active = z.get("isActive").and_then(Json::as_bool).unwrap_or(true);
                if found.is_none() || active {
                    found = Some((partner.to_owned(), n.to_owned()));
                }
                if active {
                    break;
                }
            }
        }
        let (partner, point) =
            found.ok_or_else(|| Error::Config("no metering point in the Wiener Netze account".into()))?;
        self.point = Some(point.clone());
        let now = cx.now();
        let off = jiff::tz::TimeZone::system().to_offset(now).seconds();
        let day = |back: i64| {
            jiff::Timestamp::from_second(now.as_second() + i64::from(off) - back * 86400)
                .map(|t| t.strftime("%Y-%m-%d").to_string())
                .unwrap_or_default()
        };
        let path = format!(
            "zaehlpunkte/{partner}/{point}/messwerte?datumVon={}&datumBis={}&wertetyp=METER_READ",
            day(7),
            day(0)
        );
        let v: Json = cx.http.send(api(B2B, path, &b2b)).await?.json()?;
        latest(&v).ok_or_else(|| Error::Protocol("Wiener Netze: no meter reading yet".into()))
    }
}

#[async_trait]
impl Driver for WienerNetze {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Wiener Netze".into(),
            model: "Smart meter (portal)".into(),
            serial: self.point.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::EnergyOut),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(3600)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.read(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (wh, feed) = self.read(cx).await?;
        let ch = if feed {
            Channel::EnergyOut
        } else {
            Channel::EnergyIn
        };
        Ok(vec![ChannelUpdate::new(
            "meter",
            ch,
            Value::Energy(Energy::wh(wh)),
            cx.now(),
        )])
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn readings() {
        let v = json!({"zaehlpunkt": "AT1", "zaehlwerke": [{"obisCode": "1-1:1.8.0", "einheit": "WH",
        "messwerte": [
            {"messwert": 7256686, "zeitBis": "2024-11-12T23:00:00.000Z"},
            {"messwert": 7260000, "zeitBis": "2024-11-13T23:00:00.000Z"},
            {"messwert": null, "zeitBis": "2024-11-14T23:00:00.000Z"}
        ]}]});
        assert_eq!(latest(&v), Some((7_260_000.0, false)));
        let f = json!({"zaehlwerke": [{"obisCode": "1-1:2.8.0", "einheit": "KWH",
            "messwerte": [{"messwert": 12.5, "zeitBis": "2024-11-12T23:00:00.000Z"}]}]});
        assert_eq!(latest(&f), Some((12_500.0, true)));
    }
}
