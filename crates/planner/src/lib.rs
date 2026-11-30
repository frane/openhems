//! Planning: what every flexible device should do in each interval of the horizon.
//!
//! [`build`] turns the site, live state, goals, prices and forecasts into a [`Problem`];
//! [`plan`] solves it with the MILP, falls back to the linear relaxation and then to rules,
//! and explains the result.

#![allow(clippy::needless_range_loop)]

pub mod build;
pub mod explain;
pub mod heuristic;
pub mod milp;
pub mod plan;
pub mod problem;

pub use build::{ApplianceRequest, Horizon, Inputs, asset_of};
pub use milp::Settings;
pub use plan::{DeviceStep, Method, Plan, Shortfall, Step};
pub use problem::*;

/// Solves `p`: MILP, then relaxed LP, then heuristic.
pub fn plan(p: &Problem, settings: &Settings, now: jiff::Timestamp) -> Result<Plan, String> {
    match milp::solve(p, settings, now) {
        Ok(plan) => return Ok(plan),
        Err(e) => tracing::warn!("optimiser failed: {e}; trying the relaxation"),
    }
    let relaxed = Settings {
        relaxed: true,
        ..settings.clone()
    };
    match milp::solve(p, &relaxed, now) {
        Ok(plan) => return Ok(plan),
        Err(e) => tracing::warn!("relaxation failed: {e}; using rules"),
    }
    heuristic::solve(p, now)
}

#[cfg(test)]
mod tests;
