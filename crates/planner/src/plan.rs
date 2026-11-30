//! The result of planning.

use std::collections::BTreeMap;

use jiff::Timestamp;
use openhems_model::{AssetId, Reason};
use openhems_units::Interval;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Mixed-integer optimum (or best found within the time limit).
    Optimal,
    /// Best solution found before the time limit.
    TimeLimited,
    /// Linear relaxation, rounded.
    Relaxed,
    /// Rule-based fallback.
    Heuristic,
}

/// A device's planned operation in one step.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct DeviceStep {
    /// Mean electrical power, W, positive into the device.
    pub power_w: f64,
    /// State after the step: SoC fraction for storage, temperature for heat stores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<f64>,
    /// Whether the device runs (for on/off devices) or starts (appliances).
    #[serde(default)]
    pub on: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub interval: Interval,
    pub import_w: f64,
    pub export_w: f64,
    pub pv_w: f64,
    pub curtailed_w: f64,
    pub base_load_w: f64,
    pub import_price: f64,
    pub export_price: f64,
    pub devices: BTreeMap<AssetId, DeviceStep>,
}

impl Step {
    pub fn net_grid_w(&self) -> f64 {
        self.import_w - self.export_w
    }

    pub fn cost(&self) -> f64 {
        let h = self.interval.duration().as_secs_f64() / 3600.0;
        (self.import_w * self.import_price - self.export_w * self.export_price) * h / 1000.0
    }
}

/// A goal that cannot be met as asked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shortfall {
    pub asset: AssetId,
    pub missing: f64,
    pub unit: String,
    pub reason: Reason,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub created: Timestamp,
    pub method: Method,
    pub solve_ms: u64,
    /// Objective value (currency, including penalties).
    pub objective: f64,
    /// Energy cost of the plan.
    pub cost: f64,
    pub steps: Vec<Step>,
    pub shortfalls: Vec<Shortfall>,
    /// Human-readable reasons for the main decisions.
    pub explanation: Vec<Reason>,
}

impl Plan {
    pub fn step_at(&self, t: Timestamp) -> Option<&Step> {
        self.steps.iter().find(|s| s.interval.contains(t))
    }

    pub fn device_at(&self, id: &AssetId, t: Timestamp) -> Option<&DeviceStep> {
        self.step_at(t)?.devices.get(id)
    }

    pub fn span(&self) -> Option<Interval> {
        Some(Interval::new(
            self.steps.first()?.interval.start,
            self.steps.last()?.interval.end,
        ))
    }

    /// Planned energy of a device over the horizon, Wh.
    pub fn device_energy_wh(&self, id: &AssetId) -> f64 {
        self.steps
            .iter()
            .filter_map(|s| {
                s.devices
                    .get(id)
                    .map(|d| d.power_w * s.interval.duration().as_secs_f64() / 3600.0)
            })
            .sum()
    }
}
