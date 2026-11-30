//! Typed physical quantities, money, time intervals and time series for OpenHEMS.
//!
//! Every value that flows through OpenHEMS uses these types, so watts cannot be confused
//! with kilowatts, energy with power, or a local hour with a UTC one.

pub mod interval;
pub mod quantity;
pub mod series;

pub use interval::{Calendar, Interval};
pub use quantity::*;
pub use series::{Point, Quality, Sample, Series};

/// The default planning and market interval.
pub const QUARTER_HOUR: core::time::Duration = core::time::Duration::from_secs(900);

pub use jiff::Timestamp;
