//! Charging sessions (requirements R-4.15): what one plug-in delivered, at what cost and
//! from where.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::asset::AssetId;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub charger: AssetId,
    /// The vehicle, when identified.
    #[serde(default)]
    pub vehicle: Option<AssetId>,
    /// Identifier the charger reported (RFID card, vehicle id).
    #[serde(default)]
    pub identifier: Option<String>,
    pub start: Option<Timestamp>,
    #[serde(default)]
    pub end: Option<Timestamp>,
    pub energy_wh: f64,
    /// Energy that came from the site's own production (PV, battery).
    pub own_wh: f64,
    /// What the grid part cost plus what the own part would have earned as export.
    pub cost: f64,
    /// Grid CO₂ of the grid part, g.
    pub co2_g: f64,
    pub max_power_w: f64,
}

impl Session {
    /// Share of the energy from own production.
    pub fn own_share(&self) -> f64 {
        if self.energy_wh > 0.0 {
            self.own_wh / self.energy_wh
        } else {
            0.0
        }
    }
    /// Accounts `power_w` for `seconds`, of which `grid_share` came from the grid.
    pub fn add(&mut self, power_w: f64, seconds: f64, grid_share: f64, import: f64, export: f64, co2: f64) {
        let wh = power_w.max(0.0) * seconds / 3600.0;
        let g = grid_share.clamp(0.0, 1.0);
        self.energy_wh += wh;
        self.own_wh += wh * (1.0 - g);
        self.cost += wh / 1000.0 * (g * import + (1.0 - g) * export);
        self.co2_g += wh / 1000.0 * g * co2;
        self.max_power_w = self.max_power_w.max(power_w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounting() {
        let mut s = Session::default();
        // One hour at 11 kW, a quarter from the grid at 0.30, the rest forgoing 0.08 export.
        s.add(11_000.0, 3600.0, 0.25, 0.30, 0.08, 400.0);
        assert!((s.energy_wh - 11_000.0).abs() < 1e-6);
        assert!((s.own_share() - 0.75).abs() < 1e-9);
        assert!((s.cost - (2.75 * 0.30 + 8.25 * 0.08)).abs() < 1e-9);
        assert!((s.co2_g - 1100.0).abs() < 1e-6);
    }
}
