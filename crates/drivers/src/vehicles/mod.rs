//! Vehicles through their makers' clouds.
//!
//! Each brand implements [`CloudVehicle`]: sign in, read the status, and optionally
//! start or stop charging and set the charge limit. [`CloudDriver`] turns that into a
//! driver: it polls at a slow pace (the clouds limit requests and some wake the car),
//! keeps tokens in a small file next to the database, and reports the vehicle's
//! channels.

pub mod aiways;
pub mod bluelink;
pub mod cardata;
pub mod carwings;
pub mod catalog;
pub mod connectedcars;
pub mod fiat;
pub mod fisker;
pub mod ford;
pub mod honda;
pub mod hyundai_us;
pub mod jlr;
pub mod livewire;
pub mod lucid;
pub mod lynkco;
pub mod mazda;
pub mod mercedes;
pub mod myskoda;
pub mod nio;
pub mod nissan;
pub mod nissan_na;
pub mod niu;
pub mod octopus;
pub mod ovms;
pub mod pleos;
pub mod polestar;
pub mod porsche;
pub mod psa;
pub mod renault;
pub mod saic;
pub mod skoda;
pub mod smartcar;
pub mod smarthello;
pub mod tibber;
pub mod toyota;
pub mod toyota_na;
pub mod tronity;
pub mod volvo;
pub mod vwgroup;
pub mod vwid;
pub mod web;
pub mod zero;

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Soc;
use serde::{Deserialize, Serialize};

use web::Session;

/// Settings of a cloud vehicle. Which fields a brand needs is listed with the brand.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VehicleConfig {
    /// Brand key (e.g. `renault`, `kia`, `vw`).
    pub brand: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
    /// Vehicle identification number; the first vehicle of the account when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vin: String,
    /// PIN for remote commands, where the brand asks for one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pin: String,
    /// Region or market, where the brand has several (e.g. `eu`, `us`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub region: String,
    /// Token, API key or client secret, where the brand signs in with one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token: String,
    /// Client id of an API application registered by the household.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_id: String,
    /// Refresh token from a browser sign-in (brands whose sign-in page a program cannot
    /// fill in). Renewed tokens are kept in the state file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub refresh_token: String,
    /// Account id, where the brand's API asks for one besides the client.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account: String,
    /// Server address, where the service runs on servers of its own (OVMS).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub server: String,
    /// API key of the household's developer application, where the brand asks for one
    /// besides the OAuth client.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    /// Redirect address of the household's own API application (OAuth sign-in).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub redirect_uri: String,
    /// Verification code the brand sent by e-mail to confirm a new device (Mazda).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
    /// Minutes between reads.
    #[serde(default = "five")]
    pub interval_min: u64,
    /// Home position (latitude, longitude) for the at-home flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<(f64, f64)>,
}

fn five() -> u64 {
    5
}

/// What a cloud reports about a vehicle. Missing values stay `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VehicleStatus {
    pub soc: Option<f64>,
    pub range_km: Option<f64>,
    pub plugged: Option<bool>,
    pub charging: Option<bool>,
    pub climate: Option<bool>,
    pub limit_soc: Option<f64>,
    pub position: Option<(f64, f64)>,
    pub status: Option<String>,
}

/// Small persistent state of a vehicle driver (tokens, device ids), kept as JSON.
pub struct State {
    path: Option<PathBuf>,
    pub data: serde_json::Map<String, serde_json::Value>,
}

impl State {
    pub fn load(dir: Option<PathBuf>, name: &str) -> Self {
        let path = dir.map(|d| d.join(format!("vehicle-{name}.json")));
        let data = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self { path, data }
    }

    /// A state kept only in memory (tests).
    pub fn memory() -> Self {
        Self {
            path: None,
            data: Default::default(),
        }
    }

    pub fn str(&self, k: &str) -> Option<&str> {
        self.data
            .get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    }

    pub fn i64(&self, k: &str) -> Option<i64> {
        self.data.get(k).and_then(serde_json::Value::as_i64)
    }

    pub fn set(&mut self, k: &str, v: impl Into<serde_json::Value>) {
        self.data.insert(k.to_owned(), v.into());
    }

    pub fn remove(&mut self, k: &str) {
        self.data.remove(k);
    }

    pub fn save(&self) {
        let Some(p) = &self.path else { return };
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(b) = serde_json::to_vec_pretty(&self.data)
            && std::fs::write(p, b).is_ok()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
            }
        }
    }

    /// A stored access token that is still valid for a minute, if any.
    pub fn access_token(&self, now: i64) -> Option<String> {
        let t = self.str("access_token")?;
        (self.i64("expires_at").unwrap_or(0) > now + 60).then(|| t.to_owned())
    }

    /// Stores an OAuth token response (`access_token`, `refresh_token`, `expires_in`).
    pub fn store_tokens(&mut self, v: &serde_json::Value, now: i64) -> Result<String> {
        let v = envelope(v);
        let access = v["access_token"]
            .as_str()
            .or_else(|| v["accessToken"].as_str())
            .ok_or_else(|| Error::Protocol("no access token in answer".into()))?
            .to_owned();
        let expires = v["expires_in"]
            .as_i64()
            .or_else(|| v["expires_in"].as_str().and_then(|s| s.parse().ok()))
            .or_else(|| v["expiresIn"].as_i64())
            .unwrap_or(3600);
        self.set("access_token", access.clone());
        self.set("expires_at", now + expires);
        if let Some(r) = v["refresh_token"].as_str().or_else(|| v["refreshToken"].as_str()) {
            self.set("refresh_token", r.to_owned());
        }
        if let Some(i) = v["id_token"].as_str() {
            self.set("id_token", i.to_owned());
        }
        self.save();
        Ok(access)
    }
}

/// One brand's cloud.
#[async_trait]
pub trait CloudVehicle: Send {
    fn vendor(&self) -> String;
    fn model(&self) -> String {
        "Vehicle".into()
    }
    /// Controls the brand offers.
    fn controls(&self) -> Vec<Control> {
        Vec::new()
    }
    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus>;
    async fn charge(&mut self, _cx: &mut Cx<'_>, _on: bool) -> Result<()> {
        Err(Error::Unsupported("start and stop charging".into()))
    }
    async fn set_limit(&mut self, _cx: &mut Cx<'_>, _soc: f64) -> Result<()> {
        Err(Error::Unsupported("charge limit".into()))
    }
}

/// What a brand gets to work with.
pub struct Cx<'a> {
    pub session: &'a mut Session,
    pub state: &'a mut State,
    pub cfg: &'a VehicleConfig,
    pub now: i64,
}

impl Cx<'_> {
    /// Sends a request and parses JSON, failing on HTTP errors with the status and body.
    pub async fn json(&mut self, req: openhems_http::Request) -> Result<serde_json::Value> {
        let r = self.session.send(req).await?;
        if r.status == 401 || r.status == 403 {
            return Err(Error::Device(format!(
                "sign-in refused, HTTP {}: {}",
                r.status,
                short(&r.text())
            )));
        }
        if !r.is_success() {
            return Err(Error::Protocol(format!(
                "HTTP {}: {}",
                r.status,
                short(&r.text())
            )));
        }
        if r.body.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(format!("{e}: {}", short(&r.text()))))
    }
}

/// Token answers some services wrap in `{"result_code": .., "data": {..}}`.
pub fn envelope(v: &serde_json::Value) -> &serde_json::Value {
    if v.get("access_token").is_none() && v["data"].get("access_token").is_some() {
        &v["data"]
    } else {
        v
    }
}

pub fn short(s: &str) -> String {
    s.chars().take(300).collect()
}

/// A value at a `/`-separated path whose keys match regardless of case (APIs that are
/// not consistent about it); numbers index arrays. `Null` when absent.
pub fn at<'a>(v: &'a serde_json::Value, path: &str) -> &'a serde_json::Value {
    static NULL: serde_json::Value = serde_json::Value::Null;
    let mut cur = v;
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        cur = match cur {
            serde_json::Value::Object(m) => m
                .get(seg)
                .or_else(|| {
                    m.iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(seg))
                        .map(|(_, v)| v)
                })
                .unwrap_or(&NULL),
            serde_json::Value::Array(a) => seg.parse::<usize>().ok().and_then(|i| a.get(i)).unwrap_or(&NULL),
            _ => &NULL,
        };
    }
    cur
}

/// Number from a JSON value that may be a string.
pub fn num(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// The driver around a brand.
pub struct CloudDriver {
    v: Box<dyn CloudVehicle>,
    cfg: VehicleConfig,
    session: Option<Session>,
    state: State,
    last: VehicleStatus,
}

impl CloudDriver {
    pub fn new(v: Box<dyn CloudVehicle>, cfg: VehicleConfig, state_dir: Option<PathBuf>) -> Self {
        let name = if cfg.vin.is_empty() {
            format!("{}-{}", cfg.brand, cfg.user.replace(['@', '.', '/'], "_"))
        } else {
            format!("{}-{}", cfg.brand, cfg.vin)
        };
        Self {
            v,
            state: State::load(state_dir, &name),
            cfg,
            session: None,
            last: VehicleStatus::default(),
        }
    }

    pub fn with_state(mut self, state: State) -> Self {
        self.state = state;
        self
    }

    fn cx<'a>(&'a mut self, now: i64) -> (&'a mut dyn CloudVehicle, Cx<'a>) {
        let session = self.session.as_mut().expect("connected");
        (
            self.v.as_mut(),
            Cx {
                session,
                state: &mut self.state,
                cfg: &self.cfg,
                now,
            },
        )
    }
}

#[async_trait]
impl Driver for CloudDriver {
    fn describe(&self) -> DeviceDescription {
        let mut caps: Vec<Capability> = [
            Channel::Soc,
            Channel::Range,
            Channel::VehicleConnected,
            Channel::Active,
            Channel::Climate,
            Channel::Status,
        ]
        .into_iter()
        .map(Capability::Reads)
        .collect();
        if self.cfg.home.is_some() {
            caps.push(Capability::Reads(Channel::AtHome));
        }
        caps.extend(self.v.controls().into_iter().map(Capability::Accepts));
        DeviceDescription {
            vendor: self.v.vendor(),
            model: self.v.model(),
            serial: (!self.cfg.vin.is_empty()).then(|| self.cfg.vin.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "vehicle".into(),
                kind: AssetKind::Vehicle,
                capabilities: caps,
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(self.cfg.interval_min.max(1) * 60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        if self.session.is_none() {
            self.session = Some(Session::new(cx.http.clone()));
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let home = self.cfg.home;
        let (v, mut c) = self.cx(now.as_second());
        let s = v.status(&mut c).await?;
        let mut out = Vec::new();
        let mut push = |ch: Channel, val: Value| out.push(ChannelUpdate::new("vehicle", ch, val, now));
        if let Some(x) = s.soc {
            push(Channel::Soc, Value::Soc(Soc::percent(x)));
        }
        if let Some(x) = s.range_km {
            push(Channel::Range, Value::Number(x * 1000.0));
        }
        if let Some(x) = s.plugged {
            push(Channel::VehicleConnected, Value::Bool(x));
        }
        if let Some(x) = s.charging {
            push(Channel::Active, Value::Bool(x));
        }
        if let Some(x) = s.climate {
            push(Channel::Climate, Value::Bool(x));
        }
        if let Some(x) = &s.status {
            push(Channel::Status, Value::Text(x.clone()));
        }
        if let (Some(h), Some(p)) = (home, s.position) {
            push(
                Channel::AtHome,
                Value::Bool(crate::tesla::distance_m(h, p) < 200.0),
            );
        }
        self.last = s;
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if asset != "vehicle" || !self.v.controls().contains(&control) {
            return Err(Error::Unsupported(format!("{asset}: {control}")));
        }
        let now = cx.now().as_second();
        let (v, mut c) = self.cx(now);
        match control {
            Control::Start | Control::Switch => {
                v.charge(&mut c, value.as_bool().unwrap_or(true)).await?;
            }
            Control::TargetSoc => {
                let p = value
                    .as_soc()
                    .map(|s| s.as_percent())
                    .or_else(|| value.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {value}")))?;
                v.set_limit(&mut c, p.round()).await?;
            }
            _ => return Err(Error::Unsupported(format!("{asset}: {control}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

/// An OAuth application with the authorization code flow (with PKCE).
pub struct OAuthApp {
    pub auth: &'static str,
    pub token: &'static str,
    pub scopes: &'static str,
    /// Client id and secret as basic authentication instead of form fields.
    pub basic: bool,
}

impl OAuthApp {
    /// The address where the household signs in, and the PKCE verifier.
    pub fn url(&self, client_id: &str, redirect: &str) -> (String, String) {
        let (verifier, challenge) = web::pkce();
        let mut u = url::Url::parse(self.auth).expect("url");
        u.query_pairs_mut()
            .append_pair("client_id", client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", redirect)
            .append_pair("scope", self.scopes)
            .append_pair("state", &web::random_string(16))
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        (u.into(), verifier)
    }

    fn request(
        &self,
        client_id: &str,
        secret: &str,
        mut form: Vec<(&str, String)>,
    ) -> openhems_http::Request {
        let r = openhems_http::Request::post(self.token);
        let r = if self.basic {
            r.basic(client_id, secret)
        } else {
            form.push(("client_id", client_id.to_owned()));
            if !secret.is_empty() {
                form.push(("client_secret", secret.to_owned()));
            }
            r
        };
        let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
        r.form(&pairs)
    }

    /// Exchanges the code from the address the browser ended on for a refresh token.
    pub async fn exchange(
        &self,
        http: &dyn openhems_http::Http,
        client_id: &str,
        secret: &str,
        redirect: &str,
        back: &str,
        verifier: &str,
    ) -> Result<String> {
        let code = url::Url::parse(back.trim())
            .ok()
            .and_then(|u| web::param(&u, "code"))
            .unwrap_or_else(|| back.trim().to_owned());
        let req = self.request(
            client_id,
            secret,
            vec![
                ("grant_type", "authorization_code".into()),
                ("code", code),
                ("redirect_uri", redirect.into()),
                ("code_verifier", verifier.into()),
            ],
        );
        let r = http.send(req).await.map_err(|e| Error::Connect(e.to_string()))?;
        let v: serde_json::Value =
            serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(e.to_string()))?;
        envelope(&v)["refresh_token"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::Device(format!("sign-in refused: {}", short(&r.text()))))
    }

    /// A valid access token, renewed with the stored or configured refresh token.
    pub async fn access(&self, cx: &mut Cx<'_>, client_id: &str, secret: &str) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let refresh = cx
            .state
            .str("refresh_token")
            .map(str::to_owned)
            .unwrap_or_else(|| cx.cfg.refresh_token.clone());
        if refresh.is_empty() {
            return Err(Error::Config("sign in with the browser first".into()));
        }
        let req = self.request(
            client_id,
            secret,
            vec![("grant_type", "refresh_token".into()), ("refresh_token", refresh)],
        );
        let v = cx.json(req).await?;
        cx.state.store_tokens(&v, cx.now)
    }
}

/// Brands whose sign-in happens in the household's browser.
pub fn browser_sign_in(brand: &str) -> bool {
    psa::brand(brand).is_some()
        || matches!(
            brand,
            "tibber" | "volvo" | "ford" | "ford_connect" | "bmw" | "mini" | "lynkco" | "smartcar" | "nio"
        )
}

/// Starts a browser sign-in: the address to open and what [`sign_in_finish`] needs.
pub async fn sign_in_start(http: &dyn openhems_http::Http, cfg: &VehicleConfig) -> Result<(String, String)> {
    Ok(match cfg.brand.as_str() {
        b if psa::brand(b).is_some() => (
            psa::auth_url(psa::brand(b).expect("checked"), &cfg.region),
            String::new(),
        ),
        "tibber" => tibber::auth_url(cfg),
        "volvo" => volvo::app(&cfg.client_id).url(&cfg.client_id, &cfg.redirect_uri),
        "ford" => ford::QUERY.url(&cfg.client_id, &cfg.redirect_uri),
        "ford_connect" => ford::CONNECT.url(&cfg.client_id, "https://localhost:3000"),
        "bmw" | "mini" => cardata::device_start(http, cfg).await?,
        "lynkco" => lynkco::auth_url(),
        "smartcar" => smartcar::APP.url(&cfg.client_id, &cfg.redirect_uri),
        "nio" => nio::APP.url(&cfg.client_id, &cfg.redirect_uri),
        b => return Err(Error::Config(format!("{b} signs in without the browser"))),
    })
}

/// Finishes a browser sign-in and returns the refresh token to keep in the configuration.
pub async fn sign_in_finish(
    http: &dyn openhems_http::Http,
    cfg: &VehicleConfig,
    back: &str,
    pending: &str,
) -> Result<String> {
    match cfg.brand.as_str() {
        b if psa::brand(b).is_some() => {
            psa::exchange(http, psa::brand(b).expect("checked"), &cfg.region, back).await
        }
        "tibber" => tibber::exchange(http, cfg, back, pending).await,
        "volvo" => {
            volvo::app(&cfg.client_id)
                .exchange(http, &cfg.client_id, &cfg.token, &cfg.redirect_uri, back, pending)
                .await
        }
        "ford" => {
            ford::QUERY
                .exchange(http, &cfg.client_id, &cfg.token, &cfg.redirect_uri, back, pending)
                .await
        }
        "ford_connect" => {
            ford::CONNECT
                .exchange(
                    http,
                    &cfg.client_id,
                    &cfg.token,
                    "https://localhost:3000",
                    back,
                    pending,
                )
                .await
        }
        "bmw" | "mini" => cardata::device_finish(http, cfg, pending).await,
        "lynkco" => lynkco::exchange(http, back, pending).await,
        "smartcar" => {
            smartcar::APP
                .exchange(http, &cfg.client_id, &cfg.token, &cfg.redirect_uri, back, pending)
                .await
        }
        "nio" => {
            nio::APP
                .exchange(http, &cfg.client_id, &cfg.token, &cfg.redirect_uri, back, pending)
                .await
        }
        b => Err(Error::Config(format!("{b} signs in without the browser"))),
    }
}

/// The brand behind a configuration.
pub fn brand(cfg: &VehicleConfig) -> Result<Box<dyn CloudVehicle>> {
    Ok(match cfg.brand.as_str() {
        "renault" => Box::new(renault::Renault::new("renault")),
        "dacia" => Box::new(renault::Renault::new("dacia")),
        "alpine" => Box::new(renault::Renault::new("myalpine")),
        "kia" => Box::new(bluelink::Bluelink::new(&bluelink::KIA)),
        "hyundai" if cfg.region.eq_ignore_ascii_case("au") => {
            Box::new(bluelink::Bluelink::new(&bluelink::HYUNDAI_AU))
        }
        "hyundai" => Box::new(bluelink::Bluelink::new(&bluelink::HYUNDAI)),
        "genesis" => Box::new(bluelink::Bluelink::new(&bluelink::GENESIS)),
        "skoda" => Box::new(skoda::Skoda::default()),
        "bmw" | "mini" => Box::new(cardata::Cardata::default()),
        "mercedes" | "smart" => Box::new(mercedes::Mercedes::default()),
        "ovms" => Box::new(ovms::Ovms::default()),
        "polestar" => Box::new(polestar::Polestar::default()),
        "nissan" => Box::new(nissan::Nissan::new("v1")),
        "carwings" => Box::new(carwings::Carwings::default()),
        "mazda" => Box::new(mazda::Mazda::default()),
        "nissan_ariya" => Box::new(nissan::Nissan::new("v3")),
        "octopus_de" => Box::new(octopus::Octopus::new(false)),
        "octopus_it" => Box::new(octopus::Octopus::new(true)),
        "niu" => Box::new(niu::Niu),
        "zero" => Box::new(zero::Zero::default()),
        "connected_cars" => Box::new(connectedcars::ConnectedCars::default()),
        "aiways" => Box::new(aiways::Aiways::default()),
        "livewire" => Box::new(livewire::LiveWire::default()),
        "hyundai_us" => Box::new(hyundai_us::HyundaiUs::default()),
        "pleos_hyundai" => Box::new(pleos::Pleos::new("hyundai")),
        "pleos_kia" => Box::new(pleos::Pleos::new("kia")),
        "pleos_genesis" => Box::new(pleos::Pleos::new("genesis")),
        "polestar_app" => Box::new(polestar::Polestar::app()),
        "fiat" => Box::new(fiat::Fiat::default()),
        "porsche" => Box::new(porsche::Porsche::default()),
        "subaru" => Box::new(toyota::Toyota::subaru()),
        "ford" => Box::new(ford::Ford::new(true)),
        "ford_connect" => Box::new(ford::Ford::new(false)),
        "smart_hello" => Box::new(smarthello::SmartHello::default()),
        "toyota" => Box::new(toyota::Toyota::new(false)),
        "lexus" => Box::new(toyota::Toyota::new(true)),
        "mg" => Box::new(saic::Saic::new(cfg.region.eq_ignore_ascii_case("au"))),
        "jlr" => Box::new(jlr::Jlr::default()),
        "volvo" => Box::new(volvo::Volvo::default()),
        "lynkco" => Box::new(lynkco::LynkCo::default()),
        "fisker" => Box::new(fisker::Fisker),
        "honda" => Box::new(honda::Honda::hondalink()),
        "acura" => Box::new(honda::Honda::acura()),
        "tronity" => Box::new(tronity::Tronity::default()),
        "tibber" => Box::new(tibber::Tibber::default()),
        "smartcar" => Box::new(smartcar::Smartcar::default()),
        "nio" => Box::new(nio::Nio),
        "lucid" => Box::new(lucid::Lucid::default()),
        "nissan_ca" => Box::new(nissan_na::NissanNa),
        "toyota_na" => Box::new(toyota_na::ToyotaNa::new(false)),
        "lexus_na" => Box::new(toyota_na::ToyotaNa::new(true)),
        "myskoda" => Box::new(myskoda::MySkoda::default()),
        b if vwgroup::brand(b).is_some() => {
            Box::new(vwgroup::VwGroup::new(vwgroup::brand(b).expect("checked")))
        }
        b if psa::brand(b).is_some() => Box::new(psa::Psa::new(psa::brand(b).expect("checked"))),
        b => return Err(Error::Config(format!("unknown vehicle brand `{b}`"))),
    })
}
