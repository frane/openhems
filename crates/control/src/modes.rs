//! Operating modes per asset and owner overrides.

use jiff::Timestamp;
use openhems_model::AssetId;
use openhems_units::{Power, Soc, Temperature};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BatteryMode {
    /// Follow the plan.
    #[default]
    Auto,
    /// The battery's own self-consumption behaviour.
    SelfConsumption,
    /// No discharging.
    Hold,
    ChargeTo {
        soc: Soc,
        power: Option<Power>,
    },
    DischargeTo {
        soc: Soc,
        power: Option<Power>,
    },
    /// Neither charge nor discharge.
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ChargeMode {
    Off,
    /// Full power now.
    Now,
    /// Surplus only.
    Solar,
    /// Minimum power always, more with surplus.
    MinSolar,
    /// Lowest cost to reach the goal; surplus on top.
    #[default]
    Plan,
    /// Surplus plus the home battery, down to the configured floor.
    Boost,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum HeatMode {
    /// Follow the plan (shift heat within the comfort band).
    #[default]
    Auto,
    /// Leave the device to its own control.
    Device,
    /// Heat hot water to its maximum once.
    BoostHotWater,
    /// Use surplus only on top of the device's own behaviour.
    SurplusOnly,
    /// Raise the setpoint by a fixed amount.
    Comfort { offset: f64 },
    /// Blocked (as far as the device allows; frost protection stays).
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum LoadMode {
    #[default]
    Auto,
    On,
    Off,
    /// Only on surplus.
    Surplus,
}

/// The mode of one asset.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Mode {
    Battery(BatteryMode),
    Charge(ChargeMode),
    Heat(HeatMode),
    Load(LoadMode),
    /// Do not control the asset at all.
    Manual,
}

/// A mode set by the owner, optionally until a time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Override {
    pub asset: AssetId,
    pub mode: Mode,
    pub until: Option<Timestamp>,
    /// Optional temperature target for heat boosts.
    #[serde(default)]
    pub temperature: Option<Temperature>,
}

impl Override {
    pub fn is_active(&self, now: Timestamp) -> bool {
        self.until.is_none_or(|u| now < u)
    }
}

/// Modes of all assets: configured defaults plus active overrides.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Modes {
    pub defaults: std::collections::BTreeMap<AssetId, Mode>,
    pub overrides: Vec<Override>,
}

impl Modes {
    pub fn of(&self, id: &AssetId, now: Timestamp) -> Option<(Mode, bool)> {
        if let Some(o) = self
            .overrides
            .iter()
            .rev()
            .find(|o| &o.asset == id && o.is_active(now))
        {
            return Some((o.mode, true));
        }
        self.defaults.get(id).map(|m| (*m, false))
    }

    pub fn set_override(&mut self, o: Override) {
        self.overrides.retain(|x| x.asset != o.asset);
        self.overrides.push(o);
    }

    /// Drops expired overrides; returns them for the event log.
    pub fn expire(&mut self, now: Timestamp) -> Vec<Override> {
        let (gone, keep): (Vec<_>, Vec<_>) = self.overrides.drain(..).partition(|o| !o.is_active(now));
        self.overrides = keep;
        gone
    }

    pub fn battery(&self, id: &AssetId, now: Timestamp) -> BatteryMode {
        match self.of(id, now) {
            Some((Mode::Battery(m), _)) => m,
            _ => BatteryMode::Auto,
        }
    }

    pub fn charge(&self, id: &AssetId, now: Timestamp) -> ChargeMode {
        match self.of(id, now) {
            Some((Mode::Charge(m), _)) => m,
            _ => ChargeMode::Plan,
        }
    }

    pub fn heat(&self, id: &AssetId, now: Timestamp) -> HeatMode {
        match self.of(id, now) {
            Some((Mode::Heat(m), _)) => m,
            _ => HeatMode::Auto,
        }
    }

    pub fn load(&self, id: &AssetId, now: Timestamp) -> LoadMode {
        match self.of(id, now) {
            Some((Mode::Load(m), _)) => m,
            _ => LoadMode::Auto,
        }
    }

    pub fn is_manual(&self, id: &AssetId, now: Timestamp) -> bool {
        matches!(self.of(id, now), Some((Mode::Manual, _)))
    }

    pub fn is_override(&self, id: &AssetId, now: Timestamp) -> bool {
        self.of(id, now).is_some_and(|(_, o)| o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_expires() {
        let mut m = Modes::default();
        let id = AssetId::new("wb");
        m.defaults.insert(id.clone(), Mode::Charge(ChargeMode::Solar));
        let t: Timestamp = "2026-11-30T10:00:00Z".parse().unwrap();
        m.set_override(Override {
            asset: id.clone(),
            mode: Mode::Charge(ChargeMode::Now),
            until: Some("2026-11-30T12:00:00Z".parse().unwrap()),
            temperature: None,
        });
        assert_eq!(m.charge(&id, t), ChargeMode::Now);
        assert!(m.is_override(&id, t));
        let later: Timestamp = "2026-11-30T12:00:00Z".parse().unwrap();
        assert_eq!(m.charge(&id, later), ChargeMode::Solar);
        assert_eq!(m.expire(later).len(), 1);
    }
}
