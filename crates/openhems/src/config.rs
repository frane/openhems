//! `openhems.toml` and `secrets.toml`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use openhems_api::auth::{Token, User};
use openhems_api::mqtt::MqttConfig;
use openhems_control::Mode;
use openhems_drivers::DriverConfig;
use openhems_forecast::providers::{PvConfig, TemperatureConfig, WeatherConfig};
use openhems_model::{Asset, AssetId, ConsumptionControl, ExportRules, RecurringGoal, Site};
use openhems_planner::Objective;
use openhems_tariff::{ProviderConfig, Tariff};
use openhems_units::Soc;
use serde::{Deserialize, Serialize};

/// A site asset and where its values come from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssetConfig {
    #[serde(flatten)]
    pub asset: Asset,
    /// Device providing the values (id of a `[[device]]`).
    #[serde(default)]
    pub device: Option<String>,
    /// Key of the asset within the device's description (default: the asset id).
    #[serde(default)]
    pub key: Option<String>,
    /// Default operating mode.
    #[serde(default)]
    pub mode: Option<Mode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceConfig {
    pub id: String,
    #[serde(flatten)]
    pub driver: DeviceDriver,
    /// Measure only, never write.
    #[serde(default)]
    pub read_only: bool,
    /// Poll interval override, e.g. "2s".
    #[serde(default)]
    pub poll: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    /// The catalog entry the device was added from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
    /// Run the device in the simulated house instead of connecting to it: `true`, or the
    /// product name to show.
    #[serde(default, skip_serializing_if = "Simulate::is_off")]
    pub simulate: Simulate,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Simulate {
    #[default]
    #[serde(skip)]
    Off,
    On(bool),
    As(String),
}

impl Simulate {
    pub fn is_off(&self) -> bool {
        matches!(self, Self::Off | Self::On(false))
    }

    /// The product name to show, if one is given.
    pub fn product(&self) -> Option<&str> {
        match self {
            Self::As(p) if !p.trim().is_empty() => Some(p.trim()),
            _ => None,
        }
    }
}

impl DeviceConfig {
    /// Whether this device runs in the simulated house (always in the demo).
    pub fn simulated(&self) -> bool {
        matches!(self.driver, DeviceDriver::Sim { .. })
            || !self.simulate.is_off()
            || openhems_api::demo_mode()
    }

    /// The simulated driver of a device that runs in the simulated house: a stand-in named
    /// like the real product for configured devices.
    pub fn simulated_driver(&self, world: &openhems_sim::World) -> Option<Box<dyn openhems_driver::Driver>> {
        match &self.driver {
            DeviceDriver::Sim { sim } => Some(openhems_sim::driver(*sim, world)),
            DeviceDriver::Real(c) if self.simulated() => {
                let (vendor, model, kinds) = openhems_drivers::identity(c, self.catalog.as_deref());
                let model = self.simulate.product().map_or(model, str::to_owned);
                Some(Box::new(openhems_sim::stand_in(
                    world, &self.id, &vendor, &model, &kinds,
                )))
            }
            DeviceDriver::Real(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DeviceDriver {
    Sim { sim: openhems_sim::SimKind },
    Real(DriverConfig),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PriceSource {
    #[serde(flatten)]
    pub provider: ProviderConfig,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ForecastConfig {
    #[serde(default)]
    pub weather: Vec<WeatherConfig>,
    #[serde(default)]
    pub pv: Vec<PvConfig>,
    /// Separate outdoor temperature forecast.
    #[serde(default)]
    pub temperature: Option<TemperatureConfig>,
    /// Carbon intensity source.
    #[serde(default)]
    pub co2: Option<openhems_forecast::carbon::CarbonConfig>,
    /// Shorthand for the Energy-Charts source with a country code.
    #[serde(default)]
    pub co2_country: Option<String>,
    #[serde(default)]
    pub electricity_maps_token: Option<String>,
    #[serde(default)]
    pub electricity_maps_zone: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct GridConfig {
    /// Take part in operator control of consumption (§14a EnWG); German defaults.
    #[serde(default)]
    pub consumption_control: bool,
    #[serde(default)]
    pub consumption: Option<ConsumptionControl>,
    #[serde(default)]
    pub export: ExportRules,
    /// Contact input of a control box: asset with a `contact` channel, and the limit in W
    /// while closed.
    #[serde(default)]
    pub contact_asset: Option<AssetId>,
    #[serde(default)]
    pub contact_limit_w: Option<f64>,
    /// Feed-in reduction from a ripple control receiver or control box: while the contact
    /// of `asset` is closed, feed-in is limited to `percent` of the installed PV power.
    /// The lowest closed step wins (e.g. 0 %, 30 %, 60 %).
    #[serde(default)]
    pub feed_in_steps: Vec<FeedInStep>,
    /// Switch outputs (relays) that pass a consumption limit on to devices with their own
    /// control input: closed while a limit is in force.
    #[serde(default)]
    pub passthrough: Vec<AssetId>,
    /// Blocking signals from a ripple control receiver or a utility relay (Switzerland,
    /// Austria, Czechia and others): while active, the listed devices stay off.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<BlockSignal>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockSignal {
    /// Asset with a `contact` channel.
    pub asset: AssetId,
    /// Devices held off while the signal is active.
    #[serde(default)]
    pub devices: Vec<AssetId>,
    /// Active when the contact is open instead of closed.
    #[serde(default)]
    pub inverted: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedInStep {
    pub asset: AssetId,
    pub percent: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlannerConfig {
    #[serde(default = "h36")]
    pub horizon_hours: u64,
    #[serde(default = "five")]
    pub interval_minutes: u64,
    #[serde(default = "ten")]
    pub time_limit_s: f64,
    #[serde(default)]
    pub objective: Objective,
    /// Hedge against forecast errors: 0 plans on the median, 1 on the pessimistic band
    /// (less PV, more consumption).
    #[serde(default)]
    pub risk: f64,
}

fn h36() -> u64 {
    36
}
fn five() -> u64 {
    5
}
fn ten() -> f64 {
    10.0
}

impl Default for PlannerConfig {
    fn default() -> Self {
        Self {
            horizon_hours: 36,
            interval_minutes: 5,
            time_limit_s: 10.0,
            objective: Objective::default(),
            risk: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlSettings {
    #[serde(default = "soc20")]
    pub battery_priority_soc: Soc,
    #[serde(default = "one")]
    pub cycle_seconds: u64,
    /// Battery reserve kept for the house during a grid outage.
    #[serde(default = "soc60")]
    pub off_grid_reserve: Soc,
    /// Above this SoC the home battery may hold a surplus-charging car at its minimum.
    #[serde(default)]
    pub buffer_soc: Option<Soc>,
    /// At or above this SoC surplus charging may start from the home battery alone.
    #[serde(default)]
    pub buffer_start_soc: Option<Soc>,
    /// Boost charging drains the home battery down to this SoC.
    #[serde(default = "soc20")]
    pub boost_floor: Soc,
    /// Keep grid import below this with the battery (peak shaving), in W.
    #[serde(default)]
    pub peak_limit_w: Option<f64>,
}

fn soc60() -> Soc {
    Soc::percent(60.0)
}

fn soc20() -> Soc {
    Soc::percent(20.0)
}
fn one() -> u64 {
    1
}

impl Default for ControlSettings {
    fn default() -> Self {
        Self {
            battery_priority_soc: soc20(),
            cycle_seconds: 1,
            off_grid_reserve: soc60(),
            buffer_soc: None,
            buffer_start_soc: None,
            boost_floor: soc20(),
            peak_limit_w: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiConfig {
    #[serde(default = "listen")]
    pub listen: String,
    /// Serve the web app; off leaves only the API (for devices without a screen).
    #[serde(default = "yes")]
    pub ui: bool,
    #[serde(default)]
    pub users: Vec<User>,
    #[serde(default)]
    pub tokens: Vec<Token>,
}

fn listen() -> String {
    "0.0.0.0:8080".into()
}

/// Progress of the first-run setup in the app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetupConfig {
    #[serde(default = "yes")]
    pub done: bool,
}

impl Default for SetupConfig {
    fn default() -> Self {
        Self { done: true }
    }
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            listen: listen(),
            ui: true,
            users: Vec::new(),
            tokens: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoreConfig {
    #[serde(default = "db")]
    pub path: PathBuf,
    #[serde(default = "fourteen")]
    pub retention_days: u64,
    /// Record every input to the journal (replay, what-if).
    #[serde(default = "yes")]
    pub journal: bool,
    /// How long records are kept, per kind (days; 0 = forever). `retention_days` above
    /// is the sample retention and wins when set to something other than 14.
    #[serde(default)]
    pub retention: openhems_store::Retention,
}

/// Logging to the database (searchable in the app).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoggingConfig {
    /// Lowest level stored: trace, debug, info, warn, error.
    #[serde(default)]
    pub level: openhems_store::LogLevel,
}

impl StoreConfig {
    /// The effective retention.
    pub fn effective_retention(&self) -> openhems_store::Retention {
        let mut r = self.retention.clone();
        if self.retention_days != 14 {
            r.samples = self.retention_days;
        }
        r
    }
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: openhems_store::LogLevel::Info,
        }
    }
}

fn db() -> PathBuf {
    PathBuf::from("openhems.sqlite")
}
fn fourteen() -> u64 {
    14
}
fn yes() -> bool {
    true
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            path: db(),
            retention_days: 14,
            journal: true,
            retention: openhems_store::Retention::default(),
        }
    }
}

/// The whole configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub site: SiteConfig,
    #[serde(default, rename = "asset")]
    pub assets: Vec<AssetConfig>,
    #[serde(default, rename = "device")]
    pub devices: Vec<DeviceConfig>,
    pub tariff: Tariff,
    #[serde(default, rename = "prices")]
    pub prices: Vec<PriceSource>,
    #[serde(default)]
    pub forecast: ForecastConfig,
    #[serde(default)]
    pub grid: GridConfig,
    #[serde(default)]
    pub control: ControlSettings,
    #[serde(default)]
    pub planner: PlannerConfig,
    #[serde(default, rename = "goal")]
    pub goals: Vec<RecurringGoal>,
    #[serde(default)]
    pub api: ApiConfig,
    #[serde(default)]
    pub mqtt: Option<MqttConfig>,
    #[serde(default)]
    pub store: StoreConfig,
    #[serde(default)]
    pub logging: LoggingConfig,
    /// Directory with user device profiles.
    #[serde(default)]
    pub profiles: Option<PathBuf>,
    /// EEBUS node (control box and devices).
    #[serde(default)]
    pub eebus: Option<openhems_drivers::eebus::EebusConfig>,
    /// OCPP central system for charge points.
    #[serde(default)]
    pub ocpp: Option<OcppConfig>,
    /// Comparisons on the costs page and in `openhems compare`.
    #[serde(default)]
    pub analysis: crate::analysis::AnalysisConfig,
    #[serde(default)]
    pub setup: SetupConfig,
    /// Notifications (ntfy, webhooks).
    #[serde(default, rename = "notify")]
    pub notify: Vec<crate::notify::NotifyConfig>,
    /// Simulated world settings when devices use `sim`.
    #[serde(default)]
    pub simulation: Option<openhems_sim::WorldConfig>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcppConfig {
    #[serde(default = "ocpp_listen")]
    pub listen: String,
}

fn ocpp_listen() -> String {
    "0.0.0.0:8887".into()
}

/// Site fields without assets (assets are listed separately).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SiteConfig {
    pub name: String,
    pub timezone: String,
    pub location: openhems_model::Location,
    #[serde(default = "eur")]
    pub currency: String,
    pub grid: openhems_model::GridConnection,
    #[serde(default)]
    pub circuits: Vec<openhems_model::Circuit>,
    #[serde(default)]
    pub meters: openhems_model::MeterRoles,
    /// Country template applied in the app (see `openhems_api::countries`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
}

fn eur() -> String {
    "EUR".into()
}

impl Config {
    pub fn site(&self) -> Site {
        Site {
            name: self.site.name.clone(),
            timezone: self.site.timezone.clone(),
            location: self.site.location.clone(),
            currency: self.site.currency.clone(),
            grid: self.site.grid.clone(),
            circuits: self.site.circuits.clone(),
            meters: self.site.meters.clone(),
            assets: self.assets.iter().map(|a| a.asset.clone()).collect(),
        }
    }

    /// All problems with the configuration.
    pub fn validate(&self) -> Vec<String> {
        let mut errs = self.site().validate();
        let mut ids = std::collections::BTreeSet::new();
        for d in &self.devices {
            if !ids.insert(&d.id) {
                errs.push(format!("device `{}` is defined twice", d.id));
            }
        }
        for a in &self.assets {
            if let Some(d) = &a.device
                && !self.devices.iter().any(|x| &x.id == d)
            {
                errs.push(format!("asset `{}`: device `{d}` does not exist", a.asset.id));
            }
        }
        for g in &self.goals {
            if !self.assets.iter().any(|a| a.asset.id == g.asset) {
                errs.push(format!("goal `{}`: asset `{}` does not exist", g.id, g.asset));
            }
            if g.time().is_none() {
                errs.push(format!("goal `{}`: time `{}` is not HH:MM", g.id, g.at));
            }
        }
        for b in &self.grid.blocks {
            for id in std::iter::once(&b.asset).chain(&b.devices) {
                if !self.assets.iter().any(|a| &a.asset.id == id) {
                    errs.push(format!("blocking signal: asset `{id}` does not exist"));
                }
            }
        }
        errs.extend(self.tariff.validate());
        if self.tariff.needs_spot() && !self.prices.iter().any(|p| is_spot(&p.provider)) {
            errs.push(
                "the tariff needs market prices: add a market price source (Energy-Charts, ENTSO-E, aWATTar, Nord Pool, Energi Data Service, Elering, PSE)"
                    .into(),
            );
        }
        if self.tariff.is_all_in() && !self.prices.iter().any(|p| !is_spot(&p.provider)) {
            errs.push(
                "the tariff takes the supplier's prices: add a [[prices]] source of the supplier".into(),
            );
        }
        if let Some(e) = &self.eebus {
            for p in &e.peers {
                if let Err(m) = openhems_drivers::eebus::parse_ski(&p.ski) {
                    errs.push(format!("eebus.peers: {m}"));
                }
            }
        }
        for d in &self.devices {
            if let DeviceDriver::Real(openhems_drivers::DriverConfig::Eebus { ski, .. }) = &d.driver
                && !d.simulated()
                && let Err(m) = openhems_drivers::eebus::parse_ski(ski)
            {
                errs.push(format!("device `{}`: {m}", d.id));
            }
        }
        if self.api.listen.parse::<std::net::SocketAddr>().is_err() {
            errs.push(format!(
                "api.listen `{}` is not an address like 0.0.0.0:8080",
                self.api.listen
            ));
        }
        errs
    }
}

/// Whether the source delivers wholesale market prices (as opposed to final prices).
pub fn is_spot(p: &ProviderConfig) -> bool {
    p.build()
        .is_ok_and(|b| b.kind() == openhems_tariff::PriceKind::Spot)
}

/// Replaces `"secret:name"` strings with values from the secrets table.
fn substitute(v: &mut toml::Value, secrets: &BTreeMap<String, String>, missing: &mut Vec<String>) {
    match v {
        toml::Value::String(s) => {
            if let Some(name) = s.strip_prefix("secret:") {
                match secrets.get(name) {
                    Some(x) => *s = x.clone(),
                    None => missing.push(name.to_owned()),
                }
            }
        }
        toml::Value::Array(a) => a.iter_mut().for_each(|x| substitute(x, secrets, missing)),
        toml::Value::Table(t) => t.iter_mut().for_each(|(_, x)| substitute(x, secrets, missing)),
        _ => {}
    }
}

/// Parses configuration text with secrets.
pub fn parse(text: &str, secrets: &BTreeMap<String, String>) -> Result<Config> {
    let mut v: toml::Value = toml::from_str(text).context("configuration is not valid TOML")?;
    let mut missing = Vec::new();
    substitute(&mut v, secrets, &mut missing);
    if !missing.is_empty() {
        bail!("secrets missing in secrets.toml: {}", missing.join(", "));
    }
    let c: Config = v
        .try_into()
        .context("configuration does not match the expected structure")?;
    Ok(c)
}

pub fn load_secrets(path: &Path) -> Result<BTreeMap<String, String>> {
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let s = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let t: BTreeMap<String, toml::Value> =
        toml::from_str(&s).with_context(|| format!("{} is not valid TOML", path.display()))?;
    Ok(t.into_iter()
        .map(|(k, v)| (k, v.as_str().map_or_else(|| v.to_string(), str::to_owned)))
        .collect())
}

pub fn load(path: &Path, secrets_path: &Path) -> Result<(Config, String)> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let secrets = load_secrets(secrets_path)?;
    let c = parse(&text, &secrets)?;
    Ok((c, text))
}

/// The configuration written on first start: a home without devices, set up in the app.
pub const STARTER: &str = include_str!("../../../examples/starter.toml");

/// Writes a configuration atomically (temporary file, then rename).
pub fn save(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Saves a file only its owner can read (secrets).
pub fn save_private(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("protecting {}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Sections whose changes only take effect after a restart.
pub fn needs_restart(old: &Config, new: &Config) -> bool {
    let j = |v: &dyn erased::Ser| v.json();
    j(&old.site) != j(&new.site)
        || j(&old.api) != j(&new.api)
        || j(&old.mqtt) != j(&new.mqtt)
        || j(&old.eebus) != j(&new.eebus)
        || j(&old.ocpp) != j(&new.ocpp)
        || j(&old.grid) != j(&new.grid)
        || j(&old.control) != j(&new.control)
        || j(&old.forecast) != j(&new.forecast)
        || j(&old.prices) != j(&new.prices)
        || j(&old.profiles) != j(&new.profiles)
        || j(&old.notify) != j(&new.notify)
        || j(&old.simulation) != j(&new.simulation)
        || old.devices.iter().any(|d| {
            new.devices
                .iter()
                .find(|n| n.id == d.id)
                .is_none_or(|n| j(n) != j(d))
        })
}

mod erased {
    pub trait Ser {
        fn json(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Ser for T {
        fn json(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap_or_default()
        }
    }
}

/// A complete example configuration running against the simulated household.
pub const EXAMPLE: &str = include_str!("../../../examples/simulation.toml");

/// What a visitor may not change in the public demo: real devices, and every section
/// that makes the instance reach out to other hosts or touch its own files.
pub fn demo_check(cur: &Config, next: &Config) -> std::result::Result<(), String> {
    // Every device of the demo runs in the simulated house, whatever it is configured as.
    fn same<T: Serialize>(a: &T, b: &T) -> bool {
        serde_json::to_value(a).ok() == serde_json::to_value(b).ok()
    }
    let locked: [(&str, bool); 10] = [
        ("prices", same(&cur.prices, &next.prices)),
        ("forecast", same(&cur.forecast, &next.forecast)),
        ("api", same(&cur.api, &next.api)),
        ("mqtt", same(&cur.mqtt, &next.mqtt)),
        ("store", cur.store.path == next.store.path),
        ("logging", same(&cur.logging, &next.logging)),
        ("profiles", cur.profiles == next.profiles),
        ("eebus", same(&cur.eebus, &next.eebus)),
        ("ocpp", same(&cur.ocpp, &next.ocpp)),
        ("notify", same(&cur.notify, &next.notify)),
    ];
    match locked.iter().find(|(_, ok)| !ok) {
        Some((name, _)) => Err(format!("[{name}] cannot be changed in the demo")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_keeps_visitors_inside_the_simulation() {
        let cur = parse(EXAMPLE, &BTreeMap::new()).unwrap();
        let mut next = cur.clone();
        next.goals.clear();
        assert!(demo_check(&cur, &next).is_ok());
        let api = EXAMPLE.replace("listen = \"0.0.0.0:8080\"", "listen = \"0.0.0.0:9090\"");
        assert!(
            demo_check(&cur, &parse(&api, &BTreeMap::new()).unwrap())
                .unwrap_err()
                .contains("[api]")
        );
        let added =
            format!("{EXAMPLE}\n[[device]]\nid = \"x\"\ndriver = \"sigenergy\"\nhost = \"10.0.0.1\"\n");
        let c = parse(&added, &BTreeMap::new()).unwrap();
        assert!(demo_check(&cur, &c).is_ok());
        let mqtt = format!("{EXAMPLE}\n[mqtt]\nhost = \"10.0.0.1\"\n");
        let c = parse(&mqtt, &BTreeMap::new()).unwrap();
        assert!(demo_check(&cur, &c).unwrap_err().contains("[mqtt]"));
    }

    #[test]
    fn starter_is_valid() {
        let c = parse(STARTER, &BTreeMap::new()).unwrap();
        assert!(c.validate().is_empty());
        assert!(!c.setup.done);
        assert!(c.assets.is_empty());
    }

    #[test]
    fn example_is_valid() {
        let c = parse(EXAMPLE, &BTreeMap::new()).unwrap();
        let errs = c.validate();
        assert!(errs.is_empty(), "{errs:?}");
        assert!(c.assets.len() >= 5);
    }

    #[test]
    fn secrets_are_substituted() {
        let mut secrets = BTreeMap::new();
        secrets.insert("token".to_string(), "abc".to_string());
        let mut v: toml::Value = toml::from_str("[x]\nt = \"secret:token\"\nl = [\"secret:token\"]").unwrap();
        let mut missing = vec![];
        substitute(&mut v, &secrets, &mut missing);
        assert_eq!(v["x"]["t"].as_str(), Some("abc"));
        assert!(missing.is_empty());
        let mut v: toml::Value = toml::from_str("t = \"secret:nope\"").unwrap();
        substitute(&mut v, &secrets, &mut missing);
        assert_eq!(missing, vec!["nope".to_string()]);
    }
}
