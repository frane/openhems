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
