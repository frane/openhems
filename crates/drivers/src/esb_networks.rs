//! ESB Networks smart meters (Ireland) through the customer portal: half-hourly values,
//! available after a delay. The portal limits sign-ins and may ask for a human check; this
//! driver signs in a few times a day only and reports when the portal stops it.
//!
//! `https://myaccount.esbnetworks.ie/` redirects to the Azure B2C page whose script holds
//! `var SETTINGS = {transId, csrf, …}`. `POST …/B2C_1A_signup_signin/SelfAsserted?tx&p` with
//! `signInName`, `password`, `request_type=RESPONSE` (header `x-csrf-token`), then `GET
//! …/api/CombinedSigninAndSignup/confirmed?rememberMe=false&csrf_token&tx&p` answers a form
//! `auto` (`state`, `client_info`, `code`) for the portal. With the portal cookies,
//! `GET /af/t` answers an anti-forgery `token` for `POST /energymanagement/api/consumption/
//! DownloadHdfPeriodic` (`{mprn, searchType: "intervalkw"}`, header `X-Xsrf-Token`), a CSV
//! with `Read Value` (mean kW over the half hour), `Read Type` (import or export) and
//! `Read Date and End Time` (`DD-MM-YYYY HH:MM`, local time).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use url::Url;

use crate::portal::{self, Interval};
use crate::vehicles::web::{self, Session};

const PORTAL: &str = "https://myaccount.esbnetworks.ie";
const B2C: &str =
    "https://login.esbnetworks.ie/esbntwkscustportalprdb2c01.onmicrosoft.com/B2C_1A_signup_signin";
const HISTORY: &str = "https://myaccount.esbnetworks.ie/energymanagement/historic-consumption";
const UA: &str = "Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:142.0) Gecko/20100101 Firefox/142.0";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EsbNetworksConfig {
    pub username: String,
    pub password: String,
    /// Meter Point Reference Number (MPRN).
    pub mprn: String,
}

/// A naive local date and time (`DD-MM-YYYY HH:MM` or ISO) as a timestamp, read in the
/// system's time zone.
pub fn local_time(text: &str) -> Option<Timestamp> {
    let t = text.trim();
    let iso = match t.as_bytes().get(2) {
        Some(b'-' | b'/') if t.len() >= 16 => {
            format!("{}-{}-{}T{}", &t[6..10], &t[3..5], &t[..2], &t[11..16])
        }
        _ => t.replacen(' ', "T", 1).chars().take(16).collect(),
    };
    let utc = portal::parse_time(&iso, "Z")?;
    let off = jiff::tz::TimeZone::system().to_offset(utc).seconds();
    Timestamp::from_second(utc.as_second() - i64::from(off)).ok()
}

/// Net half-hourly intervals (import minus export) of the CSV.
pub fn intervals(csv: &str) -> Vec<Interval> {
    let mut lines = csv.lines();
    let Some(head) = lines.next() else {
        return Vec::new();
    };
    let cols: Vec<String> = head
        .trim_start_matches('\u{feff}')
        .split(',')
        .map(|c| c.trim().to_ascii_lowercase())
        .collect();
    let find = |p: &str| cols.iter().position(|c| c.starts_with(p));
    let (Some(vi), Some(ti)) = (find("read value"), find("read date")) else {
        return Vec::new();
    };
    let kind = find("read type");
    let energy_header = cols[vi].contains("kwh");
    let mut net: BTreeMap<Timestamp, f64> = BTreeMap::new();
    for l in lines {
        let f: Vec<&str> = l.split(',').map(str::trim).collect();
        let (Some(v), Some(end)) = (
            f.get(vi).and_then(|v| v.parse::<f64>().ok()),
            f.get(ti).and_then(|t| local_time(t)),
        ) else {
            continue;
        };
        let export = kind
            .and_then(|k| f.get(k))
            .is_some_and(|k| k.to_ascii_lowercase().contains("export"));
        let kwh = if energy_header { v } else { v * 0.5 };
        let Ok(start) = end.checked_sub(jiff::SignedDuration::from_mins(30)) else {
            continue;
        };
        *net.entry(start).or_insert(0.0) += if export { -kwh } else { kwh };
    }
    net.into_iter()
        .map(|(start, kwh)| Interval {
            start,
            minutes: 30,
            kwh,
        })
        .collect()
}

pub struct EsbNetworks {
    cfg: EsbNetworksConfig,
    last: Option<Timestamp>,
}

impl EsbNetworks {
    pub fn new(cfg: EsbNetworksConfig) -> Self {
        Self { cfg, last: None }
    }

    async fn download(&self, cx: &DriverCx) -> Result<String> {
        let http: Arc<dyn openhems_http::Http> = cx.http.clone();
        let mut s = Session::new(http);
        s.user_agent = UA.into();
        let land = s.follow(Request::get(format!("{PORTAL}/")), |_| false).await?;
        let page = land.response.text();
        let settings = web::embedded_json(&page, "var SETTINGS =")
            .ok_or_else(|| Error::Protocol("ESB Networks: no sign-in page".into()))?;
        let field = |k: &str| {
            settings
                .get(k)
                .and_then(Json::as_str)
                .map(str::to_owned)
                .ok_or_else(|| Error::Protocol(format!("ESB Networks: no {k}")))
        };
        let (tx, csrf) = (field("transId")?, field("csrf")?);
        // The portal rejects sign-ins that come too fast.
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut u = Url::parse(&format!("{B2C}/SelfAsserted")).expect("url");
        u.query_pairs_mut()
            .append_pair("tx", &tx)
            .append_pair("p", "B2C_1A_signup_signin");
        let r = s
            .send(
                Request::post(u.to_string())
                    .form(&[
                        ("signInName", self.cfg.username.trim()),
                        ("password", &self.cfg.password),
                        ("request_type", "RESPONSE"),
                    ])
                    .header("x-csrf-token", &csrf)
                    .header("X-Requested-With", "XMLHttpRequest")
                    .header("Accept", "application/json, text/javascript, */*; q=0.01")
                    .header("Origin", "https://login.esbnetworks.ie"),
            )
            .await?;
        r.check()?;
        let v: Json = r.json().unwrap_or(Json::Null);
        if v.get("status").and_then(Json::as_str).is_some_and(|s| s != "200") {
            return Err(Error::Config(
                "ESB Networks refused the e-mail address or password".into(),
            ));
        }
        let mut u = Url::parse(&format!("{B2C}/api/CombinedSigninAndSignup/confirmed")).expect("url");
        u.query_pairs_mut()
            .append_pair("rememberMe", "false")
            .append_pair("csrf_token", &csrf)
            .append_pair("tx", &tx)
            .append_pair("p", "B2C_1A_signup_signin");
        let r = s.send(Request::get(u.to_string())).await?;
        r.check()?;
        let page = r.text();
        let auto = web::form(&page, "auto").ok_or_else(|| {
            Error::Connect("ESB Networks did not finish the sign-in (human check or sign-in limit)".into())
        })?;
        let mut f = web::Form {
            action: auto.action.clone(),
            fields: Vec::new(),
        };
        for k in ["state", "client_info", "code"] {
            let v = auto
                .get(k)
                .ok_or_else(|| Error::Protocol(format!("ESB Networks: no {k}")))?;
            f.set(k, v);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let req = f
            .request(&Url::parse(&format!("{B2C}/")).expect("url"))?
            .header("Origin", "https://login.esbnetworks.ie")
            .header("Referer", "https://login.esbnetworks.ie/");
        s.send(req).await?;
        s.follow(
            Request::get(PORTAL).header("Referer", "https://login.esbnetworks.ie/"),
            |_| false,
        )
        .await?;
        tokio::time::sleep(Duration::from_secs(3)).await;
        s.follow(
            Request::get(HISTORY).header("Referer", format!("{PORTAL}/")),
            |_| false,
        )
        .await?;
        let r = s
            .send(
                Request::get(format!("{PORTAL}/af/t"))
                    .header("Accept", "*/*")
                    .header("X-Returnurl", HISTORY)
                    .header("Referer", HISTORY),
            )
            .await?;
        r.check()?;
        let token = r
            .json::<Json>()
            .ok()
            .and_then(|v| v.get("token")?.as_str().map(str::to_owned))
            .ok_or_else(|| Error::Protocol("ESB Networks: no anti-forgery token".into()))?;
        let r = s
            .send(
                Request::post(format!(
                    "{PORTAL}/energymanagement/api/consumption/DownloadHdfPeriodic"
                ))
                .json(&json!({"mprn": self.cfg.mprn.trim(), "searchType": "intervalkw"}))
                .header("Accept", "*/*")
                .header("Referer", HISTORY)
                .header("X-Returnurl", HISTORY)
                .header("X-Xsrf-Token", &token)
                .header("Origin", PORTAL),
            )
            .await?;
        r.check()?;
        let csv = r.text();
        if !csv.trim_start_matches('\u{feff}').starts_with("MPRN") {
            return Err(Error::Protocol(
                "ESB Networks: the download is not a CSV of intervals".into(),
            ));
        }
        Ok(csv)
    }
}

#[async_trait]
impl Driver for EsbNetworks {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "ESB Networks".into(),
            model: "Smart meter (portal)".into(),
            serial: Some(self.cfg.mprn.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(8 * 3600)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let csv = self.download(cx).await?;
        Ok(portal::power_updates("meter", &intervals(&csv), &mut self.last))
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

    #[test]
    fn csv() {
        let c = "MPRN,Meter Serial Number,Read Value,Read Type,Read Date and End Time\n\
                 10001234567,123456,0.500,Active Import Interval (kW),01-01-2026 00:30\n\
                 10001234567,123456,0.250,Active Import Interval (kW),01-01-2026 01:00\n\
                 10001234567,123456,0.100,Active Export Interval (kW),01-01-2026 01:00\n";
        let iv = intervals(c);
        assert_eq!(iv.len(), 2);
        assert!((iv[0].kwh - 0.25).abs() < 1e-9);
        assert!((iv[1].kwh - 0.075).abs() < 1e-9);
        assert_eq!(iv[1].start.as_second() - iv[0].start.as_second(), 1800);
    }
}
