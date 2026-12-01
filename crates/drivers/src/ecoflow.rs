//! EcoFlow PowerOcean and Stream through the EcoFlow developer API (access and secret key
//! from the EcoFlow developer console).
//!
//! Requests are signed: the parameters, flattened (`params.quotas[0]=…`, nested keys with
//! dots) and sorted, then `accessKey`, `nonce` and `timestamp`, joined with `&`, hashed
//! with HMAC-SHA256 under the secret key; the hex digest goes in the `sign` header with
//! the other three. Values: POST `/iot-open/sign/device/quota` with the quota names; the
//! Stream's backup reserve: PUT the same path with `cmdId` 17, `cmdFunc` 254 and
//! `cfgBackupReverseSoc` (at least 3 above the discharge limit `cmsMinDsgSoc`).

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::Sha256;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EcoFlowConfig {
    pub access_key: String,
    pub secret_key: String,
    pub serial: String,
    /// "powerocean" or "stream".
    #[serde(default = "stream")]
    pub kind: String,
    /// "auto", "europe" or "america".
    #[serde(default = "auto")]
    pub region: String,
    #[serde(default = "min_soc")]
    pub min_soc: f64,
    #[serde(default = "max_soc")]
    pub max_soc: f64,
}

fn stream() -> String {
    "stream".into()
}
fn auto() -> String {
    "auto".into()
}
fn min_soc() -> f64 {
    10.0
}
fn max_soc() -> f64 {
    100.0
}

/// Quota names (grid, PV, battery power, state of charge) of a device family.
fn keys(kind: &str) -> [&'static str; 4] {
    if kind.eq_ignore_ascii_case("powerocean") {
        ["sysGridPwr", "mpptPwr", "bpPwr", "bpSoc"]
    } else {
        ["powGetSysGrid", "powGetPvSum", "powGetBpCms", "cmsBattSoc"]
    }
}

fn flatten(prefix: &str, v: &Json, out: &mut Vec<String>) {
    match v {
        Json::Object(m) => {
            for (k, x) in m {
                let p = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&p, x, out);
            }
        }
        Json::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                flatten(&format!("{prefix}[{i}]"), x, out);
            }
        }
        Json::String(s) => out.push(format!("{prefix}={s}")),
        Json::Null => {}
        x => out.push(format!("{prefix}={x}")),
    }
}

/// The text that is signed for a request body.
pub fn sign_text(body: &Json, access: &str, nonce: &str, ts: &str) -> String {
    let mut parts = Vec::new();
    flatten("", body, &mut parts);
    parts.sort();
    let tail = format!("accessKey={access}&nonce={nonce}&timestamp={ts}");
    if parts.is_empty() {
        tail
    } else {
        format!("{}&{tail}", parts.join("&"))
    }
}

pub fn sign(text: &str, secret: &str) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).expect("any key length");
    m.update(text.as_bytes());
    m.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub struct EcoFlow {
    cfg: EcoFlowConfig,
}

impl EcoFlow {
    pub fn new(cfg: EcoFlowConfig) -> Self {
        Self { cfg }
    }

    fn base(&self) -> &'static str {
        match self.cfg.region.as_str() {
            "europe" => "https://api-e.ecoflow.com",
            "america" => "https://api-a.ecoflow.com",
            _ => "https://api.ecoflow.com",
        }
    }

    async fn call(&self, cx: &DriverCx, put: bool, body: Json) -> Result<Json> {
        let nonce = format!("{:06}", rand::random::<u32>() % 1_000_000);
        let ts = cx.now().as_millisecond().to_string();
        let text = sign_text(&body, &self.cfg.access_key, &nonce, &ts);
        let url = format!("{}/iot-open/sign/device/quota", self.base());
        let mut req = if put {
            Request::put(url)
        } else {
            Request::post(url)
        };
        req = req
            .header("Content-Type", "application/json;charset=UTF-8")
            .header("accessKey", &self.cfg.access_key)
            .header("nonce", &nonce)
            .header("timestamp", &ts)
            .header("sign", sign(&text, &self.cfg.secret_key));
        req.body = Some(body.to_string().into_bytes());
        let r = cx.http.send(req).await?;
        r.check()?;
        let v: Json = r.json().map_err(Error::from)?;
        if v.get("code").and_then(Json::as_str) != Some("0") {
            return Err(Error::Device(format!(
                "EcoFlow {}: {}",
                v.get("code").and_then(Json::as_str).unwrap_or("?"),
                v.get("message").and_then(Json::as_str).unwrap_or("")
            )));
        }
        Ok(v)
    }

    async fn quotas(&self, cx: &DriverCx, names: &[&str]) -> Result<Json> {
        let v = self
            .call(
                cx,
                false,
                json!({"sn": self.cfg.serial, "params": {"quotas": names}}),
            )
            .await?;
        Ok(v.get("data").cloned().unwrap_or(Json::Null))
    }

    fn stream(&self) -> bool {
        !self.cfg.kind.eq_ignore_ascii_case("powerocean")
    }
}

fn num(d: &Json, k: &str) -> Option<f64> {
    let v = d.get(k)?;
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}

#[async_trait]
impl Driver for EcoFlow {
    fn describe(&self) -> DeviceDescription {
        let mut bat = vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)];
        if self.stream() {
            bat.push(Capability::Accepts(Control::Mode));
        }
        DeviceDescription {
            vendor: "EcoFlow".into(),
            model: if self.stream() { "Stream" } else { "PowerOcean" }.into(),
            serial: Some(self.cfg.serial.clone()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: bat,
                },
            ],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.quotas(cx, &keys(&self.cfg.kind)[..1]).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let k = keys(&self.cfg.kind);
        let d = self.quotas(cx, &k).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(w) = num(&d, k[0]) {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(w) = num(&d, k[1]) {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-w)),
                now,
            ));
        }
        // Positive while charging, as by our convention.
        if let Some(w) = num(&d, k[2]) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(s) = num(&d, k[3]) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(s)),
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
        if asset != "battery" || control != Control::Mode || !self.stream() {
            return Err(Error::Unsupported(format!("{control}")));
        }
        let d = self.quotas(cx, &["cmsMinDsgSoc", "cmsBattSoc"]).await?;
        let lo = num(&d, "cmsMinDsgSoc").unwrap_or(0.0);
        let reserve = match value {
            Value::Text(t) if t == "hold" => num(&d, "cmsBattSoc").unwrap_or(self.cfg.min_soc),
            Value::Text(t) if t == "charge" => self.cfg.max_soc,
            _ => self.cfg.min_soc,
        };
        let reserve = reserve.max(lo + 3.0).min(100.0).round();
        self.call(
            cx,
            true,
            json!({
                "sn": self.cfg.serial, "cmdId": 17, "cmdFunc": 254,
                "dirDest": 1, "dirSrc": 1, "dest": 2, "needAck": true,
                "params": {"cfgBackupReverseSoc": reserve as i64}
            }),
        )
        .await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.stream() {
            let _ = self
                .apply(cx, "battery", Control::Mode, &Value::Text("normal".into()))
                .await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_text() {
        let b = json!({"sn": "HW51", "params": {"quotas": ["a", "b"]}});
        assert_eq!(
            sign_text(&b, "AK", "123456", "1700000000000"),
            "params.quotas[0]=a&params.quotas[1]=b&sn=HW51&accessKey=AK&nonce=123456&timestamp=1700000000000"
        );
        let p = json!({"sn": "X", "needAck": true, "cmdId": 17, "params": {"cfgBackupReverseSoc": 20}});
        assert!(
            sign_text(&p, "k", "n", "t")
                .starts_with("cmdId=17&needAck=true&params.cfgBackupReverseSoc=20&sn=X&")
        );
        assert_eq!(sign("abc", "key").len(), 64);
    }
}
