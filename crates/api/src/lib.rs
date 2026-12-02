//! HTTP API (REST + WebSocket), authentication, metrics and the MQTT bridge.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use jiff::Timestamp;
use openhems_control::{Balance, Mode, Modes, Override};
use openhems_model::{AssetId, Channel, Event, Goal, Site, SiteState};
use openhems_planner::Plan;
use openhems_store::Store;
use openhems_tariff::{CostSummary, PriceCurve, Projection};
use openhems_units::Interval;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};

pub mod auth;
pub mod config_edit;
pub mod countries;
pub mod mqtt;
pub mod openapi;
pub mod scene;
pub mod support;
pub mod views;

pub use views::{
    BALANCE_CHARGE, BALANCE_CONSUMPTION, BALANCE_DISCHARGE, BALANCE_EXPORT, BALANCE_IMPORT, BALANCE_PV,
};

use auth::{Auth, Principal, Role};

/// Status of one device driver.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceStatus {
    pub id: String,
    pub driver: String,
    pub description: openhems_driver::DeviceDescription,
    pub online: bool,
    pub last_poll: Option<Timestamp>,
    pub last_error: Option<String>,
    pub read_only: bool,
    /// Site assets this device provides.
    #[serde(default)]
    pub assets: Vec<AssetId>,
}

/// Everything the UI shows live; replaced on every cycle.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Live {
    pub at: Option<Timestamp>,
    pub site: Option<Site>,
    pub state: SiteState,
    pub balance: Balance,
    pub plan: Option<Plan>,
    pub modes: Modes,
    pub goals: Vec<Goal>,
    pub devices: Vec<DeviceStatus>,
    pub import_prices: PriceCurve,
    pub export_prices: PriceCurve,
    pub costs_today: Option<CostSummary>,
    pub month: Option<Projection>,
    pub sg_ready: BTreeMap<AssetId, u8>,
    pub grid_phase: Option<String>,
    /// EEBUS node: own SKI, peers waiting for approval, LPC state.
    #[serde(default)]
    pub eebus: Option<EebusStatus>,
    /// Diagnostic findings from the recorded data.
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// Until when everything is recorded for a bug report.
    #[serde(default)]
    pub diagnose_until: Option<Timestamp>,
    /// The last 30 days as they were, and as they would have been (without battery,
    /// without PV, other tariffs, other battery sizes).
    #[serde(default)]
    pub comparisons: Vec<Comparison>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Comparison {
    pub label: String,
    pub cost: CostSummary,
}

/// Something the recorded data shows that needs attention, with the evidence and what to do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub asset: String,
    pub code: String,
    pub evidence: String,
    pub action: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EebusStatus {
    pub ski: String,
    pub port: Option<u16>,
    pub lpc_state: Option<String>,
    pub lpc_limit_w: Option<f64>,
    #[serde(default)]
    pub lpp_state: Option<String>,
    #[serde(default)]
    pub lpp_limit_w: Option<f64>,
    pub pending: Vec<String>,
    pub peers: Vec<(String, bool, Option<f64>)>,
}

/// What users can ask the runtime to do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    SetOverride(Override),
    ClearOverride {
        asset: AssetId,
    },
    SetMode {
        asset: AssetId,
        mode: Mode,
    },
    SetGoal(Goal),
    DeleteGoal {
        id: String,
    },
    Replan,
    /// A new configuration (TOML); validated by the runtime before it is applied.
    ApplyConfig {
        toml: String,
    },
    /// Trust an EEBUS peer that asked to pair.
    EebusApprove {
        ski: String,
    },
    /// Test a grid limit locally (installer check); `None` releases it.
    TestGridLimit {
        watts: Option<f64>,
        minutes: u32,
    },
    /// Record everything (trace level, including device traffic) for a while, for a bug
    /// report; 0 minutes ends it.
    Diagnose {
        minutes: u32,
    },
    /// Something happens in the simulated house of the public demo.
    Demo(Scenario),
}

/// What a demo visitor can make happen to the simulated house.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scenario {
    /// Thick clouds from now on.
    Clouds,
    /// A clear sky from now on.
    Sun,
    /// The market price jumps for three hours from the next full hour.
    PriceSpike,
    /// The heat pump stops answering for ten minutes.
    HeatPumpDown,
}

#[derive(Clone)]
pub struct AppState {
    pub live: watch::Receiver<Arc<Live>>,
    pub events: broadcast::Sender<Event>,
    pub actions: mpsc::Sender<(Action, Option<tokio::sync::oneshot::Sender<Result<(), String>>>)>,
    pub store: Arc<Store>,
    pub auth: Arc<Auth>,
    pub config: Arc<tokio::sync::RwLock<String>>,
    pub version: &'static str,
    pub ui: Option<Arc<dyn Fn(&str) -> Option<(&'static str, Vec<u8>)> + Send + Sync>>,
    /// OCPP server, to offer connected charge points during discovery.
    pub ocpp: Option<openhems_drivers::ocpp::Server>,
    pub discovery: Arc<tokio::sync::Mutex<Discovery>>,
}

static RESTARTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Marks that OpenHEMS restarts to apply saved settings.
pub fn set_restarting() {
    RESTARTING.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Whether a restart is under way (the app shows a notice and reconnects).
pub fn restarting() -> bool {
    RESTARTING.load(std::sync::atomic::Ordering::SeqCst)
}

/// State of the last discovery run.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Discovery {
    pub running: bool,
    pub started: Option<Timestamp>,
    pub finished: Option<Timestamp>,
    pub found: Vec<openhems_drivers::discovery::Found>,
}

#[derive(Debug)]
pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl From<openhems_store::Error> for ApiError {
    fn from(e: openhems_store::Error) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

pub const COOKIE: &str = "openhems_session";

fn cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| {
            let (k, v) = c.trim().split_once('=')?;
            (k == COOKIE).then(|| v.to_owned())
        })
}

/// Who is asking (session cookie or bearer token); everyone is admin without users.
pub fn principal(state: &AppState, headers: &HeaderMap) -> Option<Principal> {
    if state.auth.is_open() {
        return Some(Principal {
            name: "local".into(),
            role: Role::Admin,
        });
    }
    if let Some(b) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return state.auth.token(b.trim());
    }
    cookie(headers).and_then(|sid| state.auth.session(&sid))
}

async fn require(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let open = matches!(path.as_str(), "/api/login" | "/api/health") || !path.starts_with("/api/");
    match principal(&state, req.headers()) {
        Some(p) => {
            let needs = if req.method() == axum::http::Method::GET {
                Role::Viewer
            } else if path.starts_with("/api/config") || path.starts_with("/api/users") {
                Role::Admin
            } else {
                Role::Operator
            };
            if p.role < needs {
                return ApiError(StatusCode::FORBIDDEN, "insufficient role".into()).into_response();
            }
            req.extensions_mut().insert(p);
            next.run(req).await
        }
        None if open => next.run(req).await,
        None => ApiError(StatusCode::UNAUTHORIZED, "login required".into()).into_response(),
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/me", get(me))
        .route("/api/live", get(live))
        .route("/api/site", get(site))
        .route("/api/state", get(site_state))
        .route("/api/plan", get(plan))
        .route("/api/prices", get(prices))
        .route("/api/series", get(series))
        .route("/api/energy", get(energy))
        .route("/api/decisions", get(decisions))
        .route("/api/events", get(events))
        .route("/api/costs", get(costs))
        .route("/api/invoices", get(invoices))
        .route("/api/compliance", get(compliance))
        .route("/api/compliance.csv", get(compliance_csv))
        .route("/api/devices", get(devices))
        .route("/api/overrides", post(set_override))
        .route("/api/overrides/{asset}", delete(clear_override))
        .route("/api/modes/{asset}", post(set_mode))
        .route("/api/goals", get(goals).post(set_goal))
        .route("/api/goals/{id}", delete(delete_goal))
        .route("/api/replan", post(replan))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/config/history", get(config_history))
        .route("/api/grid/test", post(grid_test))
        .route("/api/overview", get(overview))
        .route("/api/stats", get(stats))
        .route("/api/activities", get(activities))
        .route("/api/logs", get(logs))
        .route("/api/support/bundle", get(support_bundle))
        .route("/api/support/diagnose", post(diagnose))
        .route("/api/sessions", get(sessions))
        .route("/api/discovery", get(discovery).post(start_discovery))
        .route("/api/config/devices", post(add_device))
        .route("/api/config/assets", post(add_asset))
        .route("/api/profiles", get(profiles))
        .route("/api/settings/storage", get(storage).put(put_storage))
        .route("/api/openapi.json", get(openapi))
        .route("/api/ws", get(ws))
        .route("/metrics", get(metrics))
        .fallback(get(static_files))
        .layer(middleware::from_fn_with_state(state.clone(), require))
        .layer(tower_http::compression::CompressionLayer::new())
        .with_state(state)
}

async fn health(State(s): State<AppState>) -> Json<serde_json::Value> {
    let l = s.live.borrow().clone();
    Json(serde_json::json!({ "ok": true, "version": s.version, "at": l.at, "auth": !s.auth.is_open() }))
}

#[derive(Deserialize)]
struct LoginBody {
    name: String,
    password: String,
}

async fn login(State(s): State<AppState>, Json(b): Json<LoginBody>) -> Result<Response, ApiError> {
    let sid = s
        .auth
        .login(&b.name, &b.password)
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid login".into()))?;
    let c = format!(
        "{COOKIE}={sid}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
        30 * 86_400
    );
    Ok(([(header::SET_COOKIE, c)], Json(serde_json::json!({ "ok": true }))).into_response())
}

async fn logout(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(sid) = cookie(&headers) {
        s.auth.logout(&sid);
    }
    (
        [(header::SET_COOKIE, format!("{COOKIE}=; Path=/; Max-Age=0"))],
        Json(serde_json::json!({ "ok": true })),
    )
        .into_response()
}

async fn me(req: Request) -> Json<serde_json::Value> {
    let p = req.extensions().get::<Principal>().cloned();
    Json(serde_json::json!({ "name": p.as_ref().map(|p| p.name.clone()), "role": p.map(|p| p.role) }))
}

async fn live(State(s): State<AppState>) -> Json<serde_json::Value> {
    let l = s.live.borrow().clone();
    Json(serde_json::to_value(&*l).unwrap_or_default())
}

async fn site(State(s): State<AppState>) -> Json<Option<Site>> {
    Json(s.live.borrow().site.clone())
}

async fn site_state(State(s): State<AppState>) -> Json<serde_json::Value> {
    let l = s.live.borrow().clone();
    Json(serde_json::json!({ "at": l.at, "state": l.state, "balance": l.balance }))
}

#[derive(Deserialize)]
struct PlanQuery {
    at: Option<Timestamp>,
}

async fn plan(State(s): State<AppState>, Query(q): Query<PlanQuery>) -> Result<Json<Option<Plan>>, ApiError> {
    match q.at {
        Some(at) => Ok(Json(s.store.plan_at(at)?)),
        None => Ok(Json(s.live.borrow().plan.clone())),
    }
}

#[derive(Deserialize)]
struct Range {
    from: Option<Timestamp>,
    to: Option<Timestamp>,
    #[serde(default)]
    limit: Option<usize>,
}

impl Range {
    fn interval(&self, default_back: i64, default_ahead: i64) -> Interval {
        let now = Timestamp::now();
        let from = self
            .from
            .unwrap_or_else(|| Timestamp::from_second(now.as_second() - default_back).unwrap_or(now));
        let to = self
            .to
            .unwrap_or_else(|| Timestamp::from_second(now.as_second() + default_ahead).unwrap_or(now));
        Interval::new(from.min(to), to.max(from))
    }
}

#[derive(Deserialize)]
struct PriceQuery {
    #[serde(default = "import")]
    kind: String,
    from: Option<Timestamp>,
    to: Option<Timestamp>,
}

fn import() -> String {
    "import".into()
}

async fn prices(
    State(s): State<AppState>,
    Query(q): Query<PriceQuery>,
) -> Result<Json<PriceCurve>, ApiError> {
    let r = Range {
        from: q.from,
        to: q.to,
        limit: None,
    }
    .interval(86_400, 2 * 86_400);
    Ok(Json(s.store.prices(&q.kind, r)?))
}

#[derive(Deserialize)]
struct SeriesQuery {
    asset: String,
    channel: String,
    from: Option<Timestamp>,
    to: Option<Timestamp>,
    #[serde(default = "pts")]
    points: usize,
}

fn pts() -> usize {
    300
}

fn parse_channel(s: &str) -> Result<Channel, ApiError> {
    let v = match s.split_once(':') {
        Some((c, of)) => serde_json::json!({ "channel": c, "of": of }),
        None => serde_json::json!({ "channel": s }),
    };
    serde_json::from_value(v).map_err(|e| bad(format!("channel `{s}`: {e}")))
}

async fn series(
    State(s): State<AppState>,
    Query(q): Query<SeriesQuery>,
) -> Result<Json<Vec<openhems_store::Point>>, ApiError> {
    let ch = parse_channel(&q.channel)?;
    let w = Range {
        from: q.from,
        to: q.to,
        limit: None,
    }
    .interval(86_400, 0);
    Ok(Json(s.store.series(
        &AssetId::new(q.asset),
        ch,
        w,
        q.points.clamp(10, 5000),
    )?))
}

#[derive(Deserialize)]
struct EnergyQuery {
    asset: String,
    #[serde(default = "energy_in")]
    channel: String,
    /// Resolution in seconds: 900, 3600 or 86400.
    #[serde(default = "day")]
    res: i64,
    from: Option<Timestamp>,
    to: Option<Timestamp>,
}

fn energy_in() -> String {
    "energy_in".into()
}
fn day() -> i64 {
    86_400
}

/// Energy per bucket from counter rollups (last − first, plus the step into the next bucket).
async fn energy(
    State(s): State<AppState>,
    Query(q): Query<EnergyQuery>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let ch = parse_channel(&q.channel)?;
    if !openhems_store::RESOLUTIONS.contains(&q.res) {
        return Err(bad("res must be 60, 900, 3600 or 86400"));
    }
    let w = Range {
        from: q.from,
        to: q.to,
        limit: None,
    }
    .interval(30 * 86_400, 0);
    let r = s.store.rollups(&AssetId::new(q.asset), ch, q.res, w)?;
    let out = r
        .iter()
        .enumerate()
        .map(|(i, (t, _, first, last, _))| {
            let end = r.get(i + 1).map_or(*last, |n| n.2);
            serde_json::json!({ "at": t, "wh": (end - first).max(0.0) })
        })
        .collect();
    Ok(Json(out))
}

async fn decisions(
    State(s): State<AppState>,
    Query(q): Query<Range>,
) -> Result<Json<Vec<openhems_store::Decision>>, ApiError> {
    Ok(Json(s.store.decisions(
        q.interval(86_400, 60),
        None,
        q.limit.unwrap_or(200).min(5000),
    )?))
}

async fn events(State(s): State<AppState>, Query(q): Query<Range>) -> Result<Json<Vec<Event>>, ApiError> {
    Ok(Json(s.store.events(
        q.interval(7 * 86_400, 60),
        q.limit.unwrap_or(200).min(5000),
    )?))
}

async fn costs(State(s): State<AppState>) -> Json<serde_json::Value> {
    let l = s.live.borrow().clone();
    Json(serde_json::json!({ "today": l.costs_today, "month": l.month }))
}

async fn invoices(State(s): State<AppState>) -> Result<Json<Vec<openhems_tariff::Invoice>>, ApiError> {
    Ok(Json(s.store.invoices()?))
}

async fn compliance(
    State(s): State<AppState>,
    Query(q): Query<Range>,
) -> Result<Json<Vec<openhems_grid::Record>>, ApiError> {
    Ok(Json(s.store.compliance(q.interval(365 * 86_400, 60))?))
}

async fn compliance_csv(State(s): State<AppState>, Query(q): Query<Range>) -> Result<Response, ApiError> {
    let records: Vec<openhems_grid::Record> = s.store.compliance(q.interval(365 * 86_400, 60))?;
    let log = openhems_grid::ComplianceLog { records };
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"compliance.csv\"",
            ),
        ],
        log.to_csv(),
    )
        .into_response())
}

async fn devices(State(s): State<AppState>) -> Json<Vec<DeviceStatus>> {
    Json(s.live.borrow().devices.clone())
}

async fn send(s: &AppState, a: Action) -> Result<Json<serde_json::Value>, ApiError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    s.actions
        .send((a, Some(tx)))
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "runtime not running".into()))?;
    match tokio::time::timeout(std::time::Duration::from_secs(30), rx).await {
        Ok(Ok(Ok(()))) => Ok(Json(serde_json::json!({ "ok": true }))),
        Ok(Ok(Err(e))) => Err(bad(e)),
        _ => Err(ApiError(
            StatusCode::GATEWAY_TIMEOUT,
            "no answer from runtime".into(),
        )),
    }
}

async fn set_override(
    State(s): State<AppState>,
    Json(o): Json<Override>,
) -> Result<Json<serde_json::Value>, ApiError> {
    send(&s, Action::SetOverride(o)).await
}

async fn clear_override(
    State(s): State<AppState>,
    Path(asset): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    send(
        &s,
        Action::ClearOverride {
            asset: AssetId::new(asset),
        },
    )
    .await
}

async fn set_mode(
    State(s): State<AppState>,
    Path(asset): Path<String>,
    Json(mode): Json<Mode>,
) -> Result<Json<serde_json::Value>, ApiError> {
    send(
        &s,
        Action::SetMode {
            asset: AssetId::new(asset),
            mode,
        },
    )
    .await
}

async fn goals(State(s): State<AppState>) -> Json<Vec<Goal>> {
    Json(s.live.borrow().goals.clone())
}

async fn set_goal(
    State(s): State<AppState>,
    Json(g): Json<Goal>,
) -> Result<Json<serde_json::Value>, ApiError> {
    send(&s, Action::SetGoal(g)).await
}

async fn delete_goal(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    send(&s, Action::DeleteGoal { id }).await
}

async fn replan(State(s): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    send(&s, Action::Replan).await
}

#[derive(Deserialize)]
struct DiagnoseBody {
    #[serde(default = "sixty")]
    minutes: u32,
}

fn sixty() -> u32 {
    60
}

/// Starts (or with 0 minutes ends) a diagnostic recording.
async fn diagnose(
    State(s): State<AppState>,
    Json(b): Json<DiagnoseBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    send(&s, Action::Diagnose { minutes: b.minutes }).await
}

/// Everything a bug report needs in one file: version and system, the configuration
/// without secrets and with the location rounded, the devices with what they report and
/// their last errors, findings, and the logs of the last 24 hours.
async fn support_bundle(State(s): State<AppState>) -> Result<Response, ApiError> {
    let b = support::bundle(&s, 24).await?;
    let name = format!(
        "openhems-diagnostics-{}.json",
        Timestamp::now().strftime("%Y%m%d-%H%M")
    );
    Ok((
        [
            (header::CONTENT_TYPE, "application/json".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        serde_json::to_string_pretty(&b).unwrap_or_default(),
    )
        .into_response())
}

async fn get_config(State(s): State<AppState>) -> Response {
    (
        [(header::CONTENT_TYPE, "application/toml; charset=utf-8")],
        s.config.read().await.clone(),
    )
        .into_response()
}

async fn put_config(State(s): State<AppState>, body: String) -> Result<Json<serde_json::Value>, ApiError> {
    send(&s, Action::ApplyConfig { toml: body }).await
}

async fn config_history(
    State(s): State<AppState>,
) -> Result<Json<Vec<(Timestamp, Option<String>)>>, ApiError> {
    Ok(Json(s.store.config_versions(100)?))
}

#[derive(Deserialize)]
struct GridTest {
    watts: Option<f64>,
    #[serde(default = "fifteen")]
    minutes: u32,
}

fn fifteen() -> u32 {
    15
}

async fn grid_test(
    State(s): State<AppState>,
    Json(t): Json<GridTest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    send(
        &s,
        Action::TestGridLimit {
            watts: t.watts,
            minutes: t.minutes.min(120),
        },
    )
    .await
}

async fn ws(State(s): State<AppState>, up: WebSocketUpgrade) -> Response {
    up.on_upgrade(move |socket| stream(socket, s))
}

/// Streams live snapshots (at most once per second) and events.
async fn stream(mut socket: WebSocket, s: AppState) {
    let mut live = s.live.clone();
    let mut events = s.events.subscribe();
    let first = serde_json::json!({ "type": "live", "data": &*live.borrow().clone() });
    if socket
        .send(Message::Text(first.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    loop {
        tokio::select! {
            r = live.changed() => {
                if r.is_err() { break; }
                let l = live.borrow_and_update().clone();
                // The plan is large and changes rarely: send it only on request.
                let msg = serde_json::json!({ "type": "live", "data": {
                    "at": l.at, "state": l.state, "balance": l.balance, "modes": l.modes,
                    "devices": l.devices, "sg_ready": l.sg_ready, "grid_phase": l.grid_phase,
                    "costs_today": l.costs_today,
                }});
                if socket.send(Message::Text(msg.to_string().into())).await.is_err() { break; }
            }
            e = events.recv() => {
                match e {
                    Ok(ev) => {
                        let msg = serde_json::json!({ "type": "event", "data": ev });
                        if socket.send(Message::Text(msg.to_string().into())).await.is_err() { break; }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
            m = socket.recv() => {
                match m {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

/// Prometheus text format.
pub fn prometheus(l: &Live) -> String {
    let mut s = String::new();
    let mut g = |name: &str, help: &str, labels: &str, v: f64| {
        if v.is_finite() {
            if !s.contains(&format!("# HELP {name} ")) {
                s.push_str(&format!("# HELP {name} {help}\n# TYPE {name} gauge\n"));
            }
            s.push_str(&format!("{name}{labels} {v}\n"));
        }
    };
    g(
        "openhems_grid_power_watts",
        "Grid power, positive = import",
        "",
        l.balance.grid.w(),
    );
    g("openhems_pv_power_watts", "PV production", "", l.balance.pv.w());
    g(
        "openhems_battery_power_watts",
        "Battery power, positive = charging",
        "",
        l.balance.battery.w(),
    );
    g(
        "openhems_consumption_watts",
        "House consumption",
        "",
        l.balance.consumption.w(),
    );
    g(
        "openhems_surplus_watts",
        "Surplus available to flexible consumers",
        "",
        l.balance.surplus.w(),
    );
    for (id, st) in &l.state.assets {
        for (ch, r) in &st.readings {
            if let Some(v) = r.value.as_f64() {
                let labels = format!("{{asset=\"{}\",channel=\"{}\"}}", id, ch);
                g(
                    "openhems_channel",
                    "Latest channel value in base units",
                    &labels,
                    v,
                );
            }
        }
        g(
            "openhems_asset_online",
            "1 if the asset's driver is online",
            &format!("{{asset=\"{id}\"}}"),
            f64::from(u8::from(st.health == openhems_model::Health::Online)),
        );
    }
    if let Some(p) = l.import_prices.price_at(Timestamp::now()) {
        g(
            "openhems_import_price",
            "Current import price per kWh",
            "",
            p.as_per_kwh(),
        );
    }
    if let Some(c) = &l.costs_today {
        g(
            "openhems_cost_today",
            "Energy cost today (currency)",
            "",
            c.total.amount(),
        );
    }
    s
}

async fn metrics(State(s): State<AppState>) -> Response {
    let l = s.live.borrow().clone();
    (
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        prometheus(&l),
    )
        .into_response()
}

async fn static_files(State(s): State<AppState>, req: Request) -> Response {
    let path = req.uri().path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let Some(ui) = &s.ui else {
        return (StatusCode::NOT_FOUND, "no web interface built in").into_response();
    };
    match ui(path).or_else(|| {
        if path.contains('.') {
            None
        } else {
            ui("index.html")
        }
    }) {
        Some((mime, body)) => ([(header::CONTENT_TYPE, mime)], body).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Binds and serves the API plus `extra` routes (the web interface) until `shutdown`.
pub async fn serve(
    addr: std::net::SocketAddr,
    state: AppState,
    extra: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("web interface on http://{}", listener.local_addr()?);
    axum::serve(listener, extra.merge(router(state)))
        .with_graceful_shutdown(shutdown)
        .await
}

/// Sends an action to the runtime and waits for its answer.
pub async fn dispatch(s: &AppState, a: Action) -> Result<(), String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    s.actions
        .send((a, Some(tx)))
        .await
        .map_err(|_| "runtime not running".to_string())?;
    match tokio::time::timeout(std::time::Duration::from_secs(30), rx).await {
        Ok(Ok(r)) => r,
        _ => Err("no answer from runtime".into()),
    }
}

async fn overview(State(s): State<AppState>) -> Json<views::Overview> {
    let l = s.live.borrow().clone();
    let st = s.clone();
    Json(
        tokio::task::spawn_blocking(move || views::overview(&st, &l))
            .await
            .unwrap_or_default(),
    )
}

#[derive(Deserialize)]
struct StatsQuery {
    #[serde(default)]
    period: views::Period,
    #[serde(default)]
    date: Option<jiff::civil::Date>,
}

async fn stats(
    State(s): State<AppState>,
    Query(q): Query<StatsQuery>,
) -> Result<Json<views::Stats>, ApiError> {
    let l = s.live.borrow().clone();
    let st = s.clone();
    tokio::task::spawn_blocking(move || views::stats(&st, &l, q.period, q.date))
        .await
        .map(Json)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn activities(
    State(s): State<AppState>,
    Query(q): Query<Range>,
) -> Result<Json<Vec<views::Activity>>, ApiError> {
    let w = q.interval(7 * 86_400, 60);
    let limit = q.limit.unwrap_or(100).min(2000);
    let st = s.clone();
    tokio::task::spawn_blocking(move || views::activities(&st, w, limit))
        .await
        .map(Json)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

#[derive(Deserialize)]
struct LogQuery {
    #[serde(flatten)]
    range: Range,
    #[serde(default)]
    level: openhems_store::LogLevel,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

async fn logs(
    State(s): State<AppState>,
    Query(q): Query<LogQuery>,
) -> Result<Json<Vec<openhems_store::LogRecord>>, ApiError> {
    Ok(Json(s.store.logs(
        q.range.interval(86_400, 60),
        q.level,
        q.target.as_deref().filter(|t| !t.is_empty()),
        q.q.as_deref().filter(|t| !t.is_empty()),
        q.range.limit.unwrap_or(500).min(10_000),
    )?))
}

async fn sessions(
    State(s): State<AppState>,
    Query(q): Query<Range>,
) -> Result<Json<Vec<openhems_model::Session>>, ApiError> {
    Ok(Json(s.store.sessions(q.interval(90 * 86_400, 60))?))
}

async fn discovery(State(s): State<AppState>) -> Json<Discovery> {
    Json(s.discovery.lock().await.clone())
}

/// Whether this instance is a public demo (`OPENHEMS_DEMO=1`): simulated devices only,
/// nothing that reaches into a network or a cloud on a visitor's behalf.
pub fn demo_mode() -> bool {
    static DEMO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEMO.get_or_init(|| {
        std::env::var("OPENHEMS_DEMO").is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
    })
}

/// Starts a discovery run in the background (no-op while one runs).
pub async fn run_discovery(s: &AppState, opts: openhems_drivers::discovery::Options) {
    if demo_mode() {
        let mut d = s.discovery.lock().await;
        d.running = false;
        d.found.clear();
        d.finished = Some(Timestamp::now());
        return;
    }
    {
        let mut d = s.discovery.lock().await;
        if d.running {
            return;
        }
        d.running = true;
        d.started = Some(Timestamp::now());
        d.found.clear();
    }
    let known: Vec<String> = s.live.borrow().devices.iter().map(|d| d.id.clone()).collect();
    let configured = s.config.read().await.clone();
    let st = s.clone();
    tokio::spawn(async move {
        let mut found = openhems_drivers::discovery::scan(&opts, st.ocpp.as_ref(), &known).await;
        // Leave out what is configured already (same address or EEBUS SKI).
        found.retain(|f| {
            let host = f.address.split(':').next().unwrap_or("");
            !(configured.contains(&format!("\"{host}\"")) || configured.contains(&format!("//{host}")))
                && !f
                    .key
                    .strip_prefix("eebus:")
                    .is_some_and(|ski| !ski.is_empty() && configured.contains(ski))
        });
        let mut d = st.discovery.lock().await;
        d.found = found;
        d.running = false;
        d.finished = Some(Timestamp::now());
    });
}

async fn start_discovery(
    State(s): State<AppState>,
    body: Option<Json<openhems_drivers::discovery::Options>>,
) -> Json<Discovery> {
    run_discovery(&s, body.map(|b| b.0).unwrap_or_default()).await;
    Json(s.discovery.lock().await.clone())
}

/// Applies a changed configuration through the runtime (validated there).
pub async fn apply_config(s: &AppState, toml: String) -> Result<(), String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    s.actions
        .send((Action::ApplyConfig { toml }, Some(tx)))
        .await
        .map_err(|_| "runtime not running".to_string())?;
    rx.await.map_err(|_| "no answer".to_string())?
}

async fn add_device(
    State(s): State<AppState>,
    Json(d): Json<config_edit::NewDevice>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cur = s.config.read().await.clone();
    let next = config_edit::add_device(&cur, &d).map_err(bad)?;
    apply_config(&s, next).await.map_err(bad)?;
    Ok(Json(serde_json::json!({ "ok": true, "id": d.id })))
}

async fn add_asset(
    State(s): State<AppState>,
    Json(a): Json<config_edit::NewAsset>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cur = s.config.read().await.clone();
    let next = config_edit::add_asset(&cur, &a).map_err(bad)?;
    apply_config(&s, next).await.map_err(bad)?;
    Ok(Json(serde_json::json!({ "ok": true, "id": a.id })))
}

/// A bundled device profile.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub id: String,
    /// modbus, http, mqtt
    pub transport: String,
    pub vendor: String,
    pub model: String,
    pub description: String,
    pub kinds: Vec<openhems_model::AssetKind>,
    #[serde(default)]
    pub quirks: Vec<String>,
}

pub fn profile_list() -> Vec<ProfileInfo> {
    #[derive(Deserialize)]
    struct Head {
        vendor: String,
        model: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        assets: Vec<openhems_driver::profile::ProfileAsset>,
        #[serde(default)]
        quirks: Vec<String>,
    }
    let mut out = Vec::new();
    for (transport, list) in [
        ("modbus", openhems_drivers::MODBUS_PROFILES),
        ("http", openhems_drivers::HTTP_PROFILES),
        ("mqtt", openhems_drivers::MQTT_PROFILES),
    ] {
        for (id, text) in list {
            if let Ok(h) = toml::from_str::<Head>(text) {
                out.push(ProfileInfo {
                    id: (*id).to_owned(),
                    transport: transport.into(),
                    vendor: h.vendor,
                    model: h.model,
                    description: h.description,
                    kinds: h.assets.iter().map(|a| a.kind).collect(),
                    quirks: h.quirks,
                });
            }
        }
    }
    out.sort_by(|a, b| (&a.vendor, &a.model).cmp(&(&b.vendor, &b.model)));
    out
}

async fn profiles() -> Json<Vec<ProfileInfo>> {
    Json(profile_list())
}

/// Retention and logging settings with the current table sizes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Storage {
    pub retention: openhems_store::Retention,
    pub log_level: openhems_store::LogLevel,
    #[serde(default)]
    pub sizes: Vec<(String, i64)>,
}

pub async fn storage_settings(s: &AppState) -> Storage {
    let cfg = s.config.read().await.clone();
    let (retention, log_level) = config_edit::storage(&cfg);
    Storage {
        retention,
        log_level,
        sizes: s.store.table_sizes().unwrap_or_default(),
    }
}

async fn storage(State(s): State<AppState>) -> Json<Storage> {
    Json(storage_settings(&s).await)
}

async fn put_storage(State(s): State<AppState>, Json(b): Json<Storage>) -> Result<Json<Storage>, ApiError> {
    let cur = s.config.read().await.clone();
    let next = config_edit::set_storage(&cur, &b.retention, b.log_level).map_err(bad)?;
    apply_config(&s, next).await.map_err(bad)?;
    Ok(Json(storage_settings(&s).await))
}

async fn openapi() -> Json<serde_json::Value> {
    Json(openapi::document())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn state(
        auth: Auth,
    ) -> (
        AppState,
        mpsc::Receiver<(Action, Option<tokio::sync::oneshot::Sender<Result<(), String>>>)>,
    ) {
        let (_ltx, lrx) = watch::channel(Arc::new(Live::default()));
        let (etx, _) = broadcast::channel(16);
        let (atx, arx) = mpsc::channel(16);
        std::mem::forget(_ltx);
        (
            AppState {
                live: lrx,
                events: etx,
                actions: atx,
                store: Arc::new(Store::memory().unwrap()),
                auth: Arc::new(auth),
                config: Arc::new(tokio::sync::RwLock::new("[site]\n".into())),
                version: "test",
                ui: Some(Arc::new(|p: &str| {
                    (p == "index.html").then(|| ("text/html", b"<html></html>".to_vec()))
                })),
                ocpp: None,
                discovery: Default::default(),
            },
            arx,
        )
    }

    #[tokio::test]
    async fn open_mode_and_actions() {
        let (s, mut rx) = state(Auth::new(vec![], vec![]));
        tokio::spawn(async move {
            while let Some((a, reply)) = rx.recv().await {
                let r = match a {
                    Action::Replan => Ok(()),
                    _ => Err("nope".to_string()),
                };
                if let Some(tx) = reply {
                    let _ = tx.send(r);
                }
            }
        });
        let app = router(s);
        let r = app
            .clone()
            .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = app
            .clone()
            .oneshot(Request::post("/api/replan").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = app
            .clone()
            .oneshot(Request::delete("/api/goals/x").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let r = app
            .clone()
            .oneshot(Request::get("/plan/view").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "SPA fallback");
        let r = app
            .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = r.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&body).contains("openhems_grid_power_watts"));
    }

    #[tokio::test]
    async fn login_required_and_roles() {
        let auth = Auth::new(
            vec![
                auth::User {
                    name: "admin".into(),
                    password_hash: auth::hash("pw"),
                    role: Role::Admin,
                },
                auth::User {
                    name: "guest".into(),
                    password_hash: auth::hash("pw"),
                    role: Role::Viewer,
                },
            ],
            vec![],
        );
        let (s, _rx) = state(auth);
        let app = router(s);
        let r = app
            .clone()
            .oneshot(Request::get("/api/live").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        let login = |name: &str| {
            Request::post("/api/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"name":"{name}","password":"pw"}}"#)))
                .unwrap()
        };
        let r = app.clone().oneshot(login("guest")).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let c = r
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let r = app
            .clone()
            .oneshot(
                Request::get("/api/live")
                    .header(header::COOKIE, &c)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = app
            .clone()
            .oneshot(
                Request::put("/api/config")
                    .header(header::COOKIE, &c)
                    .body(Body::from("x"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
    }
}
