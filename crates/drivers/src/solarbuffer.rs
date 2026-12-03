//! SolarBuffer hubs (surplus control of hot water boilers) over their local REST API.
//!
//! `POST http://<host>:5001/api/token` with `username` and `password` answers `token`
//! (401 for wrong credentials); tokens live until the hub restarts. `GET /status_json` with
//! the token as bearer answers `enabled` (the hub's own regulation), `inverter_enabled`,
//! `inverter_power` (W) and `devices[] {ip, on, power (W), energy_today_kwh, status}`.
//! `POST /api/regulation {"enabled": ..}` switches the regulation, `POST
//! /api/device/<ip>/power {"on": ..}` a boiler; hubs without these endpoints (404) take
//! `GET /toggle_pid` and `GET /toggle_shelly/<ip>` instead. Manual settings only hold while
//! the regulation is off.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Request, Response};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolarBufferConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    pub username: String,
    pub password: String,
    /// IP address of one SolarBuffer; all of the hub's boilers when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

fn port() -> u16 {
    5001
}

/// (power W, any on) of the selected boilers.
pub fn boilers(status: &Json, ip: Option<&str>) -> (f64, bool) {
    status
        .get("devices")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter(|d| ip.is_none_or(|ip| d.get("ip").and_then(Json::as_str) == Some(ip)))
        .fold((0.0, false), |(w, on), d| {
            (
                w + d.get("power").and_then(Json::as_f64).unwrap_or(0.0),
                on || d.get("on").and_then(Json::as_bool) == Some(true),
            )
        })
}

pub struct SolarBuffer {
    cfg: SolarBufferConfig,
    token: Option<String>,
    pv: bool,
    ips: Vec<String>,
    /// The regulation was on before the HEMS switched a boiler.
    restore_regulation: bool,
}

impl SolarBuffer {
    pub fn new(cfg: SolarBufferConfig) -> Self {
        Self {
            cfg,
            token: None,
            pv: false,
            ips: Vec::new(),
            restore_regulation: false,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}:{}{path}", self.cfg.host.trim(), self.cfg.port)
    }

    fn ip(&self) -> Option<&str> {
        self.cfg
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let r = cx
            .http
            .send(Request::post(self.url("/api/token")).json(&json!({
                "username": self.cfg.username.trim(),
                "password": self.cfg.password,
            })))
            .await?;
        if r.status == 401 {
            return Err(Error::Device("SolarBuffer: user name or password refused".into()));
        }
        r.check()?;
        let v: Json = r.json()?;
        let t = v
            .get("token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("SolarBuffer: no token".into()))?
            .to_owned();
        self.token = Some(t.clone());
        Ok(t)
    }

    async fn send(&mut self, cx: &DriverCx, make: impl Fn(String) -> Request) -> Result<Response> {
        for attempt in 0..2 {
            let t = match self.token.clone() {
                Some(t) => t,
                None => self.login(cx).await?,
            };
            let r = cx.http.send(make(t)).await?;
            if r.status == 401 && attempt == 0 {
                self.token = None;
                continue;
            }
            if r.status == 403 {
                return Err(Error::Device(
                    "SolarBuffer: this needs an administrator account".into(),
                ));
            }
            return Ok(r);
        }
        Err(Error::Device("SolarBuffer: token refused".into()))
    }

    async fn status(&mut self, cx: &DriverCx) -> Result<Json> {
        let url = self.url("/status_json");
        let r = self.send(cx, |t| Request::get(url.clone()).bearer(&t)).await?;
        r.check()?;
        Ok(r.json()?)
    }

    /// Sets a state; falls back to the toggle of older hubs when the state differs.
    async fn set(
        &mut self,
        cx: &DriverCx,
        path: &str,
        body: Json,
        toggle: &str,
        differs: bool,
    ) -> Result<()> {
        let url = self.url(path);
        let r = self
            .send(cx, |t| Request::post(url.clone()).bearer(&t).json(&body))
            .await?;
        if r.status == 404 {
            if differs {
                let url = self.url(toggle);
                self.send(cx, |t| Request::get(url.clone()).bearer(&t))
                    .await?
                    .check()?;
            }
            return Ok(());
        }
        r.check()?;
        Ok(())
    }
}

#[async_trait]
impl Driver for SolarBuffer {
    fn describe(&self) -> DeviceDescription {
        let mut assets = vec![AssetDescription {
            key: "boiler".into(),
            kind: AssetKind::HeatingRod,
            capabilities: vec![
                Capability::Reads(Channel::Power),
                Capability::Reads(Channel::Active),
                Capability::Accepts(Control::Switch),
            ],
        }];
        if self.pv {
            assets.push(AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![Capability::Reads(Channel::Power)],
            });
        }
        DeviceDescription {
            vendor: "SolarBuffer".into(),
            model: "SolarBuffer hub".into(),
            serial: None,
            firmware: None,
            assets,
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let s = self.status(cx).await?;
        self.pv = s.get("inverter_enabled").and_then(Json::as_bool) == Some(true);
        let sel = self.ip().map(str::to_owned);
        self.ips = s
            .get("devices")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(|d| d.get("ip").and_then(Json::as_str).map(str::to_owned))
            .filter(|ip| sel.as_deref().is_none_or(|s| s == ip))
            .collect();
        if self.ips.is_empty() {
            return Err(Error::Config("SolarBuffer: no such boiler on the hub".into()));
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.status(cx).await?;
        let (w, on) = boilers(&s, self.ip());
        let now = cx.now();
        let mut out = vec![
            ChannelUpdate::new("boiler", Channel::Power, Value::Power(Power::watts(w)), now),
            ChannelUpdate::new("boiler", Channel::Active, Value::Bool(on), now),
        ];
        if self.pv
            && let Some(p) = s.get("inverter_power").and_then(Json::as_f64)
        {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::Power,
                Value::Power(Power::watts(-p.abs())),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::Switch {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let on = v.as_bool().unwrap_or(false);
        let s = self.status(cx).await?;
        if s.get("enabled").and_then(Json::as_bool) == Some(true) {
            self.set(
                cx,
                "/api/regulation",
                json!({"enabled": false}),
                "/toggle_pid",
                true,
            )
            .await?;
            self.restore_regulation = true;
        }
        for ip in self.ips.clone() {
            let cur = s
                .get("devices")
                .and_then(Json::as_array)
                .and_then(|d| d.iter().find(|d| d.get("ip").and_then(Json::as_str) == Some(&ip)))
                .and_then(|d| d.get("on").and_then(Json::as_bool));
            self.set(
                cx,
                &format!("/api/device/{ip}/power"),
                json!({"on": on}),
                &format!("/toggle_shelly/{ip}"),
                cur != Some(on),
            )
            .await?;
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.restore_regulation {
            let s = self.status(cx).await?;
            let off = s.get("enabled").and_then(Json::as_bool) != Some(true);
            self.set(
                cx,
                "/api/regulation",
                json!({"enabled": true}),
                "/toggle_pid",
                off,
            )
            .await?;
            self.restore_regulation = false;
        }
        Ok(())
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices() {
        let s = json!({"devices": [{"ip": "10.0.0.5", "on": true, "power": 1200}, {"ip": "10.0.0.6", "on": false, "power": 0}]});
        assert_eq!(boilers(&s, None), (1200.0, true));
        assert_eq!(boilers(&s, Some("10.0.0.6")), (0.0, false));
    }
}
