//! Briggs & Stratton standby generators through EnergyTrak (Firebase / Firestore,
//! project `bns-coreiot-prod`).
//!
//! Sign-in by e-mail link: the EnergyTrak app or website sends a link holding `apiKey`
//! and `oobCode` (possibly inside a nested `continueUrl` or `link`); `POST
//! https://identitytoolkit.googleapis.com/v1/accounts:signInWithEmailLink?key=<apiKey>`
//! (`{email, oobCode}`) answers `refreshToken`; `POST
//! https://securetoken.googleapis.com/v1/token?key=<apiKey>` (form `grant_type=
//! refresh_token`) answers `id_token` (and possibly a new `refresh_token`).
//!
//! Firestore REST (`.../databases/(default)/documents`, `Authorization: Bearer <id
//! token>`): `site` lists the sites; a site's `devices` names its device documents in
//! `device`. The generator document (`deviceType` "generator" or an ID ending in
//! `-generator`) carries `details.rawState` (JSON, possibly as a string):
//! `Event.EquipmentEventData.LoadTotalPower` (W) and the times in
//! `Event.MessageEventData` (`ActualDate`, `ActualDateUTC`, `Created`; the newest
//! counts). The snapshot is a batch upload: older than 15 minutes, it is not reported.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use sha2::Digest;
use std::path::PathBuf;

const FIRESTORE: &str =
    "https://firestore.googleapis.com/v1/projects/bns-coreiot-prod/databases/(default)/documents";
const STALE_SECONDS: i64 = 15 * 60;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnergytrakConfig {
    pub email: String,
    /// `{"api_key", "refresh_token"}` from the sign-in.
    #[serde(default)]
    pub credentials: String,
    #[serde(default)]
    pub site_id: Option<String>,
}

/// (`apiKey`, `oobCode`) from a sign-in link.
pub fn parse_link(link: &str) -> Option<(String, String)> {
    let mut todo = vec![link.trim().to_owned()];
    let mut seen = 0;
    while let Some(cur) = todo.pop() {
        seen += 1;
        if seen > 8 {
            break;
        }
        let Ok(u) = url::Url::parse(&cur) else { continue };
        let q: Vec<(String, String)> = u
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let get = |k: &str| q.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        if let (Some(a), Some(o)) = (get("apiKey"), get("oobCode")) {
            return Some((a, o));
        }
        for k in ["continueUrl", "link", "url"] {
            if let Some(v) = get(k) {
                todo.push(v);
            }
        }
    }
    None
}

/// Signs in with the link from the e-mail; returns the credentials.
pub async fn sign_in(http: &dyn Http, email: &str, link: &str) -> Result<String> {
    let (key, code) = parse_link(link)
        .ok_or_else(|| Error::Config("paste the whole sign-in link from the e-mail".into()))?;
    let r = http
        .send(
            Request::post(format!(
                "https://identitytoolkit.googleapis.com/v1/accounts:signInWithEmailLink?key={key}"
            ))
            .json(&json!({"email": email.trim(), "oobCode": code})),
        )
        .await?;
    let v: Json = r.json()?;
    let refresh = v
        .get("refreshToken")
        .and_then(Json::as_str)
        .ok_or_else(|| Error::Config("the sign-in link has expired or was used already".into()))?;
    Ok(json!({"api_key": key, "refresh_token": refresh}).to_string())
}

/// Unwraps a Firestore typed value.
pub fn plain(v: &Json) -> Json {
    let Some((k, x)) = v.as_object().and_then(|m| m.iter().next()) else {
        return Json::Null;
    };
    match k.as_str() {
        "integerValue" => x
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .map(Json::from)
            .unwrap_or(Json::Null),
        "doubleValue" => x.clone(),
        "mapValue" => Json::Object(
            x.get("fields")
                .and_then(Json::as_object)
                .map(|f| f.iter().map(|(k, v)| (k.clone(), plain(v))).collect())
                .unwrap_or_else(Map::new),
        ),
        "arrayValue" => Json::Array(
            x.get("values")
                .and_then(Json::as_array)
                .map(|a| a.iter().map(plain).collect())
                .unwrap_or_default(),
        ),
        "nullValue" => Json::Null,
        _ => x.clone(),
    }
}

fn fields(doc: &Json) -> Json {
    plain(&json!({"mapValue": {"fields": doc.get("fields").cloned().unwrap_or(json!({}))}}))
}

/// A value by a dotted path, keys matched exactly or else ignoring case.
fn find<'a>(root: &'a Json, path: &str) -> Option<&'a Json> {
    let mut cur = root;
    for part in path.split('.') {
        let m = cur.as_object()?;
        cur = m.get(part).or_else(|| {
            m.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(part))
                .map(|(_, v)| v)
        })?;
    }
    Some(cur)
}

fn number(v: &Json) -> Option<f64> {
    if let Some(n) = v.as_f64() {
        return Some(n);
    }
    let s: String = v
        .as_str()?
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    s.parse().ok()
}

fn time(v: &Json) -> Option<i64> {
    let s = v.as_str()?.trim().replace(' ', "T");
    if s.len() < 19 {
        return None;
    }
    let with_zone = if s.ends_with('Z') || s[10..].contains(['+', '-']) {
        s
    } else {
        format!("{s}Z")
    };
    with_zone.parse::<jiff::Timestamp>().ok().map(|t| t.as_second())
}

/// Generator output (W) and the time of the snapshot from a device document.
pub fn generator(doc: &Json) -> Option<(Option<f64>, Option<i64>)> {
    let root = fields(doc);
    let id = doc.get("name").and_then(Json::as_str).unwrap_or_default();
    let kind = root.get("deviceType").and_then(Json::as_str).unwrap_or_default();
    if !kind.eq_ignore_ascii_case("generator") && !id.to_ascii_lowercase().ends_with("-generator") {
        return None;
    }
    let raw = find(&root, "details.rawState")
        .or_else(|| root.get("rawState"))
        .cloned()
        .unwrap_or(Json::Null);
    let raw = match raw {
        Json::String(s) => serde_json::from_str(&s).unwrap_or(Json::Null),
        x => x,
    };
    let power = find(&raw, "Event.EquipmentEventData.LoadTotalPower").and_then(number);
    let ts = ["ActualDate", "ActualDateUTC", "Created"]
        .iter()
        .filter_map(|k| find(&raw, &format!("Event.MessageEventData.{k}")).and_then(time))
        .max();
    Some((power, ts))
}

pub struct Energytrak {
    cfg: EnergytrakConfig,
    state_file: PathBuf,
    api_key: String,
    refresh: String,
    id_token: String,
    until: i64,
    devices: Vec<String>,
}

impl Energytrak {
    pub fn new(cfg: EnergytrakConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = sha2::Sha256::digest(cfg.credentials.as_bytes())[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let state_file = state_dir
            .unwrap_or_else(|| PathBuf::from("."))
            .join(format!("energytrak-{tag}.json"));
        Self {
            cfg,
            state_file,
            api_key: String::new(),
            refresh: String::new(),
            id_token: String::new(),
            until: 0,
            devices: Vec::new(),
        }
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        let now = cx.now().as_second();
        if !self.id_token.is_empty() && now < self.until - 120 {
            return Ok(self.id_token.clone());
        }
        if self.refresh.is_empty() {
            let c: Json = serde_json::from_str(self.cfg.credentials.trim())
                .map_err(|_| Error::Config("sign in to EnergyTrak in the app first".into()))?;
            let get = |v: &Json, k: &str| v.get(k).and_then(Json::as_str).unwrap_or_default().to_owned();
            self.api_key = get(&c, "api_key");
            self.refresh = std::fs::read(&self.state_file)
                .ok()
                .and_then(|b| serde_json::from_slice::<Json>(&b).ok())
                .map(|v| get(&v, "refresh_token"))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| get(&c, "refresh_token"));
        }
        let r = cx
            .http
            .send(
                Request::post(format!(
                    "https://securetoken.googleapis.com/v1/token?key={}",
                    self.api_key
                ))
                .form(&[("grant_type", "refresh_token"), ("refresh_token", &self.refresh)]),
            )
            .await?;
        if r.status >= 400 {
            return Err(Error::Config(
                "EnergyTrak sign-in ended: sign in again in the app".into(),
            ));
        }
        let v: Json = r.json()?;
        let s = |k: &str| v.get(k).and_then(Json::as_str).map(str::to_owned);
        self.id_token = s("id_token")
            .or_else(|| s("idToken"))
            .ok_or_else(|| Error::Protocol("EnergyTrak: no token".into()))?;
        if let Some(t) = s("refresh_token").filter(|t| *t != self.refresh) {
            self.refresh = t;
            if let Some(d) = self.state_file.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if std::fs::write(
                &self.state_file,
                json!({"refresh_token": self.refresh}).to_string(),
            )
            .is_ok()
            {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&self.state_file, std::fs::Permissions::from_mode(0o600));
                }
            }
        }
        let life = v
            .get("expires_in")
            .and_then(|x| x.as_str().and_then(|s| s.parse().ok()).or(x.as_i64()))
            .unwrap_or(3600);
        self.until = now + life;
        Ok(self.id_token.clone())
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        let t = self.token(cx).await?;
        let r = cx
            .http
            .send(Request::get(format!("{FIRESTORE}/{path}")).bearer(&t))
            .await?;
        if r.status == 401 || r.status == 403 {
            self.id_token.clear();
        }
        r.check()?;
        Ok(r.json()?)
    }

    async fn find_devices(&mut self, cx: &DriverCx) -> Result<()> {
        if !self.devices.is_empty() {
            return Ok(());
        }
        let site = match self.cfg.site_id.clone().filter(|s| !s.trim().is_empty()) {
            Some(s) => s.trim().to_owned(),
            None => self
                .get(cx, "site?pageSize=300")
                .await?
                .pointer("/documents/0/name")
                .and_then(Json::as_str)
                .and_then(|n| n.rsplit('/').next())
                .ok_or_else(|| Error::Config("no site in the EnergyTrak account".into()))?
                .to_owned(),
        };
        let doc = self.get(cx, &format!("site/{site}")).await?;
        self.devices = doc
            .pointer("/fields/devices/arrayValue/values")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(|e| {
                e.get("stringValue")
                    .or_else(|| e.get("referenceValue"))
                    .and_then(Json::as_str)
            })
            .filter_map(|s| s.rsplit('/').next().map(str::to_owned))
            .collect();
        if self.devices.is_empty() {
            return Err(Error::Config("no device linked to the EnergyTrak site".into()));
        }
        Ok(())
    }
}

#[async_trait]
impl Driver for Energytrak {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Briggs & Stratton".into(),
            model: "Standby generator (EnergyTrak)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "generator".into(),
                kind: AssetKind::Meter,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.find_devices(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.find_devices(cx).await?;
        let now = cx.now();
        let mut best: Option<(i64, f64)> = None;
        for d in self.devices.clone() {
            let doc = self.get(cx, &format!("device/{d}")).await?;
            if let Some((Some(w), Some(ts))) = generator(&doc)
                && best.is_none_or(|(t, _)| ts > t)
            {
                best = Some((ts, w));
            }
        }
        Ok(match best {
            Some((ts, w)) if now.as_second() - ts <= STALE_SECONDS => vec![ChannelUpdate::new(
                "generator",
                Channel::Power,
                Value::Power(Power::watts(-w.abs())),
                now,
            )],
            _ => Vec::new(),
        })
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
    fn link_and_document() {
        let l = "https://x.page.link/?link=https%3A%2F%2Fapp.example%2F__%2Fauth%2Faction%3FapiKey%3DAK%26oobCode%3DOC%26mode%3DsignIn";
        assert_eq!(parse_link(l), Some(("AK".into(), "OC".into())));
        let raw = r#"{"Event":{"EquipmentEventData":{"LoadTotalPower":"7400 W"},"MessageEventData":{"ActualDate":"2026-12-01 10:00:00","Created":"2026-05-01T00:00:00Z"}}}"#;
        let doc = json!({"name": "p/x/device/abc-generator", "fields": {
            "details": {"mapValue": {"fields": {"rawState": {"stringValue": raw}}}}}});
        let (w, ts) = generator(&doc).unwrap();
        assert_eq!(w, Some(7400.0));
        assert_eq!(
            ts,
            Some(
                "2026-12-01T10:00:00Z"
                    .parse::<jiff::Timestamp>()
                    .unwrap()
                    .as_second()
            )
        );
        assert!(generator(&json!({"name": "a-grid", "fields": {}})).is_none());
    }
}
