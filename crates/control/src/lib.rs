//! Real-time control: executes the plan's current step, corrects for reality, protects
//! fuses and grid limits, and writes devices safely.

pub mod arbiter;
pub mod controller;
pub mod ev;
pub mod modes;
pub mod sgready;
pub mod write_policy;

pub use arbiter::Cap;
pub use controller::{Balance, ControlConfig, Controller, Input, Output, Signals};
pub use modes::{BatteryMode, ChargeMode, HeatMode, LoadMode, Mode, Modes, Override};
pub use write_policy::{Decision, PointPolicy, WritePolicy};

#[cfg(test)]
mod tests;
