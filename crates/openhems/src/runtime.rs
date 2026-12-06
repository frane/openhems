//! Wires drivers, controller, planner, data sources, storage and the API together.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use jiff::Timestamp;
use openhems_api::{Action, AppState, DeviceStatus, Live};
use openhems_control::{ControlConfig, Controller, Decision, Modes, WritePolicy};
use openhems_driver::{ChannelUpdate, Clock, DeviceDescription, Driver, DriverCx};
use openhems_forecast::Forecast;
use openhems_forecast::pv::{Calibration, PvModel};
use openhems_forecast::weather::WeatherForecast;
use openhems_grid::{ComplianceLog, Input as GridInput, Interface, InterfaceConfig};
use openhems_model::{
    ApplyOutcome, AssetId, AssetKind, Channel, Command, Control, Direction, Event, EventKind, Goal, Health,
    Reason, Site, SiteState, Target, Value,
};
use openhems_planner::{Horizon, Inputs, Plan, Settings};
use openhems_store::Store;
use openhems_tariff::{Flow, PriceCurve, PriceKind};
use openhems_units::{Calendar, Energy, Interval, Power, Quality, interval};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::config::{Config, DeviceDriver};

mod demo;

/// A clock that follows tokio's time, so paused tests and the simulator can run fast.
pub struct TokioClock {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl TokioClock {
    pub fn new(base: Timestamp) -> Self {
        Self {
            base,
            start: tokio::time::Instant::now(),
        }
    }
}

impl Clock for TokioClock {
    fn now(&self) -> Timestamp {
        let d = self.start.elapsed();
        interval::add(self.base, d)
    }
}

enum DeviceCmd {
    Apply {
        key: String,
        control: Control,
        value: Value,
        reply: oneshot::Sender<std::result::Result<ApplyOutcome, String>>,
    },
    Release {
        reply: oneshot::Sender<()>,
    },
}

enum CoreMsg {
    Updates {
        device: String,
        updates: Vec<ChannelUpdate>,
    },
    Status {
        device: String,
        online: bool,
        error: Option<String>,
        description: Option<DeviceDescription>,
    },
    Applied {
        at: Timestamp,
        command: Command,
        outcome: ApplyOutcome,
    },
    Prices,
    Weather(WeatherForecast),
    PvService(Forecast<Power>),
    Co2(Forecast<openhems_units::Co2Intensity>),
    Plan(std::result::Result<Plan, String>),
    HeatModels(BTreeMap<AssetId, openhems_forecast::heat::HeatModel>),
    Findings(Vec<openhems_api::Finding>),
    Comparisons(Vec<openhems_api::Comparison>),
}

/// Options of `openhems run`.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    /// Compute and log decisions but never write to devices.
    pub dry_run: bool,
    pub listen: Option<String>,
    /// Start time for simulations (virtual clock); `None` = real time.
    pub start: Option<Timestamp>,
    /// Where settings changed in the app are saved.
    pub config_path: Option<std::path::PathBuf>,
    /// Where secrets entered in the app are kept.
    pub secrets_path: Option<std::path::PathBuf>,
}

/// Replaces the running process with a fresh start of the same command.
pub fn restart_process() -> ! {
    let exe = std::env::current_exe().unwrap_or_else(|_| "openhems".into());
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    tracing::info!("restarting to apply settings");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = std::process::Command::new(&exe).args(&args).exec();
        tracing::error!("restart failed: {e}");
        std::process::exit(1)
    }
    #[cfg(not(unix))]
    {
        let _ = std::process::Command::new(&exe).args(&args).spawn();
        std::process::exit(0)
    }
}

struct DeviceHandle {
    tx: mpsc::Sender<DeviceCmd>,
    read_only: bool,
    status: DeviceStatus,
}

fn poll_interval(d: &crate::config::DeviceConfig, drv: &dyn Driver) -> Duration {
    d.poll
        .as_deref()
        .and_then(|p| openhems_model::asset::humantime_secs::parse(p).ok())
        .unwrap_or_else(|| drv.poll_interval())
        .max(Duration::from_millis(500))
}

async fn device_task(
    id: String,
    mut drv: Box<dyn Driver>,
    cx: DriverCx,
    every: Duration,
    mut rx: mpsc::Receiver<DeviceCmd>,
    core: mpsc::Sender<CoreMsg>,
) {
    let mut connected = false;
    let mut backoff = Duration::from_secs(2);
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Watchdogs shorter than the poll interval get their own timer.
    let fast = drv.keepalive_interval().filter(|k| *k < every);
    let mut ka = tokio::time::interval(fast.unwrap_or(Duration::from_secs(3600)));
    ka.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ka.tick(), if fast.is_some() && connected => {
                if let Err(e) = drv.keepalive(&cx).await {
                    tracing::debug!(error = %e, "keepalive");
                }
            }
            _ = tick.tick() => {
                if !connected {
                    tracing::debug!("connecting");
                    match drv.connect(&cx).await {
                        Ok(()) => {
                            connected = true;
                            backoff = Duration::from_secs(2);
                            let d = drv.describe();
                            tracing::info!(vendor = %d.vendor, model = %d.model, firmware = %d.firmware.clone().unwrap_or_default(), assets = d.assets.len(), "connected");
                            let _ = core.send(CoreMsg::Status { device: id.clone(), online: true, error: None, description: Some(drv.describe()) }).await;
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, retry_s = backoff.as_secs(), "cannot connect");
                            let _ = core.send(CoreMsg::Status { device: id.clone(), online: false, error: Some(e.to_string()), description: None }).await;
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff * 2).min(Duration::from_secs(120));
                            continue;
                        }
                    }
                }
                if let Err(e) = drv.keepalive(&cx).await {
                    tracing::debug!(error = %e, "keepalive");
                }
                match drv.poll(&cx).await {
                    Ok(u) => {
                        if tracing::enabled!(tracing::Level::TRACE) {
                            let values: Vec<String> = u.iter().map(|x| format!("{}.{:?}={:?}", x.asset, x.channel, x.value)).collect();
                            tracing::trace!(n = u.len(), values = %values.join(", "), "poll");
                        } else {
                            tracing::debug!(n = u.len(), "poll");
                        }
                        let _ = core.send(CoreMsg::Updates { device: id.clone(), updates: u }).await;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "poll failed");
                        if e.is_connection() { connected = false; }
                        let _ = core.send(CoreMsg::Status { device: id.clone(), online: !e.is_connection(), error: Some(e.to_string()), description: None }).await;
                    }
                }
            }
            cmd = rx.recv() => {
                match cmd {
                    Some(DeviceCmd::Apply { key, control, value, reply }) => {
                        let r = if connected { drv.apply(&cx, &key, control, &value).await.map_err(|e| e.to_string()) } else { Err("device offline".into()) };
                        match &r {
                            Ok(o) => tracing::info!(asset = %key, %control, value = ?value, outcome = ?o, "apply"),
                            Err(e) => tracing::warn!(asset = %key, %control, value = ?value, error = %e, "apply failed"),
                        }
                        let _ = reply.send(r);
                    }
                    Some(DeviceCmd::Release { reply }) => {
                        if connected && let Err(e) = drv.release(&cx).await {
                            tracing::warn!(error = %e, "release");
                        }
                        let _ = reply.send(());
                        return;
                    }
                    None => return,
                }
            }
        }
    }
}

/// The channel a control's current value can be read from.
fn readback_channel(c: Control) -> Option<Channel> {
    match c {
        Control::CurrentLimit => Some(Channel::CurrentLimit),
        Control::PowerLimit(_) => Some(Channel::PowerLimit),
        Control::SgReady => Some(Channel::SgReadyState),
        Control::Switch => Some(Channel::SwitchState),
        _ => None,
    }
}

pub use openhems_api::{
    BALANCE_CHARGE, BALANCE_CONSUMPTION, BALANCE_DISCHARGE, BALANCE_EXPORT, BALANCE_IMPORT, BALANCE_PV,
};

/// Builds and starts device tasks (at start-up and for devices added while running).
struct Spawner {
    world: openhems_sim::World,
    shared: openhems_drivers::Shared,
    profiles: Option<std::path::PathBuf>,
    clock: Arc<dyn Clock>,
    http: Arc<dyn openhems_http::Http>,
    core_tx: mpsc::Sender<CoreMsg>,
    /// Latest site measurements, readable by drivers.
    site_view: openhems_driver::site::SiteView,
}

impl Spawner {
    fn spawn(&self, d: &crate::config::DeviceConfig) -> Result<DeviceHandle, String> {
        let drv: Box<dyn Driver> = match (d.simulated_driver(&self.world), &d.driver) {
            (Some(s), _) => s,
            (None, DeviceDriver::Real(c)) => {
                openhems_drivers::build_with(c, self.profiles.as_deref(), &self.shared)?
            }
            (None, DeviceDriver::Sim { .. }) => unreachable!("simulated devices always build"),
        };
        let every = poll_interval(d, drv.as_ref());
        let desc = drv.describe();
        let (tx, rx) = mpsc::channel(32);
        let cx = DriverCx::new(self.clock.clone(), self.http.clone()).with_site(self.site_view.clone());
        {
            use tracing::Instrument;
            let span = tracing::info_span!("device", device = %d.id);
            tokio::spawn(
                device_task(d.id.clone(), drv, cx, every, rx, self.core_tx.clone()).instrument(span),
            );
        }
        let driver_name = match &d.driver {
            DeviceDriver::Sim { .. } => "sim".to_string(),
            DeviceDriver::Real(c) => serde_json::to_value(c)
                .ok()
                .and_then(|v| v.get("driver").and_then(|x| x.as_str()).map(str::to_owned))
                .unwrap_or_default(),
        };
        Ok(DeviceHandle {
            tx,
            read_only: d.read_only,
            status: DeviceStatus {
                id: d.id.clone(),
                driver: driver_name,
                description: desc,
                online: false,
                last_poll: None,
                last_error: None,
                read_only: d.read_only,
                assets: Vec::new(),
            },
        })
    }
}

struct Core {
    spawner: Arc<Spawner>,
    cfg: Config,
    config_path: Option<std::path::PathBuf>,
    secrets_path: Option<std::path::PathBuf>,
    /// Devices a blocking signal held off in the last cycle.
    last_blocked: BTreeSet<AssetId>,
    /// Battery modes an external optimizer asked for in the last cycle.
    last_advice: Vec<(AssetId, openhems_control::BatteryMode)>,
    site: Site,
    cal: Calendar,
    clock: Arc<dyn Clock>,
    store: Arc<Store>,
    state: SiteState,
    controller: Controller,
    policy: WritePolicy,
    modes: Modes,
    user_goals: Vec<Goal>,
    plan: Option<Plan>,
    planning: bool,
    last_plan: Option<Timestamp>,
    replan: bool,
    devices: BTreeMap<String, DeviceHandle>,
    /// (device, key) → asset
    map: BTreeMap<(String, String), AssetId>,
    asset_device: BTreeMap<AssetId, (String, String)>,
    interface: Option<Interface>,
    eebus: Option<openhems_drivers::eebus::Eebus>,
    eebus_limit: Option<(f64, bool)>,
    compliance: ComplianceLog,
    weather: Option<WeatherForecast>,
    pv_services: Vec<Forecast<Power>>,
    co2: Option<Forecast<openhems_units::Co2Intensity>>,
    calibration: Calibration,
    /// The last quarter hour the PV correction learned from (each counts once).
    calibrated_until: Option<Timestamp>,
    pv_model: Option<PvModel>,
    samples: Vec<(AssetId, Channel, Timestamp, f64, Quality)>,
    last_flush: Option<Timestamp>,
    last_rollup: Option<Timestamp>,
    last_costs: Option<Timestamp>,
    costs_today: Option<openhems_tariff::CostSummary>,
    month: Option<openhems_tariff::Projection>,
    /// Learned heat demand per heat pump.
    heat_models: BTreeMap<AssetId, openhems_forecast::heat::HeatModel>,
    last_learn: Option<Timestamp>,
    findings: Vec<openhems_api::Finding>,
    comparisons: Vec<openhems_api::Comparison>,
    last_diagnostics: Option<Timestamp>,
    /// Until when everything is recorded for a bug report.
    diagnose_until: Option<Timestamp>,
    off_grid: bool,
    /// Open charging sessions per charger.
    sessions: BTreeMap<AssetId, openhems_model::Session>,
    last_cycle: Option<Timestamp>,
    counters: openhems_driver::counter::CounterGuard,
    dry_run: bool,
    /// Import and export prices from a month ago to the end of the horizon, recomputed
    /// when prices arrive and every 15 minutes.
    curves: Option<(Timestamp, PriceCurve, PriceCurve)>,
    events: broadcast::Sender<Event>,
    core_tx: mpsc::Sender<CoreMsg>,
}

impl Core {
    /// What all PV together can deliver: the inverter limit where configured, else the
    /// panels' peak power.
    fn pv_capacity_w(&self) -> Option<f64> {
        let w: f64 = self
            .site
            .assets_of(AssetKind::Pv)
            .filter_map(|a| a.pv())
            .map(|p| p.inverter_limit.unwrap_or_else(|| p.peak_power()).w())
            .sum();
        (w > 0.0).then_some(w)
    }

    fn event(&self, kind: EventKind) {
        let e = Event::new(self.clock.now(), kind);
        let _ = self.store.log_event(&e);
        let _ = self.events.send(e);
    }

    fn asset_for(&self, device: &str, key: &str) -> Option<AssetId> {
        self.map.get(&(device.to_owned(), key.to_owned())).cloned()
    }

    fn on_updates(&mut self, device: &str, updates: Vec<ChannelUpdate>) {
        let view = self.spawner.site_view.clone();
        view.set_kinds(self.site.assets.iter().map(|a| (a.id.clone(), a.kind)));
        for u in updates {
            let Some(id) = self.asset_for(device, &u.asset) else {
                continue;
            };
            let mut u = u;
            if matches!(u.channel, Channel::EnergyIn | Channel::EnergyOut)
                && let Some(wh) = u.value.as_f64()
            {
                match self.counters.check(&format!("{id}/{}", u.channel), wh, u.at) {
                    openhems_driver::counter::Counter::Value(v) => {
                        u.value = Value::Energy(openhems_units::Energy::wh(v));
                    }
                    openhems_driver::counter::Counter::Dropped => continue,
                }
            }
            if let Some(x) = u.value.as_f64() {
                self.samples.push((id.clone(), u.channel, u.at, x, u.quality));
            }
            view.record(&id, u.channel, u.value.clone(), u.at);
            let a = self.state.asset_mut(&id);
            a.health = Health::Online;
            a.set(u.channel, u.value, u.at, u.quality);
        }
    }

    fn on_status(
        &mut self,
        device: &str,
        online: bool,
        error: Option<String>,
        desc: Option<DeviceDescription>,
    ) {
        let now = self.clock.now();
        let Some(h) = self.devices.get_mut(device) else {
            return;
        };
        let was = h.status.online;
        h.status.online = online;
        h.status.last_error = error.clone();
        if online {
            h.status.last_poll = Some(now);
        }
        if let Some(d) = desc {
            // Fill capabilities of assets configured without them.
            for (key, id) in self
                .map
                .iter()
                .filter(|((dev, _), _)| dev == device)
                .map(|((_, k), id)| (k.clone(), id.clone()))
            {
                if let (Some(ad), Some(a)) = (d.asset(&key), self.site.assets.iter_mut().find(|a| a.id == id))
                    && a.capabilities.is_empty()
                {
                    a.capabilities = ad.capabilities.clone();
                    if h.read_only {
                        a.read_only = true;
                    }
                }
            }
            h.status.description = d;
        }
        let ids: Vec<AssetId> = self
            .map
            .iter()
            .filter(|((d, _), _)| d == device)
            .map(|(_, id)| id.clone())
            .collect();
        for id in &ids {
            self.state.asset_mut(id).health = if online { Health::Online } else { Health::Offline };
        }
        if was != online {
            let asset = ids.first().cloned().unwrap_or_else(|| AssetId::new(device));
            if online {
                self.event(EventKind::DeviceOnline { asset });
            } else {
                self.event(EventKind::DeviceOffline {
                    asset,
                    detail: error.unwrap_or_default(),
                });
            }
        }
    }

    fn goals(&self, now: Timestamp) -> Vec<Goal> {
        let mut g: Vec<Goal> = self
            .cfg
            .goals
            .iter()
            .filter_map(|r| r.next_after(now, &self.cal))
            .collect();
        g.extend(self.user_goals.iter().filter(|x| x.by > now).cloned());
        g
    }

    fn goal_reached(&self, now: Timestamp) -> BTreeSet<AssetId> {
        let mut out = BTreeSet::new();
        for g in self.goals(now) {
            let reached = match &g.target {
                Target::Soc { soc } => self
                    .state
                    .asset(&g.asset)
                    .and_then(|s| s.soc())
                    .is_some_and(|s| s >= *soc),
                _ => false,
            };
            if reached {
                out.insert(g.asset.clone());
                // The goal of a vehicle is reached for its charger too.
                if let Some(parent) = self.site.asset(&g.asset).and_then(|a| a.parent.clone()) {
                    out.insert(parent);
                }
            }
        }
        out
    }

    /// Recomputes the price curves when stale.
    fn refresh_curves(&mut self, now: Timestamp) {
        if self
            .curves
            .as_ref()
            .is_some_and(|(t, ..)| now.as_second() - t.as_second() < 900)
        {
            return;
        }
        let month = self.cal.month(now);
        let start = interval::sub(month.start, Duration::from_secs(86_400));
        let end = interval::add(
            now,
            Duration::from_secs((self.cfg.planner.horizon_hours + 12) * 3600),
        );
        let (i, e) = self.compute_curves(Interval::new(start, end));
        self.curves = Some((now, i, e));
    }

    fn compute_curves(&self, w: Interval) -> (PriceCurve, PriceCurve) {
        let step = openhems_units::QUARTER_HOUR;
        let back = Interval::new(interval::sub(w.start, Duration::from_secs(28 * 86_400)), w.end);
        let mut spot = self.store.prices("spot", back).unwrap_or_default();
        let ext = openhems_forecast::price::extend(&spot, w.end, &self.cal, Duration::from_secs(3600));
        spot.merge(&ext);
        let mut supplier = self.store.prices("supplier", w).unwrap_or_default();
        let t = &self.cfg.tariff;
        // Tempo: final prices from the day colours the meter announces.
        if let openhems_tariff::EnergyPrice::Tempo { prices } = &t.energy {
            supplier = prices.curve(w, step, &self.cal, &self.tempo_colours());
        }
        // EJP: peak prices on the announced EJP days.
        if let openhems_tariff::EnergyPrice::Ejp { prices } = &t.energy {
            supplier = prices.curve(w, step, &self.cal, &self.ejp_days());
        }
        let import = t.import_curve(
            w,
            step,
            &self.cal,
            (!spot.is_empty()).then_some(&spot),
            (!supplier.is_empty()).then_some(&supplier),
        );
        let export = t.export_curve(w, step, (!spot.is_empty()).then_some(&spot));
        (import, export)
    }

    fn import_curve(&self, w: Interval) -> (PriceCurve, PriceCurve) {
        match &self.curves {
            Some((_, i, e)) => (i.window(w), e.window(w)),
            None => self.compute_curves(w),
        }
    }

    fn pv_forecast(&self) -> Option<Forecast<Power>> {
        let mut parts: Vec<(Forecast<Power>, f64)> = Vec::new();
        if let (Some(m), Some(w)) = (&self.pv_model, &self.weather) {
            parts.push((m.forecast(w, Some(&self.calibration)), 1.0));
        }
        for f in &self.pv_services {
            parts.push((f.clone(), 1.0));
        }
        match parts.len() {
            0 => None,
            1 => Some(parts.remove(0).0),
            _ => {
                let span = parts
                    .iter()
                    .filter_map(|(f, _)| f.span())
                    .reduce(|a, b| Interval::new(a.start.min(b.start), a.end.max(b.end)))?;
                let refs: Vec<(&Forecast<Power>, f64)> = parts.iter().map(|(f, w)| (f, *w)).collect();
                Some(Forecast::blend(
                    &refs,
                    span,
                    openhems_units::QUARTER_HOUR,
                    "pv:blend",
                ))
            }
        }
    }

    fn start_planning(&mut self, now: Timestamp) {
        if self.planning {
            return;
        }
        let horizon = Horizon {
            length: Duration::from_secs(self.cfg.planner.horizon_hours * 3600),
            ..Horizon::default()
        };
        let w = Interval::starting(interval::floor(now, openhems_units::QUARTER_HOUR), horizon.length);
        let (import, export) = self.import_curve(w);
        if import.is_empty() {
            tracing::debug!("no prices yet; planning waits");
            return;
        }
        // Under net metering an exported kWh is worth what it cancels on the import side.
        let export = self.cfg.tariff.export_value_curve(&import, export);
        let pv = self.pv_forecast();
        // Base load from the recorded house consumption.
        let hist_w = Interval::new(interval::sub(now, Duration::from_secs(28 * 86_400)), now);
        let points = (hist_w.duration().as_secs() / 900) as usize;
        let history: Vec<(Interval, Power)> = self
            .store
            .series(&AssetId::new("_house"), Channel::Power, hist_w, points)
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                (
                    Interval::starting(p.at, Duration::from_secs(900)),
                    Power::watts(p.value),
                )
            })
            .collect();
        let base = openhems_forecast::load::LoadModel::new(self.cal.clone())
            .forecast(&history, now, w)
            .ok();
        // Anchor the first hour to what was just measured, then hedge if configured.
        let last_q = Interval::new(interval::sub(now, openhems_units::QUARTER_HOUR), now);
        let risk = self.cfg.planner.risk;
        let base = base.map(|f| {
            let measured = history.last().map(|(_, p)| p.w());
            let f = match (measured, f.mean_over(last_q)) {
                (Some(m), Some(fc)) => f.anchored(now, m, fc.w(), 4, false),
                _ => f,
            };
            f.hedged(risk, false)
        });
        let pv = pv.map(|f| {
            let measured = self.controller.balance(&self.site, &self.state).pv.w();
            let f = match f.mean_over(last_q).or_else(|| f.mean_over(w)) {
                Some(fc) if self.state.at.is_some() => f.anchored(now, measured, fc.w(), 4, true),
                _ => f,
            };
            // Anchoring scales by what the roof does now; never beyond what it can deliver.
            let f = match self.pv_capacity_w() {
                Some(cap) => f.capped(cap),
                None => f,
            };
            f.hedged(risk, true)
        });
        let site = self.site.clone();
        let state = self.state.clone();
        let goals = self.goals(now);
        let weather = self.weather.clone();
        let heat: BTreeMap<AssetId, Forecast<Power>> = match &weather {
            Some(wf) => self
                .heat_models
                .iter()
                .map(|(a, m)| (a.clone(), m.forecast(wf, w, openhems_units::QUARTER_HOUR)))
                .collect(),
            None => BTreeMap::new(),
        };
        let co2 = self.co2.clone();
        let mut objective = self.cfg.planner.objective.clone();
        if let Some(pc) = self.cfg.tariff.peak_cost(&self.capacity_measures(now)) {
            objective.peak_per_kw += pc.per_kw.amount();
            objective.peak_floor_kw = pc.floor_kw;
        }
        let tariff = self.cfg.tariff.clone();
        let export_cap = self.cfg.grid.export.effective_cap(
            site.assets_of(AssetKind::Pv)
                .filter_map(|a| a.pv())
                .map(|p| p.peak_power())
                .sum(),
        );
        // Devices held off by a blocking signal right now are not planned until it ends.
        let blocked = self.blocked_assets();
        let excluded: Vec<AssetId> = site
            .assets
            .iter()
            .filter(|a| self.modes.is_manual(&a.id, now) || a.read_only || blocked.contains(&a.id))
            .map(|a| a.id.clone())
            .collect();
        let settings = Settings {
            time_limit_s: self.cfg.planner.time_limit_s,
            ..Settings::default()
        };
        let tx = self.core_tx.clone();
        self.planning = true;
        tokio::task::spawn_blocking(move || {
            let inputs = Inputs {
                site: &site,
                state: &state,
                now,
                horizon,
                import_prices: &import,
                export_prices: Some(&export),
                pv: pv.as_ref(),
                base_load: base.as_ref(),
                heat_demand: heat.iter().map(|(a, f)| (a.clone(), f)).collect(),
                weather: weather.as_ref(),
                co2: co2.as_ref(),
                goals: &goals,
                appliances: &[],
                export_cap,
                objective,
                excluded: &excluded,
                tariff: Some(&tariff),
            };
            let r = openhems_planner::build::build(&inputs)
                .and_then(|p| openhems_planner::plan(&p, &settings, now));
            let _ = tx.blocking_send(CoreMsg::Plan(r));
        });
    }

    async fn cycle(&mut self) {
        let now = self.clock.now();
        self.refresh_curves(now);
        // Contracted power (per time block where the contract has them) caps the import.
        let contracted = self
            .cfg
            .tariff
            .contracted_limit_kw(now, &self.cal)
            .map(|kw| Power::watts(kw * 1000.0));
        self.site.grid.import_limit = match (self.cfg.site.grid.import_limit, contracted) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        // Grid operator interface.
        if let Some(iface) = self.interface.as_mut() {
            if let Some(a) = &self.cfg.grid.contact_asset
                && let Some(c) = self.state.asset(a).and_then(|s| s.flag(Channel::Contact))
            {
                iface.input(GridInput::Contact { closed: c }, now);
            }
            iface.tick(now);
            let limits: Vec<_> = iface.active_limit(now).into_iter().collect();
            self.state.grid_limits.retain(|l| l.direction != Direction::In);
            self.state.grid_limits.extend(limits);
            self.state.control_state = iface.control_state(now);
            let measured: Power = self
                .site
                .assets
                .iter()
                .filter(|a| a.grid_controllable)
                .filter_map(|a| self.state.power_of(&a.id))
                .sum();
            let grid = self.site.grid_meter().and_then(|g| self.state.power_of(&g.id));
            for t in iface.drain_transitions() {
                let before = self.compliance.records.len();
                self.compliance
                    .transition(Direction::In, &t, Some(measured), grid);
                for r in &self.compliance.records[before..] {
                    let _ = self.store.log_compliance(r.at, r);
                }
            }
        }
        // The control box over EEBUS (the eebus actor keeps heartbeat and failsafe rules).
        if let Some(e) = &self.eebus
            && self.cfg.eebus.as_ref().is_some_and(|c| c.controllable_system)
        {
            let lim = e.grid_limit();
            if lim != self.eebus_limit {
                let measured: Power = self
                    .site
                    .assets
                    .iter()
                    .filter(|a| a.grid_controllable)
                    .filter_map(|a| self.state.power_of(&a.id))
                    .sum();
                let rec = openhems_grid::Record {
                    at: now,
                    direction: Direction::In,
                    event: match (lim, self.eebus_limit) {
                        (Some((_, true)), _) => openhems_grid::RecordKind::FailsafeEntered,
                        (Some(_), _) => openhems_grid::RecordKind::Received {
                            source: openhems_model::LimitSource::Lpc,
                        },
                        (None, Some((_, true))) => openhems_grid::RecordKind::FailsafeLeft,
                        (None, _) => openhems_grid::RecordKind::Released,
                    },
                    limit: lim.map(|(w, _)| Power::watts(w)),
                    measured: Some(measured),
                    grid: self.site.grid_meter().and_then(|g| self.state.power_of(&g.id)),
                };
                let _ = self.store.log_compliance(now, &rec);
                self.compliance.push(rec);
                self.eebus_limit = lim;
                self.replan = true;
            }
            self.state.grid_limits.retain(|l| {
                !matches!(
                    l.source,
                    openhems_model::LimitSource::Lpc | openhems_model::LimitSource::Failsafe
                )
            });
            if let Some((w, failsafe)) = lim {
                self.state.grid_limits.push(openhems_model::GridLimit {
                    direction: Direction::In,
                    power: Power::watts(w),
                    source: if failsafe {
                        openhems_model::LimitSource::Failsafe
                    } else {
                        openhems_model::LimitSource::Lpc
                    },
                    since: now,
                    until: None,
                });
                self.state.control_state = if failsafe {
                    openhems_model::ControlState::Failsafe
                } else {
                    openhems_model::ControlState::Limited
                };
            }
        }
        // Feed-in limits: EEBUS LPP from the control box, and steps of a ripple control
        // receiver.
        let pv_peak: Power = self
            .site
            .assets_of(AssetKind::Pv)
            .filter_map(|a| a.pv())
            .map(|p| p.peak_power())
            .sum();
        let lpp = self
            .eebus
            .as_ref()
            .filter(|_| self.cfg.eebus.as_ref().is_some_and(|c| c.production_limit))
            .and_then(|e| e.production_limit());
        let step = self
            .cfg
            .grid
            .feed_in_steps
            .iter()
            .filter(|s| {
                self.state
                    .asset(&s.asset)
                    .and_then(|a| a.flag(Channel::Contact))
                    .unwrap_or(false)
            })
            .map(|s| s.percent)
            .fold(None, |m: Option<f64>, p| Some(m.map_or(p, |m| m.min(p))));
        let out_limit: Option<(Power, openhems_model::LimitSource)> = match (lpp, step) {
            (Some((w, fs)), Some(p)) => {
                let s = pv_peak * (p / 100.0);
                Some(if s.w() < w {
                    (s, openhems_model::LimitSource::Contact)
                } else {
                    (
                        Power::watts(w),
                        if fs {
                            openhems_model::LimitSource::Failsafe
                        } else {
                            openhems_model::LimitSource::Lpp
                        },
                    )
                })
            }
            (Some((w, fs)), None) => Some((
                Power::watts(w),
                if fs {
                    openhems_model::LimitSource::Failsafe
                } else {
                    openhems_model::LimitSource::Lpp
                },
            )),
            (None, Some(p)) => Some((pv_peak * (p / 100.0), openhems_model::LimitSource::Contact)),
            (None, None) => None,
        };
        let had = self
            .state
            .grid_limits
            .iter()
            .find(|l| l.direction == Direction::Out)
            .map(|l| l.power);
        if out_limit.map(|l| l.0) != had {
            let rec = openhems_grid::Record {
                at: now,
                direction: Direction::Out,
                event: match out_limit {
                    Some((_, source)) => openhems_grid::RecordKind::Received { source },
                    None => openhems_grid::RecordKind::Released,
                },
                limit: out_limit.map(|l| l.0),
                measured: Some(
                    -self
                        .controller
                        .balance(&self.site, &self.state)
                        .grid
                        .min(Power::ZERO),
                ),
                grid: self.site.grid_meter().and_then(|g| self.state.power_of(&g.id)),
            };
            let _ = self.store.log_compliance(now, &rec);
            self.compliance.push(rec);
            self.replan = true;
        }
        self.state.grid_limits.retain(|l| l.direction != Direction::Out);
        if let Some((power, source)) = out_limit {
            self.state.grid_limits.push(openhems_model::GridLimit {
                direction: Direction::Out,
                power,
                source,
                since: now,
                until: None,
            });
        }
        self.state.grid_limits.retain(|l| l.is_active_at(now));
        self.state.at = Some(now);

        for o in self.modes.expire(now) {
            self.event(EventKind::Message {
                reason: Reason::new("override_ended").with("asset", &o.asset),
            });
            self.replan = true;
        }

        let reached = self.goal_reached(now);
        let q = Interval::starting(
            interval::floor(now, openhems_units::QUARTER_HOUR),
            openhems_units::QUARTER_HOUR,
        );
        let signals = {
            let (i, e) = self.import_curve(q);
            openhems_control::Signals {
                import: i.mean_over(q).map(|p| p.as_per_kwh()),
                export: e.mean_over(q).map(|p| p.as_per_kwh()),
                co2: self
                    .co2
                    .as_ref()
                    .and_then(|f| f.mean_over(q))
                    .map(|c| c.as_grams_per_kwh()),
            }
        };
        // Blocking signals hold their devices off for as long as they are active.
        let blocked = self.blocked_assets();
        if blocked != self.last_blocked {
            // A block started or ended: plan again with or without those devices.
            self.replan = true;
            self.last_blocked = blocked.clone();
        }
        // External optimizers (devices reporting a control mode) steer the batteries.
        let advice = self.advised_battery_modes(now);
        if advice != self.last_advice {
            self.replan = true;
            self.last_advice = advice.clone();
        }
        let blocked_modes;
        let modes = if blocked.is_empty() && advice.is_empty() {
            &self.modes
        } else {
            let mut m = self.modes.clone();
            for (id, bm) in &advice {
                // The owner's own override wins.
                if !m.overrides.iter().any(|o| &o.asset == id && o.is_active(now)) {
                    m.set_override(openhems_control::Override {
                        asset: id.clone(),
                        mode: openhems_control::Mode::Battery(*bm),
                        until: None,
                        temperature: None,
                    });
                }
            }
            for id in &blocked {
                let mode = match self.site.asset(id).map(|a| a.kind) {
                    Some(AssetKind::HeatPump | AssetKind::HeatingRod) => {
                        openhems_control::Mode::Heat(openhems_control::HeatMode::Off)
                    }
                    Some(AssetKind::Wallbox) => {
                        openhems_control::Mode::Charge(openhems_control::ChargeMode::Off)
                    }
                    _ => openhems_control::Mode::Load(openhems_control::LoadMode::Off),
                };
                m.set_override(openhems_control::Override {
                    asset: id.clone(),
                    mode,
                    until: None,
                    temperature: None,
                });
            }
            blocked_modes = m;
            &blocked_modes
        };
        let out = self.controller.cycle(&openhems_control::Input {
            site: &self.site,
            state: &self.state,
            plan: self.plan.as_ref(),
            modes,
            now,
            goal_reached: &reached,
            signals,
        });

        // House consumption without flexible devices, for the load forecast.
        let flexible: Power = self
            .site
            .assets
            .iter()
            .filter(|a| {
                matches!(
                    a.kind,
                    AssetKind::Wallbox
                        | AssetKind::HeatPump
                        | AssetKind::HeatingRod
                        | AssetKind::Load
                        | AssetKind::Appliance
                )
            })
            .filter_map(|a| self.state.power_of(&a.id))
            .map(|p| p.max(Power::ZERO))
            .sum();
        let house = (out.balance.consumption - flexible).max(Power::ZERO);
        self.samples.push((
            AssetId::new("_house"),
            Channel::Power,
            now,
            house.w(),
            Quality::Estimated,
        ));
        // Site energy flows, split by direction so averages over any period are energies.
        let b = &out.balance;
        for (id, w) in [
            (BALANCE_PV, b.pv.w().max(0.0)),
            (BALANCE_CONSUMPTION, b.consumption.w().max(0.0)),
            (BALANCE_IMPORT, b.grid.w().max(0.0)),
            (BALANCE_EXPORT, (-b.grid.w()).max(0.0)),
            (BALANCE_CHARGE, b.battery.w().max(0.0)),
            (BALANCE_DISCHARGE, (-b.battery.w()).max(0.0)),
        ] {
            self.samples
                .push((AssetId::new(id), Channel::Power, now, w, Quality::Estimated));
        }

        for cmd in out.commands {
            let Some((dev, key)) = self.asset_device.get(&cmd.asset).cloned() else {
                continue;
            };
            let Some(h) = self.devices.get(&dev) else { continue };
            if h.read_only || !h.status.online {
                continue;
            }
            let readback = readback_channel(cmd.control).and_then(|ch| {
                self.state
                    .asset(&cmd.asset)
                    .and_then(|s| s.get(ch))
                    .map(|r| r.value.clone())
            });
            match self
                .policy
                .decide(&cmd.asset, cmd.control, &cmd.value, readback.as_ref(), now)
            {
                Decision::Write(v) => {
                    if self.dry_run {
                        let _ = self.store.log_decision(
                            now,
                            &cmd,
                            Some(&ApplyOutcome::Skipped {
                                detail: "dry run".into(),
                            }),
                        );
                        self.policy.written(&cmd.asset, cmd.control, &v, true, now);
                        continue;
                    }
                    let (tx, rx) = oneshot::channel();
                    if h.tx
                        .try_send(DeviceCmd::Apply {
                            key,
                            control: cmd.control,
                            value: v.clone(),
                            reply: tx,
                        })
                        .is_err()
                    {
                        continue;
                    }
                    let core = self.core_tx.clone();
                    let c = cmd.clone();
                    let clock = self.clock.clone();
                    tokio::spawn(async move {
                        let outcome = match tokio::time::timeout(Duration::from_secs(20), rx).await {
                            Ok(Ok(Ok(o))) => o,
                            Ok(Ok(Err(e))) => ApplyOutcome::Failed { detail: e },
                            _ => ApplyOutcome::Failed {
                                detail: "no answer".into(),
                            },
                        };
                        let _ = core
                            .send(CoreMsg::Applied {
                                at: clock.now(),
                                command: c,
                                outcome,
                            })
                            .await;
                    });
                    self.policy.written(&cmd.asset, cmd.control, &v, true, now);
                }
                Decision::Skip(_) => {}
                Decision::Conflict { device, ours } => {
                    self.event(EventKind::ForeignWrite {
                        asset: cmd.asset.clone(),
                        detail: format!("{}: device holds {device}, openHEMS wrote {ours}", cmd.control),
                    });
                }
            }
        }

        // Re-planning.
        let interval = Duration::from_secs(self.cfg.planner.interval_minutes * 60);
        if self.replan
            || self
                .last_plan
                .is_none_or(|t| now.as_second() - t.as_second() >= interval.as_secs() as i64)
        {
            self.replan = false;
            self.last_plan = Some(now);
            self.start_planning(now);
        }

        // Storage housekeeping.
        if self
            .last_flush
            .is_none_or(|t| now.as_second() - t.as_second() >= 10)
        {
            let rows = std::mem::take(&mut self.samples);
            let store = self.store.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = store.insert_samples(&rows) {
                    tracing::warn!("store: {e}");
                }
            });
            self.last_flush = Some(now);
        }
        if self
            .last_rollup
            .is_none_or(|t| now.as_second() - t.as_second() >= 60)
        {
            let store = self.store.clone();
            let retention = self.cfg.store.effective_retention();
            // Rollups every minute; retention once an hour.
            let prune = now.as_second() % 3600 < 60;
            tokio::task::spawn_blocking(move || {
                let _ = store.rollup(now);
                if prune {
                    match store.apply_retention(now, &retention) {
                        Ok(p) => tracing::debug!(?p, "retention applied"),
                        Err(e) => tracing::warn!("retention: {e}"),
                    }
                }
            });
            self.last_rollup = Some(now);
            self.calibrate(now);
            self.record_weather(now);
        }
        if self
            .last_learn
            .is_none_or(|t| now.as_second() - t.as_second() >= 86_400)
        {
            self.last_learn = Some(now);
            self.learn(now);
        }
        if self.diagnose_until.is_some_and(|t| t <= now) {
            self.diagnose_until = None;
            self.apply_log_level(now);
            tracing::info!("diagnostic recording ended");
        }
        if self
            .last_diagnostics
            .is_none_or(|t| now.as_second() - t.as_second() >= 3600)
        {
            self.last_diagnostics = Some(now);
            let (site, store, tx) = (self.site.clone(), self.store.clone(), self.core_tx.clone());
            tokio::task::spawn_blocking(move || {
                let f = crate::diagnostics::run(&site, &store, now);
                let _ = tx.blocking_send(CoreMsg::Findings(f));
            });
        }
        if self
            .last_costs
            .is_none_or(|t| now.as_second() - t.as_second() >= 60)
        {
            self.update_costs(now);
            self.last_costs = Some(now);
        }
        self.track_sessions(now, signals);
        let off_grid = out.notes.iter().any(|r| r.code == "off_grid");
        if off_grid != self.off_grid {
            self.off_grid = off_grid;
            self.event(EventKind::Message {
                reason: openhems_model::Reason::new(if off_grid { "grid_lost" } else { "grid_restored" }),
            });
            self.replan = !off_grid;
        }
    }

    /// Charging sessions: opened on connect, accounted every cycle, saved on disconnect.
    fn track_sessions(&mut self, now: Timestamp, sig: openhems_control::Signals) {
        let dt = self.last_cycle.map_or(0.0, |t| {
            ((now.as_second() - t.as_second()) as f64).clamp(0.0, 10.0)
        });
        self.last_cycle = Some(now);
        let b = self.controller.balance(&self.site, &self.state);
        let consumption = b.consumption.w().max(1.0);
        let grid_share = (b.grid.w().max(0.0) / consumption).clamp(0.0, 1.0);
        let chargers: Vec<AssetId> = self
            .site
            .assets_of(AssetKind::Wallbox)
            .map(|a| a.id.clone())
            .collect();
        for id in chargers {
            let st = self.state.asset(&id);
            let connected = st
                .and_then(|s| s.flag(Channel::VehicleConnected))
                .unwrap_or(false);
            let power = self.state.power_of(&id).map_or(0.0, |p| p.w());
            let ident = st
                .and_then(|s| s.get(Channel::Identifier))
                .and_then(|r| match &r.value {
                    Value::Text(t) if !t.is_empty() => Some(t.clone()),
                    _ => None,
                });
            match (connected, self.sessions.contains_key(&id)) {
                (true, false) => {
                    self.sessions.insert(
                        id.clone(),
                        openhems_model::Session {
                            charger: id.clone(),
                            start: Some(now),
                            ..Default::default()
                        },
                    );
                }
                (false, true) => {
                    if let Some(mut s) = self.sessions.remove(&id) {
                        s.end = Some(now);
                        if s.energy_wh > 10.0 {
                            let _ = self.store.save_session(&s);
                            self.event(EventKind::Message {
                                reason: Reason::new("session_ended")
                                    .with("asset", &id)
                                    .with("kwh", format!("{:.1}", s.energy_wh / 1000.0))
                                    .with("own", format!("{:.0}", s.own_share() * 100.0)),
                            });
                        }
                    }
                }
                _ => {}
            }
            if let Some(s) = self.sessions.get_mut(&id) {
                if s.identifier.is_none() {
                    s.identifier = ident.clone();
                }
                if s.vehicle.is_none() {
                    // By identifier, or the one vehicle modelled behind this charger.
                    let by_id = ident.as_ref().and_then(|i| {
                        self.site
                            .assets
                            .iter()
                            .find(|v| v.vehicle().is_some_and(|p| p.identifiers.contains(i)))
                            .map(|v| v.id.clone())
                    });
                    let children: Vec<&openhems_model::Asset> = self
                        .site
                        .assets
                        .iter()
                        .filter(|v| v.kind == AssetKind::Vehicle && v.parent.as_ref() == Some(&id))
                        .collect();
                    s.vehicle = by_id.or_else(|| (children.len() == 1).then(|| children[0].id.clone()));
                }
                s.add(
                    power,
                    dt,
                    grid_share,
                    sig.import.unwrap_or(0.0),
                    sig.export.unwrap_or(0.0),
                    sig.co2.unwrap_or(0.0),
                );
            }
        }
    }

    /// Records the forecast's outdoor temperature, so the heat model can be learned without
    /// an outdoor sensor.
    fn record_weather(&mut self, now: Timestamp) {
        if let Some(p) = self
            .weather
            .as_ref()
            .and_then(|w| w.points.iter().find(|p| p.interval.contains(now)))
        {
            self.samples.push((
                AssetId::new(crate::learn::WEATHER),
                Channel::Temperature(openhems_model::TempRole::Outdoor),
                now,
                p.temperature.c(),
                Quality::Estimated,
            ));
        }
    }

    /// Re-fits the heat demand of each heat pump from the last 60 days.
    fn learn(&mut self, now: Timestamp) {
        let (site, store, cal, tx) = (
            self.site.clone(),
            self.store.clone(),
            self.cal.clone(),
            self.core_tx.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let models: BTreeMap<AssetId, openhems_forecast::heat::HeatModel> = site
                .assets_of(AssetKind::HeatPump)
                .filter_map(|a| {
                    let m = crate::learn::heat_model(&store, &cal, a, now, 60)?;
                    let _ = store.put(&format!("heat_model:{}", a.id), &m, now);
                    Some((a.id.clone(), m))
                })
                .collect();
            let _ = tx.blocking_send(CoreMsg::HeatModels(models));
        });
        // What the last 30 days cost, and would have cost otherwise.
        let (site, store, cal, tx) = (
            self.site.clone(),
            self.store.clone(),
            self.cal.clone(),
            self.core_tx.clone(),
        );
        let (tariff, analysis) = (self.cfg.tariff.clone(), self.cfg.analysis.clone());
        tokio::task::spawn_blocking(move || {
            let today = cal.day_of(cal.date(now));
            let w = Interval::new(
                interval::sub(today.start, Duration::from_secs(30 * 86_400)),
                today.start,
            );
            let c = crate::analysis::compare(
                &site,
                &store,
                &tariff,
                w,
                &analysis.tariffs(),
                &analysis.batteries(),
            );
            let _ = tx.blocking_send(CoreMsg::Comparisons(c));
        });
    }

    /// Learns the PV correction from the last full quarter hour.
    fn calibrate(&mut self, now: Timestamp) {
        let (Some(m), Some(w)) = (&self.pv_model, &self.weather) else {
            return;
        };
        let q = Interval::starting(
            interval::sub(
                interval::floor(now, openhems_units::QUARTER_HOUR),
                openhems_units::QUARTER_HOUR,
            ),
            openhems_units::QUARTER_HOUR,
        );
        if self.calibrated_until.is_some_and(|t| t >= q.end) {
            return;
        }
        let Some(wp) = w.points.iter().find(|p| p.interval.contains(q.midpoint())) else {
            return;
        };
        self.calibrated_until = Some(q.end);
        let modelled = m.power(wp);
        let measured: f64 = self
            .site
            .assets_of(AssetKind::Pv)
            .filter_map(|a| self.store.series(&a.id, Channel::Power, q, 1000).ok())
            .map(|s| {
                let n = s.len().max(1) as f64;
                -s.iter().map(|p| p.value).sum::<f64>() / n
            })
            .sum();
        // Skip curtailed periods.
        if self
            .plan
            .as_ref()
            .and_then(|p| p.step_at(q.midpoint()))
            .is_some_and(|s| s.curtailed_w > 1.0)
        {
            return;
        }
        self.calibration
            .observe(q, modelled, Power::watts(measured), m.peak(), m.longitude);
        let _ = self.store.put("pv_calibration", &self.calibration, now);
    }

    fn flows(&self, w: Interval) -> Vec<Flow> {
        let Some(g) = self.site.grid_meter() else {
            return Vec::new();
        };
        let points = (w.duration().as_secs() / 900).max(1) as usize;
        self.store
            .series(&g.id, Channel::Power, w, points)
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                let i = Interval::starting(p.at, Duration::from_secs(900));
                Flow::net(i, Energy::wh(p.value * 0.25))
            })
            .collect()
    }

    /// Day colours of a Tempo contract: those remembered from earlier days plus what the
    /// meter reports for today and tomorrow (kept for the cost of past days).
    fn tempo_colours(&self) -> BTreeMap<jiff::civil::Date, openhems_tariff::DayColour> {
        use openhems_tariff::{DayColour, TempoPrices};
        let mut m: BTreeMap<jiff::civil::Date, DayColour> =
            self.store.get("tempo_colours").ok().flatten().unwrap_or_default();
        let before = m.clone();
        let now = self.clock.now();
        let today = TempoPrices::day_of(now, &self.cal);
        let text = |ch: Channel| {
            self.state
                .assets
                .values()
                .find_map(|s| match s.get(ch).map(|r| &r.value) {
                    Some(openhems_model::Value::Text(t)) => DayColour::from_meter(t),
                    _ => None,
                })
        };
        if let Some(c) = text(Channel::TariffPeriod) {
            m.insert(today, c);
        }
        if let (Some(c), Some(d)) = (text(Channel::TariffTomorrow), today.tomorrow().ok()) {
            m.insert(d, c);
        }
        if m != before {
            // A year of colours is plenty.
            if let Ok(cut) = today.checked_sub(jiff::Span::new().days(400)) {
                m.retain(|d, _| *d >= cut);
            }
            let _ = self.store.put("tempo_colours", &m, now);
        }
        m
    }

    /// EJP days: those fetched online plus today's period from the meter ("PM", pointe
    /// mobile, on an EJP day).
    fn ejp_days(&self) -> BTreeMap<jiff::civil::Date, bool> {
        use openhems_tariff::EjpPrices;
        let mut m: BTreeMap<jiff::civil::Date, bool> =
            self.store.get("ejp_days").ok().flatten().unwrap_or_default();
        let now = self.clock.now();
        let today = EjpPrices::day_of(now, &self.cal);
        let period =
            self.state
                .assets
                .values()
                .find_map(|s| match s.get(Channel::TariffPeriod).map(|r| &r.value) {
                    Some(openhems_model::Value::Text(t)) => Some(t.to_uppercase()),
                    _ => None,
                });
        if let Some(p) = period
            && (p.contains("PM") || p.contains("POINTE"))
            && m.get(&today) != Some(&true)
        {
            m.insert(today, true);
            let _ = self.store.put("ejp_days", &m, now);
        }
        m
    }

    /// Devices held off by an active blocking signal.
    /// Battery modes requested by control inputs that report a mode (`no_discharge`,
    /// `charge_from_grid` with a power limit), for every battery; the latest request counts
    /// for two minutes.
    fn advised_battery_modes(&self, now: Timestamp) -> Vec<(AssetId, openhems_control::BatteryMode)> {
        let fresh = std::time::Duration::from_secs(120);
        let mut mode = None;
        for a in self
            .site
            .assets
            .iter()
            .filter(|a| a.kind == AssetKind::ControlInput)
        {
            let Some(st) = self.state.asset(&a.id) else {
                continue;
            };
            let Some(Value::Text(m)) = st.fresh(Channel::ControlMode, now, fresh) else {
                continue;
            };
            let power = st
                .fresh(Channel::PowerLimit, now, fresh)
                .and_then(Value::as_f64)
                .filter(|w| *w > 0.0)
                .map(Power::watts);
            mode = match m.as_str() {
                "no_discharge" => Some(openhems_control::BatteryMode::Hold),
                "charge_from_grid" => Some(openhems_control::BatteryMode::ChargeTo {
                    soc: openhems_units::Soc::percent(100.0),
                    power,
                }),
                _ => mode,
            };
        }
        let Some(m) = mode else { return Vec::new() };
        self.site
            .assets
            .iter()
            .filter(|a| a.kind == AssetKind::Battery)
            .map(|a| (a.id.clone(), m))
            .collect()
    }

    fn blocked_assets(&self) -> BTreeSet<AssetId> {
        self.cfg
            .grid
            .blocks
            .iter()
            .filter(|b| {
                self.state
                    .asset(&b.asset)
                    .and_then(|s| s.flag(Channel::Contact))
                    .is_some_and(|closed| closed != b.inverted)
            })
            .flat_map(|b| b.devices.iter().cloned())
            .collect()
    }

    /// The peak measure of each capacity charge for the running month, from the grid
    /// meter's recorded import.
    fn capacity_measures(&self, now: Timestamp) -> Vec<f64> {
        let t = &self.cfg.tariff;
        if t.capacity.is_empty() {
            return Vec::new();
        }
        let month = Interval::new(self.cal.month(now).start, now);
        let samples: Vec<(Interval, f64)> = match self.site.grid_meter() {
            Some(g) => self
                .store
                .series(
                    &g.id,
                    Channel::Power,
                    month,
                    (month.duration().as_secs() / 900).max(1) as usize,
                )
                .unwrap_or_default()
                .into_iter()
                .map(|p| {
                    (
                        Interval::starting(p.at, Duration::from_secs(900)),
                        p.value / 1000.0,
                    )
                })
                .collect(),
            None => Vec::new(),
        };
        t.capacity
            .iter()
            .map(|c| c.measure().map_or(0.0, |m| m.of(&samples, &self.cal)))
            .collect()
    }

    fn update_costs(&mut self, now: Timestamp) {
        let day = self.cal.day(now);
        let month = self.cal.month(now);
        let (import, export) = self.import_curve(Interval::new(
            month.start,
            interval::add(now, Duration::from_secs(86_400)),
        ));
        let today = Interval::new(day.start, now);
        self.costs_today = Some(openhems_tariff::summarize(
            &self.flows(today),
            today,
            &import,
            Some(&export),
            &self.cfg.tariff,
            &self.cal,
            true,
        ));
        if let Some(c) = &self.costs_today {
            let _ = self.store.put(&format!("cost:{}", self.cal.date(now)), c, now);
        }
        let past = self.flows(Interval::new(month.start, now));
        let mut projection = openhems_tariff::project(
            month,
            now,
            &past,
            &[],
            &import,
            Some(&export),
            &self.cfg.tariff,
            &self.cal,
        );
        // Monthly net billing settles within the month.
        if matches!(
            self.cfg.tariff.settlement,
            openhems_tariff::Settlement::NetBilling {
                period: openhems_tariff::Period::Month,
                ..
            }
        ) {
            let before = projection.actual.total;
            self.cfg.tariff.settle(&mut projection.actual);
            projection.total += projection.actual.total - before;
        }
        // Power-based charges for the month on the peak reached so far.
        let capacity = self
            .cfg
            .tariff
            .capacity_for(&self.capacity_measures(now), month, &self.cal);
        projection.actual.fees += capacity;
        projection.actual.total += capacity;
        projection.total += capacity;
        self.month = Some(projection);
    }

    /// The configured log level, or everything while a diagnostic recording runs.
    fn apply_log_level(&self, now: Timestamp) {
        if self.diagnose_until.is_some_and(|t| t > now) {
            crate::logs::set_min_level(openhems_store::LogLevel::Trace);
        } else {
            crate::logs::set_min_level(self.cfg.logging.level);
        }
    }

    fn live(&self) -> Live {
        let now = self.clock.now();
        let w = Interval::new(
            interval::sub(now, Duration::from_secs(12 * 3600)),
            interval::add(now, Duration::from_secs(36 * 3600)),
        );
        let (import, export) = self.import_curve(w);
        Live {
            at: Some(now),
            site: Some(self.site.clone()),
            state: self.state.clone(),
            balance: self.controller.balance(&self.site, &self.state),
            plan: self.plan.clone(),
            modes: self.modes.clone(),
            goals: self.goals(now),
            devices: self
                .devices
                .values()
                .map(|d| {
                    let mut st = d.status.clone();
                    st.assets = self
                        .map
                        .iter()
                        .filter(|((dev, _), _)| *dev == st.id)
                        .map(|(_, id)| id.clone())
                        .collect();
                    st
                })
                .collect(),
            import_prices: import,
            export_prices: export,
            costs_today: self.costs_today.clone(),
            month: self.month.clone(),
            sg_ready: self
                .site
                .assets_of(AssetKind::HeatPump)
                .filter_map(|a| {
                    self.controller
                        .sg_state(&a.id)
                        .map(|s| (a.id.clone(), s.state.number()))
                })
                .collect(),
            grid_phase: self.interface.as_ref().map(|i| format!("{:?}", i.phase())),
            findings: self.findings.clone(),
            comparisons: self.comparisons.clone(),
            diagnose_until: self.diagnose_until.filter(|t| *t > now),
            eebus: self.eebus.as_ref().map(|e| {
                let s = e.status();
                openhems_api::EebusStatus {
                    ski: s.ski,
                    port: s.port,
                    lpc_state: s.lpc_state,
                    lpc_limit_w: s.lpc_limit_w,
                    lpp_state: s.lpp_state,
                    lpp_limit_w: s.lpp_limit_w,
                    pending: s.pending,
                    peers: s
                        .peers
                        .into_iter()
                        .map(|(k, p)| (k, p.connected, p.power_w))
                        .collect(),
                }
            }),
        }
    }

    async fn action(
        &mut self,
        a: Action,
        config_text: &Arc<tokio::sync::RwLock<String>>,
    ) -> std::result::Result<(), String> {
        let now = self.clock.now();
        match a {
            Action::SetOverride(o) => {
                if self.site.asset(&o.asset).is_none() {
                    return Err(format!("unknown asset `{}`", o.asset));
                }
                self.event(EventKind::OwnerOverride {
                    asset: o.asset.clone(),
                    detail: format!("{:?} until {:?}", o.mode, o.until),
                });
                self.modes.set_override(o);
                self.replan = true;
            }
            Action::ClearOverride { asset } => {
                self.modes.overrides.retain(|o| o.asset != asset);
                self.replan = true;
            }
            Action::SetMode { asset, mode } => {
                if self.site.asset(&asset).is_none() {
                    return Err(format!("unknown asset `{asset}`"));
                }
                self.modes.defaults.insert(asset, mode);
                let _ = self.store.put("modes", &self.modes.defaults, now);
                self.replan = true;
            }
            Action::SetGoal(g) => {
                if self.site.asset(&g.asset).is_none() {
                    return Err(format!("unknown asset `{}`", g.asset));
                }
                self.user_goals.retain(|x| x.id != g.id);
                self.user_goals.push(g);
                let _ = self.store.put("goals", &self.user_goals, now);
                self.replan = true;
            }
            Action::DeleteGoal { id } => {
                let n = self.user_goals.len();
                self.user_goals.retain(|x| x.id != id);
                if n == self.user_goals.len() {
                    return Err(format!("no goal `{id}`"));
                }
                let _ = self.store.put("goals", &self.user_goals, now);
                self.replan = true;
            }
            Action::Replan => self.replan = true,
            Action::Demo(sc) => {
                if !openhems_api::demo_mode() {
                    return Err("only in the demo".into());
                }
                self.scenario(sc, now);
            }
            Action::Diagnose { minutes } => {
                self.diagnose_until = (minutes > 0)
                    .then(|| interval::add(now, Duration::from_secs(u64::from(minutes.min(24 * 60)) * 60)));
                self.apply_log_level(now);
                tracing::info!(minutes, "diagnostic recording");
            }
            Action::ApplyConfig { toml } => {
                let secrets_path = self
                    .secrets_path
                    .clone()
                    .unwrap_or_else(|| std::path::PathBuf::from("secrets.toml"));
                // Passwords, tokens and keys entered in the app go to the secrets file; the
                // settings file only refers to them.
                // (Only when settings are saved at all; a dry run keeps them in memory.)
                let (toml, moved) = if self.config_path.is_some() {
                    openhems_api::config_edit::extract_secrets(&toml)?
                } else {
                    (toml, Vec::new())
                };
                if !moved.is_empty() {
                    let old = std::fs::read_to_string(&secrets_path).unwrap_or_default();
                    let next = openhems_api::config_edit::merge_secrets(&old, &moved)?;
                    crate::config::save_private(&secrets_path, &next).map_err(|e| format!("{e:#}"))?;
                }
                let secrets = crate::config::load_secrets(&secrets_path).map_err(|e| e.to_string())?;
                let c = crate::config::parse(&toml, &secrets).map_err(|e| format!("{e:#}"))?;
                let errs = c.validate();
                if !errs.is_empty() {
                    return Err(errs.join("; "));
                }
                if openhems_api::demo_mode() {
                    crate::config::demo_check(&self.cfg, &c)?;
                }
                let _ = self
                    .store
                    .save_config(now, &toml, Some("saved from the web interface"));
                if let Some(p) = &self.config_path {
                    crate::config::save(p, &toml).map_err(|e| format!("{e:#}"))?;
                }
                let restart = crate::config::needs_restart(&self.cfg, &c);
                *config_text.write().await = toml;
                if restart {
                    openhems_api::set_restarting();
                    self.event(EventKind::ConfigReloaded);
                    tokio::spawn(async {
                        // Let the answer reach the app first.
                        tokio::time::sleep(Duration::from_millis(800)).await;
                        restart_process();
                    });
                    return Ok(());
                }
                // Settings that take effect without a restart.
                self.cfg.tariff = c.tariff.clone();
                self.cfg.goals = c.goals.clone();
                self.cfg.planner = c.planner.clone();
                self.cfg.store.retention = c.store.retention.clone();
                self.cfg.store.retention_days = c.store.retention_days;
                self.cfg.logging = c.logging.clone();
                self.apply_log_level(now);
                self.curves = None;
                // New devices start now; new assets join the site. Changed or removed
                // devices take effect after a restart.
                for d in c.devices.iter().filter(|d| d.enabled != Some(false)) {
                    if !self.devices.contains_key(&d.id) {
                        match self.spawner.spawn(d) {
                            Ok(h) => {
                                tracing::info!(device = %d.id, "device added");
                                self.devices.insert(d.id.clone(), h);
                            }
                            Err(e) => tracing::warn!(device = %d.id, "device not started: {e}"),
                        }
                    }
                }
                for a in &c.assets {
                    if self.site.asset(&a.asset.id).is_none() {
                        if let Some(dev) = &a.device {
                            let key = a.key.clone().unwrap_or_else(|| a.asset.id.to_string());
                            self.map.insert((dev.clone(), key.clone()), a.asset.id.clone());
                            self.asset_device.insert(a.asset.id.clone(), (dev.clone(), key));
                        }
                        tracing::info!(asset = %a.asset.id, "asset added");
                        self.site.assets.push(a.asset.clone());
                    } else if let Some(x) = self.site.assets.iter_mut().find(|x| x.id == a.asset.id) {
                        // Names and parameters apply at once.
                        x.name = a.asset.name.clone();
                        x.params = a.asset.params.clone();
                    }
                }
                self.cfg.devices = c.devices.clone();
                self.cfg.assets = c.assets.clone();
                self.event(EventKind::ConfigReloaded);
                self.replan = true;
            }
            Action::EebusApprove { ski } => match &self.eebus {
                Some(e) => e.approve(&ski).await,
                None => return Err("EEBUS is not configured".into()),
            },
            Action::TestGridLimit { watts, minutes } => {
                let Some(iface) = self.interface.as_mut() else {
                    return Err("operator control is not enabled ([grid] consumption_control)".into());
                };
                iface.input(GridInput::Heartbeat, now);
                match watts {
                    Some(w) => iface.input(
                        GridInput::Limit {
                            power: Power::watts(w),
                            active: true,
                            duration: Some(Duration::from_secs(u64::from(minutes) * 60)),
                        },
                        now,
                    ),
                    None => iface.input(
                        GridInput::Limit {
                            power: Power::ZERO,
                            active: false,
                            duration: None,
                        },
                        now,
                    ),
                }
            }
        }
        Ok(())
    }

    async fn shutdown(&mut self) {
        let now = self.clock.now();
        self.event(EventKind::Stopping);
        if !self.dry_run {
            for cmd in self.controller.release(&self.site, now) {
                let Some((dev, key)) = self.asset_device.get(&cmd.asset).cloned() else {
                    continue;
                };
                let Some(h) = self.devices.get(&dev) else { continue };
                if h.read_only {
                    continue;
                }
                let (tx, rx) = oneshot::channel();
                if h.tx
                    .send(DeviceCmd::Apply {
                        key,
                        control: cmd.control,
                        value: cmd.value.clone(),
                        reply: tx,
                    })
                    .await
                    .is_ok()
                {
                    let _ = tokio::time::timeout(Duration::from_secs(5), rx).await;
                }
            }
        }
        for h in self.devices.values() {
            let (tx, rx) = oneshot::channel();
            if !h.read_only && !self.dry_run && h.tx.send(DeviceCmd::Release { reply: tx }).await.is_ok() {
                let _ = tokio::time::timeout(Duration::from_secs(5), rx).await;
            }
        }
        let rows = std::mem::take(&mut self.samples);
        let _ = self.store.insert_samples(&rows);
    }
}

async fn price_task(
    cfg: Config,
    store: Arc<Store>,
    clock: Arc<dyn Clock>,
    http: Arc<dyn openhems_http::Http>,
    core: mpsc::Sender<CoreMsg>,
) {
    let providers: Vec<_> = cfg
        .prices
        .iter()
        .filter_map(|p| {
            p.provider
                .build()
                .map_err(|e| tracing::error!("prices: {e}"))
                .ok()
        })
        .collect();
    // Tempo colours and EJP days are published online the day before.
    let days = match &cfg.tariff.energy {
        openhems_tariff::EnergyPrice::Tempo { .. } => {
            Some(("tempo_colours", openhems_tariff::tempo::TEMPO_URL))
        }
        openhems_tariff::EnergyPrice::Ejp { .. } => Some(("ejp_days", openhems_tariff::tempo::EJP_URL)),
        _ => None,
    };
    if providers.is_empty() && days.is_none() {
        return;
    }
    let mut next = vec![tokio::time::Instant::now(); providers.len()];
    let mut until: Vec<Option<jiff::Timestamp>> = vec![None; providers.len()];
    let mut invoices_at = tokio::time::Instant::now();
    let mut days_at = tokio::time::Instant::now();
    loop {
        let now = clock.now();
        if let Some((key, url)) = days
            && tokio::time::Instant::now() >= days_at
        {
            days_at = tokio::time::Instant::now() + Duration::from_secs(3600);
            match http.send(openhems_http::Request::get(url)).await {
                Ok(r) if r.is_success() => {
                    let changed = if key == "tempo_colours" {
                        merge_days(
                            &store,
                            key,
                            openhems_tariff::tempo::parse_tempo_history(&r.body),
                            now,
                        )
                    } else {
                        merge_days(&store, key, openhems_tariff::tempo::parse_ejp_days(&r.body), now)
                    };
                    if changed {
                        let _ = core.send(CoreMsg::Prices).await;
                    }
                }
                Ok(r) => tracing::warn!("{key}: HTTP {}", r.status),
                Err(e) => tracing::warn!("{key}: {e}"),
            }
        }
        for (i, p) in providers.iter().enumerate() {
            if tokio::time::Instant::now() < next[i] {
                continue;
            }
            let w = Interval::new(
                interval::sub(now, Duration::from_secs(86_400)),
                interval::add(now, Duration::from_secs(2 * 86_400)),
            );
            match p.fetch(http.as_ref(), w).await {
                Ok(c) => {
                    let kind = match p.kind() {
                        PriceKind::Spot => "spot",
                        PriceKind::AllIn => "supplier",
                    };
                    // Sources are listed by priority: a later source of the same kind only
                    // adds prices after those an earlier source last delivered.
                    let after = (0..i)
                        .filter(|&j| providers[j].kind() == p.kind())
                        .filter_map(|j| until[j])
                        .max();
                    let c = match after {
                        Some(t) => openhems_tariff::PriceCurve::new(
                            c.points()
                                .iter()
                                .filter(|x| x.interval.start >= t)
                                .cloned()
                                .collect(),
                        ),
                        None => c,
                    };
                    if let Some(end) = c.span().map(|s| s.end) {
                        until[i] = Some(until[i].map_or(end, |u: jiff::Timestamp| u.max(end)));
                    }
                    let c = if kind == "spot" {
                        demo::with_spike(&store, c)
                    } else {
                        c
                    };
                    let _ = store.save_prices(kind, &c);
                    if cfg.store.journal {
                        let _ = store.journal(now, &format!("prices:{kind}"), &c);
                    }
                    let _ = core.send(CoreMsg::Prices).await;
                    next[i] = tokio::time::Instant::now() + p.refresh();
                }
                Err(e) => {
                    tracing::warn!("prices from {}: {e}", p.id());
                    next[i] = tokio::time::Instant::now() + Duration::from_secs(300);
                }
            }
        }
        if tokio::time::Instant::now() >= invoices_at {
            for p in &providers {
                if let Ok(inv) = p.invoices(http.as_ref()).await {
                    for i in inv {
                        let _ = store.save_invoice(&i);
                    }
                }
            }
            invoices_at = tokio::time::Instant::now() + Duration::from_secs(6 * 3600);
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

/// Merges fetched day values into the stored map; true when something changed.
fn merge_days<V>(store: &Store, key: &str, new: BTreeMap<jiff::civil::Date, V>, now: jiff::Timestamp) -> bool
where
    V: serde::Serialize + serde::de::DeserializeOwned + PartialEq,
{
    let mut m: BTreeMap<jiff::civil::Date, V> = store.get(key).ok().flatten().unwrap_or_default();
    let mut changed = false;
    for (d, v) in new {
        if m.get(&d) != Some(&v) {
            m.insert(d, v);
            changed = true;
        }
    }
    if changed {
        let _ = store.put(key, &m, now);
    }
    changed
}

async fn forecast_task(
    cfg: Config,
    clock: Arc<dyn Clock>,
    http: Arc<dyn openhems_http::Http>,
    core: mpsc::Sender<CoreMsg>,
    sim: Option<openhems_sim::World>,
) {
    let loc = &cfg.site.location;
    // Without a chosen weather service, Open-Meteo (free, worldwide); a simulated household
    // keeps its simulated sky.
    let chosen = if cfg.forecast.weather.is_empty() && sim.is_none() {
        vec![openhems_forecast::providers::WeatherConfig::OpenMeteo {
            models: None,
            api_key: None,
        }]
    } else {
        cfg.forecast.weather.clone()
    };
    let weather: Vec<_> = chosen
        .iter()
        .map(|w| w.build(loc.latitude, loc.longitude))
        .collect();
    let pv_params = cfg.assets.iter().find_map(|a| a.asset.pv().cloned());
    let pv: Vec<_> = match &pv_params {
        Some(p) => cfg
            .forecast
            .pv
            .iter()
            .map(|c| c.build(loc.latitude, loc.longitude, p))
            .collect(),
        None => Vec::new(),
    };
    loop {
        let now = clock.now();
        let mut got = false;
        for w in &weather {
            match w.forecast(http.as_ref(), now).await {
                Ok(mut f) => {
                    if let Some(t) = &cfg.forecast.temperature
                        && let Err(e) = t.apply(http.as_ref(), now, &mut f).await
                    {
                        tracing::warn!("temperature forecast: {e}");
                    }
                    let _ = core.send(CoreMsg::Weather(f)).await;
                    got = true;
                    break;
                }
                Err(e) => tracing::warn!("weather from {}: {e}", w.id()),
            }
        }
        // A simulated household without a weather service sees its own simulated sky.
        if !got && let Some(world) = &sim {
            let _ = core.send(CoreMsg::Weather(world.weather(now, 48))).await;
        }
        for p in &pv {
            match p.forecast(http.as_ref(), now).await {
                Ok(f) => {
                    let _ = core.send(CoreMsg::PvService(f)).await;
                }
                Err(e) => tracing::warn!("PV forecast from {}: {e}", p.id()),
            }
        }
        use openhems_forecast::carbon::CarbonConfig;
        let co2 = cfg.forecast.co2.clone().or_else(|| {
            cfg.forecast
                .co2_country
                .clone()
                .map(|country| CarbonConfig::EnergyCharts { country })
                .or_else(|| {
                    cfg.forecast
                        .electricity_maps_token
                        .clone()
                        .zip(cfg.forecast.electricity_maps_zone.clone())
                        .map(|(token, zone)| CarbonConfig::ElectricityMaps { token, zone })
                })
        });
        if let Some(c) = co2 {
            let src = c.build();
            match src.forecast(http.as_ref(), now).await {
                Ok(f) => {
                    let _ = core.send(CoreMsg::Co2(f)).await;
                }
                Err(e) => tracing::warn!("CO2 from {}: {e}", src.id()),
            }
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

/// Runs OpenHEMS until Ctrl-C (or `stop` resolves).
pub async fn run(
    cfg: Config,
    text: String,
    opts: RunOptions,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let errs = cfg.validate();
    if !errs.is_empty() {
        anyhow::bail!("configuration invalid:\n  {}", errs.join("\n  "));
    }
    let clock: Arc<dyn Clock> = match opts.start {
        Some(t) => Arc::new(TokioClock::new(t)),
        None => Arc::new(openhems_driver::SystemClock),
    };
    let http: Arc<dyn openhems_http::Http> = Arc::new(openhems_http::Client::new());
    let store = Arc::new(
        Store::open(&cfg.store.path).with_context(|| format!("opening {}", cfg.store.path.display()))?,
    );
    let now = clock.now();
    store.save_config(now, &text, Some("started")).ok();
    // Logs into the database, at the configured level.
    crate::logs::set_min_level(cfg.logging.level);
    tokio::spawn(crate::logs::writer(crate::logs::connect(4096), store.clone()));
    let site = cfg.site();
    let cal = Calendar::named(&site.timezone).context("time zone")?;

    let (core_tx, mut core_rx) = mpsc::channel::<CoreMsg>(1024);
    let (events, _) = broadcast::channel(256);
    let (live_tx, live_rx) = watch::channel(Arc::new(Live::default()));
    let (act_tx, mut act_rx) = mpsc::channel(64);

    // Devices.
    let world = openhems_sim::World::new(cfg.simulation.clone().unwrap_or_default());
    let mut shared = openhems_drivers::Shared {
        state_dir: cfg.store.path.parent().map(std::path::Path::to_path_buf),
        ..Default::default()
    };
    if let Some(e) = cfg.eebus.clone() {
        match openhems_drivers::eebus::start(e).await {
            Ok(h) => shared.eebus = Some(h),
            Err(e) => anyhow::bail!("EEBUS: {e}"),
        }
    }
    let uses_ocpp = cfg.devices.iter().any(|d| {
        !d.simulated()
            && matches!(
                &d.driver,
                DeviceDriver::Real(openhems_drivers::DriverConfig::Ocpp { .. })
            )
    });
    if uses_ocpp || cfg.ocpp.is_some() {
        let listen = cfg
            .ocpp
            .as_ref()
            .map_or("0.0.0.0:8887".to_string(), |o| o.listen.clone());
        let addr: std::net::SocketAddr = listen
            .parse()
            .with_context(|| format!("OCPP listen address {listen}"))?;
        let srv = shared.ocpp.clone();
        tokio::spawn(async move {
            if let Err(e) = srv.listen(addr).await {
                tracing::error!("OCPP server: {e}");
            }
        });
    }
    let spawner = Arc::new(Spawner {
        world: world.clone(),
        shared: shared.clone(),
        profiles: cfg.profiles.clone(),
        clock: clock.clone(),
        http: http.clone(),
        core_tx: core_tx.clone(),
        site_view: openhems_driver::site::SiteView::new(),
    });
    let mut devices = BTreeMap::new();
    for d in cfg.devices.iter().filter(|d| d.enabled != Some(false)) {
        let h = spawner
            .spawn(d)
            .map_err(|e| anyhow::anyhow!("device `{}`: {e}", d.id))?;
        devices.insert(d.id.clone(), h);
    }
    let mut map = BTreeMap::new();
    let mut asset_device = BTreeMap::new();
    for a in &cfg.assets {
        if let Some(dev) = &a.device {
            let key = a.key.clone().unwrap_or_else(|| a.asset.id.to_string());
            map.insert((dev.clone(), key.clone()), a.asset.id.clone());
            asset_device.insert(a.asset.id.clone(), (dev.clone(), key));
        }
    }

    let mut modes = Modes::default();
    for a in &cfg.assets {
        if let Some(m) = a.mode {
            modes.defaults.insert(a.asset.id.clone(), m);
        }
    }
    if let Ok(Some(saved)) = store.get::<BTreeMap<AssetId, openhems_control::Mode>>("modes") {
        modes.defaults.extend(saved);
    }
    let consumption = cfg.grid.consumption.clone().or_else(|| {
        cfg.grid
            .consumption_control
            .then(openhems_model::ConsumptionControl::germany)
    });
    let interface = consumption.as_ref().map(|c| {
        let mut ic = InterfaceConfig::consumption(c);
        ic.contact_limit = cfg.grid.contact_limit_w.map(Power::watts);
        Interface::new(ic, now)
    });
    let control_cfg = ControlConfig {
        battery_priority_soc: cfg.control.battery_priority_soc,
        off_grid_reserve: cfg.control.off_grid_reserve,
        buffer_soc: cfg.control.buffer_soc,
        buffer_start_soc: cfg.control.buffer_start_soc,
        boost_floor: cfg.control.boost_floor,
        peak_limit: cfg.control.peak_limit_w.map(Power::watts),
        passthrough: cfg.grid.passthrough.clone(),
        consumption_control: consumption,
        ..ControlConfig::default()
    };
    let pv_model = cfg
        .assets
        .iter()
        .find_map(|a| a.asset.pv().cloned())
        .map(|p| PvModel::new(site.location.latitude, site.location.longitude, p));

    let mut core = Core {
        spawner: spawner.clone(),
        site: site.clone(),
        cal,
        clock: clock.clone(),
        store: store.clone(),
        state: SiteState::default(),
        controller: Controller::new(control_cfg),
        policy: WritePolicy::new(),
        modes,
        user_goals: store.get("goals").ok().flatten().unwrap_or_default(),
        plan: None,
        planning: false,
        last_plan: None,
        replan: true,
        devices,
        map,
        asset_device,
        interface,
        eebus: shared.eebus.clone(),
        eebus_limit: None,
        compliance: ComplianceLog::default(),
        weather: None,
        pv_services: Vec::new(),
        co2: None,
        calibration: store.get("pv_calibration").ok().flatten().unwrap_or_default(),
        calibrated_until: None,
        pv_model,
        samples: Vec::new(),
        last_flush: None,
        last_rollup: None,
        last_costs: None,
        costs_today: None,
        month: None,
        heat_models: site
            .assets_of(AssetKind::HeatPump)
            .filter_map(|a| {
                store
                    .get(&format!("heat_model:{}", a.id))
                    .ok()
                    .flatten()
                    .map(|m| (a.id.clone(), m))
            })
            .collect(),
        last_learn: None,
        findings: Vec::new(),
        comparisons: Vec::new(),
        last_diagnostics: None,
        diagnose_until: None,
        off_grid: false,
        sessions: BTreeMap::new(),
        last_cycle: None,
        counters: openhems_driver::counter::CounterGuard::new(),
        dry_run: opts.dry_run,
        curves: None,
        events: events.clone(),
        core_tx: core_tx.clone(),
        cfg: cfg.clone(),
        config_path: opts.config_path.clone(),
        secrets_path: opts.secrets_path.clone(),
        last_blocked: BTreeSet::new(),
        last_advice: Vec::new(),
    };
    // A fresh demo house starts with a month behind it.
    if openhems_api::demo_mode() {
        core.seed_history(&world);
    }
    // EEBUS limits (LPC): the implementation guide spaces writes five minutes apart, and
    // the guard holds a change back until then. The write policy follows the same rhythm,
    // so a held-back change is not taken for the device ignoring it.
    for (asset, (dev, _)) in &core.asset_device {
        let eebus = cfg.devices.iter().any(|d| {
            &d.id == dev
                && matches!(
                    &d.driver,
                    DeviceDriver::Real(openhems_drivers::DriverConfig::Eebus { .. })
                )
        });
        if eebus {
            core.policy.policies.insert(
                (asset.clone(), Control::PowerLimit(Direction::In)),
                openhems_control::PointPolicy {
                    deadband: 200.0,
                    min_interval: Duration::from_secs(300),
                    tolerance: 200.0,
                    ..openhems_control::PointPolicy::default()
                },
            );
        }
    }
    core.event(EventKind::Started {
        version: env!("CARGO_PKG_VERSION").into(),
    });

    tokio::spawn(price_task(
        cfg.clone(),
        store.clone(),
        clock.clone(),
        http.clone(),
        core_tx.clone(),
    ));
    tokio::spawn(forecast_task(
        cfg.clone(),
        clock.clone(),
        http.clone(),
        core_tx.clone(),
        cfg.simulation.is_some().then(|| world.clone()),
    ));

    // API.
    let config_text = Arc::new(tokio::sync::RwLock::new(text.clone()));
    let auth = openhems_api::auth::Auth::new(cfg.api.users.clone(), cfg.api.tokens.clone());
    if auth.is_open() {
        tracing::warn!(
            "no users configured: the web interface is open to everyone on the network (add one with `openhems user`)"
        );
    }
    let app = AppState {
        live: live_rx.clone(),
        events: events.clone(),
        actions: act_tx.clone(),
        store: store.clone(),
        auth: Arc::new(auth),
        config: config_text.clone(),
        version: env!("CARGO_PKG_VERSION"),
        ui: None,
        ocpp: Some(shared.ocpp.clone()),
        discovery: Default::default(),
    };
    let listen = opts.listen.clone().unwrap_or(cfg.api.listen.clone());
    let addr: std::net::SocketAddr = listen
        .parse()
        .with_context(|| format!("listen address {listen}"))?;
    let (stop_api_tx, stop_api_rx) = oneshot::channel::<()>();
    let ui = if cfg.api.ui {
        openhems_ui::router(app.clone()).merge(openhems_app::router(app.clone()))
    } else {
        axum::Router::new()
    };
    tokio::spawn(async move {
        if let Err(e) = openhems_api::serve(addr, app, ui, async {
            let _ = stop_api_rx.await;
        })
        .await
        {
            tracing::error!("web server: {e}");
        }
    });
    if !cfg.notify.is_empty() {
        tokio::spawn(crate::notify::run(
            cfg.notify.clone(),
            http.clone(),
            events.subscribe(),
        ));
    }
    if let Some(m) = cfg.mqtt.clone() {
        tokio::spawn(openhems_api::mqtt::run(m, live_rx.clone(), act_tx.clone()));
    }

    let mut tick = tokio::time::interval(Duration::from_secs(cfg.control.cycle_seconds.clamp(1, 2)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tokio::pin!(stop);
    loop {
        tokio::select! {
            _ = &mut stop => break,
            _ = tick.tick() => {
                core.cycle().await;
                let _ = live_tx.send(Arc::new(core.live()));
            }
            Some(msg) = core_rx.recv() => {
                match msg {
                    CoreMsg::Updates { device, updates } => core.on_updates(&device, updates),
                    CoreMsg::Status { device, online, error, description } => core.on_status(&device, online, error, description),
                    CoreMsg::Applied { at, command, outcome } => {
                        let _ = core.store.log_decision(at, &command, Some(&outcome));
                        if !outcome.is_applied() {
                            core.policy.written(&command.asset, command.control, &command.value, false, at);
                        }
                        let _ = core.events.send(Event::new(at, EventKind::CommandApplied { command, outcome }));
                    }
                    CoreMsg::Prices => { core.curves = None; core.replan = true; }
                    CoreMsg::Weather(w) => { core.weather = Some(w); core.replan = true; }
                    CoreMsg::PvService(f) => {
                        core.pv_services.retain(|x| x.source != f.source);
                        core.pv_services.push(f);
                    }
                    CoreMsg::Co2(f) => core.co2 = Some(f),
                    CoreMsg::HeatModels(m) => {
                        for (a, h) in &m {
                            tracing::info!(
                                "{a}: heat demand {:.1} kWh per kelvin-day below {:.1} °C (r² {:.2})",
                                h.per_kelvin_day.as_kwh(),
                                h.balance_point.c(),
                                h.r2
                            );
                        }
                        core.heat_models.extend(m);
                    }
                    CoreMsg::Comparisons(c) => core.comparisons = c,
                    CoreMsg::Findings(f) => {
                        for x in f.iter().filter(|x| !core.findings.contains(x)) {
                            core.event(EventKind::Message {
                                reason: openhems_model::Reason::new("finding")
                                    .with("asset", &x.asset)
                                    .with("code", &x.code)
                                    .with("evidence", &x.evidence),
                            });
                        }
                        core.findings = f;
                    }
                    CoreMsg::Plan(r) => {
                        core.planning = false;
                        match r {
                            Ok(p) => {
                                let _ = core.store.save_plan(p.created, &p);
                                for s in &p.shortfalls {
                                    core.event(EventKind::GoalAtRisk { goal: s.asset.to_string(), detail: s.reason.to_string() });
                                }
                                core.event(EventKind::PlanUpdated { objective: p.objective, solve_ms: p.solve_ms, reason: Reason::new(format!("{:?}", p.method)) });
                                core.plan = Some(p);
                            }
                            Err(e) => core.event(EventKind::PlanFailed { detail: e }),
                        }
                    }
                }
            }
            Some((a, reply)) = act_rx.recv() => {
                let r = core.action(a, &config_text).await;
                if let Some(tx) = reply { let _ = tx.send(r); }
            }
        }
    }
    tracing::info!("stopping: releasing devices");
    core.shutdown().await;
    let _ = stop_api_tx.send(());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(db: &std::path::Path) -> (Config, String) {
        let mut s = crate::config::EXAMPLE.to_owned();
        s = s.replace(
            r#"energy = { type = "spot", markup = 0.0238 }"#,
            r#"energy = { type = "time_of_use", schedule = { default = 0.15, windows = [{ price = 0.05, from = "00:00", to = "06:00" }, { price = 0.25, from = "17:00", to = "21:00" }] } }"#,
        );
        s = s.replace("[[prices]]\nprovider = \"energy_charts\"\nzone = \"DE-LU\"\n", "");
        s = s.replace(
            "export = { type = \"fixed\", price = 0.0794, zero_when_spot_negative = true }",
            "export = { type = \"fixed\", price = 0.0794 }",
        );
        s = s.replace(
            "weather = [{ provider = \"open_meteo\" }]\nco2_country = \"de\"",
            "",
        );
        s = s.replace("listen = \"0.0.0.0:8080\"", "listen = \"127.0.0.1:0\"");
        s = s.replace(
            "path = \"openhems-simulation.sqlite\"",
            &format!("path = {:?}", db.display().to_string()),
        );
        s.push_str("\n[control]\ncycle_seconds = 2\n");
        let c = crate::config::parse(&s, &Default::default()).unwrap();
        assert!(c.validate().is_empty(), "{:?}", c.validate());
        (c, s)
    }

    /// A night in the simulated household: the car must reach its 07:00 goal, charging in
    /// the cheap hours, and every write must be logged.
    #[tokio::test(start_paused = true)]
    async fn simulated_night_meets_the_goal() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sim.sqlite");
        let (cfg, text) = config(&db);
        let start: Timestamp = "2026-11-30T15:00:00Z".parse().unwrap();
        let stop = tokio::time::sleep(Duration::from_secs(16 * 3600 + 1800));
        run(
            cfg,
            text,
            RunOptions {
                start: Some(start),
                ..Default::default()
            },
            stop,
        )
        .await
        .unwrap();

        let store = Store::open(&db).unwrap();
        let car_soc = store
            .latest(&AssetId::new("car"), Channel::Soc)
            .unwrap()
            .unwrap()
            .1;
        assert!(car_soc >= 0.78, "car SoC at 07:30: {car_soc}");
        let w = Interval::new(start, interval::add(start, Duration::from_secs(20 * 3600)));
        let decisions = store
            .decisions(w, Some(&AssetId::new("wallbox")), 10_000)
            .unwrap();
        assert!(!decisions.is_empty());
        // Charging current above zero only in the cheap night window (23:00–05:00 UTC).
        for d in decisions
            .iter()
            .filter(|d| d.command.value.as_current().is_some_and(|c| c.a() >= 6.0))
        {
            let local =
                d.at.to_zoned_datetime(jiff::tz::TimeZone::get("Europe/Berlin").unwrap());
            assert!(
                local.hour() < 7 || d.command.origin != openhems_model::Origin::Plan,
                "charging at {local}"
            );
        }
        let plan: Option<Plan> = store
            .plan_at(interval::add(start, Duration::from_secs(600)))
            .unwrap();
        let plan = plan.expect("a plan was made");
        assert!(
            plan.explanation.iter().any(|r| r.code == "vehicle_charging"),
            "{:?}",
            plan.explanation
        );
    }
}
