//! Max Hauri MaxSmart power strips and plugs (Revogi based), local.
//!
//! Older firmware answers HTTP: `GET /?cmd=511` gives `{"code": 200, "data": {"switch":
//! [..], "watt": [..]}}` (one entry per outlet), `GET /?cmd=200&json={"port":n,"state":1}`
//! switches an outlet (port 0: all). Newer firmware takes the same over UDP port 8888 as
//! `V3{"cmd":90}` (data) and `V3{"cmd":20,"sn":..,"port":..,"state":..}`, answered with
//! `V3{"response":90,"code":200,"data":..}`. Watt values given as integers are milliwatts,
//! as decimals or text watts.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MaxSmartConfig {
    pub host: String,
    /// Outlet (1 to 6); 0 for the whole strip.
    #[serde(default)]
    pub outlet: u8,
    /// Serial number, needed to switch devices with the UDP protocol.
    #[serde(default)]
    pub serial: Option<String>,
}

/// Watts of one entry.
pub fn watts(v: &Json) -> Option<f64> {
    if v.is_i64() || v.is_u64() {
        return v.as_f64().map(|mw| mw / 1000.0);
    }
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}

/// (power W, on) of an outlet (0: all).
pub fn outlet(data: &Json, outlet: u8) -> Option<(f64, bool)> {
    let w: Vec<f64> = data.get("watt")?.as_array()?.iter().filter_map(watts).collect();
    let s: Vec<bool> = data
        .get("switch")?
        .as_array()?
        .iter()
        .map(|x| x.as_i64() == Some(1) || x.as_bool() == Some(true))
        .collect();
    if outlet == 0 {
        return Some((w.iter().sum(), s.iter().any(|x| *x)));
    }
    let i = usize::from(outlet - 1);
    Some((*w.get(i)?, *s.get(i)?))
}

pub struct MaxSmart {
    cfg: MaxSmartConfig,
    udp: Option<bool>,
}

impl MaxSmart {
    pub fn new(cfg: MaxSmartConfig) -> Self {
        Self { cfg, udp: None }
    }

    async fn http(&self, cx: &DriverCx, cmd: u16, params: Option<Json>) -> Result<Json> {
        let mut url = format!("http://{}/?cmd={cmd}", self.cfg.host.trim());
        if let Some(p) = params {
            let q: String = url::form_urlencoded::byte_serialize(p.to_string().as_bytes()).collect();
            url.push_str(&format!("&json={q}"));
        }
        let r = cx
            .http
            .send(Request::get(url).timeout(Duration::from_secs(3)))
            .await?;
        r.check()?;
        Ok(r.json()?)
    }

    async fn udp(&self, payload: Json, expect: i64) -> Result<Json> {
        let sock = tokio::net::UdpSocket::bind(("0.0.0.0", 0))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        sock.connect((self.cfg.host.trim(), 8888))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let m = format!("V3{payload}");
        let mut buf = [0u8; 2048];
        for _ in 0..3 {
            sock.send(m.as_bytes())
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            if let Ok(Ok(n)) = tokio::time::timeout(Duration::from_millis(1500), sock.recv(&mut buf)).await {
                let t = String::from_utf8_lossy(&buf[..n]);
                let t = t.strip_prefix("V3").unwrap_or(&t);
                if let Ok(v) = serde_json::from_str::<Json>(t)
                    && v.get("response").and_then(Json::as_i64) == Some(expect)
                    && v.get("code").and_then(Json::as_i64) == Some(200)
                {
                    return Ok(v);
                }
            }
        }
        Err(Error::Timeout)
    }

    async fn data(&mut self, cx: &DriverCx) -> Result<Json> {
        if self.udp != Some(true) {
            match self.http(cx, 511, None).await {
                Ok(v) => {
                    self.udp = Some(false);
                    return v
                        .get("data")
                        .cloned()
                        .ok_or_else(|| Error::Protocol("MaxSmart: no data".into()));
                }
                Err(e) if self.udp == Some(false) => return Err(e),
                Err(_) => {}
            }
        }
        let v = self.udp(json!({"cmd": 90}), 90).await?;
        self.udp = Some(true);
        v.get("data")
            .cloned()
            .ok_or_else(|| Error::Protocol("MaxSmart: no data".into()))
    }
}

#[async_trait]
impl Driver for MaxSmart {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Max Hauri".into(),
            model: "MaxSmart".into(),
            serial: self.cfg.serial.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "plug".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::SwitchState),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.data(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let d = self.data(cx).await?;
        let (w, on) =
            outlet(&d, self.cfg.outlet).ok_or_else(|| Error::Protocol("MaxSmart: no such outlet".into()))?;
        let now = cx.now();
        Ok(vec![
            ChannelUpdate::new("plug", Channel::Power, Value::Power(Power::watts(w)), now),
            ChannelUpdate::new("plug", Channel::SwitchState, Value::Bool(on), now),
        ])
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let state = i64::from(v.as_bool().unwrap_or(false));
        let port = i64::from(self.cfg.outlet);
        if self.udp == Some(true) {
            let mut p = json!({"cmd": 20, "port": port, "state": state});
            if let Some(sn) = self.cfg.serial.as_deref().filter(|s| !s.trim().is_empty()) {
                p["sn"] = json!(sn.trim());
            }
            self.udp(p, 20).await?;
        } else {
            self.http(cx, 200, Some(json!({"port": port, "state": state})))
                .await?;
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data() {
        let d = json!({"switch": [1, 0, 1], "watt": [12500, 0, 2000]});
        assert_eq!(outlet(&d, 1), Some((12.5, true)));
        assert_eq!(outlet(&d, 0), Some((14.5, true)));
        let d = json!({"switch": [0], "watt": ["3.5"]});
        assert_eq!(outlet(&d, 1), Some((3.5, false)));
        assert_eq!(watts(&json!(7.25)), Some(7.25));
    }
}
