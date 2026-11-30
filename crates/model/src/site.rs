//! The site: location, grid connection, circuits, meters and assets.

use openhems_units::{Current, Power, Voltage};
use serde::{Deserialize, Serialize};

use crate::asset::{Asset, AssetId, AssetKind};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Location {
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default)]
    pub altitude: f64,
}

/// The connection to the public grid.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GridConnection {
    #[serde(default = "three")]
    pub phases: u8,
    #[serde(default = "nominal")]
    pub voltage: Voltage,
    /// Main fuse per phase.
    pub fuse: Current,
    /// Contracted import capacity, if lower than the fuse allows.
    #[serde(default)]
    pub import_limit: Option<Power>,
    /// Export limit at the grid connection (absolute), if any.
    #[serde(default)]
    pub export_limit: Option<Power>,
    /// Safety margin kept below fuses and limits, as a fraction.
    #[serde(default = "margin")]
    pub margin: f64,
}

fn three() -> u8 {
    3
}
fn nominal() -> Voltage {
    Voltage::NOMINAL_EU
}
fn margin() -> f64 {
    0.05
}

impl GridConnection {
    /// Maximum import respecting fuse, contract and margin.
    pub fn max_import(&self) -> Power {
        let fuse = Power::from_current(self.fuse, self.voltage, self.phases);
        let lim = self.import_limit.map_or(fuse, |l| l.min(fuse));
        lim * (1.0 - self.margin)
    }

    /// Maximum export (absolute limit and fuse, with margin).
    pub fn max_export(&self) -> Power {
        let fuse = Power::from_current(self.fuse, self.voltage, self.phases);
        let lim = self.export_limit.map_or(fuse, |l| l.min(fuse));
        lim * (1.0 - self.margin)
    }

    /// Maximum current per phase with margin.
    pub fn max_phase_current(&self) -> Current {
        self.fuse * (1.0 - self.margin)
    }
}

/// A sub-circuit with its own fuse (e.g. the garage feeding two wallboxes).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Circuit {
    pub id: String,
    pub name: String,
    pub fuse: Current,
    /// Power limit of the circuit (e.g. a contractual or cable limit), if lower than the fuse.
    #[serde(default)]
    pub max_power: Option<Power>,
    /// Parent circuit, if nested.
    #[serde(default)]
    pub parent: Option<String>,
    /// Assets supplied by this circuit.
    pub assets: Vec<AssetId>,
}

/// Which meter is authoritative for what (requirements R-1.6).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct MeterRoles {
    /// The real-time grid-point meter.
    pub grid: Option<AssetId>,
    /// The utility (billing) meter, if its data is available (often a day late).
    pub billing: Option<AssetId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Site {
    pub name: String,
    /// IANA time zone, e.g. `Europe/Berlin`.
    pub timezone: String,
    pub location: Location,
    pub currency: String,
    pub grid: GridConnection,
    #[serde(default)]
    pub circuits: Vec<Circuit>,
    #[serde(default)]
    pub meters: MeterRoles,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

impl Site {
    pub fn asset(&self, id: &AssetId) -> Option<&Asset> {
        self.assets.iter().find(|a| &a.id == id)
    }

    pub fn assets_of(&self, kind: AssetKind) -> impl Iterator<Item = &Asset> {
        self.assets.iter().filter(move |a| a.kind == kind)
    }

    pub fn children_of<'a>(&'a self, parent: &'a AssetId) -> impl Iterator<Item = &'a Asset> + 'a {
        self.assets
            .iter()
            .filter(move |a| a.parent.as_ref() == Some(parent))
    }

    /// The grid-point meter asset: the configured one, else the first asset of kind Grid.
    pub fn grid_meter(&self) -> Option<&Asset> {
        self.meters
            .grid
            .as_ref()
            .and_then(|id| self.asset(id))
            .or_else(|| self.assets_of(AssetKind::Grid).next())
    }

    /// Validates references and basic consistency; returns all problems found.
    pub fn validate(&self) -> Vec<String> {
        let mut errs = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for a in &self.assets {
            if !seen.insert(&a.id) {
                errs.push(format!("asset `{}` is defined twice", a.id));
            }
            if let Some(p) = &a.parent
                && self.asset(p).is_none()
            {
                errs.push(format!("asset `{}`: parent `{p}` does not exist", a.id));
            }
        }
        for c in &self.circuits {
            for a in &c.assets {
                if self.asset(a).is_none() {
                    errs.push(format!("circuit `{}`: asset `{a}` does not exist", c.id));
                }
            }
            if let Some(p) = &c.parent
                && !self.circuits.iter().any(|x| &x.id == p)
            {
                errs.push(format!("circuit `{}`: parent `{p}` does not exist", c.id));
            }
        }
        for id in [&self.meters.grid, &self.meters.billing].into_iter().flatten() {
            if self.asset(id).is_none() {
                errs.push(format!("meters: asset `{id}` does not exist"));
            }
        }
        if jiff::tz::TimeZone::get(&self.timezone).is_err() {
            errs.push(format!("unknown time zone `{}`", self.timezone));
        }
        if !(-90.0..=90.0).contains(&self.location.latitude)
            || !(-180.0..=180.0).contains(&self.location.longitude)
        {
            errs.push("location out of range".into());
        }
        errs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site() -> Site {
        Site {
            name: "Home".into(),
            timezone: "Europe/Berlin".into(),
            location: Location {
                latitude: 52.4,
                longitude: 13.2,
                altitude: 40.0,
            },
            currency: "EUR".into(),
            grid: GridConnection {
                phases: 3,
                voltage: Voltage::NOMINAL_EU,
                fuse: Current::amps(35.0),
                import_limit: None,
                export_limit: None,
                margin: 0.05,
            },
            circuits: vec![],
            meters: MeterRoles::default(),
            assets: vec![Asset::new("grid", "Grid", AssetKind::Grid)],
        }
    }

    #[test]
    fn limits_with_margin() {
        let s = site();
        assert_eq!(
            s.grid.max_import().w().round(),
            (35.0 * 230.0 * 3.0 * 0.95_f64).round()
        );
        assert_eq!(s.grid_meter().unwrap().id.as_str(), "grid");
    }

    #[test]
    fn validation_finds_broken_references() {
        let mut s = site();
        let mut a = Asset::new("car", "Car", AssetKind::Vehicle);
        a.parent = Some(AssetId::new("nowhere"));
        s.assets.push(a);
        s.timezone = "Mars/Olympus".into();
        let errs = s.validate();
        assert_eq!(errs.len(), 2, "{errs:?}");
    }
}
