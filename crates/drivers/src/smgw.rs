//! Smart meter gateways (German SMGW) through their HAN interface: HTTPS with the gateway's
//! own certificate and HTTP digest authentication with the HAN user the meter operator
//! issues. The gateways publish the meter counters (OBIS 1.8.0 import, 2.8.0 export) and,
//! where the meter operator configures it, the power (16.7.0). How often they change is
//! set by the gateway's tariff use case (TAF 6/7: every 15 minutes or once a day).
//!
//! - Theben Conexa: `POST /smgw/m2m/<gateway id>.sm/json` with JSON methods `user-info`
//!   (usage points), `usage-point-info` (scaler and unit per channel) and `readings`
//!   (`last-reading`). The digest has to use MD5.
//! - EMH CASA: `GET /json/metering/origin/` lists the meters,
//!   `/json/metering/origin/<meter>/extended` gives `values` with `logical_name`, `value`
//!   and `scaler`.
//! - PPC: `/cgi-bin/hanservice.cgi`, a session cookie from the first GET, then form
//!   actions `meterform` (meters) and `showMeterProfile` (an HTML table, energy in kWh).
//!
//! Raw values times ten to the power of the scaler are Wh and W.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Client, Http, Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmgwVendor {
    Theben,
    Emh,
    Ppc,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SmgwConfig {
    pub vendor: SmgwVendor,
    pub host: String,
    pub username: String,
    pub password: String,
    /// Theben: the gateway id in the HAN address (`…/smgw/m2m/<id>.sm/json`).
    #[serde(default)]
    pub gateway_id: String,
    /// EMH: the meter to read; the first one when empty.
    #[serde(default)]
    pub meter_id: String,
}

pub struct Smgw {
    cfg: SmgwConfig,
    http: Client,
    cookie: Option<String>,
    /// Theben: scaler per OBIS code of the usage point.
    scalers: Vec<(String, i32)>,
}

/// Group C, D and E of an OBIS code in hex (`0100010800ff`, optionally followed by
/// `.<meter>.sm`) or in the usual notation (`1-0:1.8.0`).
pub fn obis(s: &str) -> Option<(u8, u8, u8)> {
    let s = s.trim();
    let hex = s.split('.').next().unwrap_or(s);
    if hex.len() == 12 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        let b = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        return Some((b(4)?, b(6)?, b(8)?));
    }
    let rest = s.split_once(':').map_or(s, |(_, r)| r);
    let mut p = rest.split(['.', '*']).map(|x| x.trim().parse::<u8>().ok());
    Some((p.next()??, p.next()??, p.next()??))
}

/// Channel updates from (OBIS, value in Wh or W) pairs.
pub fn updates(v: &[(String, f64)], now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let get = |c: u8, d: u8| {
        v.iter()
            .find(|(o, _)| obis(o).is_some_and(|x| x == (c, d, 0)))
            .map(|(_, x)| *x)
    };
    let mut out = Vec::new();
    let mut push = |c: Channel, val: Value| out.push(ChannelUpdate::new("meter", c, val, now));
    if let Some(e) = get(1, 8) {
        push(Channel::EnergyIn, Value::Energy(Energy::wh(e)));
    }
    if let Some(e) = get(2, 8) {
        push(Channel::EnergyOut, Value::Energy(Energy::wh(e)));
    }
    let power = get(16, 7).or_else(|| match (get(1, 7), get(2, 7)) {
        (None, None) => None,
        (i, o) => Some(i.unwrap_or(0.0) - o.unwrap_or(0.0)),
    });
    if let Some(w) = power {
        push(Channel::Power, Value::Power(Power::watts(w)));
    }
    out
}

fn scaled(value: &Json, scaler: i32) -> Option<f64> {
    let x = match value {
        Json::String(s) => s.trim().parse::<f64>().ok()?,
        Json::Number(n) => n.as_f64()?,
        _ => return None,
    };
    Some(x * 10f64.powi(scaler))
}

fn int(v: &Json) -> i32 {
    match v {
        Json::String(s) => s.trim().parse().unwrap_or(0),
        Json::Number(n) => n.as_i64().unwrap_or(0) as i32,
        _ => 0,
    }
}

/// EMH: values of an `extended` reading.
pub fn emh_values(d: &Json) -> Vec<(String, f64)> {
    d.get("values")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let o = v.get("logical_name")?.as_str()?;
            Some((
                o.to_owned(),
                scaled(v.get("value")?, int(v.get("scaler").unwrap_or(&Json::Null)))?,
            ))
        })
        .collect()
}

/// Theben: values of a `readings` answer, with the scalers of the usage point.
pub fn theben_values(d: &Json, scalers: &[(String, i32)]) -> Vec<(String, f64)> {
    d.pointer("/readings/channels")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let o = c.get("obis")?.as_str()?;
            let key = obis(o)?;
            let sc = scalers
                .iter()
                .find(|(s, _)| obis(s) == Some(key))
                .map_or(0, |(_, x)| *x);
            Some((o.to_owned(), scaled(c.pointer("/readings/0/value")?, sc)?))
        })
        .collect()
}

/// PPC: OBIS and value cells of the meter value table (energy in kWh, power in W).
pub fn ppc_values(html: &str) -> Vec<(String, f64)> {
    let cell = |row: &str, id: &str| -> Option<String> {
        let i = row.find(&format!("id=\"{id}\""))?;
        let rest = &row[i..];
        let start = rest.find('>')? + 1;
        let end = rest[start..].find('<')?;
        Some(rest[start..start + end].trim().to_owned())
    };
    html.split("<tr")
        .filter_map(|row| {
            let o = cell(row, "table_metervalues_col_obis")?;
            let v: f64 = cell(row, "table_metervalues_col_wert")?.parse().ok()?;
            let (c, d, _) = obis(&o)?;
            let v = if d == 8 && (c == 1 || c == 2) {
                v * 1000.0
            } else {
                v
            };
            Some((o, v))
        })
        .collect()
}

/// PPC: the first meter id in the meter form.
pub fn ppc_meter(html: &str) -> Option<String> {
    let sel = &html[html.find("meterform_select_meter")?..];
    let v = &sel[sel.find("value=\"")? + 7..];
    Some(v[..v.find('"')?].to_owned())
}

impl Smgw {
    pub fn new(cfg: SmgwConfig) -> Self {
        Self {
            cfg,
            http: Client::insecure_local(),
            cookie: None,
            scalers: Vec::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        let h = self.cfg.host.trim_end_matches('/');
        if h.starts_with("http") {
            format!("{h}{path}")
        } else {
            format!("https://{h}{path}")
        }
    }

    /// A request with digest authentication (and the session cookie, if any).
    async fn send(&self, make: impl Fn() -> Request) -> Result<Response> {
        let with_cookie = |r: Request| match &self.cookie {
            Some(c) => r.header("Cookie", c.clone()),
            None => r,
        };
        let first = self.http.send(with_cookie(make())).await?;
        if first.status != 401 {
            return Ok(first);
        }
        let mut c = first
            .header("www-authenticate")
            .and_then(openhems_driver::digest::parse)
            .ok_or_else(|| Error::Device("no digest challenge".into()))?;
        if self.cfg.vendor == SmgwVendor::Theben {
            c.algorithm = "MD5".into();
        }
        let req = make();
        let method = format!("{:?}", req.method).to_uppercase();
        let path = req.url.split_once("://").map_or(req.url.as_str(), |(_, r)| r);
        let path = path.find('/').map_or("/", |i| &path[i..]).to_owned();
        let cnonce = format!("{:016x}", jiff::Timestamp::now().as_nanosecond() as u64);
        let auth = openhems_driver::digest::authorization(
            &c,
            &method,
            &path,
            &self.cfg.username,
            &self.cfg.password,
            &cnonce,
        );
        let r = self
            .http
            .send(with_cookie(req.header("Authorization", auth)))
            .await?;
        if r.status == 401 {
            return Err(Error::Device(
                "smart meter gateway: HAN user or password not accepted".into(),
            ));
        }
        Ok(r)
    }

    async fn theben(&self, body: Json) -> Result<Json> {
        let url = self.url(&format!("/smgw/m2m/{}.sm/json", self.cfg.gateway_id));
        let r = self.send(|| Request::post(url.clone()).json(&body)).await?;
        r.check()?;
        Ok(r.json()?)
    }

    async fn read_theben(&mut self) -> Result<Vec<(String, f64)>> {
        let info = self.theben(json!({"method": "user-info"})).await?;
        let points: Vec<&Json> = info
            .pointer("/user-info/usage-points")
            .and_then(Json::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let running = |p: &Json| p.get("taf-state").and_then(Json::as_str) == Some("running");
        let point = points
            .iter()
            .find(|p| running(p) && p.get("taf-number").and_then(Json::as_str) == Some("7"))
            .or_else(|| points.iter().find(|p| running(p)))
            .and_then(|p| p.get("usage-point-id").and_then(Json::as_str))
            .ok_or_else(|| Error::Protocol("no running usage point".into()))?
            .to_owned();
        if self.scalers.is_empty() {
            let i = self
                .theben(json!({"method": "usage-point-info", "usage-point-id": point, "database": "origin"}))
                .await?;
            self.scalers = i
                .pointer("/usage-point-info/databases")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .flat_map(|d| d.get("channels").and_then(Json::as_array).into_iter().flatten())
                .filter_map(|c| Some((c.get("obis")?.as_str()?.to_owned(), int(c.get("scaler")?))))
                .collect();
        }
        let r = self
            .theben(json!({"method": "readings", "database": "origin", "usage-point-id": point, "last-reading": "true"}))
            .await?;
        Ok(theben_values(&r, &self.scalers))
    }

    async fn read_emh(&mut self) -> Result<Vec<(String, f64)>> {
        if self.cfg.meter_id.is_empty() {
            let url = self.url("/json/metering/origin/");
            let r = self.send(|| Request::get(url.clone())).await?;
            r.check()?;
            let ids: Vec<String> = r.json()?;
            self.cfg.meter_id = ids
                .into_iter()
                .next()
                .ok_or_else(|| Error::Protocol("no meter on the gateway".into()))?;
        }
        let url = self.url(&format!("/json/metering/origin/{}/extended", self.cfg.meter_id));
        let r = self.send(|| Request::get(url.clone())).await?;
        r.check()?;
        Ok(emh_values(&r.json()?))
    }

    async fn read_ppc(&mut self) -> Result<Vec<(String, f64)>> {
        let url = self.url("/cgi-bin/hanservice.cgi");
        self.cookie = None;
        let r = self.send(|| Request::get(url.clone())).await?;
        let c = r
            .header("set-cookie")
            .and_then(|c| c.split(';').next())
            .filter(|c| c.starts_with("session="))
            .ok_or_else(|| Error::Device("no session from the gateway".into()))?
            .to_owned();
        self.cookie = Some(c);
        let form = |action: &str, extra: Option<(&'static str, String)>| {
            let url = url.clone();
            let action = action.to_owned();
            move || {
                let mut pairs = vec![("action", action.clone())];
                if let Some((k, v)) = &extra {
                    pairs.push((k, v.clone()));
                }
                let p: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
                Request::post(url.clone()).form(&p)
            }
        };
        let meters = self.send(form("meterform", None)).await?;
        let mid =
            ppc_meter(&meters.text()).ok_or_else(|| Error::Protocol("no meter on the gateway".into()))?;
        let page = self.send(form("showMeterProfile", Some(("mid", mid)))).await?;
        let out = ppc_values(&page.text());
        let _ = self.send(form("logout", None)).await;
        self.cookie = None;
        Ok(out)
    }
}

#[async_trait]
impl Driver for Smgw {
    fn describe(&self) -> DeviceDescription {
        let vendor = match self.cfg.vendor {
            SmgwVendor::Theben => "Theben",
            SmgwVendor::Emh => "EMH",
            SmgwVendor::Ppc => "PPC",
        };
        DeviceDescription {
            vendor: vendor.into(),
            model: "Smart meter gateway (HAN)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::EnergyOut),
                    Capability::Reads(Channel::Power),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = match self.cfg.vendor {
            SmgwVendor::Theben => self.read_theben().await?,
            SmgwVendor::Emh => self.read_emh().await?,
            SmgwVendor::Ppc => self.read_ppc().await?,
        };
        if v.is_empty() {
            return Err(Error::Protocol("no meter values".into()));
        }
        Ok(updates(&v, cx.now()))
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        _value: &Value,
    ) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{control}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_emh() {
        let d = json!({"values": [
            {"logical_name": "0100010800ff.1EMH0012345678.sm", "scaler": -1, "unit": 30, "value": "12345678"},
            {"logical_name": "0100020800ff.1EMH0012345678.sm", "scaler": -1, "unit": 30, "value": "9876543"},
            {"logical_name": "0100100700ff.1EMH0012345678.sm", "scaler": 0, "unit": 27, "value": "500"},
            {"logical_name": "short", "scaler": 0, "value": "1"}
        ]});
        let u = updates(&emh_values(&d), jiff::Timestamp::UNIX_EPOCH);
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::EnergyIn && x.value == Value::Energy(Energy::wh(1_234_567.8)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(500.0)))
        );
    }

    #[test]
    fn reads_theben() {
        let d = json!({"readings": {"channels": [
            {"obis": "0100010800ff", "readings": [{"value": "12345678", "capture-time": "x"}]},
            {"obis": "0100020800ff", "readings": [{"value": "87654321", "capture-time": "x"}]}
        ]}});
        let s = vec![("0100010800ff".to_owned(), -1), ("0100020800ff".to_owned(), -1)];
        let v = theben_values(&d, &s);
        assert_eq!(v[0].1, 1_234_567.8);
        assert_eq!(v[1].1, 8_765_432.1);
    }

    #[test]
    fn reads_ppc() {
        let html = r#"<select id="meterform_select_meter"><option value="abc123">Meter</option></select>
        <table id="metervalue"><tr><td id="table_metervalues_col_timestamp">2026-01-01 00:00:00</td>
        <td id="table_metervalues_col_wert">724.9204</td><td id="table_metervalues_col_obis">1-0:1.8.0</td></tr>
        <tr><td id="table_metervalues_col_wert">812.5</td><td id="table_metervalues_col_obis">1-0:16.7.0</td></tr></table>"#;
        assert_eq!(ppc_meter(html).as_deref(), Some("abc123"));
        let v = ppc_values(html);
        assert_eq!(v[0].1, 724_920.4);
        assert_eq!(v[1].1, 812.5);
        assert_eq!(obis("1-0:1.8.0*255"), Some((1, 8, 0)));
    }
}
