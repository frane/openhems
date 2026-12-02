//! The public demo: the past 30 days of a fresh house, and what visitors can make happen.
//!
//! History: the simulated house runs through the last month with a simple routine (the car
//! leaves on weekday mornings and charges at night, the battery covers the house, the heat
//! pump keeps the hot water warm, the sky changes daily), so statistics, costs and savings
//! show a month of use from the first visit.
//!
//! Scenarios: clouds or sun from now on, a price spike, a heat pump that stops answering.
//! openHEMS reacts to them as it would at home.

use openhems_api::Scenario;
use openhems_model::TempRole;
use openhems_sim::SimKind;
use openhems_units::Price;

use super::*;

const DAYS: i64 = 30;
const STEP_S: i64 = 60;
const BUCKET_S: i64 = 900;
/// What a price spike adds, per kWh.
const SPIKE: f64 = 0.45;
const SPIKE_KEY: &str = "demo_price_spike";

/// Adds a visitor's price spike to fetched market prices, so it stays when prices refresh.
pub(super) fn with_spike(store: &Store, c: PriceCurve) -> PriceCurve {
    if !openhems_api::demo_mode() {
        return c;
    }
    let Some(spike) = store.get::<Interval>(SPIKE_KEY).ok().flatten() else {
        return c;
    };
    PriceCurve::new(
        c.points()
            .iter()
            .cloned()
            .map(|mut p| {
                if spike.contains(p.interval.start) {
                    p.price = Price::per_kwh(p.price.as_per_kwh() + SPIKE);
                }
                p
            })
            .collect(),
    )
}

/// A number in [0, 1) that stays the same for a day.
fn noise(day: i64, salt: u64) -> f64 {
    let mut x = (day as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ salt.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 31;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 29;
    (x >> 11) as f64 / (1u64 << 53) as f64
}

#[derive(Default)]
struct Sums {
    n: f64,
    grid: f64,
    pv: f64,
    battery: f64,
    ev: f64,
    hp: f64,
    import: f64,
    export: f64,
    charge: f64,
    discharge: f64,
}

impl Core {
    fn sim_asset(&self, kind: SimKind, key: &str) -> Option<AssetId> {
        self.cfg
            .devices
            .iter()
            .filter(|d| matches!(&d.driver, DeviceDriver::Sim { sim } if *sim == kind))
            .find_map(|d| self.asset_for(&d.id, key))
    }

    /// Fills an empty store with the simulated house's last 30 days and hands the end
    /// state (battery, car, hot water) to the live house.
    pub(super) fn seed_history(&mut self, live: &openhems_sim::World) {
        let pv_series = AssetId::new(openhems_api::BALANCE_PV);
        if self
            .store
            .latest(&pv_series, Channel::Power)
            .ok()
            .flatten()
            .is_some()
        {
            return;
        }
        let now = self.clock.now();
        let today = self.cal.date(now);
        let Ok(first) = today.checked_sub(jiff::Span::new().days(DAYS)) else {
            return;
        };
        let start = self.cal.day_start(first);
        let sim = openhems_tariff::providers::simulation::Simulation::new(&self.site.timezone);
        if let Ok(c) = sim.days(first, today) {
            let _ = self.store.save_prices("spot", &c);
        }

        let grid = self.sim_asset(SimKind::Inverter, "grid");
        let pv = self.sim_asset(SimKind::Inverter, "pv");
        let battery = self.sim_asset(SimKind::Inverter, "battery");
        let charger = self.sim_asset(SimKind::Charger, "charger");
        let vehicle = self.sim_asset(SimKind::Charger, "vehicle");
        let heat_pump = self.sim_asset(SimKind::HeatPump, "heat_pump");

        let world = openhems_sim::World::new(self.cfg.simulation.clone().unwrap_or_default());
        world.with(|s| s.now = Some(start));
        let mut rows: Vec<(AssetId, Channel, Timestamp, f64, Quality)> = Vec::new();
        let mut sums = Sums::default();
        let mut bucket = start;
        let mut t = start;
        while t < now {
            let local = self.cal.zoned(t);
            let hour = f64::from(local.hour()) + f64::from(local.minute()) / 60.0;
            let day = t.as_second().div_euclid(86_400);
            let workday = local.weekday().to_monday_one_offset() <= 5;
            let away = workday && (7.5..17.5).contains(&hour);
            world.with(|s| {
                s.cfg.clouds = 0.1 + 0.85 * noise(day, 1);
                if s.ev_connected && away {
                    s.ev_connected = false;
                }
                if !s.ev_connected && !away {
                    // Back from a day's driving.
                    s.ev_connected = true;
                    s.ev_soc = (s.ev_soc - 0.06 - 0.12 * noise(day, 2)).max(0.15);
                }
                // Charged in the cheap night hours up to 80 %.
                let night = (1.0..5.0).contains(&hour);
                s.ev_current = if s.ev_connected && night && s.ev_soc < 0.8 {
                    16.0
                } else {
                    0.0
                };
            });
            world.advance(t);
            let (g, p, b, ev, hp) = world.with(|s| (s.grid_w, s.pv_w, s.battery_w, s.ev_w, s.hp_w));
            sums.n += 1.0;
            sums.grid += g;
            sums.pv += p;
            sums.battery += b;
            sums.ev += ev;
            sums.hp += hp;
            sums.import += g.max(0.0);
            sums.export += (-g).max(0.0);
            sums.charge += b.max(0.0);
            sums.discharge += (-b).max(0.0);
            t = Timestamp::from_second(t.as_second() + STEP_S).unwrap_or(now);
            if t.as_second() - bucket.as_second() >= BUCKET_S || t >= now {
                let n = sums.n.max(1.0);
                let avg = |x: f64| x / n;
                let used = avg(sums.grid + sums.pv - sums.battery).max(0.0);
                let (soc, ev_soc, tank) = world.with(|s| (s.battery_soc, s.ev_soc, s.tank_temp));
                let mut put = |id: Option<&AssetId>, ch: Channel, v: f64| {
                    if let Some(id) = id {
                        rows.push((id.clone(), ch, bucket, v, Quality::Measured));
                    }
                };
                put(grid.as_ref(), Channel::Power, avg(sums.grid));
                put(pv.as_ref(), Channel::Power, -avg(sums.pv));
                put(battery.as_ref(), Channel::Power, avg(sums.battery));
                put(battery.as_ref(), Channel::Soc, soc);
                put(charger.as_ref(), Channel::Power, avg(sums.ev));
                put(vehicle.as_ref(), Channel::Soc, ev_soc);
                put(heat_pump.as_ref(), Channel::Power, avg(sums.hp));
                put(heat_pump.as_ref(), Channel::Temperature(TempRole::HotWater), tank);
                let synthetic = [
                    ("_house", (used - avg(sums.ev) - avg(sums.hp)).max(0.0)),
                    (openhems_api::BALANCE_PV, avg(sums.pv)),
                    (openhems_api::BALANCE_CONSUMPTION, used),
                    (openhems_api::BALANCE_IMPORT, avg(sums.import)),
                    (openhems_api::BALANCE_EXPORT, avg(sums.export)),
                    (openhems_api::BALANCE_CHARGE, avg(sums.charge)),
                    (openhems_api::BALANCE_DISCHARGE, avg(sums.discharge)),
                ];
                for (id, v) in synthetic {
                    rows.push((AssetId::new(id), Channel::Power, bucket, v, Quality::Estimated));
                }
                sums = Sums::default();
                bucket = t;
            }
        }
        if let Err(e) = self.store.insert_samples(&rows) {
            tracing::warn!("demo history: {e}");
            return;
        }
        let _ = self.store.recompute(Interval::new(start, now));

        // What each past day cost, as the live house records it for today.
        let mut d = first;
        while d < today {
            let day = self.cal.day_of(d);
            let (import, export) = self.compute_curves(day);
            let c = openhems_tariff::summarize(
                &self.flows(day),
                day,
                &import,
                Some(&export),
                &self.cfg.tariff,
                &self.cal,
                true,
            );
            let _ = self.store.put(&format!("cost:{d}"), &c, day.end);
            let Ok(next) = d.tomorrow() else { break };
            d = next;
        }

        // The live house goes on from where the history ends.
        let (soc, ev_soc, tank) = world.with(|s| (s.battery_soc, s.ev_soc, s.tank_temp));
        live.with(|s| {
            s.battery_soc = soc;
            s.ev_soc = ev_soc.min(0.7);
            s.tank_temp = tank;
        });
        tracing::info!(rows = rows.len(), "demo history: {DAYS} days");
    }
}

impl Core {
    /// Makes a visitor's scenario happen in the simulated house; the planner reacts.
    pub(super) fn scenario(&mut self, sc: Scenario, now: Timestamp) {
        let world = self.spawner.world.clone();
        match sc {
            Scenario::Clouds | Scenario::Sun => {
                let clouds = if sc == Scenario::Clouds { 0.95 } else { 0.05 };
                world.with(|s| s.cfg.clouds = clouds);
                self.weather = Some(world.weather(now, 48));
            }
            Scenario::PriceSpike => {
                let hour = now.as_second() - now.as_second().rem_euclid(3600) + 3600;
                let start = Timestamp::from_second(hour).unwrap_or(now);
                let spike = Interval::new(start, interval::add(start, Duration::from_secs(3 * 3600)));
                let _ = self.store.put(SPIKE_KEY, &spike, now);
                let prices = self.store.prices("spot", spike).unwrap_or_default();
                let _ = self.store.save_prices("spot", &with_spike(&self.store, prices));
                self.curves = None;
            }
            Scenario::HeatPumpDown => {
                let until = interval::add(now, Duration::from_secs(600));
                world.with(|s| s.heat_pump_down_until = Some(until));
            }
        }
        tracing::info!(?sc, "demo scenario");
        self.replan = true;
    }
}
