//! Driver SDK.
//!
//! A driver talks to one device and maps it onto the device class contracts: it describes
//! the assets and capabilities the device offers, reports channel values, applies control
//! values with read-back, and releases control. Transports (Modbus, HTTP, MQTT) and the
//! declarative profile engine live here so vendor drivers stay small.

use core::time::Duration;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::Http;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Quality;
use serde::{Deserialize, Serialize};

pub mod capture;
pub mod codec;
pub mod counter;
pub mod digest;
pub mod eybond;
pub mod http_json;
pub mod modbus;
pub mod mqtt;
pub mod profile;
pub mod site;

/// One asset a device provides (a hybrid inverter provides PV, battery and grid meter).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssetDescription {
    /// Key local to the driver; the configuration maps it to a site asset.
    pub key: String,
    pub kind: AssetKind,
    pub capabilities: Vec<Capability>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct DeviceDescription {
    pub vendor: String,
    pub model: String,
    #[serde(default)]
    pub serial: Option<String>,
    #[serde(default)]
    pub firmware: Option<String>,
    pub assets: Vec<AssetDescription>,
}

impl DeviceDescription {
    pub fn asset(&self, key: &str) -> Option<&AssetDescription> {
        self.assets.iter().find(|a| a.key == key)
    }
}

/// How a value reached us.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Path {
    #[default]
    Local,
    Cloud,
}

/// A new channel value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelUpdate {
    pub asset: String,
    pub channel: Channel,
    pub value: Value,
    pub at: Timestamp,
    pub quality: Quality,
    #[serde(default)]
    pub path: Path,
}

impl ChannelUpdate {
    pub fn new(asset: impl Into<String>, channel: Channel, value: Value, at: Timestamp) -> Self {
        Self {
            asset: asset.into(),
            channel,
            value,
            at,
            quality: Quality::Measured,
            path: Path::Local,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("connection: {0}")]
    Connect(String),
    #[error("timeout")]
    Timeout,
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("device refused: {0}")]
    Device(String),
    #[error("not supported: {0}")]
    Unsupported(String),
    #[error("configuration: {0}")]
    Config(String),
    #[error(transparent)]
    Http(#[from] openhems_http::Error),
}

impl Error {
    /// Whether the connection should be re-established.
    pub fn is_connection(&self) -> bool {
        matches!(self, Error::Connect(_) | Error::Timeout)
            || matches!(self, Error::Http(e) if e.is_transient())
    }
}

pub type Result<T> = core::result::Result<T, Error>;

/// Time source; tests and the simulator use a virtual clock.
pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// What a driver gets from the runtime.
#[derive(Clone)]
pub struct DriverCx {
    pub clock: Arc<dyn Clock>,
    pub http: Arc<dyn Http>,
    pub capture: Option<capture::Capture>,
    /// The latest measurements of the whole site (absent in tests and one-off tools).
    pub site: Option<site::SiteView>,
}

impl DriverCx {
    pub fn new(clock: Arc<dyn Clock>, http: Arc<dyn Http>) -> Self {
        Self {
            clock,
            http,
            capture: None,
            site: None,
        }
    }

    pub fn with_site(mut self, site: site::SiteView) -> Self {
        self.site = Some(site);
        self
    }

    /// A copy of the site's latest measurements (empty without a site).
    pub fn site(&self) -> site::Snapshot {
        self.site
            .as_ref()
            .map(site::SiteView::snapshot)
            .unwrap_or_default()
    }

    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }
}

#[async_trait]
pub trait Driver: Send {
    /// The assets and capabilities this device provides. May change after `connect`
    /// (models discovered on the device).
    fn describe(&self) -> DeviceDescription;

    /// How often `poll` should run.
    fn poll_interval(&self) -> Duration {
        Duration::from_secs(5)
    }

    /// Opens the connection and prepares the device (watchdogs, remote mode).
    async fn connect(&mut self, cx: &DriverCx) -> Result<()>;

    /// Reads the device.
    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>>;

    /// Applies a control value and reads back what the device accepted.
    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome>;

    /// Hands every control back to the device's own behaviour.
    async fn release(&mut self, cx: &DriverCx) -> Result<()>;

    /// Called regularly between polls for keep-alive writes (watchdogs). Default: nothing.
    async fn keepalive(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    /// How often [`Driver::keepalive`] must run when that is more often than the poll
    /// interval (watchdogs with short timeouts).
    fn keepalive_interval(&self) -> Option<Duration> {
        None
    }
}

/// Compares an applied value with its read-back.
pub fn outcome(want: &Value, read_back: Option<Value>, tolerance: f64) -> ApplyOutcome {
    match read_back {
        Some(rb) if rb.close_to(want, tolerance) => ApplyOutcome::Applied { read_back: Some(rb) },
        Some(rb) => ApplyOutcome::Ignored {
            detail: format!("device reports {rb}, wanted {want}"),
            read_back: Some(rb),
        },
        None => ApplyOutcome::Applied { read_back: None },
    }
}
