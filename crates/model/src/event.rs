//! Events: everything noteworthy that happens, for the log, the UI and notifications.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::asset::AssetId;
use crate::command::{ApplyOutcome, Command, Reason};
use crate::grid::{ControlState, GridLimit};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Debug,
    Info,
    Notice,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    Started {
        version: String,
    },
    Stopping,
    DeviceOnline {
        asset: AssetId,
    },
    DeviceOffline {
        asset: AssetId,
        detail: String,
    },
    DeviceFault {
        asset: AssetId,
        fault: String,
    },
    CommandApplied {
        command: Command,
        outcome: ApplyOutcome,
    },
    /// Another system changed a value we control.
    ForeignWrite {
        asset: AssetId,
        detail: String,
    },
    GridLimitStarted {
        limit: GridLimit,
    },
    GridLimitEnded {
        limit: GridLimit,
    },
    ControlStateChanged {
        from: ControlState,
        to: ControlState,
    },
    PlanUpdated {
        objective: f64,
        solve_ms: u64,
        reason: Reason,
    },
    PlanFailed {
        detail: String,
    },
    GoalAtRisk {
        goal: String,
        detail: String,
    },
    GoalReached {
        goal: String,
    },
    GoalMissed {
        goal: String,
        detail: String,
    },
    OwnerOverride {
        asset: AssetId,
        detail: String,
    },
    ConfigReloaded,
    DataSourceFailed {
        source: String,
        detail: String,
    },
    Message {
        reason: Reason,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub at: Timestamp,
    pub severity: Severity,
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    pub fn new(at: Timestamp, kind: EventKind) -> Self {
        let severity = match &kind {
            EventKind::DeviceOffline { .. }
            | EventKind::ForeignWrite { .. }
            | EventKind::GoalAtRisk { .. }
            | EventKind::DataSourceFailed { .. } => Severity::Warning,
            EventKind::DeviceFault { .. } | EventKind::PlanFailed { .. } | EventKind::GoalMissed { .. } => {
                Severity::Error
            }
            EventKind::GridLimitStarted { .. }
            | EventKind::GridLimitEnded { .. }
            | EventKind::ControlStateChanged { .. }
            | EventKind::OwnerOverride { .. } => Severity::Notice,
            EventKind::CommandApplied { outcome, .. } if !outcome.is_applied() => Severity::Warning,
            EventKind::CommandApplied { .. } | EventKind::PlanUpdated { .. } => Severity::Debug,
            _ => Severity::Info,
        };
        Self { at, severity, kind }
    }
}
