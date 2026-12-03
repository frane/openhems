//! What an asset can report (channels) and what it accepts (controls).

use core::fmt;

use serde::{Deserialize, Serialize};

/// Electrical phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    L1,
    L2,
    L3,
}

impl Phase {
    pub const ALL: [Phase; 3] = [Phase::L1, Phase::L2, Phase::L3];
}

/// The role of a temperature reading or setpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TempRole {
    Outdoor,
    Room,
    Flow,
    Return,
    HotWater,
    Buffer,
    Device,
    Battery,
    Pool,
}

/// A measured value an asset can report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "channel", content = "of", rename_all = "snake_case")]
pub enum Channel {
    /// Active power, positive into the asset (see the sign convention).
    Power,
    PhasePower(Phase),
    PhaseCurrent(Phase),
    PhaseVoltage(Phase),
    /// Energy counter of flow into the asset (import, charge, consumption).
    EnergyIn,
    /// Energy counter of flow out of the asset (export, discharge, production).
    EnergyOut,
    Soc,
    /// Remaining usable energy (batteries, vehicles).
    StoredEnergy,
    Temperature(TempRole),
    Frequency,
    PowerFactor,
    /// Number of phases in use.
    PhasesInUse,
    /// A vehicle is connected (wallboxes).
    VehicleConnected,
    /// The device is charging / running / heating (generic activity flag).
    Active,
    /// Device-specific status text or code.
    Status,
    /// Active fault code (0 or absent = no fault).
    FaultCode,
    /// The control mode the device reports (e.g. remote control enabled).
    ControlMode,
    /// Current SG-Ready state (1–4).
    SgReadyState,
    /// Switch state.
    SwitchState,
    /// Current power limit in force on the device.
    PowerLimit,
    /// Current current limit in force on the device.
    CurrentLimit,
    /// Volume flow in l/h (heat pumps, heat meters).
    Flow,
    /// Thermal energy counter (heat meters), in Wh.
    HeatEnergy,
    /// Thermal power (heat meters), in W.
    HeatPower,
    /// Pressure (heating circuits).
    Pressure,
    /// Contact input (control box, ripple control).
    Contact,
    /// Vehicle range in metres.
    Range,
    /// Vehicle is at home.
    AtHome,
    /// Maximum charge power the device can accept right now.
    MaxChargePower,
    /// Maximum discharge power the device can deliver right now.
    MaxDischargePower,
    /// The site is cut off from the grid and runs from its own sources (backup or island
    /// operation), as reported by an inverter or backup box.
    OffGrid,
    /// The vehicle is preconditioning (climate running).
    Climate,
    /// Identifier of whoever started charging (RFID card, vehicle id), as text.
    Identifier,
    /// Energy the vehicle asks for to reach its target (ISO 15118), as energy.
    EnergyRequest,
    /// When the vehicle wants to leave (ISO 15118), as seconds since the Unix epoch.
    Departure,
    /// The tariff period the meter reports now, as text (e.g. Linky `HPJB`: peak hours of
    /// a blue Tempo day).
    TariffPeriod,
    /// The day colour the meter announces for tomorrow, as text (Linky `BLEU`, `BLAN`,
    /// `ROUG`).
    TariffTomorrow,
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = serde_json::to_value(self).map_err(|_| fmt::Error)?;
        match (s.get("channel"), s.get("of")) {
            (Some(c), Some(o)) => write!(f, "{}:{}", c.as_str().unwrap_or(""), o.as_str().unwrap_or("")),
            (Some(c), None) => f.write_str(c.as_str().unwrap_or("")),
            _ => Err(fmt::Error),
        }
    }
}

/// Direction of a power limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Into the asset or site (consumption, charging, import).
    In,
    /// Out of the asset or site (production, discharging, export).
    Out,
}

/// A control point an asset accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "control", content = "of", rename_all = "snake_case")]
pub enum Control {
    /// Hold a power (signed per the sign convention), e.g. battery setpoint.
    PowerSetpoint,
    /// Upper bound of power in one direction.
    PowerLimit(Direction),
    /// Current per phase (wallboxes).
    CurrentLimit,
    /// Number of phases (1 or 3).
    Phases,
    Switch,
    SgReady,
    TemperatureSetpoint(TempRole),
    /// Device mode (e.g. heating/cooling/auto, battery remote mode).
    Mode,
    /// Start a program (appliances).
    Start,
    /// Target state of charge (vehicles via cloud).
    TargetSoc,
    /// PV curtailment as a fraction of peak power.
    Curtailment,
}

impl fmt::Display for Control {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = serde_json::to_value(self).map_err(|_| fmt::Error)?;
        match (s.get("control"), s.get("of")) {
            (Some(c), Some(o)) => write!(f, "{}:{}", c.as_str().unwrap_or(""), o.as_str().unwrap_or("")),
            (Some(c), None) => f.write_str(c.as_str().unwrap_or("")),
            _ => Err(fmt::Error),
        }
    }
}

/// A capability: a channel the asset reports or a control it accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Capability {
    Reads(Channel),
    Accepts(Control),
}

/// SG-Ready operating states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SgReady {
    /// State 1 (contacts 1:0): operation blocked (utility block). Limited in duration and
    /// frequency; frost protection stays active.
    Blocked = 1,
    /// State 2 (0:0): normal operation.
    Normal = 2,
    /// State 3 (0:1): recommended on; raised setpoints.
    Recommended = 3,
    /// State 4 (1:1): forced on up to the limit temperatures.
    Forced = 4,
}

impl SgReady {
    /// The two contact states (contact 1, contact 2) that encode this state.
    pub fn contacts(self) -> (bool, bool) {
        match self {
            Self::Blocked => (true, false),
            Self::Normal => (false, false),
            Self::Recommended => (false, true),
            Self::Forced => (true, true),
        }
    }

    pub fn from_contacts(c1: bool, c2: bool) -> Self {
        match (c1, c2) {
            (true, false) => Self::Blocked,
            (false, false) => Self::Normal,
            (false, true) => Self::Recommended,
            (true, true) => Self::Forced,
        }
    }

    pub fn number(self) -> u8 {
        self as u8
    }

    pub fn from_number(n: u8) -> Option<Self> {
        Some(match n {
            1 => Self::Blocked,
            2 => Self::Normal,
            3 => Self::Recommended,
            4 => Self::Forced,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display() {
        assert_eq!(Channel::Power.to_string(), "power");
        assert_eq!(
            Channel::Temperature(TempRole::HotWater).to_string(),
            "temperature:hot_water"
        );
        assert_eq!(Control::PowerLimit(Direction::Out).to_string(), "power_limit:out");
    }

    #[test]
    fn sg_ready_contacts_roundtrip() {
        for s in [
            SgReady::Blocked,
            SgReady::Normal,
            SgReady::Recommended,
            SgReady::Forced,
        ] {
            let (a, b) = s.contacts();
            assert_eq!(SgReady::from_contacts(a, b), s);
            assert_eq!(SgReady::from_number(s.number()), Some(s));
        }
    }

    #[test]
    fn capability_serde() {
        let c: Capability = serde_json::from_str(r#"{"channel":"temperature","of":"flow"}"#).unwrap();
        assert_eq!(c, Capability::Reads(Channel::Temperature(TempRole::Flow)));
        let c: Capability = serde_json::from_str(r#"{"control":"current_limit"}"#).unwrap();
        assert_eq!(c, Capability::Accepts(Control::CurrentLimit));
    }
}
