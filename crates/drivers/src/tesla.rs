//! Tesla vehicles through the official Fleet API.
//!
//! Reading never wakes a sleeping car: the vehicle list tells whether it is online, and
//! data is only fetched then. A wake-up is sent only when it is worth it (a command, or
//! the car was last seen plugged in at home and its state of charge is older than
//! `max_age`), and never more often than `wake_interval`. Every Fleet API request is
//! billed, so polling slows down while the car sleeps.
//!
//! Tokens: the refresh token rotates on every refresh, so the current pair is kept in a
//! small file next to the database. Vehicle commands need a signing proxy for most cars;
//! with `command_proxy` set, commands go there instead of the Fleet API.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Soc, Temperature};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TeslaConfig {
    pub vin: String,
    /// Fleet API region: "eu", "na" or "cn".
    #[serde(default = "eu")]
    pub region: String,
    /// Client id of the registered Fleet API application.
    pub client_id: String,
    /// Initial refresh token; replaced by the rotated one in the token file.
    pub refresh_token: String,
    /// Base URL of a vehicle command signing proxy (e.g. https://localhost:4443).
    #[serde(default)]
    pub command_proxy: Option<String>,
    /// Home position (latitude, longitude) for the at-home flag.
    #[serde(default)]
    pub home: Option<(f64, f64)>,
    /// Wake a sleeping car at most this often (minutes).
    #[serde(default = "wake_minutes")]
    pub wake_interval_min: u64,
    /// Wake a plugged-in car at home when its SoC is older than this (minutes); 0 = never.
    #[serde(default = "max_age_minutes")]
    pub max_age_min: u64,
}

fn eu() -> String {
    "eu".into()
}
fn wake_minutes() -> u64 {
    30
}
fn max_age_minutes() -> u64 {
    360
}

impl TeslaConfig {
    pub fn api_base(&self) -> Result<&'static str> {
        Ok(match self.region.as_str() {
            "eu" => "https://fleet-api.prd.eu.vn.cloud.tesla.com",
            "na" => "https://fleet-api.prd.na.vn.cloud.tesla.com",
            "cn" => "https://fleet-api.prd.cn.vn.cloud.tesla.cn",
            r => return Err(Error::Config(format!("Tesla region `{r}`"))),
        })
    }

    fn auth_url(&self) -> &'static str {
        if self.region == "cn" {
            "https://auth.tesla.cn/oauth2/v3/token"
        } else {
            "https://auth.tesla.com/oauth2/v3/token"
        }
    }
}

/// The token pair kept on disk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: i64,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: i64,
}

/// Vehicle values from `vehicle_data`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VehicleState {
    pub soc: Option<f64>,
    pub range_m: Option<f64>,
    pub limit_soc: Option<f64>,
    pub charging_state: Option<String>,
    pub climate: Option<bool>,
    pub inside_temp: Option<f64>,
    pub position: Option<(f64, f64)>,
}

impl VehicleState {
    pub fn plugged(&self) -> Option<bool> {
        self.charging_state.as_deref().map(|s| s != "Disconnected")
    }
}

pub fn parse_vehicle_data(body: &[u8]) -> Result<VehicleState> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|e| Error::Protocol(e.to_string()))?;
    let r = &v["response"];
    let cs = &r["charge_state"];
    let num = |x: &serde_json::Value| x.as_f64();
    Ok(VehicleState {
        soc: num(&cs["battery_level"]),
        range_m: num(&cs["battery_range"]).map(|mi| mi * 1609.344),
        limit_soc: num(&cs["charge_limit_soc"]),
        charging_state: cs["charging_state"].as_str().map(str::to_owned),
        climate: r["climate_state"]["is_climate_on"].as_bool().map(|on| {
            on || r["climate_state"]["is_preconditioning"]
                .as_bool()
                .unwrap_or(false)
        }),
        inside_temp: num(&r["climate_state"]["inside_temp"]),
        position: num(&r["drive_state"]["latitude"]).zip(num(&r["drive_state"]["longitude"])),
    })
}

/// Online state from the vehicle record (does not wake the car).
pub fn parse_online(body: &[u8]) -> Result<bool> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|e| Error::Protocol(e.to_string()))?;
    Ok(v["response"]["state"].as_str() == Some("online"))
}

/// Great-circle distance in metres.
pub fn distance_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    let r = 6_371_000.0_f64;
    let (la1, la2) = (a.0.to_radians(), b.0.to_radians());
    let dla = la2 - la1;
    let dlo = (b.1 - a.1).to_radians();
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * r * h.sqrt().asin()
}

pub struct Tesla {
    cfg: TeslaConfig,
    token_file: PathBuf,
    tokens: Option<Tokens>,
    state: VehicleState,
    online: bool,
    seen: Option<Timestamp>,
    last_wake: Option<Timestamp>,
    last_poll: Option<Timestamp>,
}

impl Tesla {
    pub fn new(cfg: TeslaConfig, state_dir: Option<PathBuf>) -> Self {
        let token_file = state_dir
            .unwrap_or_else(|| PathBuf::from("."))
            .join(format!("tesla-{}.json", cfg.vin));
        Self {
            cfg,
            token_file,
            tokens: None,
            state: VehicleState::default(),
            online: false,
            seen: None,
            last_wake: None,
            last_poll: None,
        }
    }

    fn load_tokens(&mut self) {
        if self.tokens.is_none() {
            self.tokens = std::fs::read(&self.token_file)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
        }
    }

    async fn access_token(&mut self, http: &dyn Http, now: Timestamp) -> Result<String> {
        self.load_tokens();
        if let Some(t) = &self.tokens
            && t.expires_at - 300 > now.as_second()
        {
            return Ok(t.access_token.clone());
        }
        let refresh = self
            .tokens
            .as_ref()
            .map_or_else(|| self.cfg.refresh_token.clone(), |t| t.refresh_token.clone());
        let r = http
            .send(Request::post(self.cfg.auth_url()).form(&[
                ("grant_type", "refresh_token"),
                ("client_id", &self.cfg.client_id),
                ("refresh_token", &refresh),
            ]))
            .await?;
        if r.status == 401 || r.status == 400 {
            return Err(Error::Config(
                "Tesla refresh token rejected; sign in again".into(),
            ));
        }
        r.check()?;
        let t: TokenResponse = serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(e.to_string()))?;
        let tokens = Tokens {
            access_token: t.access_token,
            refresh_token: t.refresh_token.unwrap_or(refresh),
            expires_at: now.as_second() + t.expires_in,
        };
        // The refresh token rotates: keep the new one, readable by the owner only.
        if let Ok(b) = serde_json::to_vec(&tokens) {
            if let Some(dir) = self.token_file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::write(&self.token_file, b).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&self.token_file, std::fs::Permissions::from_mode(0o600));
                }
            }
        }
        let a = tokens.access_token.clone();
        self.tokens = Some(tokens);
        Ok(a)
    }

    async fn get(&mut self, cx: &DriverCx, path: &str) -> Result<Vec<u8>> {
        let token = self.access_token(cx.http.as_ref(), cx.now()).await?;
        let url = format!("{}{path}", self.cfg.api_base()?);
        let r = cx.http.send(Request::get(url).bearer(&token)).await?;
        if r.status == 408 {
            // Vehicle unavailable (asleep or offline).
            self.online = false;
            return Err(Error::Device("vehicle unavailable".into()));
        }
        r.check()?;
        Ok(r.body)
    }

    async fn post(&mut self, cx: &DriverCx, path: &str, body: serde_json::Value, signed: bool) -> Result<()> {
        let token = self.access_token(cx.http.as_ref(), cx.now()).await?;
        let base = match (&self.cfg.command_proxy, signed) {
            (Some(p), true) => p.trim_end_matches('/').to_owned(),
            _ => self.cfg.api_base()?.to_owned(),
        };
        let r = cx
            .http
            .send(Request::post(format!("{base}{path}")).bearer(&token).json(&body))
            .await?;
        r.check()?;
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap_or_default();
        if v["response"]["result"].as_bool() == Some(false) {
            let reason = v["response"]["reason"].as_str().unwrap_or("refused");
            // Already in the requested state is fine.
            if !matches!(
                reason,
                "is_charging" | "not_charging" | "already_set" | "complete"
            ) {
                return Err(Error::Device(format!("vehicle: {reason}")));
            }
        }
        Ok(())
    }

    fn wake_due(&self, now: Timestamp) -> bool {
        let since = |t: Option<Timestamp>| t.map_or(i64::MAX, |t| now.as_second() - t.as_second());
        if since(self.last_wake) < (self.cfg.wake_interval_min * 60) as i64 {
            return false;
        }
        if self.cfg.max_age_min == 0 {
            return false;
        }
        let at_home = match (self.cfg.home, self.state.position) {
            (Some(h), Some(p)) => distance_m(h, p) < 300.0,
            (None, _) => true,
            (Some(_), None) => false,
        };
        self.state.plugged() == Some(true) && at_home && since(self.seen) > (self.cfg.max_age_min * 60) as i64
    }

    async fn wake(&mut self, cx: &DriverCx) -> Result<()> {
        self.last_wake = Some(cx.now());
        let vin = self.cfg.vin.clone();
        self.post(
            cx,
            &format!("/api/1/vehicles/{vin}/wake_up"),
            serde_json::json!({}),
            false,
        )
        .await
    }

    /// Waits briefly for the car to come online after a wake-up.
    async fn ensure_awake(&mut self, cx: &DriverCx) -> Result<()> {
        if self.online {
            return Ok(());
        }
        self.wake(cx).await?;
        let vin = self.cfg.vin.clone();
        for _ in 0..6 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if let Ok(b) = self.get(cx, &format!("/api/1/vehicles/{vin}")).await
                && parse_online(&b)?
            {
                self.online = true;
                return Ok(());
            }
        }
        Err(Error::Device("vehicle did not wake up".into()))
    }

    fn updates(&self, now: Timestamp) -> Vec<ChannelUpdate> {
        let s = &self.state;
        let at = self.seen.unwrap_or(now);
        let mut u = Vec::new();
        let mut push = |ch: Channel, v: Value| u.push(ChannelUpdate::new("vehicle", ch, v, at));
        if let Some(x) = s.soc {
            push(Channel::Soc, Value::Soc(Soc::percent(x)));
        }
        if let Some(x) = s.range_m {
            push(Channel::Range, Value::Number(x));
        }
        if let Some(p) = s.plugged() {
            push(Channel::VehicleConnected, Value::Bool(p));
        }
        if let Some(cs) = &s.charging_state {
            push(Channel::Active, Value::Bool(cs == "Charging"));
            push(Channel::Status, Value::Text(cs.clone()));
        }
        if let Some(c) = s.climate {
            push(Channel::Climate, Value::Bool(c));
        }
        if let Some(t) = s.inside_temp {
            push(
                Channel::Temperature(openhems_model::TempRole::Room),
                Value::Temperature(Temperature::celsius(t)),
            );
        }
        if let (Some(h), Some(p)) = (self.cfg.home, s.position) {
            push(Channel::AtHome, Value::Bool(distance_m(h, p) < 300.0));
        }
        u
    }
}

#[async_trait]
impl Driver for Tesla {
    fn describe(&self) -> DeviceDescription {
        let mut caps: Vec<Capability> = [
            Channel::Soc,
            Channel::Range,
            Channel::VehicleConnected,
            Channel::Active,
            Channel::Status,
            Channel::Climate,
            Channel::Temperature(openhems_model::TempRole::Room),
        ]
        .into_iter()
        .map(Capability::Reads)
        .collect();
        if self.cfg.home.is_some() {
            caps.push(Capability::Reads(Channel::AtHome));
        }
        caps.extend([
            Capability::Accepts(Control::TargetSoc),
            Capability::Accepts(Control::Start),
        ]);
        if self.cfg.command_proxy.is_some() {
            caps.push(Capability::Accepts(Control::CurrentLimit));
        }
        DeviceDescription {
            vendor: "Tesla".into(),
            model: "Vehicle (Fleet API)".into(),
            serial: Some(self.cfg.vin.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "vehicle".into(),
                kind: AssetKind::Vehicle,
                capabilities: caps,
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.cfg.api_base()?;
        self.access_token(cx.http.as_ref(), cx.now()).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        // Charging or plugged in: every minute; otherwise every 5 minutes (billed API).
        let every = if self.state.plugged() == Some(true) {
            60
        } else {
            300
        };
        if self
            .last_poll
            .is_some_and(|t| now.as_second() - t.as_second() < every - 5)
        {
            return Ok(self.updates(now));
        }
        self.last_poll = Some(now);
        let vin = self.cfg.vin.clone();
        let rec = self.get(cx, &format!("/api/1/vehicles/{vin}")).await?;
        self.online = parse_online(&rec)?;
        if !self.online && self.wake_due(now) {
            if let Err(e) = self.wake(cx).await {
                tracing::debug!("tesla: wake: {e}");
            }
            // Data follows at the next poll once the car is online.
            return Ok(self.updates(now));
        }
        if self.online {
            match self
                .get(
                    cx,
                    &format!("/api/1/vehicles/{vin}/vehicle_data?endpoints=charge_state%3Bclimate_state%3Blocation_data"),
                )
                .await
            {
                Ok(b) => {
                    self.state = parse_vehicle_data(&b)?;
                    self.seen = Some(now);
                }
                Err(Error::Device(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(self.updates(now))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if asset != "vehicle" {
            return Err(Error::Unsupported(format!("{asset}: {control}")));
        }
        self.ensure_awake(cx).await?;
        let vin = self.cfg.vin.clone();
        let cmd = |c: &str| format!("/api/1/vehicles/{vin}/command/{c}");
        match control {
            Control::TargetSoc => {
                let p = value
                    .as_soc()
                    .map(|s| s.as_percent())
                    .or_else(|| value.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {value}")))?;
                // The car accepts 50–100 %.
                let p = p.clamp(50.0, 100.0).round();
                self.post(
                    cx,
                    &cmd("set_charge_limit"),
                    serde_json::json!({ "percent": p }),
                    true,
                )
                .await?;
                self.state.limit_soc = Some(p);
            }
            Control::Start | Control::Switch => {
                let on = value.as_bool().unwrap_or(true);
                let c = if on { "charge_start" } else { "charge_stop" };
                self.post(cx, &cmd(c), serde_json::json!({}), true).await?;
            }
            Control::CurrentLimit => {
                let a = value
                    .as_f64()
                    .ok_or_else(|| Error::Unsupported(format!("value {value}")))?
                    .round()
                    .max(0.0);
                self.post(
                    cx,
                    &cmd("set_charging_amps"),
                    serde_json::json!({ "charging_amps": a }),
                    true,
                )
                .await?;
            }
            c => return Err(Error::Unsupported(format!("vehicle: {c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        // Nothing to hand back: the car keeps its own limit and schedule.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_http::{Response, ScriptedHttp};
    use std::sync::Arc;

    const DATA: &str = r#"{"response":{"id":1,"vin":"5YJ3E7EB0LF000000","state":"online",
        "charge_state":{"battery_level":62,"battery_range":180.0,"charge_limit_soc":80,"charging_state":"Charging","charger_actual_current":16},
        "climate_state":{"inside_temp":19.5,"is_climate_on":false,"is_preconditioning":true},
        "drive_state":{"latitude":52.5200,"longitude":13.4050}}}"#;

    #[test]
    fn parses_vehicle_data() {
        let s = parse_vehicle_data(DATA.as_bytes()).unwrap();
        assert_eq!(s.soc, Some(62.0));
        assert_eq!(s.plugged(), Some(true));
        assert_eq!(s.climate, Some(true));
        assert!((s.range_m.unwrap() - 289_682.0).abs() < 1.0);
        assert!(distance_m((52.52, 13.405), (52.5227, 13.405)) < 310.0);
    }

    struct C(Timestamp);
    impl openhems_driver::Clock for C {
        fn now(&self) -> Timestamp {
            self.0
        }
    }

    #[tokio::test]
    async fn sleeping_car_is_not_woken_without_reason() {
        let dir = std::env::temp_dir().join(format!("openhems-tesla-{}", std::process::id()));
        let http = Arc::new(ScriptedHttp::new());
        http.on(
            "oauth2",
            Response::ok(r#"{"access_token":"a1","refresh_token":"r2","expires_in":28800}"#),
        );
        http.on(
            "/api/1/vehicles/VIN1",
            Response::ok(r#"{"response":{"state":"asleep"}}"#),
        );
        let now: Timestamp = "2026-11-30T10:00:00Z".parse().unwrap();
        let cx = DriverCx::new(Arc::new(C(now)), http.clone());
        let mut t = Tesla::new(
            TeslaConfig {
                vin: "VIN1".into(),
                region: "eu".into(),
                client_id: "cid".into(),
                refresh_token: "r1".into(),
                command_proxy: None,
                home: None,
                wake_interval_min: 30,
                max_age_min: 360,
            },
            Some(dir.clone()),
        );
        t.connect(&cx).await.unwrap();
        // The rotated refresh token is kept.
        let saved: Tokens =
            serde_json::from_slice(&std::fs::read(dir.join("tesla-VIN1.json")).unwrap()).unwrap();
        assert_eq!(saved.refresh_token, "r2");
        let u = t.poll(&cx).await.unwrap();
        assert!(u.is_empty());
        // Unknown plug state: no wake-up, only the token refresh and the vehicle record.
        assert!(http.sent().iter().all(|r| !r.url.contains("wake_up")));
        // Plugged in at home with old data: one wake-up.
        t.state.charging_state = Some("Stopped".into());
        t.last_poll = None;
        http.on(
            "/api/1/vehicles/VIN1",
            Response::ok(r#"{"response":{"state":"asleep"}}"#),
        );
        http.on("wake_up", Response::ok(r#"{"response":{"state":"online"}}"#));
        t.poll(&cx).await.unwrap();
        assert_eq!(
            http.sent().iter().filter(|r| r.url.contains("wake_up")).count(),
            1
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
