//! Pool controllers on the Hayward / Sugar Valley Vistapool (Aquarite) cloud: the
//! filtration pump and the water temperature.
//!
//! Sign-in through Firebase (`identitytoolkit … accounts:signInWithPassword` with the app's
//! web key and its referrer) answers `idToken` and `localId`. The Firestore documents
//! `users/<localId>` (`pools[]`) and `pools/<id>` hold the controller state: `wifi`
//! (gateway), `main.temperature`, `filtration.status`. `POST https://europe-west1-
//! hayward-europe.cloudfunctions.net/sendPoolCommand` with `{gateway, poolId, operation: "WRP",
//! changes: "<the whole changed branch as JSON text>", source: "web"}` writes.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

const KEY: &str = "AIzaSyBLaxiyZ2nS1KgRBqWe-NY4EG7OzG5fKpE";
const REFERRER: &str = "https://hayward-europe.web.app/";
const FIRESTORE: &str =
    "https://firestore.googleapis.com/v1/projects/hayward-europe/databases/(default)/documents";
const COMMAND: &str = "https://europe-west1-hayward-europe.cloudfunctions.net/sendPoolCommand";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VistapoolConfig {
    pub email: String,
    pub password: String,
    /// Pool ID; the first pool of the account when empty.
    #[serde(default)]
    pub pool_id: Option<String>,
}

/// A Firestore REST value as plain JSON.
pub fn plain(v: &Json) -> Json {
    let Some(o) = v.as_object() else {
        return Json::Null;
    };
    if let Some(m) = o.get("mapValue") {
        return fields(m.get("fields").unwrap_or(&Json::Null));
    }
    if let Some(a) = o.get("arrayValue") {
        return Json::Array(
            a.get("values")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .map(plain)
                .collect(),
        );
    }
    if let Some(i) = o.get("integerValue") {
        return i
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .map_or_else(|| i.clone(), Json::from);
    }
    for k in ["stringValue", "doubleValue", "booleanValue", "timestampValue"] {
        if let Some(x) = o.get(k) {
            return x.clone();
        }
    }
    Json::Null
}

/// A Firestore `fields` object as plain JSON.
pub fn fields(f: &Json) -> Json {
    Json::Object(
        f.as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), plain(v)))
            .collect::<Map<String, Json>>(),
    )
}

fn number(v: Option<&Json>) -> Option<f64> {
    let v = v?;
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}

pub struct Vistapool {
    cfg: VistapoolConfig,
    token: String,
    user: String,
    pool: Option<String>,
    data: Json,
}

impl Vistapool {
    pub fn new(cfg: VistapoolConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
            user: String::new(),
            pool: None,
            data: Json::Null,
        }
    }

    async fn sign_in(&mut self, cx: &DriverCx) -> Result<()> {
        let r = cx
            .http
            .send(
                Request::post(format!(
                    "https://identitytoolkit.googleapis.com/v1/accounts:signInWithPassword?key={KEY}"
                ))
                .json(&json!({"email": self.cfg.email.trim(), "password": self.cfg.password, "returnSecureToken": true}))
                .header("Referer", REFERRER)
                .header("Origin", "https://hayward-europe.web.app"),
            )
            .await?;
        if r.status == 400 {
            return Err(Error::Config(
                "Vistapool refused the e-mail address or password".into(),
            ));
        }
        r.check()?;
        let v: Json = r.json()?;
        let get = |k: &str| v.get(k).and_then(Json::as_str).map(str::to_owned);
        self.token = get("idToken").ok_or_else(|| Error::Protocol("Vistapool: no token".into()))?;
        self.user = get("localId").unwrap_or_default();
        Ok(())
    }

    async fn document(&mut self, cx: &DriverCx, path: &str) -> Result<Json> {
        for attempt in 0..2 {
            if self.token.is_empty() || attempt == 1 {
                self.sign_in(cx).await?;
            }
            let r = cx
                .http
                .send(Request::get(format!("{FIRESTORE}/{path}")).bearer(&self.token))
                .await?;
            if r.status == 401 || r.status == 403 {
                continue;
            }
            r.check()?;
            let v: Json = r.json()?;
            return Ok(fields(v.get("fields").unwrap_or(&Json::Null)));
        }
        Err(Error::Config("Vistapool refused the session".into()))
    }

    async fn refresh(&mut self, cx: &DriverCx) -> Result<()> {
        if self.pool.is_none() {
            if self.token.is_empty() {
                self.sign_in(cx).await?;
            }
            let want = self.cfg.pool_id.clone().unwrap_or_default();
            let pool = if want.trim().is_empty() {
                let u = self.user.clone();
                let user = self.document(cx, &format!("users/{u}")).await?;
                user.get("pools")
                    .and_then(Json::as_array)
                    .and_then(|a| a.first())
                    .and_then(Json::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| Error::Config("no pool in the Vistapool account".into()))?
            } else {
                want.trim().to_owned()
            };
            self.pool = Some(pool);
        }
        let p = self.pool.clone().unwrap_or_default();
        self.data = self.document(cx, &format!("pools/{p}")).await?;
        Ok(())
    }
}

#[async_trait]
impl Driver for Vistapool {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Hayward".into(),
            model: "Pool controller (Vistapool)".into(),
            serial: self.pool.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "pump".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Temperature(TempRole::Pool)),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.refresh(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.refresh(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(s) = number(self.data.pointer("/filtration/status")) {
            out.push(ChannelUpdate::new(
                "pump",
                Channel::SwitchState,
                Value::Bool(s != 0.0),
                now,
            ));
        }
        if let Some(t) = number(self.data.pointer("/main/temperature")) {
            out.push(ChannelUpdate::new(
                "pump",
                Channel::Temperature(TempRole::Pool),
                Value::Temperature(Temperature::celsius(t)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        self.refresh(cx).await?;
        let mut branch = self
            .data
            .get("filtration")
            .cloned()
            .filter(Json::is_object)
            .ok_or_else(|| Error::Protocol("Vistapool: no filtration settings".into()))?;
        branch["status"] = json!(i32::from(v.as_bool().unwrap_or(false)));
        let body = json!({
            "gateway": self.data.get("wifi").cloned().unwrap_or(Json::Null),
            "poolId": self.pool.clone().unwrap_or_default(),
            "operation": "WRP",
            "changes": json!({"filtration": branch}).to_string(),
            "source": "web",
        });
        let r = cx
            .http
            .send(Request::post(COMMAND).json(&body).bearer(&self.token))
            .await?;
        r.check()?;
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
    fn firestore_values() {
        let f = json!({"wifi": {"stringValue": "GW1"},
            "main": {"mapValue": {"fields": {"temperature": {"doubleValue": 26.5}}}},
            "filtration": {"mapValue": {"fields": {"status": {"integerValue": "1"},
                "intel": {"mapValue": {"fields": {"time": {"integerValue": "300"}}}}}}},
            "pools": {"arrayValue": {"values": [{"stringValue": "p1"}]}}});
        let d = fields(&f);
        assert_eq!(d.pointer("/filtration/status"), Some(&json!(1)));
        assert_eq!(d.pointer("/main/temperature"), Some(&json!(26.5)));
        assert_eq!(d["pools"][0], json!("p1"));
    }
}
