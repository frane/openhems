//! Pentair Intellipool pool controllers (INTP-1010B).
//!
//! Values come from the installer API `https://api.domotique-piscine.eu/api/install/
//! <installation>/probes?key=<API key>`: `values[] {typeInfo, value, unit}` with
//! `WATER_TEMP`, `AIR_TEMP`, `OMEOTECH_FLAG_FILTRATION` and `OMEOTECH_FLAG_HEATING`.
//!
//! Filtration is switched through `https://www.intellipool.eu` with the web app's sign-in:
//! `POST /pool/poolLogin/login` (form `login`, `pass`) sets the session cookie, the
//! landing page names the pool in `displaySummary('<serial>')`. `GET /pool/ajaxCommands/get?
//! serial=` answers `<datas>` with the command fields; `POST /pool/ajaxCommands/save` takes
//! `serial` and the fields `filtration` (1 on, 2 off, 0 automatic), `lighting`, `type_aux1`,
//! `heating_regulation`, `ph_regulation`, `orp_regulation` and `aux1_2p` / `aux1_3p`
//! (`aux1`, by `type_aux1`) with only the changed one different.

use std::sync::Arc;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::vehicles::web::Session;

const OFFICIAL: &str = "https://api.domotique-piscine.eu";
const CLOUD: &str = "https://www.intellipool.eu";
const SAVE_FIELDS: [&str; 6] = [
    "filtration",
    "lighting",
    "type_aux1",
    "heating_regulation",
    "ph_regulation",
    "orp_regulation",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IntellipoolConfig {
    pub api_key: String,
    pub installation_id: String,
    /// intellipool.eu sign-in, for switching the filtration.
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

/// Probe values by `typeInfo`.
pub fn probes(v: &Json) -> Vec<(String, String)> {
    v.get("values")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let k = i.get("typeInfo")?.as_str()?.to_owned();
            let v = match i.get("value")? {
                Json::String(s) => s.trim().to_owned(),
                other => other.to_string(),
            };
            Some((k, v))
        })
        .collect()
}

/// The leading number of a text such as "26.5 °C".
fn number(s: &str) -> Option<f64> {
    let t: String = s
        .trim()
        .replace(',', ".")
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    t.parse().ok()
}

fn flag(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

/// Direct children of `<datas>` as (tag, text).
pub fn datas(xml: &str) -> Vec<(String, String)> {
    let body = xml
        .find("<datas")
        .and_then(|i| {
            let s = i + xml[i..].find('>')? + 1;
            let e = s + xml[s..].find("</datas>")?;
            Some(&xml[s..e])
        })
        .unwrap_or(xml);
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.find('<') {
        rest = &rest[i + 1..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[..end];
        if tag.is_empty() || !tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let after = &rest[end + 1..];
        let close = format!("</{tag}>");
        if let Some(c) = after.find(&close)
            && !after[..c].contains('<')
        {
            out.push((tag.to_owned(), after[..c].trim().to_owned()));
            rest = &after[c + close.len()..];
        }
    }
    out
}

/// The save body after setting `field` to `value`.
pub fn save_body(
    serial: &str,
    state: &[(String, String)],
    field: &str,
    value: &str,
) -> Vec<(String, String)> {
    let get = |k: &str| {
        if k == field {
            return Some(value.to_owned());
        }
        state.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
    };
    let mut out = vec![("serial".to_owned(), serial.to_owned())];
    for f in SAVE_FIELDS {
        if let Some(v) = get(f) {
            out.push((f.to_owned(), v));
        }
    }
    if let Some(v) = get("aux1") {
        let three = get("type_aux1").is_some_and(|t| t != "0");
        out.push((if three { "aux1_3p" } else { "aux1_2p" }.to_owned(), v));
    }
    out
}

pub struct Intellipool {
    cfg: IntellipoolConfig,
    web: Option<(Session, String)>,
}

impl Intellipool {
    pub fn new(cfg: IntellipoolConfig) -> Self {
        Self { cfg, web: None }
    }

    async fn sign_in(&mut self, cx: &DriverCx) -> Result<()> {
        let (Some(u), Some(p)) = (
            self.cfg.username.clone().filter(|u| !u.trim().is_empty()),
            self.cfg.password.clone().filter(|p| !p.is_empty()),
        ) else {
            return Err(Error::Config("switching needs the intellipool.eu sign-in".into()));
        };
        let http: Arc<dyn openhems_http::Http> = cx.http.clone();
        let mut s = Session::new(http);
        let land = s
            .follow(
                Request::post(format!("{CLOUD}/pool/poolLogin/login"))
                    .form(&[("login", u.trim()), ("pass", &p)]),
                |_| false,
            )
            .await?;
        let mut body = land.response.text();
        if body.contains("poolLogin/login") && body.contains("name=\"pass\"") {
            return Err(Error::Config("intellipool.eu refused the sign-in".into()));
        }
        let find = |b: &str| {
            let i = b.find("displaySummary(")? + 15;
            let r = b[i..].trim_start_matches(['\'', '"']);
            let n: String = r.chars().take_while(char::is_ascii_digit).collect();
            (!n.is_empty()).then_some(n)
        };
        if find(&body).is_none() {
            body = s
                .follow(Request::get(format!("{CLOUD}/pool/poolList/group")), |_| false)
                .await?
                .response
                .text();
        }
        let serial =
            find(&body).ok_or_else(|| Error::Config("no pool in the intellipool.eu account".into()))?;
        self.web = Some((s, serial));
        Ok(())
    }

    async fn filtration(&mut self, cx: &DriverCx, on: bool) -> Result<()> {
        for attempt in 0..2 {
            if self.web.is_none() || attempt == 1 {
                self.sign_in(cx).await?;
            }
            let (s, serial) = self.web.as_mut().expect("signed in");
            let serial = serial.clone();
            let r = s
                .send(
                    Request::get(format!("{CLOUD}/pool/ajaxCommands/get"))
                        .query(&[("serial", serial.as_str())]),
                )
                .await?;
            let text = r.text();
            if !text.contains("<datas") {
                continue;
            }
            let body = save_body(&serial, &datas(&text), "filtration", if on { "1" } else { "2" });
            let pairs: Vec<(&str, &str)> = body.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let r = s
                .send(Request::post(format!("{CLOUD}/pool/ajaxCommands/save")).form(&pairs))
                .await?;
            let t = r.text();
            if t.contains("poolLogin/login") && !t.contains("Command was sent") {
                continue;
            }
            r.check()?;
            return Ok(());
        }
        Err(Error::Config("intellipool.eu refused the session".into()))
    }
}

#[async_trait]
impl Driver for Intellipool {
    fn describe(&self) -> DeviceDescription {
        let mut capabilities = vec![
            Capability::Reads(Channel::Active),
            Capability::Reads(Channel::Temperature(TempRole::Pool)),
            Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
        ];
        if self.cfg.username.as_deref().is_some_and(|u| !u.trim().is_empty()) {
            capabilities.push(Capability::Accepts(Control::Switch));
        }
        DeviceDescription {
            vendor: "Pentair".into(),
            model: "Intellipool".into(),
            serial: Some(self.cfg.installation_id.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "pool".into(),
                kind: AssetKind::Load,
                capabilities,
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.poll(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = cx
            .http
            .send(
                Request::get(format!(
                    "{OFFICIAL}/api/install/{}/probes",
                    self.cfg.installation_id.trim()
                ))
                .query(&[("key", self.cfg.api_key.trim())]),
            )
            .await?;
        if [400, 401, 403].contains(&r.status) {
            return Err(Error::Config("the pool API refused the key".into()));
        }
        r.check()?;
        let v: Json = r.json()?;
        if v.get("status").and_then(Json::as_str) == Some("error") {
            return Err(Error::Config("the pool API refused the key".into()));
        }
        let p = probes(&v);
        let get = |k: &str| p.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(on) = get("OMEOTECH_FLAG_FILTRATION").and_then(flag) {
            out.push(ChannelUpdate::new("pool", Channel::Active, Value::Bool(on), now));
        }
        for (k, role) in [("WATER_TEMP", TempRole::Pool), ("AIR_TEMP", TempRole::Outdoor)] {
            if let Some(t) = get(k).and_then(number) {
                out.push(ChannelUpdate::new(
                    "pool",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let Control::Switch = c else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        self.filtration(cx, v.as_bool().unwrap_or(false)).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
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
    fn values_and_form() {
        let v = json!({"values": [{"typeInfo": "WATER_TEMP", "value": "26.5", "unit": "°C"},
            {"typeInfo": "OMEOTECH_FLAG_FILTRATION", "value": "1"}]});
        let p = probes(&v);
        assert_eq!(number(&p[0].1), Some(26.5));
        assert_eq!(flag(&p[1].1), Some(true));
        let x = "<?xml version=\"1.0\"?><datas><filtration>0</filtration><lighting>2</lighting><type_aux1>0</type_aux1><aux1>2</aux1></datas>";
        let d = datas(x);
        assert_eq!(d.len(), 4);
        let b = save_body("123", &d, "filtration", "1");
        assert_eq!(
            b,
            vec![
                ("serial".into(), "123".into()),
                ("filtration".into(), "1".into()),
                ("lighting".into(), "2".into()),
                ("type_aux1".into(), "0".into()),
                ("aux1_2p".into(), "2".into()),
            ]
        );
    }
}
