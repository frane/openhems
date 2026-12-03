//! Energa Operator smart meters (Poland) through the Mój Licznik service: meter readings
//! and hourly values, the latter available after a delay.
//!
//! `GET https://api-mojlicznik.energa-operator.pl/dp/apihelper/SessionStatus` opens a
//! cookie session; `GET …/apihelper/UserLogin?clientOS=ios&notifyService=APNs&username&
//! password&token=<installation token>` answers `success` and possibly a `token` that later
//! requests carry as a parameter. `GET …/resources/user/data` lists `response.meterPoints[]`
//! (`id`, `dev` serial, `agreementPoints[].code` PPE, `lastMeasurements[]` with `zone` "A+",
//! "A-" or "A+ strefa 1" … and `value` in kWh, `meterObjects[].obis`). `GET …/resources/
//! mchart?meterPoint&type=DAY&meterObject=<obis>&mainChartDate=<ms>` answers
//! `response.mainChart[]` with `tm` (ms) and `zones[]` (kWh per hour).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Energy;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::portal::{self, Interval};
use crate::vehicles::web::Session;

const BASE: &str = "https://api-mojlicznik.energa-operator.pl/dp";
const UA: &str = "Energa/3.1.2 (pl.energa-operator.mojlicznik; build:1; iOS 16.6.1) Alamofire/5.6.4";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnergaConfig {
    pub username: String,
    pub password: String,
    /// PPE code or meter serial number; the first meter of the account when empty.
    #[serde(default)]
    pub metering_point: Option<String>,
}

/// A meter point: (id, serial, PPE, import kWh, export kWh, import OBIS, export OBIS).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Point {
    pub id: String,
    pub serial: String,
    pub ppe: String,
    pub import_kwh: Option<f64>,
    pub export_kwh: Option<f64>,
    pub obis_import: Option<String>,
    pub obis_export: Option<String>,
}

fn text(v: &Json) -> Option<String> {
    match v {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The meter points of a `user/data` answer.
pub fn points(v: &Json) -> Vec<Point> {
    let r = v.get("response").unwrap_or(&Json::Null);
    r.get("meterPoints")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .map(|mp| {
            let mut p = Point {
                id: mp.get("id").and_then(text).unwrap_or_default(),
                serial: mp.get("dev").and_then(text).unwrap_or_default(),
                ppe: mp
                    .get("agreementPoints")
                    .and_then(Json::as_array)
                    .into_iter()
                    .flatten()
                    .find_map(|a| a.get("code").and_then(text))
                    .unwrap_or_default(),
                ..Point::default()
            };
            for m in mp
                .get("lastMeasurements")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
            {
                let zone = m.get("zone").and_then(Json::as_str).unwrap_or_default();
                let Some(val) = m
                    .get("value")
                    .and_then(|x| x.as_f64().or_else(|| x.as_str()?.parse().ok()))
                else {
                    continue;
                };
                let slot = if zone.contains("A+") {
                    &mut p.import_kwh
                } else if zone.contains("A-") {
                    &mut p.export_kwh
                } else {
                    continue;
                };
                *slot = Some(slot.unwrap_or(0.0) + val);
            }
            for o in mp
                .get("meterObjects")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
            {
                let obis = o.get("obis").and_then(Json::as_str).unwrap_or_default();
                if obis.starts_with("1-0:1.8.0") {
                    p.obis_import = Some(obis.to_owned());
                } else if obis.starts_with("1-0:2.8.0") {
                    p.obis_export = Some(obis.to_owned());
                }
            }
            p
        })
        .collect()
}

/// Hourly values of an `mchart` answer: start (ms) → kWh (all zones).
pub fn chart(v: &Json) -> BTreeMap<i64, f64> {
    v.pointer("/response/mainChart")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let tm = p
                .get("tm")
                .and_then(|t| t.as_i64().or_else(|| t.as_str()?.parse().ok()))?;
            let zones = p.get("zones")?.as_array()?;
            if zones.iter().all(Json::is_null) {
                return None;
            }
            Some((tm, zones.iter().filter_map(Json::as_f64).sum()))
        })
        .collect()
}

pub struct Energa {
    cfg: EnergaConfig,
    state_file: PathBuf,
    point: Option<Point>,
    last: Option<Timestamp>,
}

impl Energa {
    pub fn new(cfg: EnergaConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = cfg
            .username
            .trim()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        Self {
            state_file: state_dir
                .unwrap_or_else(|| PathBuf::from("."))
                .join(format!("energa-{tag}.json")),
            cfg,
            point: None,
            last: None,
        }
    }

    /// The installation token the service expects with every sign-in, kept across restarts.
    fn installation_token(&self) -> String {
        if let Some(t) = std::fs::read(&self.state_file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Json>(&b).ok())
            .and_then(|v| v.get("token")?.as_str().map(str::to_owned))
        {
            return t;
        }
        let t = format!("{:032x}{:032x}", rand::random::<u128>(), rand::random::<u128>());
        if let Some(d) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if std::fs::write(&self.state_file, json!({"token": t}).to_string()).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.state_file, std::fs::Permissions::from_mode(0o600));
            }
        }
        t
    }

    async fn get(
        s: &mut Session,
        path: &str,
        params: &[(&str, &str)],
        token: &Option<String>,
    ) -> Result<Json> {
        let mut u = url::Url::parse(&format!("{BASE}{path}")).expect("url");
        {
            let mut q = u.query_pairs_mut();
            for (k, v) in params {
                q.append_pair(k, v);
            }
            if let Some(t) = token {
                q.append_pair("token", t);
            }
        }
        let r = s
            .send(
                Request::get(u.to_string())
                    .header("User-Agent", UA)
                    .header("Accept", "application/json")
                    .header("Accept-Language", "pl-PL;q=1.0, en-PL;q=0.9"),
            )
            .await?;
        if r.status == 401 || r.status == 403 {
            return Err(Error::Config("Energa refused the session".into()));
        }
        r.check()?;
        Ok(r.json()?)
    }

    async fn read(&mut self, cx: &DriverCx) -> Result<(Point, BTreeMap<i64, f64>)> {
        let http: Arc<dyn openhems_http::Http> = cx.http.clone();
        let mut s = Session::new(http);
        Self::get(&mut s, "/apihelper/SessionStatus", &[], &None).await?;
        let dt = self.installation_token();
        let login = Self::get(
            &mut s,
            "/apihelper/UserLogin",
            &[
                ("clientOS", "ios"),
                ("notifyService", "APNs"),
                ("username", self.cfg.username.trim()),
                ("password", &self.cfg.password),
                ("token", &dt),
            ],
            &None,
        )
        .await?;
        if login.get("success").and_then(Json::as_bool) != Some(true) {
            return Err(Error::Config("Energa refused the user name or password".into()));
        }
        let token = login
            .get("token")
            .or_else(|| login.pointer("/response/token"))
            .and_then(Json::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let data = Self::get(&mut s, "/resources/user/data", &[], &token).await?;
        let want = self.cfg.metering_point.clone().unwrap_or_default();
        let want = want.trim();
        let p = points(&data)
            .into_iter()
            .find(|p| want.is_empty() || p.ppe == want || p.serial == want || p.id == want)
            .ok_or_else(|| Error::Config("no meter in the Energa account".into()))?;
        self.point = Some(p.clone());
        // Net hourly values of yesterday and today.
        let mut net: BTreeMap<i64, f64> = BTreeMap::new();
        let now = cx.now();
        let off = i64::from(jiff::tz::TimeZone::system().to_offset(now).seconds());
        let midnight = (now.as_second() + off).div_euclid(86_400) * 86_400 - off;
        for day in [midnight - 86_400, midnight] {
            let ms = (day * 1000).to_string();
            for (obis, sign) in [(&p.obis_import, 1.0), (&p.obis_export, -1.0)] {
                let Some(o) = obis else { continue };
                let v = Self::get(
                    &mut s,
                    "/resources/mchart",
                    &[
                        ("meterPoint", &p.id),
                        ("type", "DAY"),
                        ("meterObject", o),
                        ("mainChartDate", &ms),
                    ],
                    &token,
                )
                .await?;
                for (tm, kwh) in chart(&v) {
                    *net.entry(tm).or_insert(0.0) += sign * kwh;
                }
            }
        }
        Ok((p, net))
    }
}

#[async_trait]
impl Driver for Energa {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Energa Operator".into(),
            model: "Smart meter (Mój Licznik)".into(),
            serial: self.point.as_ref().map(|p| p.serial.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::EnergyOut),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(3600)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (p, net) = self.read(cx).await?;
        let iv: Vec<Interval> = net
            .iter()
            .filter_map(|(tm, kwh)| {
                Some(Interval {
                    start: Timestamp::from_millisecond(*tm).ok()?,
                    minutes: 60,
                    kwh: *kwh,
                })
            })
            .collect();
        // The current hour is still filling up.
        let done: Vec<Interval> = iv
            .into_iter()
            .filter(|i| i.start.as_second() + 3600 <= cx.now().as_second())
            .collect();
        let mut out = portal::power_updates("meter", &done, &mut self.last);
        let now = cx.now();
        if let Some(k) = p.import_kwh {
            out.push(ChannelUpdate::new(
                "meter",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(k * 1000.0)),
                now,
            ));
        }
        if let Some(k) = p.export_kwh {
            out.push(ChannelUpdate::new(
                "meter",
                Channel::EnergyOut,
                Value::Energy(Energy::wh(k * 1000.0)),
                now,
            ));
        }
        Ok(out)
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
    fn answers() {
        let d = json!({"response": {"meterPoints": [{"id": 123, "dev": "30132815",
            "agreementPoints": [{"code": "PL0037"}],
            "lastMeasurements": [{"zone": "A+ strefa 1", "value": 100.5}, {"zone": "A+ strefa 2", "value": 50.0},
                {"zone": "A-", "value": 20.25}],
            "meterObjects": [{"obis": "1-0:1.8.0*255"}, {"obis": "1-0:2.8.0*255"}]}]}});
        let p = &points(&d)[0];
        assert_eq!(p.id, "123");
        assert_eq!(p.import_kwh, Some(150.5));
        assert_eq!(p.export_kwh, Some(20.25));
        assert_eq!(p.obis_export.as_deref(), Some("1-0:2.8.0*255"));
        let c = json!({"response": {"mainChart": [{"tm": "1700000000000", "zones": [0.4, 0.1]},
            {"tm": 1700003600000i64, "zones": [null]}]}});
        assert_eq!(
            chart(&c).into_iter().collect::<Vec<_>>(),
            vec![(1_700_000_000_000, 0.5)]
        );
    }
}
