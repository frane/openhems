//! What the app needs from OpenHEMS. In the live view it is the running process; a native
//! build implements the same calls over the HTTP API.

use std::sync::Arc;

use openhems_api::auth::Role;
use openhems_api::config_edit::{NewAsset, NewDevice};
use openhems_api::views::{self, Activity, Overview, Period, Stats};
use openhems_api::{Action, AppState, Discovery, Live, Storage};
use openhems_control::{Mode, Override};
use openhems_model::{AssetId, Goal};
use openhems_store::{LogLevel, LogRecord};
use openhems_units::Interval;
use tokio::sync::watch;

#[derive(Clone)]
pub struct Backend {
    state: AppState,
    pub role: Role,
}

impl PartialEq for Backend {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Backend {
    pub fn local(state: AppState, role: Role) -> Self {
        Self { state, role }
    }

    pub fn can_operate(&self) -> bool {
        self.role >= Role::Operator
    }

    pub fn is_admin(&self) -> bool {
        self.role >= Role::Admin
    }

    pub fn version(&self) -> &'static str {
        self.state.version
    }

    pub fn live(&self) -> watch::Receiver<Arc<Live>> {
        self.state.live.clone()
    }

    pub async fn overview(&self, l: Arc<Live>) -> Overview {
        let s = self.state.clone();
        tokio::task::spawn_blocking(move || views::overview(&s, &l))
            .await
            .unwrap_or_default()
    }

    pub async fn stats(&self, period: Period, date: Option<jiff::civil::Date>) -> Option<Stats> {
        let s = self.state.clone();
        let l = self.state.live.borrow().clone();
        tokio::task::spawn_blocking(move || views::stats(&s, &l, period, date))
            .await
            .ok()
    }

    pub async fn activities(&self, days: i64, limit: usize) -> Vec<Activity> {
        let s = self.state.clone();
        // The site's clock (a simulation may run in another time).
        let now = self.state.live.borrow().at.unwrap_or_else(jiff::Timestamp::now);
        let w = Interval::new(
            jiff::Timestamp::from_second(now.as_second() - days * 86_400).unwrap_or(now),
            jiff::Timestamp::from_second(now.as_second() + 60).unwrap_or(now),
        );
        tokio::task::spawn_blocking(move || views::activities(&s, w, limit))
            .await
            .unwrap_or_default()
    }

    pub async fn logs(&self, hours: i64, level: LogLevel, target: String, q: String) -> Vec<LogRecord> {
        let s = self.state.clone();
        let now = jiff::Timestamp::now();
        let w = Interval::new(
            jiff::Timestamp::from_second(now.as_second() - hours * 3600).unwrap_or(now),
            jiff::Timestamp::from_second(now.as_second() + 60).unwrap_or(now),
        );
        tokio::task::spawn_blocking(move || {
            s.store
                .logs(
                    w,
                    level,
                    Some(target.as_str()).filter(|t| !t.is_empty()),
                    Some(q.as_str()).filter(|t| !t.is_empty()),
                    1000,
                )
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default()
    }

    pub async fn set_mode(&self, asset: AssetId, mode: Mode) -> Result<(), String> {
        openhems_api::dispatch(&self.state, Action::SetMode { asset, mode }).await
    }

    pub async fn set_override(&self, o: Override) -> Result<(), String> {
        openhems_api::dispatch(&self.state, Action::SetOverride(o)).await
    }

    pub async fn set_goal(&self, g: Goal) -> Result<(), String> {
        openhems_api::dispatch(&self.state, Action::SetGoal(g)).await
    }

    pub async fn delete_goal(&self, id: String) -> Result<(), String> {
        openhems_api::dispatch(&self.state, Action::DeleteGoal { id }).await
    }

    /// Starts (or with 0 ends) a diagnostic recording.
    pub async fn diagnose(&self, minutes: u32) -> Result<(), String> {
        openhems_api::dispatch(&self.state, Action::Diagnose { minutes }).await
    }

    /// Until when a diagnostic recording runs.
    pub fn diagnose_until(&self) -> Option<jiff::Timestamp> {
        self.state.live.borrow().diagnose_until
    }

    /// Makes something happen in the simulated house of the public demo.
    pub async fn demo(&self, s: openhems_api::Scenario) -> Result<(), String> {
        openhems_api::dispatch(&self.state, Action::Demo(s)).await
    }

    pub async fn replan(&self) -> Result<(), String> {
        openhems_api::dispatch(&self.state, Action::Replan).await
    }

    pub async fn discovery(&self) -> Discovery {
        self.state.discovery.lock().await.clone()
    }

    pub async fn start_discovery(&self) {
        openhems_api::run_discovery(&self.state, Default::default()).await;
    }

    pub async fn add_device(&self, d: NewDevice) -> Result<(), String> {
        let cur = self.state.config.read().await.clone();
        let next = openhems_api::config_edit::add_device(&cur, &d)?;
        openhems_api::apply_config(&self.state, next).await
    }

    pub async fn add_asset(&self, a: NewAsset) -> Result<(), String> {
        let cur = self.state.config.read().await.clone();
        let next = openhems_api::config_edit::add_asset(&cur, &a)?;
        openhems_api::apply_config(&self.state, next).await
    }

    pub async fn storage(&self) -> Storage {
        openhems_api::storage_settings(&self.state).await
    }

    pub async fn set_storage(&self, s: &Storage) -> Result<(), String> {
        let cur = self.state.config.read().await.clone();
        let next = openhems_api::config_edit::set_storage(&cur, &s.retention, s.log_level)?;
        openhems_api::apply_config(&self.state, next).await
    }

    /// (device, key) pairs that are mapped to an asset in the configuration.
    pub async fn assigned(&self) -> Vec<(String, String)> {
        let cfg = self.state.config.read().await.clone();
        let v: toml::Value = toml::from_str(&cfg).unwrap_or(toml::Value::Table(Default::default()));
        v.get("asset")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|t| {
                        let dev = t.get("device")?.as_str()?.to_owned();
                        let id = t.get("id")?.as_str()?.to_owned();
                        let key = t.get("key").and_then(|k| k.as_str()).map_or(id, str::to_owned);
                        Some((dev, key))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A value of the configuration as JSON (dotted path, e.g. `site.grid`).
    pub async fn get(&self, path: &str) -> serde_json::Value {
        let cfg = self.state.config.read().await.clone();
        openhems_api::config_edit::get(&cfg, path)
    }

    /// Sets (or with `null` removes) a value of the configuration and applies it.
    pub async fn set(&self, path: &str, v: serde_json::Value) -> Result<(), String> {
        let cur = self.state.config.read().await.clone();
        let next = openhems_api::config_edit::set(&cur, path, &v)?;
        openhems_api::apply_config(&self.state, next).await
    }

    /// Several values at once (one save, one restart at most).
    pub async fn set_many(&self, values: Vec<(String, serde_json::Value)>) -> Result<(), String> {
        let mut next = self.state.config.read().await.clone();
        for (p, v) in &values {
            next = openhems_api::config_edit::set(&next, p, v)?;
        }
        openhems_api::apply_config(&self.state, next).await
    }

    pub async fn update_device(&self, d: NewDevice) -> Result<(), String> {
        let cur = self.state.config.read().await.clone();
        let next = openhems_api::config_edit::update_device(&cur, &d)?;
        openhems_api::apply_config(&self.state, next).await
    }

    pub async fn remove_device(&self, id: &str) -> Result<(), String> {
        let cur = self.state.config.read().await.clone();
        let next = openhems_api::config_edit::remove_device(&cur, id)?;
        openhems_api::apply_config(&self.state, next).await
    }

    pub async fn remove_asset(&self, id: &str) -> Result<(), String> {
        let cur = self.state.config.read().await.clone();
        let next = openhems_api::config_edit::remove_asset(&cur, id)?;
        openhems_api::apply_config(&self.state, next).await
    }

    /// Whether OpenHEMS is restarting to apply settings.
    pub fn restarting(&self) -> bool {
        openhems_api::restarting()
    }

    pub async fn config(&self) -> String {
        self.state.config.read().await.clone()
    }

    pub async fn set_config(&self, toml: String) -> Result<(), String> {
        openhems_api::apply_config(&self.state, toml).await
    }

    /// A small per-installation setting of the app (e.g. expert mode).
    pub fn setting(&self, key: &str) -> Option<String> {
        self.state
            .store
            .get::<String>(&format!("app.{key}"))
            .ok()
            .flatten()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), String> {
        self.state
            .store
            .put(&format!("app.{key}"), &value.to_string(), jiff::Timestamp::now())
            .map_err(err)
    }
}
