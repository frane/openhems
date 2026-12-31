//! EEBUS: OpenHEMS as one SHIP node with a CEM entity that plays three roles.
//!
//! - **Controllable System (LPC)** towards the grid operator's control box: OpenHEMS
//!   receives consumption limits, keeps the heartbeat and failsafe rules, and hands the
//!   limit in force to the controller (§14a EnWG in EMS mode).
//! - **Energy Guard (LPC)** towards devices: heat pumps, wallboxes and other controllable
//!   systems get consumption limits from OpenHEMS.
//! - **Monitoring Appliance (MPC)** towards devices: their power is read.
//!
//! Identity (key and certificate) and the trust store persist in a state directory; peers
//! are trusted by SKI from the configuration or approved in the web interface.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use eebus::model::ElectricalConnectionPhaseName as Phase;
use eebus::model::{AddressDevice, DeviceType, EntityType};
use eebus::runtime::{Hub, HubEvent, Node, TrustStore, TrustedPeer};
use eebus::ship::{ShipId, Ski};
use eebus::spine::{Engine, LocalDevice, LocalEntity};
use eebus::tls::ShipTls;
use eebus::usecases::emobility::charging::{self, ChargingCurrents, OverloadGuardActor};
use eebus::usecases::emobility::{evcc, evcem, evsoc, opev, oscev};
use eebus::usecases::limitation::{
    self, ControllableSystem, ControllableSystemActor, CsConfig, CsFeatures, EffectiveLimit,
    EnergyGuardActor, FailsafeValues, GuardEvent, LimitWrite, LimitationState,
};
use eebus::usecases::monitoring::{self, MonitoringApplianceActor};
use eebus::usecases::monitoring::{Measurand, Quantity};
use eebus::usecases::{lpc, lpp, mgcp, mpc, ohpcf};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Direction, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

const IANA_PEN: &str = "46925";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EebusPeer {
    /// SKI of the peer (40 hex digits, spaces allowed).
    pub ski: String,
    /// Address to dial when mDNS is not available, e.g. "192.168.1.20:4712".
    #[serde(default)]
    pub address: Option<String>,
}

/// Devices known to speak EEBUS, for the catalog: (id, vendor, model, products, kind).
/// They pair by SKI: the device shows its own, and openHEMS's SKI is entered on the
/// device or in its app.
#[allow(clippy::type_complexity)]
pub const CATALOG: &[(&str, &str, &str, &[&str], &str)] = &[
    (
        "eebus-elli-2",
        "Elli",
        "Charger 2 (EEBUS)",
        &[
            "Elli Charger Connect 2",
            "Elli Charger Pro 2",
            "Elli Charger Pro Eichrecht 2",
            "Volkswagen Charger Connect 2",
            "Volkswagen Charger Pro 2",
            "Volkswagen Charger Pro Eichrecht 2",
            "Skoda Charger Connect",
            "Skoda Charger Pro",
            "Skoda Charger Pro Eichrecht",
            "Cupra Charger Connect 2",
            "Cupra Charger Pro 2",
            "Cupra Charger Pro Eichrecht 2",
        ],
        "wallbox",
    ),
    (
        "eebus-elli",
        "Elli",
        "Charger Connect and Pro, first generation (EEBUS)",
        &[
            "Elli Charger Connect",
            "Elli Charger Pro",
            "Volkswagen ID. Charger Connect",
            "Volkswagen ID. Charger Pro",
            "Skoda iV Charger Connect",
            "Skoda iV Charger Connect+",
            "Cupra Charger Connect",
            "Cupra Charger Pro",
            "Audi Wallbox plus",
            "Audi Wallbox pro",
        ],
        "wallbox",
    ),
    (
        "eebus-porsche",
        "Porsche",
        "Wallbox and Mobile Charger (EEBUS)",
        &[
            "Porsche Wallbox",
            "Porsche Mobile Charger Connect",
            "Porsche Mobile Charger Plus",
        ],
        "wallbox",
    ),
    ("eebus-evbox", "EVBox", "Livo (EEBUS)", &["EVBox Livo"], "wallbox"),
    (
        "eebus-ghost",
        "eSystems",
        "ghostONE (EEBUS)",
        &["eSystems ghostONE", "Kontron Solar Charger", "Steca StecaCharger"],
        "wallbox",
    ),
    (
        "eebus-wallbox",
        "EEBUS",
        "Wallbox",
        &["Any EEBUS wallbox"],
        "wallbox",
    ),
    (
        "eebus-bosch",
        "Bosch",
        "Heat pumps with EEBUS",
        &[
            "Bosch Compress 3800i AW",
            "Bosch Compress 5800i AW",
            "Bosch Compress 6800i AW",
            "Bosch Compress 8800i AW",
            "Buderus Logatherm WLW166i MBB AR",
            "Buderus Logatherm WLW176i MB AR",
            "Buderus Logatherm WLW186i MB AR",
            "Buderus Logatherm WLW186i MBE+ AR",
            "Buderus Kaskade WLW MBE+ mit Logamatic WPM400 K",
        ],
        "heat_pump",
    ),
    (
        "eebus-vaillant",
        "Vaillant",
        "Heat pumps with EEBUS",
        &[
            "Vaillant aroTHERM plus",
            "Wolf CHA-Monoblock",
            "Wolf FHA-Monoblock",
        ],
        "heat_pump",
    ),
    (
        "eebus-heat-pump",
        "EEBUS",
        "Heat pump",
        &["Any EEBUS heat pump"],
        "heat_pump",
    ),
    (
        "eebus-meter",
        "EEBUS",
        "Meter or other device",
        &["EEBUS grid meter", "EEBUS consumer meter"],
        "meter",
    ),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EebusConfig {
    #[serde(default = "port")]
    pub port: u16,
    #[serde(default = "dir")]
    pub state_dir: PathBuf,
    /// Act as Controllable System towards a control box.
    #[serde(default = "yes")]
    pub controllable_system: bool,
    /// Limit applied when the control box goes silent (W).
    #[serde(default = "failsafe")]
    pub failsafe_w: f64,
    /// LPC failsafe advertised to each downstream EEBUS device (W).
    /// Independent of the grid control box's household limit.
    #[serde(default = "failsafe")]
    pub device_failsafe_w: f64,
    /// Nominal maximum consumption of the household (W).
    #[serde(default)]
    pub nominal_max_w: Option<f64>,
    /// Also act as Controllable System for production limits (LPP, feed-in caps).
    #[serde(default)]
    pub production_limit: bool,
    /// Feed-in limit applied when the control box goes silent (W); none = no limit.
    #[serde(default)]
    pub production_failsafe_w: Option<f64>,
    /// Nominal maximum feed-in of the site (W), usually the installed PV power.
    #[serde(default)]
    pub production_nominal_max_w: Option<f64>,
    /// Trusted peers: control boxes and devices.
    #[serde(default)]
    pub peers: Vec<EebusPeer>,
    /// Announce and browse with mDNS.
    #[serde(default = "yes")]
    pub mdns: bool,
    #[serde(default = "product")]
    pub name: String,
}

fn port() -> u16 {
    4712
}
fn dir() -> PathBuf {
    PathBuf::from("eebus")
}
fn yes() -> bool {
    true
}
fn failsafe() -> f64 {
    4200.0
}
fn product() -> String {
    "openHEMS".into()
}

/// What the service publishes for the runtime and drivers.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub ski: String,
    pub port: Option<u16>,
    /// The LPC state towards the control box and the limit in force.
    pub lpc_state: Option<String>,
    pub lpc_limit_w: Option<f64>,
    pub lpc_failsafe: bool,
    /// The LPP state and the feed-in limit in force.
    pub lpp_state: Option<String>,
    pub lpp_limit_w: Option<f64>,
    pub lpp_failsafe: bool,
    /// Per peer SKI: connected, device address.
    pub peers: BTreeMap<String, PeerInfo>,
    /// Peers asking to be trusted.
    pub pending: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct PeerInfo {
    pub connected: bool,
    pub device: Option<String>,
    pub controllable: bool,
    pub ready: bool,
    pub power_w: Option<f64>,
    pub applied_limit_w: Option<Option<f64>>,
    /// What OpenHEMS last asked for; the guard may hold it back (five-minute spacing).
    pub required_w: Option<Option<f64>>,
    pub nominal_max_w: Option<f64>,
    /// A wallbox answering OPEV (per-phase current limits).
    pub ev: bool,
    /// The car's charging band (min, max A), once it said so.
    pub ev_band: Option<(f64, f64)>,
    /// Currents per phase (EVCEM or MPC), A.
    pub currents: [Option<f64>; 3],
    /// The car's state of charge (EVSOC), %.
    pub ev_soc: Option<f64>,
    /// The car's identification (EVCC: its ISO 15118 MAC address).
    pub ev_id: Option<String>,
    /// The car's maximum charge power (EVCC), W.
    pub ev_max_w: Option<f64>,
    /// How the car talks to the wallbox (EVCC): `iso15118-2ed1`, `iso15118-2ed2`, `iec61851`.
    pub ev_standard: Option<String>,
    /// A heat pump compressor offering flexibility (OHPCF): (power W, running).
    pub compressor: Option<(Option<f64>, bool)>,
    /// Grid connection point power (MGCP), W, import positive.
    pub grid_w: Option<f64>,
}

enum Cmd {
    Limit { ski: String, watts: Option<f64> },
    Current { ski: String, amps: Option<f64> },
    Compressor { ski: String, run: bool },
    Approve { ski: String },
}

/// Handle to the running service.
#[derive(Clone)]
pub struct Eebus {
    status: Arc<Mutex<Status>>,
    tx: mpsc::Sender<Cmd>,
}

/// Parses a SKI written with or without separators.
pub fn parse_ski(s: &str) -> std::result::Result<Ski, String> {
    let n = normalize_ski(s);
    if n.len() != 40 {
        return Err(format!(
            "SKI `{s}`: expected 40 hexadecimal characters (shown on the device, in its app or by `openhems discover`)"
        ));
    }
    n.parse().map_err(|e| format!("SKI `{s}`: {e:?}"))
}

pub fn normalize_ski(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_lowercase()
}

impl Eebus {
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    /// The consumption limit the control box has in force (None = unlimited).
    pub fn grid_limit(&self) -> Option<(f64, bool)> {
        let s = self.status.lock().unwrap();
        s.lpc_limit_w.map(|w| (w, s.lpc_failsafe))
    }

    /// The feed-in limit the control box has in force (None = unlimited).
    pub fn production_limit(&self) -> Option<(f64, bool)> {
        let s = self.status.lock().unwrap();
        s.lpp_limit_w.map(|w| (w, s.lpp_failsafe))
    }

    pub async fn limit(&self, ski: &str, watts: Option<f64>) -> std::result::Result<(), String> {
        self.tx
            .send(Cmd::Limit {
                ski: normalize_ski(ski),
                watts,
            })
            .await
            .map_err(|_| "EEBUS service stopped".to_string())
    }

    /// Per-phase current limit for a wallbox over OPEV (obligation) and OSCEV
    /// (recommendation); `None` lifts the curtailment.
    pub async fn current(&self, ski: &str, amps: Option<f64>) -> std::result::Result<(), String> {
        self.tx
            .send(Cmd::Current {
                ski: normalize_ski(ski),
                amps,
            })
            .await
            .map_err(|_| "EEBUS service stopped".to_string())
    }

    /// Starts (or stops) a heat pump compressor's offered process (OHPCF).
    pub async fn compressor(&self, ski: &str, run: bool) -> std::result::Result<(), String> {
        self.tx
            .send(Cmd::Compressor {
                ski: normalize_ski(ski),
                run,
            })
            .await
            .map_err(|_| "EEBUS service stopped".to_string())
    }

    pub async fn approve(&self, ski: &str) {
        let _ = self
            .tx
            .send(Cmd::Approve {
                ski: normalize_ski(ski),
            })
            .await;
    }

    pub fn peer(&self, ski: &str) -> Option<PeerInfo> {
        self.status
            .lock()
            .unwrap()
            .peers
            .get(&normalize_ski(ski))
            .cloned()
    }
}

fn identity(dir: &Path, ship_id: &str) -> std::result::Result<eebus::cert::Identity, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let (kp, cp) = (dir.join("identity.key.pem"), dir.join("identity.cert.pem"));
    match (std::fs::read_to_string(&kp), std::fs::read_to_string(&cp)) {
        (Ok(k), Ok(c)) => eebus::cert::Identity::from_pem(&c, &k).map_err(|e| e.to_string()),
        _ => {
            let id =
                eebus::cert::self_signed(eebus::cert::CertParams::new(ship_id)).map_err(|e| e.to_string())?;
            std::fs::write(&kp, id.key_pem()).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&kp, std::fs::Permissions::from_mode(0o600));
            }
            std::fs::write(&cp, id.certificate_pem()).map_err(|e| e.to_string())?;
            Ok(id)
        }
    }
}

fn trust_store(dir: &Path) -> TrustStore {
    std::fs::read_to_string(dir.join("trust.json"))
        .ok()
        .and_then(|j| TrustStore::from_json(&j).ok())
        .unwrap_or_default()
}

fn save_trust(dir: &Path, t: &TrustStore) {
    if let Ok(j) = t.to_json() {
        let _ = std::fs::write(dir.join("trust.json"), j);
    }
}

type Build = (
    Engine,
    Option<limitation::ControllableSystemBuilder>,
    Option<limitation::ControllableSystemBuilder>,
    eebus::model::FeatureAddress,
    eebus::model::FeatureAddress,
);

fn build(cfg: &EebusConfig) -> std::result::Result<Build, String> {
    let mut device = LocalDevice::new(
        &format!("i:{IANA_PEN}"),
        &cfg.name,
        DeviceType::EnergyManagementSystem,
    )
    .expect("device address");
    let mut entity = LocalEntity::new([1], EntityType::CEM)
        .with_feature(limitation::client_feature(10))
        .with_feature(limitation::device_diagnosis_feature(3));
    if cfg.controllable_system {
        entity = entity
            .with_feature(limitation::load_control_feature(1))
            .with_feature(limitation::device_configuration_feature(2))
            .with_feature(limitation::device_diagnosis_client_feature(5))
            .with_feature(limitation::electrical_connection_feature(4));
    }
    device.add_entity(entity).expect("entity");
    // Keep the original entity layout for existing peers. EEBUS 0.20 also
    // supports serving both directions on one entity.
    if cfg.production_limit {
        device
            .add_entity(
                LocalEntity::new([2], EntityType::CEM)
                    .with_feature(limitation::load_control_feature(1))
                    .with_feature(limitation::device_configuration_feature(2))
                    .with_feature(limitation::device_diagnosis_feature(3))
                    .with_feature(limitation::device_diagnosis_client_feature(5))
                    .with_feature(limitation::electrical_connection_feature(4)),
            )
            .expect("entity");
    }
    let lpp = cfg
        .production_limit
        .then(|| -> std::result::Result<_, String> {
            let features = CsFeatures {
                load_control: device.address_of(&[2], 1),
                device_configuration: device.address_of(&[2], 2),
                device_diagnosis: device.address_of(&[2], 3),
                device_diagnosis_client: device.address_of(&[2], 5),
            };
            // Without a failsafe value the system stays unlimited when the box goes silent.
            let failsafe = cfg
                .production_failsafe_w
                .unwrap_or(cfg.production_nominal_max_w.unwrap_or(1.0e7));
            let mut c = CsConfig::new(failsafe, Duration::from_secs(2 * 3600)).on_cem();
            if let Some(n) = cfg.production_nominal_max_w {
                c = c.with_nominal_max(n);
            }
            let system = ControllableSystem::new(c, Duration::ZERO).map_err(|e| e.to_string())?;
            Ok(ControllableSystemActor::builder(features)
                .production(system)
                .with_electrical_connection(device.address_of(&[2], 4)))
        })
        .transpose()?;
    // One charging guard manages both OPEV and OSCEV per EV entity.
    device
        .add_entity(
            LocalEntity::new([3], EntityType::CEM)
                .with_feature(limitation::client_feature(1))
                .with_feature(OverloadGuardActor::device_diagnosis_feature(2)),
        )
        .expect("entity");
    let client = device.address_of(&[1], 10);
    let diagnosis = device.address_of(&[1], 3);
    let cs = cfg
        .controllable_system
        .then(|| -> std::result::Result<_, String> {
            let features = CsFeatures {
                load_control: device.address_of(&[1], 1),
                device_configuration: device.address_of(&[1], 2),
                device_diagnosis: diagnosis.clone(),
                device_diagnosis_client: device.address_of(&[1], 5),
            };
            let electrical = device.address_of(&[1], 4);
            let mut c = CsConfig::new(cfg.failsafe_w, Duration::from_secs(2 * 3600)).on_cem();
            if let Some(n) = cfg.nominal_max_w {
                c = c.with_nominal_max(n);
            }
            let system = ControllableSystem::new(c, Duration::ZERO).map_err(|e| e.to_string())?;
            Ok(ControllableSystemActor::builder(features)
                .consumption(system)
                .with_electrical_connection(electrical))
        })
        .transpose()?;
    let mut engine = Engine::new(device);
    if cfg.controllable_system {
        engine.add_use_case([1], 1, &lpc::CONTROLLABLE_SYSTEM);
    }
    if cfg.production_limit {
        engine.add_use_case([2], 1, &lpp::CONTROLLABLE_SYSTEM);
    }
    engine.add_use_case([1], 1, &lpc::ENERGY_GUARD);
    engine.add_use_case([1], 1, &mpc::MONITORING_APPLIANCE);
    engine.add_use_case([1], 1, &mgcp::MONITORING_APPLIANCE);
    engine.add_use_case([3], 1, &opev::ENERGY_GUARD);
    engine.add_use_case([3], 1, &oscev::CEM);
    engine.add_use_case([1], 1, &evcem::ENERGY_GUARD);
    engine.add_use_case([1], 1, &evsoc::MONITORING_APPLIANCE);
    engine.add_use_case([1], 1, &evcc::CEM);
    engine.add_use_case([1], 1, &ohpcf::CEM);
    Ok((engine, cs, lpp, client, diagnosis))
}

/// Starts the service; runs until the process ends.
pub async fn start(cfg: EebusConfig) -> std::result::Result<Eebus, String> {
    let ship_id = ShipId::new(IANA_PEN, &cfg.name);
    let id = identity(&cfg.state_dir, ship_id.as_str())?;
    let ski = id.ski;
    let trust = trust_store(&cfg.state_dir);
    for p in &cfg.peers {
        let s = parse_ski(&p.ski)?;
        trust.remember(TrustedPeer::new(s));
    }
    let node = Node::new(ship_id.as_str(), ShipTls::new(id), trust.clone());
    let (mut engine, cs, lpp, client, diagnosis) = build(&cfg)?;
    let cs = cs
        .map(|b| b.install(&mut engine, Duration::ZERO))
        .transpose()
        .map_err(|e| e.to_string())?;
    let lpp = lpp
        .map(|b| b.install(&mut engine, Duration::ZERO))
        .transpose()
        .map_err(|e| e.to_string())?;
    // 0.20 requires explicit downstream failsafe values. Keep the device-side
    // value independent of the household control-box failsafe.
    let guard = EnergyGuardActor::new(
        client.clone(),
        diagnosis.clone(),
        FailsafeValues::new(Duration::from_secs(2 * 3600)).consumption(cfg.device_failsafe_w),
        Duration::ZERO,
    )
    .map_err(|e| e.to_string())?;
    let mut hub = Hub::new(node, engine);
    let bound = hub
        .listen(("0.0.0.0", cfg.port))
        .await
        .map_err(|e| e.to_string())?;
    for p in &cfg.peers {
        if let Some(a) = &p.address {
            let addr: SocketAddr = a.parse().map_err(|e| format!("{a}: {e}"))?;
            let s = parse_ski(&p.ski)?;
            hub.remember(s, addr);
        }
    }
    let mdns = if cfg.mdns {
        let record = eebus::ship::ShipTxtRecord::new(ship_id.clone(), ski)
            .with_brand("openHEMS")
            .with_model("openHEMS")
            .with_device_type("EnergyManagementSystem");
        match eebus::mdns::Mdns::new() {
            Ok(mut m) => {
                let _ = m.announce(
                    ship_id.as_str(),
                    &record,
                    bound.port(),
                    eebus::mdns::Addresses::auto(),
                );
                let _ = hub.browse(&m);
                Some(m)
            }
            Err(e) => {
                tracing::warn!("EEBUS: no mDNS ({e}); peers need an address");
                None
            }
        }
    } else {
        None
    };
    let status = Arc::new(Mutex::new(Status {
        ski: ski.to_display_string(),
        port: Some(bound.port()),
        ..Default::default()
    }));
    tracing::info!(
        "EEBUS node {} on port {} (SKI {})",
        ship_id.as_str(),
        bound.port(),
        ski.to_display_string()
    );
    let (tx, rx) = mpsc::channel(32);
    let st = status.clone();
    let dir = cfg.state_dir.clone();
    tokio::spawn(async move {
        let _keep = mdns;
        run(hub, cs, lpp, guard, client, diagnosis, st, rx, trust, dir).await;
    });
    Ok(Eebus { status, tx })
}

#[allow(clippy::too_many_arguments)]
async fn run(
    mut hub: Hub,
    mut cs: Option<ControllableSystemActor>,
    mut lpp: Option<ControllableSystemActor>,
    mut guard: EnergyGuardActor,
    client: eebus::model::FeatureAddress,
    diagnosis: eebus::model::FeatureAddress,
    status: Arc<Mutex<Status>>,
    mut rx: mpsc::Receiver<Cmd>,
    trust: TrustStore,
    dir: PathBuf,
) {
    let now = hub.now();
    let on = |entity: u32, feature: u32| {
        let mut a = diagnosis.clone();
        a.entity = Some(vec![entity.into()]);
        a.feature = Some(feature.into());
        a
    };
    let mut ev_guard = OverloadGuardActor::new(on(3, 1), on(3, 2), now);
    let mut ev_peers: BTreeMap<String, Vec<charging::EvPeer>> = BTreeMap::new();
    let mut compressors: BTreeMap<String, (ohpcf::CompressorPeer, Option<ohpcf::CompressorOffer>)> =
        BTreeMap::new();
    let ohpcf_client = client.clone();
    let evcc_client = client.clone();
    // EVCC: what each car says about itself, by SKI, and the features it says it from.
    let mut cars: BTreeMap<String, (Vec<eebus::model::FeatureAddress>, evcc::EvReader)> = BTreeMap::new();
    // Units found under MGCP: their power is the grid connection point's.
    let mut grid_units: Vec<monitoring::UnitId> = Vec::new();
    let mut monitor = MonitoringApplianceActor::new(client);
    // SKI → SPINE device address, and back.
    let mut devices: BTreeMap<String, AddressDevice> = BTreeMap::new();
    let publish_cs = |cs: &Option<ControllableSystemActor>, status: &Arc<Mutex<Status>>| {
        if let Some(sys) = cs.as_ref().and_then(|a| a.system(lpc::DIRECTION)) {
            let mut s = status.lock().unwrap();
            s.lpc_state = Some(format!("{:?}", sys.state()));
            match sys.effective_limit() {
                EffectiveLimit::Active(_) => {
                    s.lpc_limit_w = sys.effective_limit().watts();
                    s.lpc_failsafe = false;
                }
                EffectiveLimit::Failsafe(_) => {
                    // A restart runs on the failsafe value until the box speaks.
                    s.lpc_limit_w = sys.effective_limit().watts();
                    s.lpc_failsafe = true;
                }
                _ => {
                    s.lpc_limit_w = None;
                    s.lpc_failsafe = sys.state() == LimitationState::FailsafeState;
                }
            }
        }
    };
    let publish_lpp = |cs: &Option<ControllableSystemActor>, status: &Arc<Mutex<Status>>| {
        if let Some(sys) = cs.as_ref().and_then(|a| a.system(lpp::DIRECTION)) {
            let mut s = status.lock().unwrap();
            s.lpp_state = Some(format!("{:?}", sys.state()));
            let l = sys.effective_limit();
            s.lpp_failsafe = matches!(l, EffectiveLimit::Failsafe(_));
            s.lpp_limit_w = match l {
                EffectiveLimit::Active(_) | EffectiveLimit::Failsafe(_) => l.watts(),
                _ => None,
            };
        }
    };
    publish_cs(&cs, &status);
    publish_lpp(&lpp, &status);
    loop {
        if let Some(a) = &cs {
            hub.wake_at(a.poll_timeout());
        }
        if let Some(a) = &lpp {
            hub.wake_at(a.poll_timeout());
        }
        hub.wake_at(guard.poll_timeout());
        hub.wake_at(ev_guard.poll_timeout());
        hub.wake_at(hub.now() + Duration::from_secs(1));
        let now = hub.now();
        let ev = tokio::select! {
            e = hub.next() => match e {
                Ok(e) => e,
                Err(e) => {
                    tracing::error!("EEBUS stopped: {e}");
                    return;
                }
            },
            Some(cmd) = rx.recv() => {
                match cmd {
                    Cmd::Limit { ski, watts } => {
                        if let Some(dev) = devices.get(&ski) {
                            let w = match watts {
                                Some(w) => LimitWrite::active(w),
                                None => LimitWrite::deactivated(),
                            };
                            match guard.require(dev, lpc::DIRECTION, Some(w)) {
                                Ok(()) => {
                                    status.lock().unwrap().peers.entry(ski.clone()).or_default().required_w =
                                        Some(watts);
                                }
                                Err(e) => tracing::warn!("EEBUS limit for {ski}: {e:?}"),
                            }
                        }
                    }
                    Cmd::Current { ski, amps } => {
                        if let Some(peers) = ev_peers.get(&ski) {
                            let c = amps.map_or_else(ChargingCurrents::default, ChargingCurrents::same);
                            // The public driver addresses a wallbox by SKI, not by socket.
                            // Do not multiply a device-level current request across several EVs.
                            if let [peer] = peers.as_slice() {
                                for &purpose in &peer.purposes {
                                    if let Err(e) = ev_guard.require(hub.engine_mut(), &peer.unit, purpose, c, now) {
                                        tracing::warn!("EEBUS current for {ski}: {e:?}");
                                    }
                                }
                            } else if peers.len() > 1 {
                                tracing::warn!("EEBUS current for {ski}: ambiguous EV entity");
                            }
                        }
                    }
                    Cmd::Compressor { ski, run } => {
                        if let Some((peer, Some(offer))) = compressors.get(&ski) {
                            let data = if run && offer.is_available() {
                                Some(ohpcf::activate(offer.sequence, Duration::ZERO))
                            } else if !run && offer.is_active() && offer.is_stoppable {
                                Some(ohpcf::stop(offer.sequence))
                            } else {
                                None
                            };
                            if let Some(d) = data {
                                hub.engine_mut().write(&peer.flexibility, &ohpcf_client, d, true, now);
                            }
                        }
                    }
                    Cmd::Approve { ski } => {
                        if let Ok(s) = ski.parse::<Ski>() {
                            hub.approve(s);
                            trust.remember(TrustedPeer::new(s));
                            save_trust(&dir, &trust);
                        }
                    }
                }
                continue;
            }
        };
        let mut reports = Vec::new();
        match ev {
            HubEvent::TrustRequested { peer, .. } => {
                let k = normalize_ski(&peer.ski.to_display_string());
                tracing::info!(
                    "EEBUS: {k} asks to be trusted; approve it in the configuration or the web interface"
                );
                let mut s = status.lock().unwrap();
                if !s.pending.contains(&k) {
                    s.pending.push(k);
                }
            }
            HubEvent::Connected { ski, .. } => {
                let k = normalize_ski(&ski.to_display_string());
                status.lock().unwrap().peers.entry(k).or_default().connected = true;
            }
            HubEvent::Disconnected { ski, reason } => {
                let k = normalize_ski(&ski.to_display_string());
                tracing::info!("EEBUS: {k} disconnected: {reason}");
                if let Some(p) = status.lock().unwrap().peers.get_mut(&k) {
                    p.connected = false;
                    p.ready = false;
                }
            }
            HubEvent::PeerDiscovered { device, ski } => {
                let k = normalize_ski(&ski.to_display_string());
                devices.insert(k.clone(), device.clone());
                let remote = hub.engine().peer(&device).cloned();
                let mut controllable = false;
                if let Some(remote) = remote {
                    if let Some(peer) = limitation::locate(&remote, lpc::DIRECTION) {
                        controllable = guard.attach(hub.engine_mut(), peer, now).is_ok();
                    }
                    for (name, actor) in [
                        (mpc::MONITORED_UNIT.name, mpc::MONITORED_UNIT.actor),
                        (
                            mgcp::GRID_CONNECTION_POINT.name,
                            mgcp::GRID_CONNECTION_POINT.actor,
                        ),
                        (evcem::EV.name, evcem::EV.actor),
                        (evsoc::EV.name, evsoc::EV.actor),
                    ] {
                        if let Some(unit) = monitoring::locate(&remote, name, actor) {
                            if name == mgcp::GRID_CONNECTION_POINT.name {
                                grid_units.push(unit.id());
                            }
                            monitor.attach(hub.engine_mut(), unit, now);
                        }
                    }
                    let peers = charging::locate_all(&remote);
                    let ev = matches!(peers.as_slice(), [p] if p.purposes.contains(&opev::PURPOSE));
                    for peer in &peers {
                        ev_guard.attach(hub.engine_mut(), peer.clone(), now);
                    }
                    ev_peers.insert(k.clone(), peers);
                    if let Some(uc) = remote.use_case(evcc::EV.name, evcc::EV.actor) {
                        use eebus::model::{FeatureType, Function, Role};
                        // Descriptions first: they say which of the car's ids is which.
                        let wanted = [
                            (
                                FeatureType::DeviceConfiguration,
                                &[
                                    Function::DeviceConfigurationKeyValueDescriptionListData,
                                    Function::DeviceConfigurationKeyValueListData,
                                ][..],
                            ),
                            (
                                FeatureType::ElectricalConnection,
                                &[
                                    Function::ElectricalConnectionParameterDescriptionListData,
                                    Function::ElectricalConnectionPermittedValueSetListData,
                                ][..],
                            ),
                            (
                                FeatureType::Identification,
                                &[Function::IdentificationListData][..],
                            ),
                        ];
                        let mut features = Vec::new();
                        for (ft, functions) in wanted {
                            let Some(addr) = remote.address_of(uc, &ft, Role::Server) else {
                                continue;
                            };
                            hub.engine_mut().request_subscription(&evcc_client, &addr, now);
                            for f in functions {
                                hub.engine_mut().read(&addr, &evcc_client, f.clone(), now);
                            }
                            features.push(addr);
                        }
                        let entry = cars.entry(k.clone()).or_default();
                        if entry.0 != features {
                            *entry = (features, evcc::EvReader::new());
                        }
                    } else if cars.remove(&k).is_some() {
                        let mut s = status.lock().unwrap();
                        if let Some(p) = s.peers.get_mut(&k) {
                            p.ev_id = None;
                            p.ev_max_w = None;
                            p.ev_standard = None;
                        }
                    }
                    if let Some(c) = ohpcf::locate(&remote) {
                        c.follow(hub.engine_mut(), &ohpcf_client, now);
                        compressors.insert(k.clone(), (c, None));
                    }
                    status.lock().unwrap().peers.entry(k.clone()).or_default().ev = ev;
                }
                let mut s = status.lock().unwrap();
                let p = s.peers.entry(k).or_default();
                p.device = Some(device.as_str().to_owned());
                p.controllable = controllable;
            }
            HubEvent::Spine(event) => {
                if let Some(a) = cs.as_mut() {
                    let _ = a.handle_event(hub.engine_mut(), &event, now);
                }
                if let Some(a) = lpp.as_mut() {
                    let _ = a.handle_event(hub.engine_mut(), &event, now);
                }
                reports.extend(guard.handle_event(hub.engine_mut(), &event, now));
                let _ = ev_guard.handle_event(hub.engine_mut(), &event, now);
                if let eebus::spine::SpineEvent::DataNotified {
                    feature, resolved, ..
                }
                | eebus::spine::SpineEvent::ReplyReceived {
                    feature, resolved, ..
                } = &event
                {
                    for (k, (features, reader)) in cars.iter_mut() {
                        if features.contains(feature) && reader.apply(resolved) {
                            let car = reader.profile();
                            let mut s = status.lock().unwrap();
                            let p = s.peers.entry(k.clone()).or_default();
                            p.ev_id = car.identification.as_ref().map(|i| i.value.clone());
                            p.ev_max_w = car.charging_power.and_then(|(_, max)| max);
                            p.ev_standard =
                                car.communication_standard.as_ref().map(|c| c.as_str().to_owned());
                        }
                    }
                    for (k, (peer, offer)) in compressors.iter_mut() {
                        if &peer.flexibility == feature {
                            *offer = ohpcf::CompressorOffer::read(resolved);
                            let mut s = status.lock().unwrap();
                            s.peers.entry(k.clone()).or_default().compressor =
                                offer.as_ref().map(|o| (o.power_watts, o.is_active()));
                        }
                    }
                }
                if !monitor.handle_event(hub.engine_mut(), &event, now).is_empty() {
                    let mut s = status.lock().unwrap();
                    for (k, dev) in &devices {
                        let Some(info) = s.peers.get_mut(k) else { continue };
                        for u in monitor.units().filter(|u| &u.id().device == dev) {
                            let Some(r) = monitor.readings(&u.id()) else {
                                continue;
                            };
                            let grid = grid_units.contains(&u.id());
                            if let Some(p) = r.total_power() {
                                if grid {
                                    info.grid_w = Some(p);
                                } else {
                                    info.power_w = Some(p);
                                }
                            }
                            for (i, ph) in [Phase::A, Phase::B, Phase::C].into_iter().enumerate() {
                                if let Some(a) = r.value(&Measurand::on(Quantity::Current, ph))
                                    && !grid
                                {
                                    info.currents[i] = Some(a);
                                }
                            }
                            if let Some(soc) = r.value(&Measurand::unphased(Quantity::StateOfCharge)) {
                                info.ev_soc = Some(soc);
                            }
                        }
                    }
                }
                // Charging bands come from the charging actor, not the monitoring actor.
                let mut s = status.lock().unwrap();
                for (k, peers) in &ev_peers {
                    s.peers.entry(k.clone()).or_default().ev_band = match peers.as_slice() {
                        [peer] => ev_guard.band_of(&peer.unit).and_then(|band| {
                            band.phases()
                                .filter_map(|phase| band.for_phase(phase))
                                .reduce(|(lo, hi), (min, max)| (lo.max(min), hi.min(max)))
                                .filter(|(lo, hi)| lo <= hi)
                        }),
                        _ => None,
                    };
                }
            }
            HubEvent::Tick => {
                if let Some(a) = cs.as_mut() {
                    let _ = a.handle_timeout(hub.engine_mut(), now);
                }
                if let Some(a) = lpp.as_mut() {
                    let _ = a.handle_timeout(hub.engine_mut(), now);
                }
                reports.extend(guard.handle_timeout(hub.engine_mut(), now));
                ev_guard.handle_timeout(hub.engine_mut(), now);
            }
            HubEvent::PeerKeysUpdated { .. } | HubEvent::Paired { .. } => save_trust(&dir, &trust),
            _ => {}
        }
        for r in reports {
            let mut s = status.lock().unwrap();
            let find = |d: &AddressDevice| devices.iter().find(|(_, v)| *v == d).map(|(k, _)| k.clone());
            match r {
                GuardEvent::Ready { device, .. } => {
                    if let Some(k) = find(&device) {
                        s.peers.entry(k).or_default().ready = true;
                    }
                }
                GuardEvent::ConstraintsLearned {
                    device, nominal_max, ..
                } => {
                    if let Some(k) = find(&device) {
                        s.peers.entry(k).or_default().nominal_max_w = Some(nominal_max.watts());
                    }
                }
                GuardEvent::LimitAccepted { device, limit, .. } => {
                    if let Some(k) = find(&device) {
                        s.peers.entry(k).or_default().applied_limit_w =
                            Some(limit.is_active.then(|| limit.watts()));
                    }
                }
                GuardEvent::LimitRefused {
                    device, limit, error, ..
                } => {
                    tracing::warn!(
                        "EEBUS: {} refused {:.0} W: {error}",
                        device.as_str(),
                        limit.watts()
                    );
                }
                _ => {}
            }
        }
        publish_cs(&cs, &status);
        publish_lpp(&lpp, &status);
    }
}

/// Driver for an EEBUS device (heat pump, wallbox, any LPC Controllable System with MPC).
pub struct EebusDevice {
    pub service: Eebus,
    pub ski: String,
    pub kind: AssetKind,
}

#[async_trait]
impl Driver for EebusDevice {
    fn describe(&self) -> DeviceDescription {
        let p = self.service.peer(&self.ski).unwrap_or_default();
        let mut caps = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::PowerLimit),
        ];
        if p.controllable || !p.connected {
            caps.push(Capability::Accepts(Control::PowerLimit(Direction::In)));
        }
        if p.ev {
            // Per-phase currents over OPEV/OSCEV. The car clamps to its own band: a
            // limit below its minimum does not pause charging (LPC does).
            caps.push(Capability::Accepts(Control::CurrentLimit));
            for ph in openhems_model::Phase::ALL {
                caps.push(Capability::Reads(Channel::PhaseCurrent(ph)));
            }
            // The car's ISO 15118 id, once it is plugged in (EVCC).
            caps.push(Capability::Reads(Channel::Identifier));
        }
        if p.compressor.is_some() {
            caps.push(Capability::Accepts(Control::Switch));
            caps.push(Capability::Reads(Channel::Active));
        }
        if p.grid_w.is_some() {
            caps.push(Capability::Reads(Channel::Power));
        }
        let mut assets = vec![AssetDescription {
            key: "device".into(),
            kind: self.kind,
            capabilities: caps,
        }];
        if p.ev_soc.is_some() || p.ev_max_w.is_some() {
            assets.push(AssetDescription {
                key: "vehicle".into(),
                kind: AssetKind::Vehicle,
                capabilities: vec![
                    Capability::Reads(Channel::Soc),
                    Capability::Reads(Channel::MaxChargePower),
                ],
            });
        }
        if p.grid_w.is_some() {
            assets.push(AssetDescription {
                key: "grid".into(),
                kind: AssetKind::Grid,
                capabilities: vec![Capability::Reads(Channel::Power)],
            });
        }
        DeviceDescription {
            vendor: "EEBUS".into(),
            model: p.device.unwrap_or_default(),
            serial: Some(self.ski.clone()),
            firmware: None,
            assets,
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        match self.service.peer(&self.ski) {
            Some(p) if p.connected => Ok(()),
            _ => Err(Error::Connect(format!("EEBUS peer {} not connected", self.ski))),
        }
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let p = self
            .service
            .peer(&self.ski)
            .filter(|p| p.connected)
            .ok_or_else(|| Error::Connect("EEBUS peer gone".into()))?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(w) = p.power_w {
            out.push(ChannelUpdate::new(
                "device",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(Some(l)) = p.applied_limit_w {
            out.push(ChannelUpdate::new(
                "device",
                Channel::PowerLimit,
                Value::Power(Power::watts(l)),
                now,
            ));
        }
        for (i, ph) in openhems_model::Phase::ALL.into_iter().enumerate() {
            if let Some(a) = p.currents[i] {
                out.push(ChannelUpdate::new(
                    "device",
                    Channel::PhaseCurrent(ph),
                    Value::Current(openhems_units::Current::amps(a)),
                    now,
                ));
            }
        }
        if let Some((_, running)) = p.compressor {
            out.push(ChannelUpdate::new(
                "device",
                Channel::Active,
                Value::Bool(running),
                now,
            ));
        }
        if let Some(soc) = p.ev_soc {
            out.push(ChannelUpdate::new(
                "vehicle",
                Channel::Soc,
                Value::Soc(openhems_units::Soc::percent(soc)),
                now,
            ));
        }
        if let Some(w) = p.ev_max_w {
            out.push(ChannelUpdate::new(
                "vehicle",
                Channel::MaxChargePower,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(id) = &p.ev_id {
            out.push(ChannelUpdate::new(
                "device",
                Channel::Identifier,
                Value::Text(id.clone()),
                now,
            ));
        }
        if let Some(g) = p.grid_w {
            out.push(ChannelUpdate::new(
                "grid",
                Channel::Power,
                Value::Power(Power::watts(g)),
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
        match (control, value) {
            (Control::CurrentLimit, v) => {
                let a = v.as_current().map(|c| c.a());
                self.service
                    .current(&self.ski, a.filter(|a| *a > 0.0))
                    .await
                    .map_err(Error::Device)?;
                return Ok(ApplyOutcome::Applied { read_back: None });
            }
            (Control::Switch, Value::Bool(on)) => {
                self.service
                    .compressor(&self.ski, *on)
                    .await
                    .map_err(Error::Device)?;
                return Ok(ApplyOutcome::Applied { read_back: None });
            }
            (Control::PowerLimit(Direction::In), _) => {}
            _ => return Err(Error::Unsupported(format!("{control}"))),
        }
        let w = value.as_power().map(|p| p.w());
        // A limit at or above the device's maximum is no limit.
        let nominal = self.service.peer(&self.ski).and_then(|p| p.nominal_max_w);
        let w = match (w, nominal) {
            (Some(w), Some(n)) if w >= n => None,
            (w, _) => w,
        };
        self.service.limit(&self.ski, w).await.map_err(Error::Device)?;
        // The acknowledgement arrives asynchronously; the next poll shows the limit.
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        if self.service.peer(&self.ski).is_some_and(|p| p.ev) {
            self.service
                .current(&self.ski, None)
                .await
                .map_err(Error::Device)?;
        }
        self.service.limit(&self.ski, None).await.map_err(Error::Device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skis() {
        assert_eq!(normalize_ski("5555 AAAA ffff 1111"), "5555aaaaffff1111");
    }

    #[test]
    fn legacy_trust_records_still_load() {
        let ski: Ski = "0123456789abcdef0123456789abcdef01234567".parse().unwrap();
        // 0.16 stored only the primary SKI; 0.20 flattens the key fields and
        // defaults the other key and update counter.
        let legacy = serde_json::json!({"peers": [{"ski": ski, "name": "box"}]});
        let store = TrustStore::from_json(&legacy.to_string()).unwrap();
        assert!(store.is_trusted(&ski));
        assert_eq!(store.peers()[0].name.as_deref(), Some("box"));
        let restored = TrustStore::from_json(&store.to_json().unwrap()).unwrap();
        assert!(restored.is_trusted(&ski));
    }

    #[tokio::test]
    async fn starts_and_persists_identity() {
        let dir = std::env::temp_dir().join(format!("openhems-eebus-{}", std::process::id()));
        let cfg = EebusConfig {
            port: 0,
            state_dir: dir.clone(),
            controllable_system: true,
            failsafe_w: 4200.0,
            device_failsafe_w: 4200.0,
            nominal_max_w: Some(30_000.0),
            production_limit: true,
            production_failsafe_w: None,
            production_nominal_max_w: Some(10_000.0),
            peers: vec![],
            mdns: false,
            name: "OpenHEMS-Test".into(),
        };
        let a = start(cfg.clone()).await.unwrap();
        let s = a.status();
        assert!(s.port.is_some_and(|p| p > 0));
        // Starts in the LPC init state with the failsafe value as the ceiling.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let st = a.status();
        assert!(st.lpc_state.is_some());
        let b = start(cfg.clone()).await.unwrap();
        assert_eq!(b.status().ski, s.ski, "identity persists");
        let mut invalid = cfg;
        invalid.failsafe_w = -1.0;
        assert!(
            start(invalid).await.is_err(),
            "reject invalid failsafe before starting"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
