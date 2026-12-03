//! OCPP central system (OCPP 1.6J and 2.0.1 over WebSocket).
//!
//! Charge points connect to `ws://<host>:<port>/<path>/<charge point id>`. The protocol
//! core ([`Session`]) is sans-I/O: it turns incoming frames into replies and state, and
//! builds outgoing calls. [`Server`] runs the WebSocket listener; [`OcppCharger`] is the
//! driver for one charge point.
//!
//! Control: the charging current is set with a `TxDefaultProfile` charging profile
//! (relative, in amperes). Profiles carry no end date; the controller rewrites them on
//! change, and on release a profile at the charger's maximum is installed.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use jiff::Timestamp;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power, Soc};
use serde_json::{Value as Json, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request as HsRequest, Response as HsResponse};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    V16,
    V201,
}

impl Version {
    pub fn subprotocol(self) -> &'static str {
        match self {
            Version::V16 => "ocpp1.6",
            Version::V201 => "ocpp2.0.1",
        }
    }
}

/// What a charge point reports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CpState {
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    pub status: Option<String>,
    pub power_w: Option<f64>,
    pub energy_wh: Option<f64>,
    pub currents: [Option<f64>; 3],
    pub soc: Option<f64>,
    pub transaction: Option<String>,
    pub offered_a: Option<f64>,
    /// Who started charging: RFID tag, or the vehicle's contract or MAC address when it
    /// identifies itself over ISO 15118.
    pub identifier: Option<String>,
    /// What the vehicle asks for over ISO 15118 (OCPP 2.0.1 `NotifyEVChargingNeeds`):
    /// energy in Wh, maximum DC power in W, departure time.
    pub ev_energy_wh: Option<f64>,
    pub ev_max_power_w: Option<f64>,
    pub departure: Option<String>,
    pub last_seen: Option<Timestamp>,
}

impl CpState {
    pub fn connected(&self) -> bool {
        matches!(
            self.status.as_deref(),
            Some("Preparing" | "Charging" | "SuspendedEV" | "SuspendedEVSE" | "Finishing" | "Occupied")
        )
    }

    pub fn charging(&self) -> bool {
        self.status.as_deref() == Some("Charging")
    }
}

/// Applies an OCPP 2.0.1 `NotifyEVChargingNeeds` (ISO 15118 charging parameters).
pub fn apply_charging_needs(st: &mut CpState, p: &Json) {
    let Some(n) = p.get("chargingNeeds") else { return };
    let f = |v: Option<&Json>| v.and_then(Json::as_f64);
    if let Some(t) = n.get("departureTime").and_then(Json::as_str) {
        st.departure = Some(t.to_owned());
    }
    if let Some(dc) = n.get("dcChargingParameters") {
        if let Some(soc) = f(dc.get("stateOfCharge")) {
            st.soc = Some(soc);
        }
        st.ev_energy_wh = f(dc.get("energyAmount")).or(st.ev_energy_wh);
        st.ev_max_power_w = f(dc.get("evMaxPower")).or(st.ev_max_power_w);
    }
    if let Some(ac) = n.get("acChargingParameters") {
        st.ev_energy_wh = f(ac.get("energyAmount")).or(st.ev_energy_wh);
    }
}

/// Parses `sampledValue` entries of OCPP 1.6 and 2.0.1 meter values.
pub fn apply_meter_values(st: &mut CpState, values: &[Json]) {
    for mv in values {
        let Some(samples) = mv.get("sampledValue").and_then(Json::as_array) else {
            continue;
        };
        for s in samples {
            let measurand = s
                .get("measurand")
                .and_then(Json::as_str)
                .unwrap_or("Energy.Active.Import.Register");
            let phase = s.get("phase").and_then(Json::as_str);
            let unit = s
                .get("unit")
                .or_else(|| s.pointer("/unitOfMeasure/unit"))
                .and_then(Json::as_str)
                .unwrap_or("");
            let mult = s
                .pointer("/unitOfMeasure/multiplier")
                .and_then(Json::as_i64)
                .unwrap_or(0);
            let v = s
                .get("value")
                .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|x| x.parse().ok())))
                .map(|x| x * 10f64.powi(mult as i32));
            let Some(v) = v else { continue };
            let k = if unit.starts_with('k') { 1000.0 } else { 1.0 };
            match (measurand, phase) {
                ("Power.Active.Import", None) => st.power_w = Some(v * k),
                ("Energy.Active.Import.Register", None) => st.energy_wh = Some(v * k),
                ("Current.Import", Some(p)) => {
                    let i = match p {
                        "L1" | "L1-N" => 0,
                        "L2" | "L2-N" => 1,
                        "L3" | "L3-N" => 2,
                        _ => continue,
                    };
                    st.currents[i] = Some(v);
                }
                ("Current.Offered", None) => st.offered_a = Some(v),
                ("SoC", _) => st.soc = Some(v),
                _ => {}
            }
        }
    }
}

/// Sans-I/O protocol state of one connection.
pub struct Session {
    pub version: Version,
    pub state: CpState,
    next_id: u64,
    pub tx_counter: u64,
}

pub enum Incoming {
    /// A reply to send.
    Reply(String),
    /// A result for one of our calls.
    Result {
        id: String,
        ok: std::result::Result<Json, String>,
    },
    Nothing,
}

impl Session {
    pub fn new(version: Version) -> Self {
        Self {
            version,
            state: CpState::default(),
            next_id: 1,
            tx_counter: 1,
        }
    }

    pub fn call(&mut self, action: &str, payload: Json) -> (String, String) {
        let id = format!("oh{}", self.next_id);
        self.next_id += 1;
        (id.clone(), json!([2, id, action, payload]).to_string())
    }

    pub fn handle(&mut self, text: &str, now: Timestamp) -> Incoming {
        let Ok(Json::Array(a)) = serde_json::from_str::<Json>(text) else {
            return Incoming::Nothing;
        };
        self.state.last_seen = Some(now);
        let kind = a.first().and_then(Json::as_u64);
        let id = a.get(1).and_then(Json::as_str).unwrap_or("").to_owned();
        match kind {
            Some(2) => {
                let action = a.get(2).and_then(Json::as_str).unwrap_or("");
                let payload = a.get(3).cloned().unwrap_or(Json::Null);
                match self.on_call(action, &payload, now) {
                    Some(r) => Incoming::Reply(json!([3, id, r]).to_string()),
                    None => Incoming::Reply(
                        json!([4, id, "NotImplemented", format!("{action} not supported"), {}]).to_string(),
                    ),
                }
            }
            Some(3) => Incoming::Result {
                id,
                ok: Ok(a.get(2).cloned().unwrap_or(Json::Null)),
            },
            Some(4) => Incoming::Result {
                id,
                ok: Err(format!(
                    "{} {}",
                    a.get(2).and_then(Json::as_str).unwrap_or(""),
                    a.get(3).and_then(Json::as_str).unwrap_or("")
                )),
            },
            _ => Incoming::Nothing,
        }
    }

    fn on_call(&mut self, action: &str, p: &Json, now: Timestamp) -> Option<Json> {
        let s = |v: &Json, k: &str| v.get(k).and_then(Json::as_str).map(str::to_owned);
        let t = now.to_string();
        Some(match (self.version, action) {
            (_, "BootNotification") => {
                let cs = p.get("chargingStation").unwrap_or(p);
                self.state.vendor = s(cs, "vendorName").or_else(|| s(p, "chargePointVendor"));
                self.state.model = s(cs, "model").or_else(|| s(p, "chargePointModel"));
                self.state.serial = s(cs, "serialNumber").or_else(|| s(p, "chargePointSerialNumber"));
                self.state.firmware = s(cs, "firmwareVersion").or_else(|| s(p, "firmwareVersion"));
                json!({ "status": "Accepted", "currentTime": t, "interval": 60 })
            }
            (_, "Heartbeat") => json!({ "currentTime": t }),
            (Version::V16, "StatusNotification") => {
                if p.get("connectorId").and_then(Json::as_u64).unwrap_or(1) > 0 {
                    self.state.status = s(p, "status");
                }
                json!({})
            }
            (Version::V201, "StatusNotification") => {
                self.state.status = s(p, "connectorStatus");
                json!({})
            }
            (_, "MeterValues") => {
                if let Some(v) = p.get("meterValue").and_then(Json::as_array) {
                    apply_meter_values(&mut self.state, v);
                }
                json!({})
            }
            (Version::V16, "Authorize") => {
                self.state.identifier = s(p, "idTag").or(self.state.identifier.take());
                json!({ "idTagInfo": { "status": "Accepted" } })
            }
            (Version::V201, "Authorize") => {
                if let Some(t) = p.pointer("/idToken/idToken").and_then(Json::as_str) {
                    self.state.identifier = Some(t.to_owned());
                }
                json!({ "idTokenInfo": { "status": "Accepted" } })
            }
            (Version::V201, "NotifyEVChargingNeeds") => {
                apply_charging_needs(&mut self.state, p);
                json!({ "status": "Accepted" })
            }
            (Version::V16, "StartTransaction") => {
                if let Some(t) = s(p, "idTag") {
                    self.state.identifier = Some(t);
                }
                let id = self.tx_counter;
                self.tx_counter += 1;
                self.state.transaction = Some(id.to_string());
                if let Some(m) = p.get("meterStart").and_then(Json::as_f64) {
                    self.state.energy_wh = Some(m);
                }
                json!({ "transactionId": id, "idTagInfo": { "status": "Accepted" } })
            }
            (Version::V16, "StopTransaction") => {
                self.state.transaction = None;
                if let Some(v) = p.get("transactionData").and_then(Json::as_array) {
                    apply_meter_values(&mut self.state, v);
                }
                json!({ "idTagInfo": { "status": "Accepted" } })
            }
            (Version::V201, "TransactionEvent") => {
                if let Some(t) = p.pointer("/idToken/idToken").and_then(Json::as_str) {
                    self.state.identifier = Some(t.to_owned());
                }
                match s(p, "eventType").as_deref() {
                    Some("Ended") => {
                        self.state.transaction = None;
                        self.state.ev_energy_wh = None;
                        self.state.ev_max_power_w = None;
                        self.state.departure = None;
                    }
                    _ => {
                        self.state.transaction = p
                            .pointer("/transactionInfo/transactionId")
                            .and_then(Json::as_str)
                            .map(str::to_owned)
                    }
                }
                if let Some(cs) = p.pointer("/transactionInfo/chargingState").and_then(Json::as_str) {
                    self.state.status = Some(
                        match cs {
                            "Charging" => "Charging",
                            "SuspendedEV" => "SuspendedEV",
                            "SuspendedEVSE" => "SuspendedEVSE",
                            "EVConnected" => "Preparing",
                            _ => "Available",
                        }
                        .into(),
                    );
                }
                if let Some(v) = p.get("meterValue").and_then(Json::as_array) {
                    apply_meter_values(&mut self.state, v);
                }
                json!({ "idTokenInfo": { "status": "Accepted" } })
            }
            (_, "DataTransfer") => json!({ "status": "UnknownVendorId" }),
            (
                _,
                "FirmwareStatusNotification"
                | "DiagnosticsStatusNotification"
                | "LogStatusNotification"
                | "SecurityEventNotification"
                | "NotifyEvent"
                | "NotifyReport",
            ) => json!({}),
            _ => return None,
        })
    }

    /// Payload of a charging profile limiting the current.
    pub fn current_profile(&self, amps: f64, phases: Option<u8>, profile_id: u64) -> (&'static str, Json) {
        let mut period = json!({ "startPeriod": 0, "limit": (amps * 10.0).round() / 10.0 });
        if let Some(n) = phases {
            period["numberPhases"] = json!(n);
        }
        match self.version {
            Version::V16 => (
                "SetChargingProfile",
                json!({ "connectorId": 0, "csChargingProfiles": {
                    "chargingProfileId": profile_id, "stackLevel": 1,
                    "chargingProfilePurpose": "TxDefaultProfile", "chargingProfileKind": "Relative",
                    "chargingSchedule": { "chargingRateUnit": "A", "chargingSchedulePeriod": [period] } } }),
            ),
            Version::V201 => (
                "SetChargingProfile",
                json!({ "evseId": 0, "chargingProfile": {
                    "id": profile_id, "stackLevel": 1,
                    "chargingProfilePurpose": "TxDefaultProfile", "chargingProfileKind": "Relative",
                    "chargingSchedule": [{ "id": profile_id, "chargingRateUnit": "A", "chargingSchedulePeriod": [period] }] } }),
            ),
        }
    }

    /// Calls to make after boot: faster meter values.
    pub fn after_boot(&mut self) -> Vec<(String, String)> {
        match self.version {
            Version::V16 => vec![
                self.call("ChangeConfiguration", json!({ "key": "MeterValueSampleInterval", "value": "10" })),
                self.call(
                    "ChangeConfiguration",
                    json!({ "key": "MeterValuesSampledData", "value": "Energy.Active.Import.Register,Power.Active.Import,Current.Import,SoC" }),
                ),
            ],
            Version::V201 => vec![self.call(
                "SetVariables",
                json!({ "setVariableData": [
                    { "component": { "name": "SampledDataCtrlr" }, "variable": { "name": "TxUpdatedInterval" }, "attributeValue": "10" },
                    { "component": { "name": "AlignedDataCtrlr" }, "variable": { "name": "Interval" }, "attributeValue": "10" }
                ] }),
            )],
        }
    }
}

type Pending = Arc<Mutex<BTreeMap<String, oneshot::Sender<std::result::Result<Json, String>>>>>;

struct Conn {
    version: Version,
    state: Arc<Mutex<CpState>>,
    out: mpsc::Sender<String>,
    pending: Pending,
    next_id: Arc<std::sync::atomic::AtomicU64>,
}

/// The WebSocket server for all charge points.
#[derive(Clone, Default)]
pub struct Server {
    conns: Arc<Mutex<BTreeMap<String, Conn>>>,
}

impl Server {
    pub fn new() -> Self {
        Self::default()
    }

    /// Charge points connected right now (id, vendor/model from BootNotification when known).
    pub fn connected_ids(&self) -> Vec<String> {
        self.conns
            .lock()
            .map(|c| c.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Listens until the task is dropped.
    pub async fn listen(self, addr: std::net::SocketAddr) -> std::io::Result<()> {
        let l = tokio::net::TcpListener::bind(addr).await?;
        tracing::info!("OCPP central system on ws://{}", l.local_addr()?);
        loop {
            let (stream, peer) = l.accept().await?;
            let me = self.clone();
            tokio::spawn(async move {
                if let Err(e) = me.serve(stream).await {
                    tracing::warn!("OCPP connection from {peer}: {e}");
                }
            });
        }
    }

    pub async fn serve(&self, stream: tokio::net::TcpStream) -> std::result::Result<(), String> {
        let chosen: Arc<Mutex<Option<(String, Version)>>> = Arc::new(Mutex::new(None));
        let c2 = chosen.clone();
        let ws = tokio_tungstenite::accept_hdr_async(stream, move |req: &HsRequest, mut resp: HsResponse| {
            let id = req
                .uri()
                .path()
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_owned();
            let offered: Vec<String> = req
                .headers()
                .get("Sec-WebSocket-Protocol")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.split(',').map(|s| s.trim().to_owned()).collect())
                .unwrap_or_default();
            let v = if offered.iter().any(|p| p == "ocpp2.0.1") {
                Version::V201
            } else {
                Version::V16
            };
            if offered.iter().any(|p| p == v.subprotocol()) {
                resp.headers_mut()
                    .insert("Sec-WebSocket-Protocol", v.subprotocol().parse().expect("header"));
            }
            *c2.lock().unwrap() = Some((id, v));
            Ok(resp)
        })
        .await
        .map_err(|e| e.to_string())?;
        let (id, version) = chosen.lock().unwrap().clone().ok_or("no charge point id")?;
        if id.is_empty() {
            return Err("charge point id missing in the URL".into());
        }
        tracing::info!("charge point `{id}` connected ({})", version.subprotocol());
        let (mut sink, mut stream) = ws.split();
        let (out_tx, mut out_rx) = mpsc::channel::<String>(32);
        let state = Arc::new(Mutex::new(CpState::default()));
        let pending: Pending = Arc::new(Mutex::new(BTreeMap::new()));
        let next_id = Arc::new(std::sync::atomic::AtomicU64::new(1000));
        self.conns.lock().unwrap().insert(
            id.clone(),
            Conn {
                version,
                state: state.clone(),
                out: out_tx.clone(),
                pending: pending.clone(),
                next_id: next_id.clone(),
            },
        );
        let writer = tokio::spawn(async move {
            while let Some(m) = out_rx.recv().await {
                if sink.send(Message::Text(m.into())).await.is_err() {
                    break;
                }
            }
        });
        let mut session = Session::new(version);
        while let Some(msg) = stream.next().await {
            let text = match msg {
                Ok(Message::Text(t)) => t.to_string(),
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => continue,
            };
            let booted = text.contains("\"BootNotification\"");
            match session.handle(&text, Timestamp::now()) {
                Incoming::Reply(r) => {
                    let _ = out_tx.send(r).await;
                }
                Incoming::Result { id, ok } => {
                    if let Some(tx) = pending.lock().unwrap().remove(&id) {
                        let _ = tx.send(ok);
                    }
                }
                Incoming::Nothing => {}
            }
            *state.lock().unwrap() = session.state.clone();
            if booted {
                for (_, call) in session.after_boot() {
                    let _ = out_tx.send(call).await;
                }
            }
        }
        writer.abort();
        self.conns.lock().unwrap().remove(&id);
        tracing::info!("charge point `{id}` disconnected");
        Ok(())
    }

    pub fn state(&self, id: &str) -> Option<CpState> {
        self.conns
            .lock()
            .unwrap()
            .get(id)
            .map(|c| c.state.lock().unwrap().clone())
    }

    pub fn version(&self, id: &str) -> Option<Version> {
        self.conns.lock().unwrap().get(id).map(|c| c.version)
    }

    /// Sends a call and waits for its result.
    pub async fn call(&self, id: &str, action: &str, payload: Json) -> std::result::Result<Json, String> {
        let (out, pending, n) = {
            let c = self.conns.lock().unwrap();
            let c = c
                .get(id)
                .ok_or_else(|| format!("charge point `{id}` not connected"))?;
            (
                c.out.clone(),
                c.pending.clone(),
                c.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
            )
        };
        let mid = format!("oh{n}");
        let (tx, rx) = oneshot::channel();
        pending.lock().unwrap().insert(mid.clone(), tx);
        out.send(json!([2, mid, action, payload]).to_string())
            .await
            .map_err(|_| "connection closed".to_string())?;
        match tokio::time::timeout(Duration::from_secs(15), rx).await {
            Ok(Ok(r)) => r,
            _ => {
                pending.lock().unwrap().remove(&mid);
                Err("no answer".into())
            }
        }
    }
}

/// Driver for one charge point of the central system.
pub struct OcppCharger {
    pub server: Server,
    pub id: String,
    pub max_current: f64,
    profile_id: u64,
    /// Limits go to this configuration key in W instead of a charging profile.
    power_limit_key: Option<String>,
}

impl OcppCharger {
    pub fn new(server: Server, id: &str, max_current: f64) -> Self {
        Self {
            server,
            id: id.into(),
            max_current,
            profile_id: 1,
            power_limit_key: None,
        }
    }

    pub fn with_power_limit_key(mut self, key: Option<String>) -> Self {
        self.power_limit_key = key.filter(|k| !k.trim().is_empty());
        self
    }
}

/// The power of a current limit on three phases at 230 V, in whole W.
pub fn three_phase_watts(amps: f64) -> i64 {
    (amps * 230.0 * 3.0).round() as i64
}

#[async_trait]
impl Driver for OcppCharger {
    fn describe(&self) -> DeviceDescription {
        let st = self.server.state(&self.id).unwrap_or_default();
        let mut caps = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::EnergyIn),
            Capability::Reads(Channel::VehicleConnected),
            Capability::Reads(Channel::Active),
            Capability::Reads(Channel::Status),
            Capability::Reads(Channel::Identifier),
            Capability::Accepts(Control::CurrentLimit),
            Capability::Accepts(Control::Phases),
        ];
        for p in Phase::ALL {
            caps.push(Capability::Reads(Channel::PhaseCurrent(p)));
        }
        DeviceDescription {
            vendor: st.vendor.unwrap_or_else(|| "OCPP".into()),
            model: st.model.unwrap_or_default(),
            serial: st.serial,
            firmware: st.firmware,
            assets: vec![
                AssetDescription {
                    key: "charger".into(),
                    kind: AssetKind::Wallbox,
                    capabilities: caps,
                },
                AssetDescription {
                    key: "vehicle".into(),
                    kind: AssetKind::Vehicle,
                    capabilities: vec![
                        Capability::Reads(Channel::Soc),
                        Capability::Reads(Channel::MaxChargePower),
                        Capability::Reads(Channel::EnergyRequest),
                        Capability::Reads(Channel::Departure),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if self.server.state(&self.id).is_some() {
            Ok(())
        } else {
            Err(Error::Connect(format!(
                "charge point `{}` has not connected",
                self.id
            )))
        }
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let st = self
            .server
            .state(&self.id)
            .ok_or_else(|| Error::Connect("disconnected".into()))?;
        let now = cx.now();
        let mut out = vec![
            ChannelUpdate::new(
                "charger",
                Channel::VehicleConnected,
                Value::Bool(st.connected()),
                now,
            ),
            ChannelUpdate::new("charger", Channel::Active, Value::Bool(st.charging()), now),
        ];
        if let Some(s) = &st.status {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::Status,
                Value::Text(s.clone()),
                now,
            ));
        }
        if let Some(p) = st.power_w {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::Power,
                Value::Power(Power::watts(p)),
                now,
            ));
        }
        if let Some(e) = st.energy_wh {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(e)),
                now,
            ));
        }
        for (i, p) in Phase::ALL.iter().enumerate() {
            if let Some(a) = st.currents[i] {
                out.push(ChannelUpdate::new(
                    "charger",
                    Channel::PhaseCurrent(*p),
                    Value::Current(Current::amps(a)),
                    now,
                ));
            }
        }
        if let Some(s) = st.soc {
            out.push(ChannelUpdate::new(
                "vehicle",
                Channel::Soc,
                Value::Soc(Soc::percent(s)),
                now,
            ));
        }
        if let Some(w) = st.ev_max_power_w {
            out.push(ChannelUpdate::new(
                "vehicle",
                Channel::MaxChargePower,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        if let Some(wh) = st.ev_energy_wh {
            out.push(ChannelUpdate::new(
                "vehicle",
                Channel::EnergyRequest,
                Value::Energy(Energy::wh(wh)),
                now,
            ));
        }
        if let Some(t) = st
            .departure
            .as_deref()
            .and_then(|t| t.parse::<jiff::Timestamp>().ok())
        {
            out.push(ChannelUpdate::new(
                "vehicle",
                Channel::Departure,
                Value::Number(t.as_second() as f64),
                now,
            ));
        }
        if let Some(t) = st.identifier.as_ref().filter(|t| !t.is_empty()) {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::Identifier,
                Value::Text(t.clone()),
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
        let version = self
            .server
            .version(&self.id)
            .ok_or_else(|| Error::Connect("disconnected".into()))?;
        let session = Session::new(version);
        let (amps, phases) = match control {
            Control::CurrentLimit => (
                value.as_current().map_or(0.0, |c| c.a()).min(self.max_current),
                None,
            ),
            Control::Phases => (
                self.max_current,
                Some(if value.as_f64().unwrap_or(3.0) <= 1.0 {
                    1
                } else {
                    3
                }),
            ),
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        let (action, payload) = match (&self.power_limit_key, phases, version) {
            (Some(key), None, Version::V16) => (
                "ChangeConfiguration",
                json!({ "key": key, "value": three_phase_watts(amps).to_string() }),
            ),
            _ => session.current_profile(amps, phases, self.profile_id),
        };
        let r = self
            .server
            .call(&self.id, action, payload)
            .await
            .map_err(Error::Device)?;
        let status = r.get("status").and_then(Json::as_str).unwrap_or("");
        Ok(if status == "Accepted" {
            ApplyOutcome::Applied { read_back: None }
        } else {
            ApplyOutcome::Ignored {
                read_back: None,
                detail: format!("{action}: {status}"),
            }
        })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        let m = self.max_current;
        self.apply(
            cx,
            "charger",
            Control::CurrentLimit,
            &Value::Current(Current::amps(m)),
        )
        .await
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_16() {
        let now: Timestamp = "2026-11-30T10:00:00Z".parse().unwrap();
        let mut s = Session::new(Version::V16);
        let r = s.handle(
            r#"[2,"1","BootNotification",{"chargePointVendor":"ACME","chargePointModel":"X1"}]"#,
            now,
        );
        let Incoming::Reply(r) = r else { panic!() };
        assert!(r.contains("Accepted"));
        assert_eq!(s.state.vendor.as_deref(), Some("ACME"));
        s.handle(
            r#"[2,"2","StatusNotification",{"connectorId":1,"errorCode":"NoError","status":"Charging"}]"#,
            now,
        );
        assert!(s.state.charging() && s.state.connected());
        s.handle(
            r#"[2,"3","MeterValues",{"connectorId":1,"meterValue":[{"timestamp":"2026-11-30T10:00:00Z","sampledValue":[
                {"value":"7.2","measurand":"Power.Active.Import","unit":"kW"},
                {"value":"12345","measurand":"Energy.Active.Import.Register","unit":"Wh"},
                {"value":"10.4","measurand":"Current.Import","phase":"L2","unit":"A"},
                {"value":"63","measurand":"SoC","unit":"Percent"}]}]}]"#,
            now,
        );
        assert_eq!(s.state.power_w, Some(7200.0));
        assert_eq!(s.state.currents[1], Some(10.4));
        assert_eq!(s.state.soc, Some(63.0));
        let Incoming::Reply(r) = s.handle(r#"[2,"4","Foo",{}]"#, now) else {
            panic!()
        };
        assert!(r.starts_with("[4,"));
        let (_, p) = s.current_profile(10.0, Some(1), 1);
        assert_eq!(
            p["csChargingProfiles"]["chargingSchedule"]["chargingSchedulePeriod"][0]["limit"],
            json!(10.0)
        );
    }

    #[test]
    fn session_201() {
        let now: Timestamp = "2026-11-30T10:00:00Z".parse().unwrap();
        let mut s = Session::new(Version::V201);
        s.handle(r#"[2,"1","BootNotification",{"reason":"PowerUp","chargingStation":{"vendorName":"ACME","model":"Y"}}]"#, now);
        assert_eq!(s.state.model.as_deref(), Some("Y"));
        s.handle(
            r#"[2,"2","TransactionEvent",{"eventType":"Updated","timestamp":"2026-11-30T10:00:00Z","triggerReason":"MeterValuePeriodic","seqNo":1,
              "transactionInfo":{"transactionId":"t1","chargingState":"Charging"},
              "meterValue":[{"timestamp":"2026-11-30T10:00:00Z","sampledValue":[{"value":11000,"measurand":"Power.Active.Import","unitOfMeasure":{"unit":"W"}}]}]}]"#,
            now,
        );
        assert!(s.state.charging());
        assert_eq!(s.state.power_w, Some(11000.0));
        assert_eq!(s.state.transaction.as_deref(), Some("t1"));
        let r = s.handle(
            r#"[2,"3","NotifyEVChargingNeeds",{"evseId":1,"chargingNeeds":{"requestedEnergyTransfer":"DC",
              "departureTime":"2026-11-30T17:00:00Z",
              "dcChargingParameters":{"evMaxCurrent":300,"evMaxVoltage":800,"energyAmount":42000,"evMaxPower":150000,"stateOfCharge":37}}}]"#,
            now,
        );
        assert!(matches!(r, Incoming::Reply(t) if t.contains("Accepted")));
        assert_eq!(s.state.soc, Some(37.0));
        assert_eq!(s.state.ev_energy_wh, Some(42000.0));
        assert_eq!(s.state.ev_max_power_w, Some(150000.0));
        s.handle(
            r#"[2,"4","Authorize",{"idToken":{"idToken":"DE*ABC*E123456*7","type":"eMAID"}}]"#,
            now,
        );
        assert_eq!(s.state.identifier.as_deref(), Some("DE*ABC*E123456*7"));
    }

    #[tokio::test]
    async fn server_with_a_charge_point() {
        let server = Server::new();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let srv = server.clone();
        tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let _ = srv.serve(s).await;
        });
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut req = format!("ws://{addr}/ocpp/CP1").into_client_request().unwrap();
        req.headers_mut()
            .insert("Sec-WebSocket-Protocol", "ocpp1.6".parse().unwrap());
        let (mut ws, resp) = tokio_tungstenite::connect_async(req).await.unwrap();
        assert_eq!(resp.headers().get("Sec-WebSocket-Protocol").unwrap(), "ocpp1.6");
        ws.send(Message::Text(
            r#"[2,"b1","BootNotification",{"chargePointVendor":"ACME","chargePointModel":"X1"}]"#.into(),
        ))
        .await
        .unwrap();
        // Boot reply, then two configuration calls from the central system.
        let mut got = Vec::new();
        for _ in 0..3 {
            if let Some(Ok(Message::Text(t))) = ws.next().await {
                got.push(t.to_string());
            }
        }
        assert!(got[0].starts_with(r#"[3,"b1""#));
        assert!(got.iter().any(|m| m.contains("MeterValueSampleInterval")));
        ws.send(Message::Text(
            r#"[2,"s1","StatusNotification",{"connectorId":1,"errorCode":"NoError","status":"Preparing"}]"#
                .into(),
        ))
        .await
        .unwrap();
        let _ = ws.next().await;

        let mut drv = OcppCharger::new(server.clone(), "CP1", 16.0);
        struct C;
        impl openhems_driver::Clock for C {
            fn now(&self) -> Timestamp {
                "2026-11-30T10:00:00Z".parse().unwrap()
            }
        }
        let cx = DriverCx::new(Arc::new(C), Arc::new(openhems_http::ScriptedHttp::new()));
        drv.connect(&cx).await.unwrap();
        let u = drv.poll(&cx).await.unwrap();
        assert_eq!(u[0].value, Value::Bool(true));
        // Answer the profile call as the charge point.
        let answer = tokio::spawn(async move {
            while let Some(Ok(Message::Text(t))) = ws.next().await {
                let v: Json = serde_json::from_str(&t).unwrap();
                if v[2] == "SetChargingProfile" {
                    assert_eq!(
                        v[3]["csChargingProfiles"]["chargingSchedule"]["chargingSchedulePeriod"][0]["limit"],
                        json!(8.0)
                    );
                    ws.send(Message::Text(
                        json!([3, v[1], { "status": "Accepted" }]).to_string().into(),
                    ))
                    .await
                    .unwrap();
                    break;
                }
                // Acknowledge configuration calls.
                ws.send(Message::Text(
                    json!([3, v[1], { "status": "Accepted" }]).to_string().into(),
                ))
                .await
                .unwrap();
            }
        });
        let o = drv
            .apply(
                &cx,
                "charger",
                Control::CurrentLimit,
                &Value::Current(Current::amps(8.0)),
            )
            .await
            .unwrap();
        assert!(o.is_applied(), "{o:?}");
        answer.await.unwrap();
    }
}
