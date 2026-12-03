//! GNE micro inverters ("honeybees" behind a "beehive" gateway) through the GNE open API.
//!
//! `POST https://newapi.gnetek.com/trdapp/queryBeehiveHoneybees` with the header
//! `client_signature` = JSON `{rand, appId, sign, stamp}`, where `stamp` is the time in ms,
//! `rand` a ten-digit number and `sign` = MD5 hex of `secret + stamp + rand`. The body asks
//! for a beehive and a time window (`beehiveId`, `startTransTime`, `endTransTime` as
//! `YYYY-MM-DD HH:MM:SS`, `queryBean {current, size, descs: ["transTime"]}`); the answer is
//! `code` 200 and `data.queryBean.records[]`, newest first, with `macId`, `power1` (W) and
//! `transTime`. The API takes a call every five minutes.

use async_trait::async_trait;
use md5::{Digest, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const URL: &str = "https://newapi.gnetek.com/trdapp/queryBeehiveHoneybees";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GneConfig {
    pub client_id: String,
    pub client_secret: String,
    /// Beehive (gateway) ID.
    pub device_id: String,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The `client_signature` header.
pub fn signature(app: &str, secret: &str, stamp: i64, rand: u64) -> String {
    let sign = hex(&Md5::digest(format!("{secret}{stamp}{rand}").as_bytes()));
    json!({"rand": rand, "appId": app, "sign": sign, "stamp": stamp}).to_string()
}

/// Sum of the newest `power1` of each micro inverter (W), counting only records within 15
/// minutes of the newest one (inverters that stopped reporting count as 0).
pub fn power(v: &Json) -> Option<f64> {
    let recs = v.pointer("/data/queryBean/records")?.as_array()?;
    let time = |r: &Json| {
        r.get("transTime")
            .and_then(Json::as_str)
            .and_then(|t| jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M:%S", t).ok())
    };
    let newest = recs.iter().filter_map(time).max();
    let mut seen = std::collections::BTreeSet::new();
    let mut sum = 0.0;
    for r in recs {
        let Some(mac) = r.get("macId").map(Json::to_string) else {
            continue;
        };
        if !seen.insert(mac) {
            continue;
        }
        let fresh = match (newest, time(r)) {
            (Some(n), Some(t)) => n.duration_since(t).as_secs() <= 900,
            _ => true,
        };
        if fresh {
            sum += r.get("power1").and_then(crate::vehicles::num).unwrap_or(0.0);
        }
    }
    Some(sum)
}

pub struct Gne {
    cfg: GneConfig,
}

impl Gne {
    pub fn new(cfg: GneConfig) -> Self {
        Self { cfg }
    }
}

#[async_trait]
impl Driver for Gne {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "GNE".into(),
            model: "Micro inverters (cloud)".into(),
            serial: Some(self.cfg.device_id.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![Capability::Reads(Channel::Power)],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(301)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        // The window is in the gateway's local time; a wide window around UTC covers every
        // time zone, and the newest record comes first.
        let fmt = "%Y-%m-%d %H:%M:%S";
        let start = (now - jiff::SignedDuration::from_hours(16))
            .strftime(fmt)
            .to_string();
        let end = (now + jiff::SignedDuration::from_hours(15))
            .strftime(fmt)
            .to_string();
        let rand: u64 = 1_000_000_000 + rand::random::<u64>() % 9_000_000_000;
        let header = signature(
            self.cfg.client_id.trim(),
            self.cfg.client_secret.trim(),
            now.as_millisecond(),
            rand,
        );
        let body = json!({
            "beehiveId": self.cfg.device_id.trim(),
            "startTransTime": start,
            "endTransTime": end,
            "queryBean": {"current": 1, "size": 100, "ascs": [], "descs": ["transTime"]},
        });
        let v: Json = cx
            .http
            .send(Request::post(URL).header("client_signature", header).json(&body))
            .await?
            .json()?;
        if v.get("code").and_then(Json::as_i64) != Some(200) {
            return Err(Error::Device(format!(
                "GNE: {}",
                v.get("msg").and_then(Json::as_str).unwrap_or("request refused")
            )));
        }
        Ok(power(&v)
            .map(|w| {
                vec![ChannelUpdate::new(
                    "pv",
                    Channel::Power,
                    Value::Power(Power::watts(-w)),
                    now,
                )]
            })
            .unwrap_or_default())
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
    fn parsing() {
        let v = json!({"code": 200, "data": {"queryBean": {"records": [
            {"macId": "A", "power1": 210, "transTime": "2026-12-03 12:00:00"},
            {"macId": "B", "power1": "180.5", "transTime": "2026-12-03 11:55:00"},
            {"macId": "A", "power1": 999, "transTime": "2026-12-03 11:50:00"},
            {"macId": "C", "power1": 300, "transTime": "2026-12-02 15:00:00"}]}}});
        assert_eq!(power(&v), Some(390.5));
        let s: Json = serde_json::from_str(&signature("app", "sec", 1000, 1234567890)).unwrap();
        assert_eq!(s["sign"], hex(&Md5::digest(b"sec10001234567890")));
    }
}
