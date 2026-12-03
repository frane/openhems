//! SunPower PV supervisors (PVS6 from build 61840, PVS5 from build 5408) on the local
//! network. Sign-in at `https://<pvs>/auth?login` with HTTP basic authentication, user
//! `ssm_owner` and the last five characters of the PVS serial number as password, gives a
//! session cookie. `POST /vars` with `match=/sys/livedata/` then returns
//! `{"values":[{"name":…,"value":…}]}`: `pv_p`, `net_p` (kW, positive is import), `ess_p`
//! (kW, positive is discharge) and `soc` (0 to 1).

use async_trait::async_trait;
use base64::Engine;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Client, Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SunPowerConfig {
    pub host: String,
    /// The last five characters of the PVS serial number.
    pub pvs_password: String,
}

pub struct SunPower {
    cfg: SunPowerConfig,
    http: Client,
    cookie: Option<String>,
}

/// Name and value of every live data variable.
pub fn values(d: &Json) -> Vec<(String, f64)> {
    d.get("values")
        .and_then(Json::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| {
                    let n = v.get("name")?.as_str()?;
                    let x = match v.get("value")? {
                        Json::String(s) => s.trim().parse().ok()?,
                        Json::Number(n) => n.as_f64()?,
                        _ => return None,
                    };
                    Some((n.rsplit('/').next().unwrap_or(n).to_owned(), x))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Channel updates from the live data.
pub fn updates(v: &[(String, f64)], now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let get = |k: &str| v.iter().find(|(n, _)| n == k).map(|(_, x)| *x);
    let mut out = Vec::new();
    if let Some(p) = get("net_p") {
        out.push(ChannelUpdate::new(
            "grid",
            Channel::Power,
            Value::Power(Power::watts(p * 1000.0)),
            now,
        ));
    }
    if let Some(p) = get("pv_p") {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-(p * 1000.0))),
            now,
        ));
    }
    if let Some(p) = get("ess_p") {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(-p * 1000.0)),
            now,
        ));
    }
    if let Some(s) = get("soc") {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Soc,
            Value::Soc(Soc::percent(s * 100.0)),
            now,
        ));
    }
    out
}

impl SunPower {
    pub fn new(cfg: SunPowerConfig) -> Self {
        Self {
            cfg,
            http: Client::insecure_local(),
            cookie: None,
        }
    }

    async fn login(&mut self) -> Result<String> {
        let b =
            base64::engine::general_purpose::STANDARD.encode(format!("ssm_owner:{}", self.cfg.pvs_password));
        let r = self
            .http
            .send(
                Request::get(format!("https://{}/auth?login", self.cfg.host))
                    .header("Authorization", format!("basic {b}")),
            )
            .await?;
        if r.status != 200 {
            return Err(Error::Device(
                "SunPower: password not accepted (the last five characters of the PVS serial number)".into(),
            ));
        }
        let c = r
            .header("set-cookie")
            .and_then(|c| c.split(';').next())
            .ok_or_else(|| Error::Protocol("no session cookie".into()))?
            .to_owned();
        self.cookie = Some(c.clone());
        Ok(c)
    }

    async fn livedata(&mut self) -> Result<Vec<(String, f64)>> {
        for attempt in 0..2 {
            let cookie = match &self.cookie {
                Some(c) => c.clone(),
                None => self.login().await?,
            };
            let mut req = Request::post(format!("https://{}/vars", self.cfg.host))
                .header("Cookie", cookie)
                .header("Content-Type", "text/plain; charset=utf-8");
            req.body = Some(b"match=/sys/livedata/".to_vec());
            let r = self.http.send(req).await?;
            if matches!(r.status, 401 | 403 | 500) && attempt == 0 {
                self.cookie = None;
                continue;
            }
            r.check()?;
            return Ok(values(&r.json()?));
        }
        Err(Error::Device("SunPower: session refused".into()))
    }
}

#[async_trait]
impl Driver for SunPower {
    fn describe(&self) -> DeviceDescription {
        let r = |k: &str, kind, caps: Vec<Capability>| AssetDescription {
            key: k.into(),
            kind,
            capabilities: caps,
        };
        DeviceDescription {
            vendor: "SunPower".into(),
            model: "PV Supervisor (PVS5, PVS6)".into(),
            serial: None,
            firmware: None,
            assets: vec![
                r("grid", AssetKind::Grid, vec![Capability::Reads(Channel::Power)]),
                r("pv", AssetKind::Pv, vec![Capability::Reads(Channel::Power)]),
                r(
                    "battery",
                    AssetKind::Battery,
                    vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                ),
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.login().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = self.livedata().await?;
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
    fn reads_livedata() {
        let d: Json = serde_json::from_str(
            r#"{"count":4,"values":[
              {"name":"/sys/livedata/pv_p","value":"3.21"},
              {"name":"/sys/livedata/net_p","value":"-1.5"},
              {"name":"/sys/livedata/ess_p","value":"0.4"},
              {"name":"/sys/livedata/soc","value":"0.82"}]}"#,
        )
        .unwrap();
        let u = updates(&values(&d), jiff::Timestamp::UNIX_EPOCH);
        assert!(
            u.iter()
                .any(|x| x.asset == "grid" && x.value == Value::Power(Power::watts(-1500.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.asset == "battery" && x.value == Value::Power(Power::watts(-400.0)))
        );
        assert!(u.iter().any(|x| x.channel == Channel::Soc));
    }
}
