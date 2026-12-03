//! Pentair IntelliCenter pool controllers over the local network (TCP port 6681).
//!
//! Requests and answers are JSON lines ending in CR LF: `{"messageID", "command":
//! "GetParamList", "condition": "OBJTYP=PUMP", "objectList": [{"objnam": "INCR", "keys":
//! [...]}]}` answers `objectList[] {objnam, params}`; a key the object does not have comes
//! back with its own name as value. `NotifyList` messages arrive in between. Pumps report
//! `STATUS` ("10" running), `PWR` (W) and `RPM`; bodies (`OBJTYP=BODY`, `SUBTYP` POOL or
//! SPA) the water temperature `LSTTMP`; the system (`OBJTYP=SYSTEM`) the unit system `MODE`
//! (METRIC or ENGLISH). `SetParamList` with `objectList [{objnam, params: {STATUS: "ON" |
//! "OFF"}}]` switches a circuit.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::{Power, Temperature};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IntelliCenterConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    /// Name of the circuit to switch (as in the IntelliCenter app, e.g. "Pool"); none when
    /// empty.
    #[serde(default)]
    pub circuit_name: Option<String>,
}

fn port() -> u16 {
    6681
}

/// (objnam, params) of an answer; keys echoed as their own value are left out.
pub fn objects(v: &Json) -> Vec<(String, serde_json::Map<String, Json>)> {
    v.get("objectList")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let name = o.get("objnam")?.as_str()?.to_owned();
            let mut p = o.get("params")?.as_object()?.clone();
            p.retain(|k, v| v.as_str() != Some(k.as_str()));
            Some((name, p))
        })
        .collect()
}

fn num(p: &serde_json::Map<String, Json>, k: &str) -> Option<f64> {
    let v = p.get(k)?;
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}

fn text<'a>(p: &'a serde_json::Map<String, Json>, k: &str) -> Option<&'a str> {
    p.get(k)?.as_str()
}

pub struct IntelliCenter {
    cfg: IntelliCenterConfig,
    id: u64,
}

impl IntelliCenter {
    pub fn new(cfg: IntelliCenterConfig) -> Self {
        Self { cfg, id: 0 }
    }

    async fn ask(&mut self, requests: Vec<Json>) -> Result<Vec<Json>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let s = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect((self.cfg.host.trim(), self.cfg.port)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(io)?;
        let (r, mut w) = s.into_split();
        let mut lines = BufReader::new(r).lines();
        let mut out = Vec::new();
        for mut req in requests {
            self.id += 1;
            let id = format!("openhems-{}", self.id);
            req["messageID"] = json!(id);
            w.write_all(format!("{req}\r\n").as_bytes()).await.map_err(io)?;
            loop {
                let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                    .await
                    .map_err(|_| Error::Timeout)?
                    .map_err(io)?
                    .ok_or_else(|| Error::Connect("IntelliCenter closed the connection".into()))?;
                let Ok(v) = serde_json::from_str::<Json>(line.trim()) else {
                    continue;
                };
                if v.get("messageID").and_then(Json::as_str) == Some(id.as_str()) {
                    if let Some(code) = v.get("response").and_then(Json::as_str)
                        && code != "200"
                    {
                        return Err(Error::Device(format!("IntelliCenter answered {code}")));
                    }
                    out.push(v);
                    break;
                }
            }
        }
        Ok(out)
    }

    fn query(condition: &str, keys: &[&str]) -> Json {
        json!({"command": "GetParamList", "condition": condition,
            "objectList": [{"objnam": "INCR", "keys": keys}]})
    }
}

#[async_trait]
impl Driver for IntelliCenter {
    fn describe(&self) -> DeviceDescription {
        let mut capabilities = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::Active),
            Capability::Reads(Channel::Temperature(TempRole::Pool)),
        ];
        if self
            .cfg
            .circuit_name
            .as_deref()
            .is_some_and(|c| !c.trim().is_empty())
        {
            capabilities.push(Capability::Reads(Channel::SwitchState));
            capabilities.push(Capability::Accepts(Control::Switch));
        }
        DeviceDescription {
            vendor: "Pentair".into(),
            model: "IntelliCenter".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "pool".into(),
                kind: AssetKind::Load,
                capabilities,
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.ask(vec![Self::query("OBJTYP=SYSTEM", &["MODE"])])
            .await
            .map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let a = self
            .ask(vec![
                Self::query("OBJTYP=SYSTEM", &["MODE"]),
                Self::query("OBJTYP=PUMP", &["OBJTYP", "STATUS", "PWR", "RPM"]),
                Self::query("OBJTYP=BODY", &["OBJTYP", "SUBTYP", "LSTTMP"]),
                Self::query("OBJTYP=CIRCUIT", &["OBJTYP", "SNAME", "STATUS"]),
            ])
            .await?;
        let metric = objects(&a[0])
            .first()
            .and_then(|(_, p)| text(p, "MODE"))
            .is_some_and(|m| m == "METRIC");
        let now = cx.now();
        let mut out = Vec::new();
        let pumps: Vec<_> = objects(&a[1])
            .into_iter()
            .filter(|(_, p)| text(p, "OBJTYP").is_none_or(|t| t == "PUMP"))
            .collect();
        if !pumps.is_empty() {
            let watts: f64 = pumps.iter().filter_map(|(_, p)| num(p, "PWR")).sum();
            let running = pumps.iter().any(|(_, p)| text(p, "STATUS") == Some("10"));
            out.push(ChannelUpdate::new(
                "pool",
                Channel::Power,
                Value::Power(Power::watts(watts)),
                now,
            ));
            out.push(ChannelUpdate::new(
                "pool",
                Channel::Active,
                Value::Bool(running),
                now,
            ));
        }
        if let Some(t) = objects(&a[2])
            .iter()
            .find(|(_, p)| text(p, "SUBTYP") == Some("POOL"))
            .and_then(|(_, p)| num(p, "LSTTMP"))
        {
            let c = if metric { t } else { (t - 32.0) / 1.8 };
            out.push(ChannelUpdate::new(
                "pool",
                Channel::Temperature(TempRole::Pool),
                Value::Temperature(Temperature::celsius(c)),
                now,
            ));
        }
        if let Some(want) = self
            .cfg
            .circuit_name
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            && let Some((_, p)) = objects(&a[3])
                .into_iter()
                .find(|(n, p)| n == want || text(p, "SNAME").is_some_and(|s| s.eq_ignore_ascii_case(want)))
            && let Some(s) = text(&p, "STATUS")
        {
            out.push(ChannelUpdate::new(
                "pool",
                Channel::SwitchState,
                Value::Bool(s == "ON"),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let Control::Switch = c else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        let want = self
            .cfg
            .circuit_name
            .clone()
            .filter(|c| !c.trim().is_empty())
            .ok_or_else(|| Error::Config("no circuit configured".into()))?;
        let a = self
            .ask(vec![Self::query(
                "OBJTYP=CIRCUIT",
                &["OBJTYP", "SNAME", "STATUS"],
            )])
            .await?;
        let objnam = objects(&a[0])
            .into_iter()
            .find(|(n, p)| {
                n == want.trim() || text(p, "SNAME").is_some_and(|s| s.eq_ignore_ascii_case(want.trim()))
            })
            .map(|(n, _)| n)
            .ok_or_else(|| Error::Config(format!("IntelliCenter has no circuit {want}")))?;
        let on = v.as_bool().unwrap_or(false);
        self.ask(vec![json!({"command": "SetParamList",
            "objectList": [{"objnam": objnam, "params": {"STATUS": if on { "ON" } else { "OFF" }}}]})])
            .await?;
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
    fn answer() {
        let v = json!({"command": "SendParamList", "messageID": "openhems-1", "response": "200",
            "objectList": [{"objnam": "PMP01", "params": {"OBJTYP": "PUMP", "STATUS": "10", "PWR": "1150", "RPM": "RPM"}}]});
        let o = objects(&v);
        assert_eq!(o[0].0, "PMP01");
        assert_eq!(num(&o[0].1, "PWR"), Some(1150.0));
        assert!(!o[0].1.contains_key("RPM"));
    }
}
