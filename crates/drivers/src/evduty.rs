//! EVduty wallboxes through the EVduty cloud (`https://api.evduty.net`).
//!
//! `POST /v1/account/login` with `{device, email, password}` answers `accessToken` (bearer).
//! `GET /v1/account/stations` lists stations (`id`, `terminals[]` with `id` and `status`:
//! `available`, `inUse`, `outOfService`). `GET .../stations/<s>/terminals/<t>/session`
//! answers the running session (empty without one): `power` (W), `isCharging`.
//! `GET .../stations/<s>/terminals/<t>` answers the terminal settings with `amperage` (the
//! installed maximum); the same body with `chargingProfile: {chargingRate, chargingRateUnit:
//! "A"}` and without `cost`, `alternateCost` and `sessionTimeLimits` (and without
//! `costLocal` and `energyLimits` when they are null) is put back to limit the current.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const API: &str = "https://api.evduty.net/v1/account";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvdutyConfig {
    pub username: String,
    pub password: String,
    /// Station and terminal ID; empty takes the first of the account.
    #[serde(default)]
    pub station: String,
    #[serde(default)]
    pub terminal: String,
}

pub struct Evduty {
    cfg: EvdutyConfig,
    token: Option<String>,
    station: String,
    terminal: String,
    limited: bool,
}

fn id(v: &Json) -> String {
    match v {
        Json::String(s) => s.clone(),
        Json::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// The station and terminal (configured or the first) and the terminal's status.
pub fn pick(stations: &Json, station: &str, terminal: &str) -> Option<(String, String, String)> {
    stations.as_array()?.iter().find_map(|s| {
        let sid = id(&s["id"]);
        if !station.is_empty() && sid != station {
            return None;
        }
        s["terminals"].as_array()?.iter().find_map(|t| {
            let tid = id(&t["id"]);
            (terminal.is_empty() || tid == terminal).then(|| {
                (
                    sid.clone(),
                    tid,
                    t["status"].as_str().unwrap_or_default().to_owned(),
                )
            })
        })
    })
}

/// The terminal body for a current limit.
pub fn limit_body(terminal: &Json, amps: f64) -> Json {
    let mut b = terminal.clone();
    if let Some(m) = b.as_object_mut() {
        m.remove("cost");
        m.remove("alternateCost");
        m.remove("sessionTimeLimits");
        for k in ["costLocal", "energyLimits"] {
            if m.get(k).is_some_and(Json::is_null) {
                m.remove(k);
            }
        }
        m.insert(
            "chargingProfile".into(),
            json!({"chargingRate": amps.round() as i64, "chargingRateUnit": "A"}),
        );
    }
    b
}

impl Evduty {
    pub fn new(cfg: EvdutyConfig) -> Self {
        Self {
            cfg,
            token: None,
            station: String::new(),
            terminal: String::new(),
            limited: false,
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let body = json!({"device": {"id": "", "model": "", "type": "ANDROID"},
            "email": self.cfg.username, "password": self.cfg.password});
        let r = cx
            .http
            .send(Request::post(format!("{API}/login")).json(&body))
            .await?;
        if r.status == 400 || r.status == 401 || r.status == 403 {
            return Err(Error::Config("EVduty: e-mail or password refused".into()));
        }
        r.check()?;
        let v: Json = r.json()?;
        let t = v["accessToken"]
            .as_str()
            .ok_or_else(|| Error::Protocol("EVduty: no token".into()))?
            .to_owned();
        self.token = Some(t.clone());
        Ok(t)
    }

    async fn call(&mut self, cx: &DriverCx, put: Option<&Json>, path: &str) -> Result<Json> {
        for attempt in 0..2 {
            let t = match self.token.clone() {
                Some(t) => t,
                None => self.login(cx).await?,
            };
            let url = format!("{API}{path}");
            let req = match put {
                Some(b) => Request::put(url).json(b),
                None => Request::get(url),
            };
            let r = cx.http.send(req.bearer(&t)).await?;
            if r.status == 401 && attempt == 0 {
                self.token = None;
                continue;
            }
            r.check()?;
            return Ok(serde_json::from_slice(&r.body).unwrap_or(Json::Null));
        }
        Err(Error::Config("EVduty: sign-in expired".into()))
    }

    fn terminal_path(&self) -> String {
        format!("/stations/{}/terminals/{}", self.station, self.terminal)
    }

    async fn limit(&mut self, cx: &DriverCx, amps: Option<f64>) -> Result<()> {
        let path = self.terminal_path();
        let t = self.call(cx, None, &path).await?;
        let max = t["amperage"].as_f64().unwrap_or(32.0);
        let body = limit_body(&t, amps.unwrap_or(max).min(max));
        self.call(cx, Some(&body), &path).await.map(|_| ())
    }
}

#[async_trait]
impl Driver for Evduty {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "EVduty".into(),
            model: "Wallbox (EVduty cloud)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Accepts(Control::CurrentLimit),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let s = self.call(cx, None, "/stations").await?;
        let (sid, tid, _) = pick(&s, self.cfg.station.trim(), self.cfg.terminal.trim())
            .ok_or_else(|| Error::Config("EVduty: station or terminal not found in the account".into()))?;
        self.station = sid;
        self.terminal = tid;
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let s = self.call(cx, None, "/stations").await?;
        let status = pick(&s, &self.station, &self.terminal).map(|p| p.2);
        let path = format!("{}/session", self.terminal_path());
        let session = self.call(cx, None, &path).await?;
        let mut out = vec![
            ChannelUpdate::new(
                "charger",
                Channel::Power,
                Value::Power(Power::watts(session["power"].as_f64().unwrap_or(0.0))),
                now,
            ),
            ChannelUpdate::new(
                "charger",
                Channel::Active,
                Value::Bool(session["isCharging"].as_bool().unwrap_or(false)),
                now,
            ),
        ];
        if let Some(st) = status {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::VehicleConnected,
                Value::Bool(st == "inUse"),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::CurrentLimit {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let a = v.as_current().map_or(0.0, |c| c.a()).max(0.0);
        self.limit(cx, Some(a)).await?;
        self.limited = true;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.limited {
            self.limit(cx, None).await?;
            self.limited = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_and_limits() {
        let s = json!([{"id": 5, "terminals": [{"id": "t1", "status": "inUse"}]}]);
        assert_eq!(pick(&s, "", ""), Some(("5".into(), "t1".into(), "inUse".into())));
        assert_eq!(pick(&s, "6", ""), None);
        let t = json!({"amperage": 40, "cost": {}, "costLocal": null, "energyLimits": {"x": 1}, "name": "Garage"});
        let b = limit_body(&t, 16.4);
        assert_eq!(b["chargingProfile"]["chargingRate"], 16);
        assert!(b.get("cost").is_none() && b.get("costLocal").is_none());
        assert_eq!(b["energyLimits"]["x"], 1);
        assert_eq!(b["name"], "Garage");
    }
}
