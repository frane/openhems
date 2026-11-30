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
use eebus::model::{AddressDevice, DeviceType, EntityType};
use eebus::runtime::{Hub, HubEvent, Node, TrustStore, TrustedPeer};
use eebus::ship::{ShipId, Ski};
use eebus::spine::{Engine, LocalDevice, LocalEntity};
use eebus::tls::ShipTls;
use eebus::usecases::limitation::{
    self, ControllableSystem, ControllableSystemActor, CsConfig, CsFeatures, EffectiveLimit,
    EnergyGuardActor, GuardEvent, LimitWrite, LimitationState,
};
use eebus::usecases::monitoring::{self, MonitoringApplianceActor};
use eebus::usecases::{lpc, mpc};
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
    /// Nominal maximum consumption of the household (W).
    #[serde(default)]
    pub nominal_max_w: Option<f64>,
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
    "OpenHEMS".into()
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
}

enum Cmd {
    Limit { ski: String, watts: Option<f64> },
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

    pub async fn limit(&self, ski: &str, watts: Option<f64>) -> std::result::Result<(), String> {
        self.tx
            .send(Cmd::Limit {
                ski: normalize_ski(ski),
                watts,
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

fn build(
    cfg: &EebusConfig,
) -> (
    Engine,
    Option<limitation::ControllableSystemBuilder>,
    eebus::model::FeatureAddress,
    eebus::model::FeatureAddress,
) {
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
    let client = device.address_of(&[1], 10);
    let diagnosis = device.address_of(&[1], 3);
    let cs = cfg.controllable_system.then(|| {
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
        ControllableSystemActor::builder(
            ControllableSystem::new(c, Duration::ZERO),
            lpc::DIRECTION,
            features,
        )
        .with_electrical_connection(electrical)
    });
    let mut engine = Engine::new(device);
    if cfg.controllable_system {
        engine.add_use_case([1], 1, &lpc::CONTROLLABLE_SYSTEM);
    }
    engine.add_use_case([1], 1, &lpc::ENERGY_GUARD);
    engine.add_use_case([1], 1, &mpc::MONITORING_APPLIANCE);
    (engine, cs, client, diagnosis)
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
    let (engine, cs, client, diagnosis) = build(&cfg);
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
            .with_brand("OpenHEMS")
            .with_model("OpenHEMS")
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
        run(hub, cs, client, diagnosis, st, rx, trust, dir).await;
    });
    Ok(Eebus { status, tx })
}

async fn run(
    mut hub: Hub,
    cs: Option<limitation::ControllableSystemBuilder>,
    client: eebus::model::FeatureAddress,
    diagnosis: eebus::model::FeatureAddress,
    status: Arc<Mutex<Status>>,
    mut rx: mpsc::Receiver<Cmd>,
    trust: TrustStore,
    dir: PathBuf,
) {
    let now = hub.now();
    let mut cs = cs.map(|b| b.install(hub.engine_mut(), now));
    let mut guard = EnergyGuardActor::new(lpc::DIRECTION, client.clone(), diagnosis, Duration::ZERO);
    let mut monitor = MonitoringApplianceActor::new(client);
    // SKI → SPINE device address, and back.
    let mut devices: BTreeMap<String, AddressDevice> = BTreeMap::new();
    let publish_cs = |cs: &Option<ControllableSystemActor>, status: &Arc<Mutex<Status>>| {
        if let Some(a) = cs {
            let sys = a.system();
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
    publish_cs(&cs, &status);
    loop {
        if let Some(a) = &cs {
            hub.wake_at(a.poll_timeout());
        }
        hub.wake_at(guard.poll_timeout());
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
                            match guard.require(dev, Some(w), now) {
                                Ok(()) => {
                                    status.lock().unwrap().peers.entry(ski.clone()).or_default().required_w =
                                        Some(watts);
                                }
                                Err(e) => tracing::warn!("EEBUS limit for {ski}: {e:?}"),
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
                        guard.attach(hub.engine_mut(), peer, now);
                        controllable = true;
                    }
                    if let Some(unit) =
                        monitoring::locate(&remote, mpc::MONITORED_UNIT.name, mpc::MONITORED_UNIT.actor)
                    {
                        monitor.attach(hub.engine_mut(), unit, now);
                    }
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
                reports.extend(guard.handle_event(hub.engine_mut(), &event, now));
                if monitor.handle_event(&event).is_some() {
                    let mut s = status.lock().unwrap();
                    for (k, dev) in &devices {
                        let power = monitor
                            .units()
                            .filter(|u| &u.id().device == dev)
                            .find_map(|u| monitor.readings(&u.id()).and_then(|r| r.total_power()));
                        if let (Some(p), Some(info)) = (power, s.peers.get_mut(k)) {
                            info.power_w = Some(p);
                        }
                    }
                }
            }
            HubEvent::Tick => {
                if let Some(a) = cs.as_mut() {
                    let _ = a.handle_timeout(hub.engine_mut(), now);
                }
                reports.extend(guard.handle_timeout(hub.engine_mut(), now));
            }
            HubEvent::PeerKeysUpdated { .. } | HubEvent::Paired { .. } => save_trust(&dir, &trust),
            _ => {}
        }
        for r in reports {
            let mut s = status.lock().unwrap();
            let find = |d: &AddressDevice| devices.iter().find(|(_, v)| *v == d).map(|(k, _)| k.clone());
            match r {
                GuardEvent::Ready { device } => {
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
        DeviceDescription {
            vendor: "EEBUS".into(),
            model: p.device.unwrap_or_default(),
            serial: Some(self.ski.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "device".into(),
                kind: self.kind,
                capabilities: caps,
            }],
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
        Ok(out)
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if control != Control::PowerLimit(Direction::In) {
            return Err(Error::Unsupported(format!("{control}")));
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

    #[tokio::test]
    async fn starts_and_persists_identity() {
        let dir = std::env::temp_dir().join(format!("openhems-eebus-{}", std::process::id()));
        let cfg = EebusConfig {
            port: 0,
            state_dir: dir.clone(),
            controllable_system: true,
            failsafe_w: 4200.0,
            nominal_max_w: Some(30_000.0),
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
        let b = start(cfg).await.unwrap();
        assert_eq!(b.status().ski, s.ski, "identity persists");
        let _ = std::fs::remove_dir_all(dir);
    }
}
