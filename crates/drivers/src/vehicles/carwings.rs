//! Nissan Leaf up to model year 2018 through the original NissanConnect EV service
//! (Carwings).
//!
//! Every request is a form post. The account password travels AES encrypted with a key
//! fixed in the app. The service answers with the last report of the car. When that
//! report is old, the car is asked for a fresh one and the answer is collected on a later
//! poll, because the car takes up to a few minutes to respond.

use aes::cipher::{BlockEncryptMut, KeyIvInit};
use async_trait::async_trait;
use base64::Engine;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use openhems_model::Control;

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const API: &str = "https://gdcportalgw.its-mo.com/api_v250205_NE/gdc/";
const INITIAL_APP: &str = "9s5rfKVuMrT03RtzajWNcA";
const KEY: &[u8; 32] = b"H9YsaE6mr3jBEsAaLC4EJRjn9VXEtTzV";
const IV: &[u8; 16] = b"xaX4ui2PLnwqcc74";
const AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/132.0.0.0 Safari/537.36";
/// A report older than this asks the car for a fresh one.
const STALE_S: i64 = 15 * 60;
/// How long a requested report is waited for.
const REFRESH_WAIT_S: i64 = 3 * 60;

/// The password as the service expects it.
pub fn encrypt_password(password: &str) -> String {
    let c = cbc::Encryptor::<aes::Aes256>::new(KEY.into(), IV.into());
    let out = c.encrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(password.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(out)
}

/// Region codes of the service: Europe, USA, Canada, Australia, Japan.
fn region(r: &str) -> &'static str {
    match r.trim().to_ascii_uppercase().as_str() {
        "NNA" | "US" | "USA" => "NNA",
        "NCI" | "CA" | "CANADA" => "NCI",
        "NMA" | "AU" | "AUSTRALIA" => "NMA",
        "NML" | "JP" | "JAPAN" => "NML",
        _ => "NE",
    }
}

/// Seconds since the epoch of a report time (the service writes several formats, in UTC).
pub fn report_time(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Ok(t) = s.parse::<jiff::Timestamp>() {
        return Some(t.as_second());
    }
    for f in [
        "%Y/%m/%d %H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%b %e, %Y %I:%M %p",
    ] {
        if let Ok(dt) = jiff::civil::DateTime::strptime(f, s) {
            return dt
                .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .ok()
                .map(|z| z.timestamp().as_second());
        }
    }
    None
}

pub fn parse_battery(r: &serde_json::Value) -> VehicleStatus {
    let b = at(r, "BatteryStatus");
    let soc = num(at(b, "SOC/Value")).filter(|x| *x > 0.0).or_else(|| {
        let cap = num(at(b, "BatteryCapacity"))?;
        let rem = num(at(b, "BatteryRemainingAmount"))?;
        (cap > 0.0).then(|| (rem / cap * 100.0).round())
    });
    let plugged = at(r, "PluginState").as_str().and_then(|p| match p {
        "CONNECTED" | "QC_CONNECTED" => Some(true),
        "NOT_CONNECTED" => Some(false),
        _ => None,
    });
    let charging = at(b, "BatteryChargingStatus").as_str().and_then(|c| match c {
        "NORMAL_CHARGING" | "RAPIDLY_CHARGING" => Some(true),
        "NOT_CHARGING" => Some(false),
        _ => None,
    });
    VehicleStatus {
        soc,
        range_km: num(at(r, "CruisingRangeAcOn")).map(|m| m / 1000.0),
        plugged,
        charging,
        ..Default::default()
    }
}

struct Login {
    vin: String,
    session: String,
    tz: String,
}

#[derive(Default)]
pub struct Carwings {
    login: Option<Login>,
    /// A fresh report the car was asked for, and when.
    pending: Option<(String, i64)>,
}

impl Carwings {
    async fn sign_in(&mut self, cx: &mut Cx<'_>) -> Result<()> {
        let pw = encrypt_password(&cx.cfg.password);
        let user = cx.cfg.user.clone();
        let reg = region(&cx.cfg.region);
        let v = self
            .raw(
                cx,
                "UserLoginRequest.php",
                &[
                    ("initial_app_str", INITIAL_APP),
                    ("UserId", &user),
                    ("Password", &pw),
                    ("RegionCode", reg),
                ],
            )
            .await?;
        let infos = [
            at(&v, "vehicleInfo"),
            at(&v, "vehicleInfoList/vehicleInfo"),
            at(&v, "CustomerInfo/VehicleInfo"),
            at(&v, "VehicleInfo"),
        ];
        let want = cx.cfg.vin.trim().to_ascii_uppercase();
        let car = infos
            .iter()
            .flat_map(|i| match i {
                serde_json::Value::Array(a) => a.iter().collect::<Vec<_>>(),
                serde_json::Value::Object(_) => vec![*i],
                _ => Vec::new(),
            })
            .find(|c| {
                want.is_empty()
                    || at(c, "vin")
                        .as_str()
                        .is_some_and(|x| x.eq_ignore_ascii_case(&want))
            })
            .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
        let vin = at(car, "vin").as_str().unwrap_or_default().to_owned();
        let session = at(car, "custom_sessionid")
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if vin.is_empty() || session.is_empty() {
            return Err(Error::Protocol("sign-in answer without vehicle session".into()));
        }
        let tz = at(&v, "CustomerInfo/Timezone")
            .as_str()
            .unwrap_or("UTC")
            .to_owned();
        tracing::debug!("carwings: signed in");
        self.login = Some(Login { vin, session, tz });
        Ok(())
    }

    /// One form post; the service reports its own status inside the body.
    async fn raw(
        &mut self,
        cx: &mut Cx<'_>,
        endpoint: &str,
        form: &[(&str, &str)],
    ) -> Result<serde_json::Value> {
        let r = cx
            .session
            .send(
                Request::post(format!("{API}{endpoint}"))
                    .form(form)
                    .header("User-Agent", AGENT)
                    .timeout(std::time::Duration::from_secs(90)),
            )
            .await?;
        if !r.is_success() {
            return Err(Error::Protocol(format!("{endpoint}: HTTP {}", r.status)));
        }
        let v: serde_json::Value =
            serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(format!("{endpoint}: {e}")))?;
        match num(at(&v, "status")).map(|s| s as i64) {
            Some(200) | None => Ok(v),
            Some(s @ (401 | 408)) => Err(Error::Device(format!("not signed in ({s})"))),
            Some(s) => Err(Error::Protocol(format!(
                "{endpoint}: status {s} {}",
                at(&v, "message").as_str().unwrap_or("")
            ))),
        }
    }

    /// A request with the vehicle session, signing in again once when it expired.
    async fn call(
        &mut self,
        cx: &mut Cx<'_>,
        endpoint: &str,
        extra: &[(&str, &str)],
    ) -> Result<serde_json::Value> {
        for attempt in 0..2 {
            if self.login.is_none() {
                self.sign_in(cx).await?;
            }
            let l = self.login.as_ref().expect("signed in");
            let (vin, sid, tz) = (l.vin.clone(), l.session.clone(), l.tz.clone());
            let reg = region(&cx.cfg.region);
            let mut form: Vec<(&str, &str)> = vec![
                ("RegionCode", reg),
                ("VIN", &vin),
                ("custom_sessionid", &sid),
                ("tz", &tz),
            ];
            form.extend_from_slice(extra);
            match self.raw(cx, endpoint, &form).await {
                Err(Error::Device(m)) if attempt == 0 && m.starts_with("not signed in") => {
                    self.login = None;
                }
                r => return r,
            }
        }
        Err(Error::Device("sign-in refused".into()))
    }

    /// Collects or asks for a fresh report from the car.
    async fn refresh(&mut self, cx: &mut Cx<'_>, reported: Option<i64>) -> Result<()> {
        if let Some((key, since)) = self.pending.clone() {
            let v = self
                .call(cx, "BatteryStatusCheckResultRequest.php", &[("resultKey", &key)])
                .await?;
            let done = num(at(&v, "responseFlag")) == Some(1.0);
            if done || cx.now - since > REFRESH_WAIT_S {
                if at(&v, "operationResult").as_str() == Some("ELECTRIC_WAVE_ABNORMAL") {
                    tracing::info!("carwings: the car did not answer the update request");
                }
                self.pending = None;
            }
            return Ok(());
        }
        if reported.is_some_and(|t| cx.now - t < STALE_S) {
            return Ok(());
        }
        let v = self.call(cx, "BatteryStatusCheckRequest.php", &[]).await?;
        if let Some(k) = at(&v, "resultKey").as_str().filter(|k| !k.is_empty()) {
            tracing::debug!("carwings: asked the car for a fresh report");
            self.pending = Some((k.to_owned(), cx.now));
        }
        Ok(())
    }
}

#[async_trait]
impl CloudVehicle for Carwings {
    fn vendor(&self) -> String {
        "Nissan".into()
    }

    fn model(&self) -> String {
        "Leaf".into()
    }

    fn controls(&self) -> Vec<Control> {
        vec![Control::Start]
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let v = self.call(cx, "BatteryStatusRecordsRequest.php", &[]).await?;
        let rec = at(&v, "BatteryStatusRecords");
        if !rec.is_object() {
            return Err(Error::Device("no battery report yet".into()));
        }
        let mut s = parse_battery(rec);
        let reported = at(rec, "NotificationDateAndTime").as_str().and_then(report_time);
        if let Err(e) = self.refresh(cx, reported).await {
            tracing::debug!(error = %e, "carwings: refresh");
        }
        if let Ok(c) = self.call(cx, "RemoteACRecordsRequest.php", &[]).await {
            s.climate = at(&c, "RemoteACRecords/RemoteACOperation")
                .as_str()
                .map(|o| o == "START");
        }
        Ok(s)
    }

    async fn charge(&mut self, cx: &mut Cx<'_>, on: bool) -> Result<()> {
        if !on {
            return Err(Error::Unsupported("the service cannot stop charging".into()));
        }
        let tz = self.login.as_ref().map_or("UTC".to_owned(), |l| l.tz.clone());
        let zone = jiff::tz::TimeZone::get(&tz).unwrap_or(jiff::tz::TimeZone::UTC);
        let today = jiff::Timestamp::from_second(cx.now)
            .map_err(|e| Error::Protocol(e.to_string()))?
            .to_zoned_datetime(zone)
            .strftime("%Y-%m-%d")
            .to_string();
        self.call(cx, "BatteryRemoteChargingRequest.php", &[("ExecuteTime", &today)])
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_and_password() {
        let r = serde_json::json!({
            "BatteryStatus": {"BatteryChargingStatus": "NORMAL_CHARGING", "BatteryCapacity": "240",
                "BatteryRemainingAmount": "180", "SOC": {"Value": "0"}},
            "PluginState": "CONNECTED", "CruisingRangeAcOn": "112000",
            "NotificationDateAndTime": "2026/12/01 09:30"});
        let s = parse_battery(&r);
        assert_eq!(
            (s.soc, s.range_km, s.plugged, s.charging),
            (Some(75.0), Some(112.0), Some(true), Some(true))
        );
        assert_eq!(report_time("2026/12/01 09:30"), Some(1_796_117_400));
        assert_eq!(report_time("2026-12-01T09:30:00Z"), Some(1_796_117_400));
        assert_eq!(report_time("Dec  1, 2026 09:30 AM"), Some(1_796_117_400));
        assert_eq!(encrypt_password("secret"), "WmH6ILXzxE6aTqtZ4//2kA==");
        assert_eq!(region("de"), "NE");
        assert_eq!(region("usa"), "NNA");
    }
}
