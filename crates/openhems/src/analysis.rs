//! What the recorded data says (requirements R-16.2, R-16.3): costs under other tariffs,
//! with a battery of another size, and what the same days would have cost without the
//! battery or without PV and battery.

use std::time::Duration;

use openhems_model::{AssetKind, Channel, Site};
use openhems_store::Store;
use openhems_tariff::{CostSummary, Flow, PriceCurve, Tariff};
use openhems_units::{Calendar, Energy, Interval};
use serde::{Deserialize, Serialize};

/// Other tariffs and battery sizes to compare against (`[analysis]`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AnalysisConfig {
    #[serde(default)]
    pub tariffs: Vec<NamedTariff>,
    #[serde(default)]
    pub batteries: Vec<BatterySize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NamedTariff {
    pub name: String,
    pub tariff: Tariff,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatterySize {
    pub capacity_kwh: f64,
    pub power_kw: f64,
}

impl AnalysisConfig {
    pub fn tariffs(&self) -> Vec<(String, Tariff)> {
        self.tariffs
            .iter()
            .map(|t| (t.name.clone(), t.tariff.clone()))
            .collect()
    }
    pub fn batteries(&self) -> Vec<(f64, f64)> {
        self.batteries
            .iter()
            .map(|b| (b.capacity_kwh * 1000.0, b.power_kw * 1000.0))
            .collect()
    }
}

const Q: Duration = Duration::from_secs(900);

/// Quarter-hour mean power of all assets of a kind (W, our sign convention).
fn kind_series(site: &Site, store: &Store, kind: AssetKind, w: Interval) -> Vec<f64> {
    let n = (w.duration().as_secs() / 900) as usize;
    let mut out = vec![0.0; n];
    for a in site.assets_of(kind) {
        for p in store.series(&a.id, Channel::Power, w, n).unwrap_or_default() {
            let i = ((p.at.as_second() - w.start.as_second()) / 900) as usize;
            if i < n {
                out[i] += p.value;
            }
        }
    }
    out
}

/// The site's recorded quarter hours: grid, PV (negative) and battery power.
pub struct Recorded {
    pub window: Interval,
    pub grid: Vec<f64>,
    pub pv: Vec<f64>,
    pub battery: Vec<f64>,
}

impl Recorded {
    pub fn load(site: &Site, store: &Store, w: Interval) -> Self {
        Self {
            window: w,
            grid: kind_series(site, store, AssetKind::Grid, w),
            pv: kind_series(site, store, AssetKind::Pv, w),
            battery: kind_series(site, store, AssetKind::Battery, w),
        }
    }

    fn flows(&self, net_w: &[f64]) -> Vec<Flow> {
        net_w
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let iv =
                    Interval::starting(openhems_units::interval::add(self.window.start, Q * i as u32), Q);
                Flow::net(iv, Energy::wh(w * 0.25))
            })
            .collect()
    }

    pub fn actual(&self) -> Vec<Flow> {
        self.flows(&self.grid)
    }

    /// The same consumption without the battery.
    pub fn without_battery(&self) -> Vec<Flow> {
        let g: Vec<f64> = self.grid.iter().zip(&self.battery).map(|(g, b)| g - b).collect();
        self.flows(&g)
    }

    /// The same consumption without PV and battery.
    pub fn without_pv_and_battery(&self) -> Vec<Flow> {
        let g: Vec<f64> = self
            .grid
            .iter()
            .zip(&self.battery)
            .zip(&self.pv)
            .map(|((g, b), p)| g - b - p)
            .collect();
        self.flows(&g)
    }

    /// The net load with a battery of `capacity_wh` / `power_w` run for self-consumption
    /// (round-trip efficiency 90 %), instead of the real one.
    pub fn with_battery(&self, capacity_wh: f64, power_w: f64) -> Vec<Flow> {
        let mut soc = 0.5 * capacity_wh;
        let g: Vec<f64> = self
            .grid
            .iter()
            .zip(&self.battery)
            .map(|(g, b)| {
                let net = g - b;
                let w = if net < 0.0 {
                    let room = (capacity_wh - soc) / 0.95 / 0.25;
                    (-net).min(power_w).min(room)
                } else {
                    let avail = soc * 0.95 / 0.25;
                    -(net.min(power_w).min(avail))
                };
                soc += if w >= 0.0 {
                    w * 0.95 * 0.25
                } else {
                    w / 0.95 * 0.25
                };
                net + w
            })
            .collect();
        self.flows(&g)
    }
}

pub use openhems_api::Comparison;

pub fn cost(
    flows: &[Flow],
    w: Interval,
    tariff: &Tariff,
    cal: &Calendar,
    spot: &PriceCurve,
    supplier: &PriceCurve,
) -> CostSummary {
    let import = tariff.import_curve(
        w,
        Q,
        cal,
        (!spot.is_empty()).then_some(spot),
        (!supplier.is_empty()).then_some(supplier),
    );
    let export = tariff.export_curve(w, Q, (!spot.is_empty()).then_some(spot));
    openhems_tariff::summarize(flows, w, &import, Some(&export), tariff, cal, true)
}

/// The standard set of comparisons over `w`, plus other tariffs and battery sizes.
pub fn compare(
    site: &Site,
    store: &Store,
    tariff: &Tariff,
    w: Interval,
    other_tariffs: &[(String, Tariff)],
    batteries: &[(f64, f64)],
) -> Vec<Comparison> {
    let cal = Calendar::named(&site.timezone).unwrap_or_else(|_| Calendar::utc());
    let spot = store.prices("spot", w).unwrap_or_default();
    let supplier = store.prices("supplier", w).unwrap_or_default();
    let r = Recorded::load(site, store, w);
    let mut out = vec![
        Comparison {
            label: "actual".into(),
            cost: cost(&r.actual(), w, tariff, &cal, &spot, &supplier),
        },
        Comparison {
            label: "without battery".into(),
            cost: cost(&r.without_battery(), w, tariff, &cal, &spot, &supplier),
        },
        Comparison {
            label: "without PV and battery".into(),
            cost: cost(&r.without_pv_and_battery(), w, tariff, &cal, &spot, &supplier),
        },
    ];
    for (name, t) in other_tariffs {
        out.push(Comparison {
            label: format!("tariff: {name}"),
            cost: cost(&r.actual(), w, t, &cal, &spot, &supplier),
        });
    }
    for (cap, p) in batteries {
        out.push(Comparison {
            label: format!("battery {:.1} kWh / {:.1} kW", cap / 1000.0, p / 1000.0),
            cost: cost(&r.with_battery(*cap, *p), w, tariff, &cal, &spot, &supplier),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_whatif_reduces_import() {
        let w = Interval::starting(
            "2026-06-21T00:00:00Z".parse().unwrap(),
            Duration::from_secs(86_400),
        );
        // Night load 500 W, midday surplus 3 kW, no battery.
        let grid: Vec<f64> = (0..96)
            .map(|i| if (40..64).contains(&i) { -3000.0 } else { 500.0 })
            .collect();
        let r = Recorded {
            window: w,
            grid: grid.clone(),
            pv: vec![0.0; 96],
            battery: vec![0.0; 96],
        };
        let imp = |f: &[Flow]| f.iter().map(|x| x.import.as_wh()).sum::<f64>();
        let before = imp(&r.actual());
        let after = imp(&r.with_battery(10_000.0, 5000.0));
        assert!(after < before * 0.6, "{before} → {after}");
        assert!((imp(&r.without_battery()) - before).abs() < 1e-6);
    }
}
