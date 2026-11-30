//! Diagnostics from recorded data (requirements R-16.4): findings with evidence and a
//! suggested action.

use std::time::Duration;

use jiff::Timestamp;
use openhems_model::{AssetKind, Channel, Site};
use openhems_store::Store;
use openhems_units::{Interval, interval};

pub use openhems_api::Finding;

/// Starts of a device from its power samples (off below 5 % of its maximum).
pub fn starts(power: &[(Timestamp, f64)]) -> Vec<Timestamp> {
    let max = power.iter().map(|p| p.1).fold(0.0, f64::max);
    if max <= 0.0 {
        return Vec::new();
    }
    let on = |w: f64| w > 0.05 * max.max(200.0);
    power
        .windows(2)
        .filter(|w| !on(w[0].1) && on(w[1].1))
        .map(|w| w[1].0)
        .collect()
}

/// Short cycling: more than `max_per_hour` starts in any hour, or most runs shorter than
/// `min_run`.
pub fn short_cycling(power: &[(Timestamp, f64)], max_per_hour: usize, min_run: Duration) -> Option<String> {
    let s = starts(power);
    let worst = s
        .iter()
        .map(|t| {
            s.iter()
                .filter(|u| u.as_second() >= t.as_second() && u.as_second() < t.as_second() + 3600)
                .count()
        })
        .max()
        .unwrap_or(0);
    // Run lengths.
    let max = power.iter().map(|p| p.1).fold(0.0, f64::max).max(200.0);
    let mut runs = Vec::new();
    let mut start: Option<Timestamp> = None;
    for p in power {
        let on = p.1 > 0.05 * max;
        match (on, start) {
            (true, None) => start = Some(p.0),
            (false, Some(s0)) => {
                runs.push(p.0.as_second() - s0.as_second());
                start = None;
            }
            _ => {}
        }
    }
    let short = runs.iter().filter(|r| (**r as u64) < min_run.as_secs()).count();
    if worst > max_per_hour {
        Some(format!("{worst} starts within one hour"))
    } else if runs.len() >= 6 && short * 2 > runs.len() {
        Some(format!(
            "{short} of {} runs shorter than {} min",
            runs.len(),
            min_run.as_secs() / 60
        ))
    } else {
        None
    }
}

pub fn run(site: &Site, store: &Store, now: Timestamp) -> Vec<Finding> {
    let mut out = Vec::new();
    let day = Interval::new(interval::sub(now, Duration::from_secs(86_400)), now);
    for a in &site.assets {
        let series: Vec<(Timestamp, f64)> = store
            .series(&a.id, Channel::Power, day, 5000)
            .unwrap_or_default()
            .into_iter()
            .map(|p| (p.at, p.value))
            .collect();
        match a.kind {
            AssetKind::HeatPump => {
                let (max_starts, min_run) = a.heat_pump().map_or((3, Duration::from_secs(600)), |h| {
                    (usize::from(h.max_starts_per_hour), h.min_run)
                });
                if let Some(ev) = short_cycling(&series, max_starts, min_run) {
                    out.push(Finding {
                        asset: a.id.to_string(),
                        code: "short_cycling".into(),
                        evidence: ev,
                        action: "Check the heating curve, the hysteresis and the minimum run time; a buffer or lower flow temperature often helps.".into(),
                    });
                }
            }
            AssetKind::Pv
                if series.iter().filter(|(_, w)| *w > 500.0).count() > series.len() / 4
                    && series.len() > 20 =>
            {
                // Production reads positive: the sign convention is the other way round.
                out.push(Finding {
                    asset: a.id.to_string(),
                    code: "pv_sign".into(),
                    evidence: "PV power reads positive (consumption) most of the day".into(),
                    action: "Set `negate = true` for the PV power in the device profile, or check the meter direction.".into(),
                });
            }
            AssetKind::Pv => {
                if let Ok(Some(cal)) = store.get::<openhems_forecast::pv::Calibration>("pv_calibration") {
                    let learned: Vec<f64> = cal
                        .factors
                        .iter()
                        .zip(cal.samples)
                        .filter(|(_, n)| *n >= 20)
                        .map(|(f, _)| *f)
                        .collect();
                    if !learned.is_empty() {
                        let mean = learned.iter().sum::<f64>() / learned.len() as f64;
                        if mean < 0.75 {
                            out.push(Finding {
                                asset: a.id.to_string(),
                                code: "pv_underperformance".into(),
                                evidence: format!("produces {:.0} % of the modelled output", mean * 100.0),
                                action: "Check orientation and peak power in the configuration, shading, soiling and the inverter's errors.".into(),
                            });
                        }
                    }
                }
            }
            AssetKind::Battery => {
                let month = Interval::new(interval::sub(now, Duration::from_secs(30 * 86_400)), now);
                let n = 30 * 24;
                let p = store.series(&a.id, Channel::Power, month, n).unwrap_or_default();
                let soc: std::collections::BTreeMap<i64, f64> = store
                    .series(&a.id, Channel::Soc, month, n)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|x| (x.at.as_second(), x.value))
                    .collect();
                let samples: Vec<(Timestamp, f64, f64)> = p
                    .into_iter()
                    .filter_map(|x| soc.get(&x.at.as_second()).map(|s| (x.at, x.value, *s)))
                    .collect();
                let facts = crate::learn::battery_facts(&samples, 1.0);
                let _ = store.put(&format!("battery_facts:{}", a.id), &facts, now);
                if let (Some(c), Some(b)) = (facts.capacity_wh, a.battery()) {
                    let rated = b.capacity.as_wh();
                    if rated > 0.0 && c < 0.8 * rated {
                        out.push(Finding {
                            asset: a.id.to_string(),
                            code: "battery_capacity_low".into(),
                            evidence: format!("{:.1} kWh usable of {:.1} kWh rated", c / 1000.0, rated / 1000.0),
                            action: "Check the battery's state of health and its SoC limits; a capacity test by the installer settles it.".into(),
                        });
                    }
                }
                if let Some(rt) = facts.round_trip
                    && rt < 0.8
                {
                    out.push(Finding {
                        asset: a.id.to_string(),
                        code: "battery_efficiency_low".into(),
                        evidence: format!("{:.0} % round trip", rt * 100.0),
                        action: "High standby consumption or frequent small cycles; check the inverter's standby settings.".into(),
                    });
                }
            }
            _ => {}
        }
    }
    // Writes the devices did not follow.
    if let Ok(d) = store.decisions(day, None, 10_000) {
        let mut failed: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
        for x in d {
            let e = failed.entry(x.command.asset.to_string()).or_default();
            e.1 += 1;
            if x.outcome.as_ref().is_some_and(|o| {
                !o.is_applied() && !matches!(o, openhems_model::ApplyOutcome::Skipped { .. })
            }) {
                e.0 += 1;
            }
        }
        for (asset, (bad, all)) in failed {
            if all >= 10 && bad * 5 > all {
                out.push(Finding {
                    asset,
                    code: "writes_not_followed".into(),
                    evidence: format!("{bad} of {all} writes in 24 h failed or were ignored"),
                    action: "Check the device's remote-control setting, its firmware and the connection."
                        .into(),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_short_cycling() {
        let t0 = 1_796_032_800i64;
        // On for 3 min, off for 7 min, for two hours.
        let pts: Vec<(Timestamp, f64)> = (0..720)
            .map(|i| {
                (
                    Timestamp::from_second(t0 + i * 10).unwrap(),
                    if (i % 60) < 18 { 2500.0 } else { 0.0 },
                )
            })
            .collect();
        let r = short_cycling(&pts, 3, Duration::from_secs(600));
        assert!(r.is_some(), "{r:?}");
        let steady: Vec<(Timestamp, f64)> = (0..720)
            .map(|i| (Timestamp::from_second(t0 + i * 10).unwrap(), 2500.0))
            .collect();
        assert!(short_cycling(&steady, 3, Duration::from_secs(600)).is_none());
    }
}
