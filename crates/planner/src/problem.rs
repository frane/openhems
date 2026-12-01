//! The planning problem in plain numbers (W, Wh, currency per kWh), independent of how it
//! was assembled.

use openhems_model::{AssetId, Strictness};
use openhems_units::Interval;
use serde::{Deserialize, Serialize};

/// A stationary battery.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatteryModel {
    pub id: AssetId,
    pub capacity_wh: f64,
    /// State of charge now, fraction.
    pub soc: f64,
    pub min_soc: f64,
    pub max_soc: f64,
    pub max_charge_w: f64,
    pub max_discharge_w: f64,
    pub eta_charge: f64,
    pub eta_discharge: f64,
    /// Wear cost per kWh discharged.
    pub wear_per_kwh: f64,
    pub grid_charging: bool,
    /// Whether energy may flow from the battery to the grid.
    pub export_allowed: bool,
    /// Value per kWh of energy left at the end of the horizon; `None` = derived from prices.
    pub terminal_value: Option<f64>,
    /// Minimum SoC per step (backup reserve before a forecast outage, etc.), if any.
    #[serde(default)]
    pub min_soc_at: Vec<(usize, f64)>,
    /// DC-coupled behind the hybrid inverter that also carries the PV: its discharge
    /// shares the inverter's AC limit, and its charging can take PV above it.
    #[serde(default)]
    pub dc_coupled: bool,
}

/// A vehicle on a charger (or a charger with an energy goal).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VehicleModel {
    pub id: AssetId,
    /// Plugged in per step.
    pub available: Vec<bool>,
    /// Energy to add (into the vehicle battery) by the deadline.
    pub energy_wh: f64,
    /// Step index by whose end the energy must be in; `None` = no deadline (opportunistic).
    pub deadline: Option<usize>,
    pub min_w: f64,
    pub max_w: f64,
    /// Charger to battery efficiency.
    pub eta: f64,
    pub strictness: Strictness,
    /// Only charge below this import price (opportunistic goals).
    pub max_price: Option<f64>,
    /// Value per kWh of energy charged beyond the goal (to use cheap or surplus energy).
    pub extra_value: f64,
    /// Remaining room in the vehicle battery.
    pub room_wh: f64,
    /// Discharge for the house (V2H) up to this power, if supported.
    #[serde(default)]
    pub v2h_w: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThermalKind {
    HotWater,
    Space,
    Buffer,
}

/// A heat generator (heat pump or heating element) heating one thermal store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThermalModel {
    pub id: AssetId,
    pub kind: ThermalKind,
    /// Heat capacity of the store, Wh/K.
    pub capacity_wh_per_k: f64,
    pub temp: f64,
    /// Comfort band per step, °C.
    pub min_temp: Vec<f64>,
    pub max_temp: Vec<f64>,
    /// Heat loss coefficient to the surroundings, W/K.
    pub loss_w_per_k: f64,
    /// Temperature of the surroundings per step (outdoor for space heating, room for tanks).
    pub ambient: Vec<f64>,
    /// Heat drawn per step (hot water tapping, heating demand), W.
    pub demand_w: Vec<f64>,
    /// Coefficient of performance per step (1 for resistive heaters).
    pub cop: Vec<f64>,
    /// Electrical power at full load.
    pub rated_w: f64,
    /// Lowest electrical power while running (0 = fully modulating from zero).
    pub min_w: f64,
    pub min_run_steps: usize,
    pub min_pause_steps: usize,
    /// Penalty per K·h outside the comfort band.
    pub discomfort_per_kh: f64,
    /// Fixed power steps for heating elements (e.g. 0/2000/4000/6000 W); empty = continuous.
    #[serde(default)]
    pub power_levels: Vec<f64>,
    /// Stores heated by the same generator share its rated power (space heating and hot
    /// water from one heat pump).
    #[serde(default)]
    pub group: Option<String>,
}

/// A program that runs once with a fixed power profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplianceModel {
    pub id: AssetId,
    /// Power per step of the program, W (in planner steps).
    pub profile_w: Vec<f64>,
    /// First step it may start in.
    pub earliest: usize,
    /// Step by whose end it must be finished.
    pub latest_end: usize,
}

/// A switchable or modulating load with an energy need in a window (pool pump, …) or none
/// (runs only when it pays: `value_per_kwh`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlexLoadModel {
    pub id: AssetId,
    pub power_w: f64,
    pub modulated: bool,
    /// Energy needed within [from, to] steps.
    pub energy_wh: f64,
    pub from: usize,
    pub to: usize,
    /// Value of each kWh it consumes beyond the need.
    pub value_per_kwh: f64,
}

/// What to optimise. All terms are added, so weights express trade-offs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Objective {
    /// Weight of energy cost.
    pub cost: f64,
    /// Weight of emissions in currency per kg CO₂ (needs `co2_g_per_kwh`).
    pub co2_per_kg: f64,
    /// Bonus per kWh of self-consumed PV (beyond its money value).
    pub self_consumption_bonus: f64,
    /// Cost per kW of the highest import in the horizon above `peak_floor_kw` (power-based
    /// network charges).
    #[serde(default)]
    pub peak_per_kw: f64,
    /// The peak already reached in the running billing period: import up to it costs nothing
    /// extra.
    #[serde(default)]
    pub peak_floor_kw: f64,
}

impl Default for Objective {
    fn default() -> Self {
        Self {
            cost: 1.0,
            co2_per_kg: 0.0,
            self_consumption_bonus: 0.0,
            peak_per_kw: 0.0,
            peak_floor_kw: 0.0,
        }
    }
}

/// The whole problem.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    pub steps: Vec<Interval>,
    /// Currency per kWh.
    pub import_price: Vec<f64>,
    pub export_price: Vec<f64>,
    /// Fixed consumption, W (positive).
    pub base_load_w: Vec<f64>,
    /// PV production, W (positive).
    pub pv_w: Vec<f64>,
    pub import_limit_w: Vec<f64>,
    pub export_limit_w: Vec<f64>,
    /// Steps whose import counts for the peak charge; empty = all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peak_counts: Vec<bool>,
    /// May PV be curtailed (always true when export can be priced negative).
    pub curtailable_pv: bool,
    /// AC output limit of the hybrid inverter (PV plus DC-coupled batteries), W.
    #[serde(default)]
    pub hybrid_ac_limit_w: Option<f64>,
    #[serde(default)]
    pub co2_g_per_kwh: Option<Vec<f64>>,
    #[serde(default)]
    pub batteries: Vec<BatteryModel>,
    #[serde(default)]
    pub vehicles: Vec<VehicleModel>,
    #[serde(default)]
    pub thermal: Vec<ThermalModel>,
    #[serde(default)]
    pub appliances: Vec<ApplianceModel>,
    #[serde(default)]
    pub loads: Vec<FlexLoadModel>,
    #[serde(default)]
    pub objective: Objective,
}

impl Problem {
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Step length in hours.
    pub fn hours(&self, t: usize) -> f64 {
        self.steps[t].duration().as_secs_f64() / 3600.0
    }

    pub fn validate(&self) -> Result<(), String> {
        let n = self.steps.len();
        if n == 0 {
            return Err("empty horizon".into());
        }
        let check = |name: &str, len: usize| {
            if len == n {
                Ok(())
            } else {
                Err(format!("{name}: {len} values for {n} steps"))
            }
        };
        check("import_price", self.import_price.len())?;
        check("export_price", self.export_price.len())?;
        check("base_load_w", self.base_load_w.len())?;
        check("pv_w", self.pv_w.len())?;
        check("import_limit_w", self.import_limit_w.len())?;
        check("export_limit_w", self.export_limit_w.len())?;
        if let Some(c) = &self.co2_g_per_kwh {
            check("co2_g_per_kwh", c.len())?;
        }
        for v in &self.vehicles {
            check(&format!("vehicle {} available", v.id), v.available.len())?;
            if v.deadline.is_some_and(|d| d >= n) {
                return Err(format!("vehicle {}: deadline beyond horizon", v.id));
            }
        }
        for h in &self.thermal {
            for (name, l) in [
                ("min_temp", h.min_temp.len()),
                ("max_temp", h.max_temp.len()),
                ("ambient", h.ambient.len()),
                ("demand_w", h.demand_w.len()),
                ("cop", h.cop.len()),
            ] {
                check(&format!("thermal {} {name}", h.id), l)?;
            }
        }
        for a in &self.appliances {
            if a.profile_w.is_empty() || a.earliest + a.profile_w.len() > a.latest_end.min(n - 1) + 1 {
                return Err(format!("appliance {}: program does not fit its window", a.id));
            }
        }
        for b in &self.batteries {
            if b.capacity_wh <= 0.0 || b.min_soc > b.max_soc {
                return Err(format!("battery {}: bad capacity or SoC bounds", b.id));
            }
        }
        for s in 1..n {
            if self.steps[s].start != self.steps[s - 1].end {
                return Err("steps must be contiguous".into());
            }
        }
        Ok(())
    }
}
