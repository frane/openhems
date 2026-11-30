//! Learning the house (requirements R-6.4): the heat demand of each heat pump's building as
//! a function of outdoor temperature, from its recorded power and the outdoor temperature.

use std::time::Duration;

use jiff::Timestamp;
use openhems_forecast::heat::{HeatModel, daily_pairs};
use openhems_model::{Asset, AssetId, Channel, TempRole};
use openhems_planner::build::cop_at;
use openhems_store::Store;
use openhems_units::{Calendar, Energy, Interval, Temperature, interval};

/// Pseudo-asset under which the forecast's outdoor temperature is recorded when no device
/// measures it.
pub const WEATHER: &str = "_weather";

const HOUR: Duration = Duration::from_secs(3600);

fn hourly(store: &Store, asset: &AssetId, ch: Channel, w: Interval) -> Vec<(Interval, f64)> {
    let n = (w.duration().as_secs() / 3600) as usize;
    store
        .series(asset, ch, w, n)
        .unwrap_or_default()
        .into_iter()
        .map(|p| (Interval::starting(interval::floor(p.at, HOUR), HOUR), p.value))
        .collect()
}

/// Fits the heat model of a heat pump from the last `days` days: electrical power times the
/// COP at the hour's outdoor temperature gives the delivered heat.
pub fn heat_model(store: &Store, cal: &Calendar, a: &Asset, now: Timestamp, days: u64) -> Option<HeatModel> {
    let hp = a.heat_pump()?;
    let w = Interval::new(
        interval::sub(interval::floor(now, HOUR), Duration::from_secs(days * 86_400)),
        interval::floor(now, HOUR),
    );
    let mut outdoor = hourly(store, &a.id, Channel::Temperature(TempRole::Outdoor), w);
    if outdoor.len() < 24 * 7 {
        outdoor = hourly(
            store,
            &AssetId::new(WEATHER),
            Channel::Temperature(TempRole::Outdoor),
            w,
        );
    }
    let temp: std::collections::BTreeMap<i64, f64> =
        outdoor.iter().map(|(i, t)| (i.start.as_second(), *t)).collect();
    let heat: Vec<(Interval, Energy)> = hourly(store, &a.id, Channel::Power, w)
        .into_iter()
        .filter_map(|(i, p)| {
            let t = *temp.get(&i.start.as_second())?;
            let flow = hp
                .heating
                .as_ref()
                .map_or(35.0, |c| c.flow_for(Temperature::celsius(t)).c());
            Some((i, Energy::wh(p.max(0.0) * cop_at(&hp.cop_points, t, flow))))
        })
        .collect();
    let temps: Vec<(Interval, Temperature)> = outdoor
        .into_iter()
        .map(|(i, t)| (i, Temperature::celsius(t)))
        .collect();
    let pairs = daily_pairs(cal, &heat, &temps);
    let mut m = HeatModel::fit(&pairs).ok()?;
    // Hot water is planned separately; the space-heating demand is the temperature part.
    if hp.hot_water.is_some() {
        m.base_per_day = Energy::wh(0.0);
    }
    (m.r2 > 0.3 && m.per_kelvin_day.as_kwh() > 0.0).then_some(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_model::{AssetKind, AssetParams, CopPoint, HeatPumpParams};
    use openhems_units::{Power, Quality};

    #[test]
    fn learns_from_history() {
        let dir = std::env::temp_dir().join(format!("openhems-learn-{}", std::process::id()));
        let _ = std::fs::remove_file(&dir);
        let store = Store::open(&dir).unwrap();
        let cal = Calendar::named("Europe/Berlin").unwrap();
        let mut a = Asset::new("hp", "Heat pump", AssetKind::HeatPump);
        a.params = AssetParams::HeatPump(HeatPumpParams {
            rated_power: Power::watts(3000.0),
            min_modulation: 0.3,
            cop_points: vec![CopPoint {
                outdoor: Temperature::celsius(2.0),
                flow: Temperature::celsius(35.0),
                cop: 3.0,
            }],
            min_run: Duration::from_secs(1200),
            min_pause: Duration::from_secs(900),
            max_starts_per_hour: 3,
            heating: None,
            hot_water: None,
        });
        let now: Timestamp = "2026-02-01T00:00:00Z".parse().unwrap();
        let start = interval::sub(now, Duration::from_secs(30 * 86_400));
        let mut rows = Vec::new();
        // 30 days; daily mean outdoor temperature from −5 to 19 °C; heat 250 W/K below 16 °C.
        for d in 0..30i64 {
            let t = -5.0 + (d % 25) as f64;
            for h in 0..24i64 {
                for q in 0..4i64 {
                    let at =
                        Timestamp::from_second(start.as_second() + d * 86_400 + h * 3600 + q * 900).unwrap();
                    let heat_w = (16.0 - t).max(0.0) * 250.0;
                    rows.push((a.id.clone(), Channel::Power, at, heat_w / 3.0, Quality::Measured));
                    rows.push((
                        AssetId::new(WEATHER),
                        Channel::Temperature(TempRole::Outdoor),
                        at,
                        t,
                        Quality::Estimated,
                    ));
                }
            }
        }
        store.insert_samples(&rows).unwrap();
        store.recompute(Interval::new(start, now)).unwrap();
        let m = heat_model(&store, &cal, &a, now, 60).expect("model");
        assert!((m.balance_point.c() - 16.0).abs() <= 1.0, "{m:?}");
        assert!((m.per_kelvin_day.as_kwh() - 6.0).abs() < 1.0, "{m:?}");
        let _ = std::fs::remove_file(&dir);
    }
}

/// What the recorded data says about a battery: usable capacity (Wh) from energy moved per
/// SoC point, and round-trip efficiency from energy in vs. out between equal SoC levels.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BatteryFacts {
    pub capacity_wh: Option<f64>,
    pub round_trip: Option<f64>,
}

/// Learns from (time, power W positive = charging, SoC fraction) samples at a fixed step.
pub fn battery_facts(samples: &[(Timestamp, f64, f64)], step_h: f64) -> BatteryFacts {
    // Capacity: over runs where the SoC moves in one direction by at least 30 points.
    let mut caps = Vec::new();
    let mut i = 0;
    while i + 1 < samples.len() {
        let dir = (samples[i + 1].2 - samples[i].2).signum();
        if dir == 0.0 {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let mut e = 0.0;
        while j < samples.len() && (samples[j].2 - samples[j - 1].2).signum() == dir {
            e += samples[j].1 * step_h;
            j += 1;
        }
        let dsoc = samples[j - 1].2 - samples[i].2;
        if dsoc.abs() >= 0.3 && e.signum() == dsoc.signum() {
            caps.push(e / dsoc);
        }
        i = j.max(i + 1);
    }
    caps.sort_by(f64::total_cmp);
    let capacity_wh = (!caps.is_empty()).then(|| caps[caps.len() / 2].abs());
    // Round trip: from one SoC level back to the same level, out / in.
    let (mut ein, mut eout) = (0.0, 0.0);
    let start = samples.first().map(|s| s.2);
    let mut cycles = (0.0, 0.0);
    for s in samples {
        if s.1 > 0.0 {
            ein += s.1 * step_h;
        } else {
            eout -= s.1 * step_h;
        }
        if start.is_some_and(|x| (s.2 - x).abs() < 0.01) && ein > 1000.0 && eout > 1000.0 {
            cycles.0 += ein;
            cycles.1 += eout;
            ein = 0.0;
            eout = 0.0;
        }
    }
    let round_trip = (cycles.0 > 5000.0).then(|| (cycles.1 / cycles.0).clamp(0.5, 1.0));
    BatteryFacts {
        capacity_wh,
        round_trip,
    }
}

#[cfg(test)]
mod battery_tests {
    use super::*;

    #[test]
    fn learns_capacity_and_efficiency() {
        // 8 kWh usable, 90 % round trip: charge 10 h at 889 W (to 100 %), discharge
        // 8 h at -900 W (back to 10 %), twice.
        let t0 = 1_796_032_800i64;
        let mut v = Vec::new();
        let mut soc: f64 = 0.1;
        let mut t = t0;
        for _ in 0..2 {
            for _ in 0..10 {
                let p: f64 = 8000.0 / 10.0 / 0.9; // 800 Wh stored per hour at 90 %
                soc += p * 0.9 / 8000.0;
                v.push((Timestamp::from_second(t).unwrap(), p, soc.min(1.0)));
                t += 3600;
            }
            for _ in 0..8 {
                let p = -900.0;
                soc -= 900.0 / 8000.0;
                v.push((Timestamp::from_second(t).unwrap(), p, soc.max(0.1)));
                t += 3600;
            }
        }
        let f = battery_facts(&v, 1.0);
        let c = f.capacity_wh.expect("capacity");
        assert!((c - 8000.0).abs() < 1500.0, "{c}");
        let rt = f.round_trip.expect("round trip");
        assert!(rt > 0.75 && rt < 0.95, "{rt}");
    }
}
