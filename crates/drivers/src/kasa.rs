//! TP-Link Kasa smart plugs (HS110, KP115, HS300 outlets …) over the local protocol on
//! TCP port 9999: JSON with a 4-byte length prefix, obfuscated by an autokey XOR
//! starting at 171.
//!
//! Firmware versions report either `power`/`total` (W, kWh) or `power_mw`/`total_wh`.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KasaConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    /// Outlet of a power strip (0-based); absent for single plugs.
    #[serde(default)]
    pub outlet: Option<usize>,
}

fn port() -> u16 {
    9999
}

pub fn encrypt(plain: &[u8]) -> Vec<u8> {
    let mut key = 171u8;
    let mut out = Vec::with_capacity(plain.len() + 4);
    out.extend_from_slice(&(plain.len() as u32).to_be_bytes());
    for b in plain {
        key ^= b;
        out.push(key);
    }
    out
}

pub fn decrypt(cipher: &[u8]) -> Vec<u8> {
    let mut key = 171u8;
    cipher
        .iter()
        .map(|c| {
            let p = key ^ c;
            key = *c;
            p
        })
        .collect()
}

pub struct Kasa {
    cfg: KasaConfig,
    child: Option<String>,
}

impl Kasa {
    pub fn new(cfg: KasaConfig) -> Self {
        Self { cfg, child: None }
    }

    async fn call(&self, req: &Json) -> Result<Json> {
        let addr = format!("{}:{}", self.cfg.host, self.cfg.port);
        let io = async {
            let mut s = TcpStream::connect(&addr).await?;
            s.write_all(&encrypt(req.to_string().as_bytes())).await?;
            let mut len = [0u8; 4];
            s.read_exact(&mut len).await?;
            let n = u32::from_be_bytes(len) as usize;
            if n > 1 << 20 {
                return Err(std::io::Error::other("answer too long"));
            }
            let mut buf = vec![0u8; n];
            s.read_exact(&mut buf).await?;
            Ok(buf)
        };
        let buf = tokio::time::timeout(Duration::from_secs(5), io)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(format!("{addr}: {e}")))?;
        serde_json::from_slice(&decrypt(&buf)).map_err(|e| Error::Protocol(e.to_string()))
    }

    /// Wraps a request for one outlet of a strip.
    fn scoped(&self, req: Json) -> Json {
        match &self.child {
            Some(id) => {
                json!({ "context": { "child_ids": [id] }, "system": req.get("system"), "emeter": req.get("emeter") })
            }
            None => req,
        }
    }
}

/// Reads power (W) and energy (Wh) from an `emeter.get_realtime` answer.
pub fn realtime(v: &Json) -> (Option<f64>, Option<f64>) {
    let rt = &v["emeter"]["get_realtime"];
    let p = rt["power_mw"]
        .as_f64()
        .map(|x| x / 1000.0)
        .or_else(|| rt["power"].as_f64());
    let e = rt["total_wh"]
        .as_f64()
        .or_else(|| rt["total"].as_f64().map(|x| x * 1000.0));
    (p, e)
}

#[async_trait]
impl Driver for Kasa {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "TP-Link".into(),
            model: "Kasa smart plug".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "plug".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::SwitchState),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let info = self.call(&json!({ "system": { "get_sysinfo": {} } })).await?;
        if let Some(i) = self.cfg.outlet {
            let sys = &info["system"]["get_sysinfo"];
            let id = sys["children"][i]["id"]
                .as_str()
                .ok_or_else(|| Error::Config(format!("no outlet {i}")))?;
            let dev = sys["deviceId"].as_str().unwrap_or("");
            // Older firmware lists only the suffix of the child id.
            self.child = Some(if id.len() <= 2 {
                format!("{dev}{id}")
            } else {
                id.to_owned()
            });
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = self
            .call(&self.scoped(json!({ "system": { "get_sysinfo": {} }, "emeter": { "get_realtime": {} } })))
            .await?;
        let now = cx.now();
        let mut out = Vec::new();
        let (p, e) = realtime(&v);
        if let Some(p) = p {
            out.push(ChannelUpdate::new(
                "plug",
                Channel::Power,
                Value::Power(Power::watts(p)),
                now,
            ));
        }
        if let Some(e) = e {
            out.push(ChannelUpdate::new(
                "plug",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(e)),
                now,
            ));
        }
        let sys = &v["system"]["get_sysinfo"];
        let state = match self.cfg.outlet {
            Some(i) => sys["children"][i]["state"].as_i64(),
            None => sys["relay_state"].as_i64(),
        };
        if let Some(s) = state {
            out.push(ChannelUpdate::new(
                "plug",
                Channel::SwitchState,
                Value::Bool(s == 1),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if control != Control::Switch {
            return Err(Error::Unsupported(format!("{control}")));
        }
        let on = value
            .as_bool()
            .ok_or_else(|| Error::Unsupported(format!("{value} for switch")))?;
        let r = self
            .call(&self.scoped(json!({ "system": { "set_relay_state": { "state": u8::from(on) } } })))
            .await?;
        if r["system"]["set_relay_state"]["err_code"].as_i64().unwrap_or(0) != 0 {
            return Err(Error::Device(r.to_string()));
        }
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
    fn xor_round_trip() {
        let msg = br#"{"system":{"get_sysinfo":{}}}"#;
        let c = encrypt(msg);
        assert_eq!(u32::from_be_bytes([c[0], c[1], c[2], c[3]]) as usize, msg.len());
        assert_eq!(c[4], 171 ^ b'{');
        assert_eq!(decrypt(&c[4..]), msg);
    }

    #[test]
    fn both_firmware_formats() {
        let old = json!({"emeter":{"get_realtime":{"power":12.5,"total":3.2}}});
        let new = json!({"emeter":{"get_realtime":{"power_mw":12500,"total_wh":3200}}});
        assert_eq!(realtime(&old), (Some(12.5), Some(3200.0)));
        assert_eq!(realtime(&new), (Some(12.5), Some(3200.0)));
    }
}
