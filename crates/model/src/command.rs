//! Values, commands and the reasons behind them.

use core::fmt;

use jiff::Timestamp;
use openhems_units::{Current, Energy, Power, Soc, Temperature};
use serde::{Deserialize, Serialize};

use crate::asset::AssetId;
use crate::capability::{Control, SgReady};

/// A channel or control value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Value {
    Power(Power),
    Energy(Energy),
    Current(Current),
    Temperature(Temperature),
    Soc(Soc),
    /// Dimensionless number (voltage, frequency, power factor, flow, codes …).
    Number(f64),
    Bool(bool),
    Text(String),
    SgReady(SgReady),
}

impl Value {
    /// Numeric view of the value (for storage, charts and comparisons).
    pub fn as_f64(&self) -> Option<f64> {
        Some(match self {
            Value::Power(p) => p.w(),
            Value::Energy(e) => e.as_wh(),
            Value::Current(c) => c.a(),
            Value::Temperature(t) => t.c(),
            Value::Soc(s) => s.as_fraction(),
            Value::Number(n) => *n,
            Value::Bool(b) => f64::from(u8::from(*b)),
            Value::SgReady(s) => f64::from(s.number()),
            Value::Text(_) => return None,
        })
    }

    pub fn as_power(&self) -> Option<Power> {
        match self {
            Value::Power(p) => Some(*p),
            _ => None,
        }
    }
    pub fn as_energy(&self) -> Option<Energy> {
        match self {
            Value::Energy(e) => Some(*e),
            _ => None,
        }
    }
    pub fn as_soc(&self) -> Option<Soc> {
        match self {
            Value::Soc(s) => Some(*s),
            _ => None,
        }
    }
    pub fn as_temperature(&self) -> Option<Temperature> {
        match self {
            Value::Temperature(t) => Some(*t),
            _ => None,
        }
    }
    pub fn as_current(&self) -> Option<Current> {
        match self {
            Value::Current(c) => Some(*c),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            Value::Number(n) => Some(*n != 0.0),
            _ => None,
        }
    }
    pub fn as_sg_ready(&self) -> Option<SgReady> {
        match self {
            Value::SgReady(s) => Some(*s),
            Value::Number(n) => SgReady::from_number(*n as u8),
            _ => None,
        }
    }

    /// Whether two values are equal within an absolute tolerance (numbers) or exactly.
    pub fn close_to(&self, other: &Value, tolerance: f64) -> bool {
        match (self.as_f64(), other.as_f64()) {
            (Some(a), Some(b)) => (a - b).abs() <= tolerance,
            _ => self == other,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Power(p) => write!(f, "{:.0}", p),
            Value::Energy(e) => write!(f, "{:.0}", e),
            Value::Current(c) => write!(f, "{:.1}", c),
            Value::Temperature(t) => write!(f, "{:.1}", t),
            Value::Soc(s) => write!(f, "{:.0} %", s.as_percent()),
            Value::Number(n) => write!(f, "{n}"),
            Value::Bool(b) => write!(f, "{}", if *b { "on" } else { "off" }),
            Value::Text(t) => f.write_str(t),
            Value::SgReady(s) => write!(f, "SG-Ready {}", s.number()),
        }
    }
}

/// Who asked for a command. Higher variants win when several origins want the same
/// control point (requirements R-7.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// The device's own behaviour (release / default).
    Default,
    /// The plan for the current interval.
    Plan,
    /// Real-time correction by the controller (surplus, deviations).
    Controller,
    /// An explicit owner override.
    Owner,
    /// A grid operator limit (§14a, EEG).
    Grid,
    /// Fuses, device limits, protection.
    Safety,
}

/// A structured, translatable reason. `code` selects a message template; `params` fill it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Reason {
    pub code: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<(String, String)>,
}

impl Reason {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            params: Vec::new(),
        }
    }

    pub fn with(mut self, key: impl Into<String>, value: impl fmt::Display) -> Self {
        self.params.push((key.into(), value.to_string()));
        self
    }

    pub fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.code)?;
        for (i, (k, v)) in self.params.iter().enumerate() {
            write!(f, "{}{k}={v}", if i == 0 { " (" } else { ", " })?;
        }
        if !self.params.is_empty() {
            f.write_str(")")?;
        }
        Ok(())
    }
}

/// A request to set a control point of an asset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub asset: AssetId,
    pub control: Control,
    pub value: Value,
    pub origin: Origin,
    pub reason: Reason,
    /// After this instant the command lapses and the device returns to the next command in
    /// line or its own behaviour.
    pub valid_until: Option<Timestamp>,
}

impl Command {
    pub fn new(asset: AssetId, control: Control, value: Value, origin: Origin, reason: Reason) -> Self {
        Self {
            asset,
            control,
            value,
            origin,
            reason,
            valid_until: None,
        }
    }

    pub fn until(mut self, t: Timestamp) -> Self {
        self.valid_until = Some(t);
        self
    }

    pub fn is_valid_at(&self, now: Timestamp) -> bool {
        self.valid_until.is_none_or(|t| now < t)
    }
}

/// What happened when a driver applied a command.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ApplyOutcome {
    /// Written and read back as requested (or within tolerance).
    Applied { read_back: Option<Value> },
    /// Written, but the device reports a different value.
    Ignored {
        read_back: Option<Value>,
        detail: String,
    },
    /// Not written: unchanged, within deadband, or rate-limited.
    Skipped { detail: String },
    /// The write failed.
    Failed { detail: String },
}

impl ApplyOutcome {
    pub fn is_applied(&self) -> bool {
        matches!(self, Self::Applied { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_precedence() {
        assert!(Origin::Safety > Origin::Grid);
        assert!(Origin::Grid > Origin::Owner);
        assert!(Origin::Owner > Origin::Controller);
        assert!(Origin::Controller > Origin::Plan);
        assert!(Origin::Plan > Origin::Default);
    }

    #[test]
    fn reason_display() {
        let r = Reason::new("surplus").with("power", "1200 W");
        assert_eq!(r.to_string(), "surplus (power=1200 W)");
        assert_eq!(r.param("power"), Some("1200 W"));
    }

    #[test]
    fn value_tolerance() {
        assert!(Value::Power(Power::watts(1000.0)).close_to(&Value::Power(Power::watts(1040.0)), 50.0));
        assert!(!Value::Bool(true).close_to(&Value::Bool(false), 0.5));
        assert_eq!(Value::Number(3.0).as_sg_ready(), Some(SgReady::Recommended));
    }
}
