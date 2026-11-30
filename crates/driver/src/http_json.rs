//! Generic HTTP/JSON driver driven by a declarative profile: reads are JSON pointers into
//! responses of GET requests; controls are URL (and body) templates.

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_http::{Method, Request};
use openhems_model::{ApplyOutcome, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};

use crate::profile::{ProfileAsset, channel_value};
use crate::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome};

fn one() -> f64 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonRead {
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(flatten)]
    pub channel: Channel,
    /// Path relative to the base URL.
    pub path: String,
    /// JSON pointer (RFC 6901) into the response.
    pub pointer: String,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub negate: bool,
    #[serde(default)]
    pub true_when: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonControl {
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(flatten)]
    pub control: Control,
    #[serde(default = "get")]
    pub method: String,
    /// Path template: `{value}` (scaled number), `{bool}` (true/false), `{int}`, `{onoff}`.
    pub path: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    /// Read-back location after writing.
    #[serde(default)]
    pub read_back: Option<(String, String)>,
    #[serde(default)]
    pub tolerance: f64,
    #[serde(default)]
    pub release: Option<f64>,
}

fn get() -> String {
    "GET".into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HttpProfile {
    pub id: String,
    pub vendor: String,
    pub model: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "five", with = "openhems_model::asset::humantime_secs")]
    pub poll: core::time::Duration,
    pub assets: Vec<ProfileAsset>,
    #[serde(default)]
    pub read: Vec<JsonRead>,
    #[serde(default)]
    pub control: Vec<JsonControl>,
    /// Extra headers (e.g. API keys) with `{secret}` replaced from configuration.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

fn five() -> core::time::Duration {
    core::time::Duration::from_secs(5)
}

impl HttpProfile {
    pub fn parse(s: &str) -> Result<Self> {
        toml::from_str(s).map_err(|e| Error::Config(e.to_string()))
    }
}

pub struct HttpDriver {
    pub profile: HttpProfile,
    base: String,
    auth: Option<(String, String)>,
    secret: Option<String>,
}

impl HttpDriver {
    pub fn new(
        profile: HttpProfile,
        base: &str,
        auth: Option<(String, String)>,
        secret: Option<String>,
    ) -> Self {
        Self {
            profile,
            base: base.trim_end_matches('/').to_owned(),
            auth,
            secret,
        }
    }

    fn asset_of(&self, k: &Option<String>) -> String {
        k.clone().unwrap_or_else(|| self.profile.assets[0].key.clone())
    }

    fn request(&self, method: &str, path: &str) -> Request {
        let url = format!("{}{}", self.base, path);
        let mut r = match method.to_ascii_uppercase().as_str() {
            "POST" => Request::post(url),
            "PUT" => Request::put(url),
            _ => Request::get(url),
        };
        if let Some((u, p)) = &self.auth {
            r = r.basic(u, p);
        }
        for (k, v) in &self.profile.headers {
            r = r.header(k, v.replace("{secret}", self.secret.as_deref().unwrap_or("")));
        }
        r
    }

    async fn fetch(&self, cx: &DriverCx, path: &str) -> Result<serde_json::Value> {
        let resp = cx.http.send(self.request("GET", path)).await?;
        resp.json().map_err(Error::from)
    }
}

pub fn pointer_number(v: &serde_json::Value, pointer: &str) -> Option<f64> {
    let x = v.pointer(pointer)?;
    x.as_f64()
        .or_else(|| x.as_bool().map(|b| f64::from(u8::from(b))))
        .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
}

pub fn fill(template: &str, x: f64) -> String {
    template
        .replace("{value}", &format!("{x}"))
        .replace("{int}", &format!("{}", x.round() as i64))
        .replace("{bool}", if x != 0.0 { "true" } else { "false" })
        .replace("{onoff}", if x != 0.0 { "on" } else { "off" })
        .replace("{ONOFF}", if x != 0.0 { "ON" } else { "OFF" })
}

#[async_trait]
impl Driver for HttpDriver {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: self.profile.vendor.clone(),
            model: self.profile.model.clone(),
            serial: None,
            firmware: None,
            assets: self
                .profile
                .assets
                .iter()
                .map(|a| AssetDescription {
                    key: a.key.clone(),
                    kind: a.kind,
                    capabilities: self
                        .profile
                        .read
                        .iter()
                        .filter(|r| self.asset_of(&r.asset) == a.key)
                        .map(|r| Capability::Reads(r.channel))
                        .chain(
                            self.profile
                                .control
                                .iter()
                                .filter(|c| self.asset_of(&c.asset) == a.key)
                                .map(|c| Capability::Accepts(c.control)),
                        )
                        .collect(),
                })
                .collect(),
        }
    }

    fn poll_interval(&self) -> core::time::Duration {
        self.profile.poll
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        // Reachability check with the first read path.
        if let Some(r) = self.profile.read.first() {
            self.fetch(cx, &r.path.clone()).await?;
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut cache: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        let mut out = Vec::new();
        for r in self.profile.read.clone() {
            if !cache.contains_key(&r.path) {
                let v = self.fetch(cx, &r.path).await?;
                cache.insert(r.path.clone(), v);
            }
            let Some(mut x) = pointer_number(&cache[&r.path], &r.pointer) else {
                continue;
            };
            x *= r.scale;
            if r.negate {
                x = -x;
            }
            let fake = crate::profile::Read {
                asset: None,
                channel: r.channel,
                reg: crate::profile::Register {
                    table: crate::modbus::Table::Holding,
                    address: 0,
                    ty: crate::codec::RegType::U16,
                    word_order: None,
                    write: None,
                },
                scale: 1.0,
                offset: 0.0,
                negate: false,
                true_when: r.true_when.clone(),
                labels: Default::default(),
                true_when_text: Vec::new(),
                max_raw: None,
                every: None,
                firmware_min: None,
                firmware_max: None,
                add: false,
                sign_from: None,
            };
            out.push(ChannelUpdate::new(
                self.asset_of(&r.asset),
                r.channel,
                channel_value(r.channel, x, Some(&fake)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let def = self
            .profile
            .control
            .iter()
            .find(|c| c.control == control && self.asset_of(&c.asset) == asset)
            .cloned()
            .ok_or_else(|| Error::Unsupported(format!("{asset}: {control}")))?;
        let mut x = value
            .as_f64()
            .ok_or_else(|| Error::Unsupported(format!("value {value}")))?;
        if let Some(m) = def.min {
            x = x.max(m);
        }
        if let Some(m) = def.max {
            x = x.min(m);
        }
        let raw = x / def.scale;
        let mut req = self.request(&def.method, &fill(&def.path, raw));
        if let Some(b) = &def.body {
            req.body = Some(fill(b, raw).into_bytes());
            req = req.header("Content-Type", "application/json");
        }
        let resp = cx.http.send(req).await?;
        resp.check()?;
        let rb = match &def.read_back {
            Some((path, ptr)) => {
                let v = self.fetch(cx, path).await?;
                pointer_number(&v, ptr).map(|r| match value {
                    Value::Bool(_) => Value::Bool(r != 0.0),
                    _ => Value::Number(r * def.scale),
                })
            }
            None => None,
        };
        let want = match value {
            Value::Bool(_) => value.clone(),
            _ => Value::Number(x),
        };
        Ok(outcome(&want, rb, def.tolerance.max(def.scale.abs() / 2.0)))
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        for def in self.profile.control.clone() {
            if let Some(v) = def.release {
                let req = self.request(&def.method, &fill(&def.path, v / def.scale));
                cx.http.send(req).await?.check()?;
            }
        }
        Ok(())
    }
}

/// HTTP method helper for drivers that need one.
pub fn method(m: &str) -> Method {
    match m.to_ascii_uppercase().as_str() {
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "PATCH" => Method::Patch,
        "DELETE" => Method::Delete,
        _ => Method::Get,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_http::{Response, ScriptedHttp};
    use std::sync::Arc;

    const P: &str = r#"
id = "test-relay"
vendor = "Test"
model = "Relay"
[[assets]]
key = "relay"
kind = "load"
[[read]]
channel = "power"
path = "/rpc/Switch.GetStatus?id=0"
pointer = "/apower"
[[read]]
channel = "switch_state"
path = "/rpc/Switch.GetStatus?id=0"
pointer = "/output"
[[control]]
control = "switch"
path = "/rpc/Switch.Set?id=0&on={bool}"
read_back = ["/rpc/Switch.GetStatus?id=0", "/output"]
release = 0
"#;

    #[tokio::test]
    async fn reads_and_switches() {
        let http = Arc::new(ScriptedHttp::new());
        http.on(
            "GetStatus",
            Response::ok(r#"{"id":0,"output":false,"apower":0.0}"#),
        );
        http.on("Switch.Set", Response::ok(r#"{"was_on":false}"#));
        http.on(
            "GetStatus",
            Response::ok(r#"{"id":0,"output":true,"apower":812.5}"#),
        );
        struct C;
        impl crate::Clock for C {
            fn now(&self) -> jiff::Timestamp {
                "2026-11-30T10:00:00Z".parse().unwrap()
            }
        }
        let cx = DriverCx::new(Arc::new(C), http.clone());
        let mut d = HttpDriver::new(HttpProfile::parse(P).unwrap(), "http://192.0.2.5/", None, None);
        let u = d.poll(&cx).await.unwrap();
        assert_eq!(u.len(), 2);
        assert_eq!(u[1].value, Value::Bool(false));
        let o = d
            .apply(&cx, "relay", Control::Switch, &Value::Bool(true))
            .await
            .unwrap();
        assert!(o.is_applied(), "{o:?}");
        let sent = http.sent();
        assert_eq!(sent.len(), 3, "one GET for both reads");
        assert_eq!(sent[1].url, "http://192.0.2.5/rpc/Switch.Set?id=0&on=true");
    }
}
