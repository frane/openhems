//! Limits imposed by the grid operator and the rules behind them.

use jiff::Timestamp;
use openhems_units::Power;
use serde::{Deserialize, Serialize};

use crate::capability::Direction;

/// Where a grid limit came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitSource {
    /// Consumption limit via a digital interface (EEBUS LPC).
    Lpc,
    /// Production limit via a digital interface (EEBUS LPP).
    Lpp,
    /// A relay or contact input of a control box or ripple control receiver.
    Contact,
    /// Failsafe after loss of the control connection.
    Failsafe,
    /// Static configuration (e.g. a fixed export cap).
    Static,
    /// Set manually for testing.
    Manual,
}

/// An active limit at the grid connection point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GridLimit {
    pub direction: Direction,
    /// Maximum power in the given direction (absolute value).
    pub power: Power,
    pub source: LimitSource,
    pub since: Timestamp,
    /// The limit ends here unless renewed.
    pub until: Option<Timestamp>,
}

impl GridLimit {
    pub fn is_active_at(&self, now: Timestamp) -> bool {
        self.since <= now && self.until.is_none_or(|u| now < u)
    }
}

/// Operating state of the controllable-consumer interface (§14a EnWG style).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ControlState {
    /// No limit.
    #[default]
    Normal,
    /// A limit is in force.
    Limited,
    /// The interface lost its heartbeat; the failsafe limit applies.
    Failsafe,
    /// After a limit or failsafe ended, until the autonomous period ends.
    Recovering,
}

/// Configuration of the operator's control of consumption.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConsumptionControl {
    /// The guaranteed minimum power per controllable device (4.2 kW in Germany).
    pub min_power_per_device: Power,
    /// Above this many devices, the guaranteed power per device scales with a factor.
    #[serde(default)]
    pub scaling: Vec<(u32, f64)>,
    /// Limit applied if the heartbeat is lost.
    pub failsafe_limit: Option<Power>,
    /// Failsafe duration before returning to normal if nothing else arrives.
    #[serde(default = "two_hours", with = "crate::asset::humantime_secs")]
    pub failsafe_duration: std::time::Duration,
    /// Heartbeat timeout.
    #[serde(default = "two_minutes", with = "crate::asset::humantime_secs")]
    pub heartbeat_timeout: std::time::Duration,
}

fn two_hours() -> std::time::Duration {
    std::time::Duration::from_secs(7200)
}
fn two_minutes() -> std::time::Duration {
    std::time::Duration::from_secs(120)
}

impl ConsumptionControl {
    /// German defaults for a household connection.
    pub fn germany() -> Self {
        Self {
            min_power_per_device: Power::watts(4200.0),
            // Factors for more than two devices with an EMS (BNetzA rules).
            scaling: vec![
                (2, 1.0),
                (3, 0.8),
                (4, 0.75),
                (5, 0.7),
                (6, 0.65),
                (7, 0.6),
                (8, 0.55),
                (9, 0.5),
            ],
            failsafe_limit: None,
            failsafe_duration: two_hours(),
            heartbeat_timeout: two_minutes(),
        }
    }

    /// The minimum total power the site may always draw for `n` controllable devices
    /// when an energy management system allocates it.
    pub fn guaranteed_power(&self, n: u32) -> Power {
        if n == 0 {
            return Power::ZERO;
        }
        let factor = self
            .scaling
            .iter()
            .filter(|(k, _)| *k <= n)
            .max_by_key(|(k, _)| *k)
            .map_or(1.0, |(_, f)| *f);
        let factor = if n <= 2 { 1.0 } else { factor };
        self.min_power_per_device * f64::from(n) * factor
    }
}

/// Export rules (feed-in caps, negative price rules).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ExportRules {
    /// Export cap as fraction of installed PV peak (e.g. 0.6), if any.
    #[serde(default)]
    pub cap_fraction: Option<f64>,
    /// Absolute export cap.
    #[serde(default)]
    pub cap: Option<Power>,
    /// No feed-in tariff is paid while the spot price is negative.
    #[serde(default)]
    pub no_tariff_when_negative: bool,
}

impl ExportRules {
    pub fn effective_cap(&self, pv_peak: Power) -> Option<Power> {
        let frac = self.cap_fraction.map(|f| pv_peak * f);
        match (frac, self.cap) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guaranteed_power_scaling() {
        let c = ConsumptionControl::germany();
        assert_eq!(c.guaranteed_power(0), Power::ZERO);
        assert_eq!(c.guaranteed_power(1).w(), 4200.0);
        assert_eq!(c.guaranteed_power(2).w(), 8400.0);
        assert!((c.guaranteed_power(3).w() - 3.0 * 4200.0 * 0.8).abs() < 1e-6);
        assert!((c.guaranteed_power(12).w() - 12.0 * 4200.0 * 0.5).abs() < 1e-6);
    }

    #[test]
    fn export_cap() {
        let r = ExportRules {
            cap_fraction: Some(0.6),
            cap: Some(Power::watts(5000.0)),
            ..Default::default()
        };
        assert_eq!(
            r.effective_cap(Power::kilowatts(10.0)),
            Some(Power::watts(5000.0))
        );
        assert_eq!(ExportRules::default().effective_cap(Power::kilowatts(10.0)), None);
    }
}
