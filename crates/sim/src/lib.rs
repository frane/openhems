//! A simulated household for development, demos and scenario tests.
//!
//! One [`World`] holds the physics (sun, house load, battery, vehicle, hot-water tank,
//! switchable loads); simulated drivers expose it through the normal driver contract, so
//! the whole stack — drivers, controller, planner — runs unchanged. The world advances
//! lazily to the time of each poll, so it works with real and with virtual clocks.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{
    AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome,
};
use openhems_model::{
    ApplyOutcome, AssetKind, Capability, Channel, Control, Direction, Phase, SgReady, TempRole, Value,
};
use openhems_units::{Current, Energy, Power, Soc, Temperature};
use serde::{Deserialize, Serialize};

mod stand_in;
pub use stand_in::{Extra, Slot, StandIn, stand_in};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorldConfig {
    pub latitude: f64,
    pub longitude: f64,
    pub pv_peak_w: f64,
    /// 0 = clear sky, 1 = overcast.
    pub clouds: f64,
    pub base_load_w: f64,
    pub battery_wh: f64,
    pub battery_max_w: f64,
    pub battery_soc: f64,
    pub ev_capacity_wh: f64,
    pub ev_soc: f64,
    pub ev_connected: bool,
    pub tank_litres: f64,
    pub tank_temp: f64,
    pub heat_pump_w: f64,
    pub outdoor: f64,
    /// A lived-in house: appliances, passing clouds, a daily temperature curve, space
    /// heating and car trips. Off, every value follows the plain model above.
    #[serde(default)]
    pub realistic: bool,
    /// Makes each realistic house its own: when its people cook, wash and drive.
    #[serde(default)]
    pub seed: u64,
    /// Heat the building loses per kelvin between inside and outside, W/K.
    #[serde(default = "default_heat_loss")]
    pub heat_loss_w_per_k: f64,
}

fn default_heat_loss() -> f64 {
    170.0
}

impl Default for WorldConfig {
    fn default() -> Self {
        Self {
            latitude: 52.5,
            longitude: 13.4,
            pv_peak_w: 10_000.0,
            clouds: 0.2,
            base_load_w: 400.0,
            battery_wh: 10_000.0,
            battery_max_w: 5000.0,
            battery_soc: 0.5,
            ev_capacity_wh: 60_000.0,
            ev_soc: 0.4,
            ev_connected: true,
            tank_litres: 300.0,
            tank_temp: 48.0,
            heat_pump_w: 2500.0,
            outdoor: 5.0,
            realistic: false,
            seed: 0,
            heat_loss_w_per_k: default_heat_loss(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum BatteryMode {
    SelfConsumption,
    Setpoint(f64),
}

#[derive(Debug)]
pub struct WorldState {
    pub cfg: WorldConfig,
    pub now: Option<Timestamp>,
    pub battery_soc: f64,
    pub battery_mode: BatteryMode,
    pub battery_discharge_limit: f64,
    pub battery_charge_limit: f64,
    pub battery_w: f64,
    pub pv_limit: f64,
    pub pv_w: f64,
    pub ev_connected: bool,
    pub ev_soc: f64,
    pub ev_current: f64,
    pub ev_phases: u8,
    pub ev_w: f64,
    pub ev_energy_wh: f64,
    pub sg: SgReady,
    pub hp_w: f64,
    /// The heat pump runs for hot water rather than for the rooms.
    pub hp_hot_water: bool,
    /// Clouds a visitor of the demo asked for; replaces the day's own sky.
    pub clouds_override: Option<f64>,
    /// Everything the house uses besides the controlled devices, W.
    pub house_w: f64,
    pub tank_temp: f64,
    pub hot_water_setpoint: f64,
    /// The heat pump does not answer until then (demo).
    pub heat_pump_down_until: Option<Timestamp>,
    pub relays: [bool; 4],
    pub relay_w: [f64; 4],
    pub grid_w: f64,
    pub import_wh: f64,
    pub export_wh: f64,
    pub writes: Vec<String>,
    /// Which device and asset key stands for each part of the house (first claim wins).
    pub owners: Vec<(AssetKind, String, String, u64)>,
    /// Which device and asset key switches each relay.
    pub relay_owners: [Option<(String, String, u64)>; 4],
    /// Equipment beyond the house's own: a second wallbox, more panels, another battery.
    pub extras: Vec<Extra>,
    pub next_token: u64,
}

#[derive(Clone)]
pub struct World {
    inner: Arc<Mutex<WorldState>>,
}

impl World {
    pub fn new(cfg: WorldConfig) -> Self {
        let s = WorldState {
            battery_soc: cfg.battery_soc,
            battery_mode: BatteryMode::SelfConsumption,
            battery_discharge_limit: cfg.battery_max_w,
            battery_charge_limit: cfg.battery_max_w,
            battery_w: 0.0,
            pv_limit: f64::INFINITY,
            pv_w: 0.0,
            ev_connected: cfg.ev_connected,
            ev_soc: cfg.ev_soc,
            ev_current: 16.0,
            ev_phases: 3,
            ev_w: 0.0,
            ev_energy_wh: 0.0,
            sg: SgReady::Normal,
            hp_w: 0.0,
            hp_hot_water: false,
            clouds_override: None,
            house_w: 0.0,
            tank_temp: cfg.tank_temp,
            hot_water_setpoint: 48.0,
            heat_pump_down_until: None,
            relays: [false; 4],
            relay_w: [800.0, 2000.0, 1500.0, 600.0],
            grid_w: 0.0,
            import_wh: 0.0,
            export_wh: 0.0,
            writes: Vec::new(),
            owners: Vec::new(),
            relay_owners: [None, None, None, None],
            extras: Vec::new(),
            next_token: 1,
            now: None,
            cfg,
        };
        Self {
            inner: Arc::new(Mutex::new(s)),
        }
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut WorldState) -> R) -> R {
        f(&mut self.inner.lock().unwrap())
    }

    /// The simulated weather ahead, hourly, as a weather forecast — what the household's sky
    /// will do, so the planner of a simulation sees the same sun as the simulated roof.
    pub fn weather(&self, from: Timestamp, hours: u32) -> openhems_forecast::weather::WeatherForecast {
        let s = self.inner.lock().unwrap();
        let start =
            Timestamp::from_second(from.as_second() - from.as_second().rem_euclid(3600)).unwrap_or(from);
        let points = (0..hours)
            .map(|h| {
                let a = openhems_units::interval::add(
                    start,
                    core::time::Duration::from_secs(u64::from(h) * 3600),
                );
                let b = openhems_units::interval::add(a, core::time::Duration::from_secs(3600));
                // Mean of the hour from four samples.
                let ghi = (0..4)
                    .map(|q| {
                        let t =
                            openhems_units::interval::add(a, core::time::Duration::from_secs(450 + q * 900));
                        Self::ghi(&s, t)
                    })
                    .sum::<f64>()
                    / 4.0;
                openhems_forecast::weather::WeatherPoint {
                    interval: openhems_units::Interval::new(a, b),
                    ghi,
                    dni: None,
                    dhi: None,
                    temperature: openhems_units::Temperature::celsius(life::outdoor(&s, a)),
                    cloud_cover: Some(life::clouds(&s, a, true)),
                    wind: None,
                }
            })
            .collect();
        openhems_forecast::weather::WeatherForecast {
            source: "simulation".into(),
            issued: from,
            points,
        }
    }

    /// Irradiance on the ground, W/m². `forecast` leaves out the passing clouds a forecast
    /// cannot know about.
    fn ghi_at(s: &WorldState, t: Timestamp, forecast: bool) -> f64 {
        let sun = openhems_forecast::sun::position(t, s.cfg.latitude, s.cfg.longitude);
        if !sun.is_up() {
            return 0.0;
        }
        let ghi_clear = 1000.0 * (sun.elevation().to_radians().sin()).max(0.0).powf(1.15);
        ghi_clear * (1.0 - 0.75 * life::clouds(s, t, forecast))
    }

    fn ghi(s: &WorldState, t: Timestamp) -> f64 {
        Self::ghi_at(s, t, true)
    }

    /// PV power from the sky reduced by clouds.
    fn pv_available(s: &WorldState, t: Timestamp) -> f64 {
        Self::pv_for(s, t, s.cfg.pv_peak_w)
    }

    /// What an array of `peak` W facing south at 30° makes now.
    pub(crate) fn pv_for(s: &WorldState, t: Timestamp, peak: f64) -> f64 {
        let sun = openhems_forecast::sun::position(t, s.cfg.latitude, s.cfg.longitude);
        if !sun.is_up() {
            return 0.0;
        }
        let ghi = Self::ghi_at(s, t, false);
        let irr = openhems_forecast::sun::decompose(ghi, &sun);
        let poa = openhems_forecast::sun::plane_of_array(&irr, &sun, 30.0, 180.0, 0.2);
        (peak * poa / 1000.0 * 0.86).max(0.0)
    }

    fn base_load(s: &WorldState, t: Timestamp) -> f64 {
        if s.cfg.realistic {
            return life::house(s.cfg.seed, s.cfg.longitude, t);
        }
        let h = (t.as_second().rem_euclid(86_400) as f64 / 3600.0 + s.cfg.longitude / 15.0).rem_euclid(24.0);
        let peak = if (6.5..8.5).contains(&h) || (18.0..21.0).contains(&h) {
            2.5
        } else {
            1.0
        };
        s.cfg.base_load_w * peak
    }

    /// Advances the physics to `now` in steps of at most 10 s.
    pub fn advance(&self, now: Timestamp) {
        let mut s = self.inner.lock().unwrap();
        let Some(mut t) = s.now else {
            s.now = Some(now);
            Self::settle(&mut s, now);
            return;
        };
        while t < now {
            let dt = (now.as_second() - t.as_second()).clamp(1, 10) as f64;
            t = openhems_units::interval::add(t, core::time::Duration::from_secs(dt as u64));
            if s.cfg.realistic {
                // The car comes and goes with its people.
                let away = life::car_away(s.cfg.seed, s.cfg.longitude, t);
                if away && s.ev_connected {
                    s.ev_connected = false;
                } else if !away && !s.ev_connected {
                    let trip = life::trip_kwh(s.cfg.seed, s.cfg.longitude, t) * 1000.0;
                    s.ev_soc = (s.ev_soc - trip / s.cfg.ev_capacity_wh.max(1.0)).max(0.08);
                    s.ev_connected = true;
                }
            }
            Self::settle(&mut s, t);
            let h = dt / 3600.0;
            // Battery
            let cap = s.cfg.battery_wh.max(1.0);
            let e = if s.battery_w >= 0.0 {
                s.battery_w * 0.95
            } else {
                s.battery_w / 0.95
            };
            s.battery_soc = (s.battery_soc + e * h / cap).clamp(0.0, 1.0);
            // Vehicle
            if s.ev_connected && s.ev_w > 0.0 {
                s.ev_soc = (s.ev_soc + s.ev_w * 0.9 * h / s.cfg.ev_capacity_wh).min(1.0);
                s.ev_energy_wh += s.ev_w * h;
            }
            // Tank: 1.163 Wh per litre and kelvin; COP 3; losses 1.5 W/K and what is tapped.
            let c = s.cfg.tank_litres * 1.163;
            let tapped = if s.cfg.realistic {
                life::hot_water_tap(s.cfg.seed, s.cfg.longitude, t)
            } else {
                100.0
            };
            let into_tank = if !s.cfg.realistic || s.hp_hot_water {
                s.hp_w * 3.0
            } else {
                0.0
            };
            let heat = into_tank - 1.5 * (s.tank_temp - 20.0) - tapped;
            s.tank_temp += heat * h / c;
            stand_in::advance_extras(&mut s, h);
            if s.grid_w > 0.0 {
                s.import_wh += s.grid_w * h;
            } else {
                s.export_wh -= s.grid_w * h;
            }
        }
        s.now = Some(now);
    }

    /// Outside temperature now, °C.
    pub fn outdoor(&self, t: Timestamp) -> f64 {
        let s = self.inner.lock().unwrap();
        life::outdoor(&s, t)
    }

    /// Recomputes powers for the instant `t`.
    fn settle(s: &mut WorldState, t: Timestamp) {
        s.pv_w = Self::pv_available(s, t).min(s.pv_limit);
        // Vehicle draws what the current allows until full.
        s.ev_w = if s.ev_connected && s.ev_current >= 6.0 && s.ev_soc < 1.0 {
            s.ev_current * 230.0 * f64::from(s.ev_phases)
        } else {
            0.0
        };
        // Heat pump follows SG-Ready and its own thermostat; hot water comes first.
        let (target, run) = match s.sg {
            SgReady::Blocked => (0.0, false),
            SgReady::Normal => (s.hot_water_setpoint, true),
            SgReady::Recommended => (s.hot_water_setpoint + 5.0, true),
            SgReady::Forced => (60.0, true),
        };
        let hyst = if s.hp_w > 0.0 && (s.hp_hot_water || !s.cfg.realistic) {
            0.0
        } else {
            3.0
        };
        let hot_water = run && s.tank_temp < target - hyst;
        s.hp_hot_water = hot_water;
        s.hp_w = if hot_water {
            s.cfg.heat_pump_w
        } else if run && s.cfg.realistic {
            // The rooms: the heat the building loses, at the heat pump's efficiency at this
            // outside temperature, modulating between 25 % and full power. A surplus signal
            // lets it store a little more heat in the floor.
            let out = life::outdoor(s, t);
            let loss = (s.cfg.heat_loss_w_per_k * (20.5 - out)).max(0.0);
            let cop = (3.4 + 0.09 * (out - 2.0)).clamp(2.2, 4.8);
            let boost = if matches!(s.sg, SgReady::Recommended | SgReady::Forced) {
                1.3
            } else {
                1.0
            };
            let wobble = 0.92 + 0.16 * life::smooth(s.cfg.seed ^ 0x51, t.as_second() as f64 / 420.0);
            let w = loss / cop * boost * wobble;
            if w < 120.0 {
                0.0
            } else {
                w.clamp(0.25 * s.cfg.heat_pump_w, s.cfg.heat_pump_w)
            }
        } else {
            0.0
        };
        let relays: f64 = s
            .relays
            .iter()
            .zip(s.relay_w)
            .filter(|(on, _)| **on)
            .map(|(_, w)| w)
            .sum();
        s.house_w = Self::base_load(s, t);
        let (extra_load, extra_pv) = stand_in::settle_extras(s, t);
        let load = s.house_w + s.ev_w + s.hp_w + relays + extra_load;
        let net = load - s.pv_w - extra_pv;
        let soc = s.battery_soc;
        let maxw = s.cfg.battery_max_w;
        s.battery_w = match s.battery_mode {
            BatteryMode::SelfConsumption => {
                if net < 0.0 {
                    (-net).min(maxw).min(s.battery_charge_limit).min(if soc >= 1.0 {
                        0.0
                    } else {
                        f64::INFINITY
                    })
                } else {
                    -(net.min(maxw).min(s.battery_discharge_limit).min(if soc <= 0.05 {
                        0.0
                    } else {
                        f64::INFINITY
                    }))
                }
            }
            BatteryMode::Setpoint(w) => {
                if (w > 0.0 && soc >= 1.0) || (w < 0.0 && soc <= 0.05) {
                    0.0
                } else {
                    w.clamp(-maxw, maxw)
                }
            }
        };
        s.grid_w = stand_in::extra_batteries(s, net + s.battery_w);
    }
}

/// How a lived-in house behaves. Everything here is a function of the house's seed and the
/// time, so the same house does the same thing however fast or slow it is run.
pub mod life {
    use jiff::Timestamp;

    use super::WorldState;

    /// A number in [0, 1) for a pair of integers and a salt.
    pub fn hash(seed: u64, a: i64, salt: u64) -> f64 {
        let mut x = seed
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add((a as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9))
            ^ salt.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 30;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 31;
        (x >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Smooth noise in [0, 1): random values at whole numbers of `x`, eased in between.
    pub fn smooth(seed: u64, x: f64) -> f64 {
        let i = x.floor();
        let f = x - i;
        let e = f * f * (3.0 - 2.0 * f);
        let a = hash(seed, i as i64, 1);
        let b = hash(seed, i as i64 + 1, 1);
        a + (b - a) * e
    }

    /// Local solar time: seconds since the epoch, shifted by the longitude.
    fn local(longitude: f64, t: Timestamp) -> i64 {
        t.as_second() + (longitude / 15.0 * 3600.0) as i64
    }

    fn day_and_hour(longitude: f64, t: Timestamp) -> (i64, f64, bool) {
        let l = local(longitude, t);
        let day = l.div_euclid(86_400);
        let hour = l.rem_euclid(86_400) as f64 / 3600.0;
        // 1 January 1970 was a Thursday.
        let weekend = (day + 3).rem_euclid(7) >= 5;
        (day, hour, weekend)
    }

    fn between(h: f64, from: f64, to: f64) -> bool {
        (from..to).contains(&h)
    }

    /// How busy the house is, 0 (asleep or out) to 1.
    fn presence(h: f64, weekend: bool) -> f64 {
        match h {
            h if h < 6.0 => 0.05,
            h if h < 6.5 => 0.3,
            h if h < 8.5 => 0.85,
            h if h < 16.5 => {
                if weekend {
                    0.6
                } else {
                    0.2
                }
            }
            h if h < 22.5 => 0.9,
            h if h < 23.5 => 0.4,
            _ => 0.08,
        }
    }

    /// Something that runs from `start` hours for `minutes` at `w` watts.
    fn on(h: f64, start: f64, minutes: f64, w: f64) -> f64 {
        if between(h, start, start + minutes / 60.0) {
            w
        } else {
            0.0
        }
    }

    /// Everything the household uses besides the managed devices, W.
    pub fn house(seed: u64, longitude: f64, t: Timestamp) -> f64 {
        let (day, h, weekend) = day_and_hour(longitude, t);
        let l = local(longitude, t);
        let p = presence(h, weekend);
        // Always on: router, standby, circulation pump.
        let mut w = 140.0 + 50.0 * smooth(seed ^ 1, l as f64 / 900.0);
        // The fridge: a quarter of an hour on, half an hour off.
        let phase = (hash(seed, 0, 2) * 2700.0) as i64;
        if (l + phase).rem_euclid(2700) < 900 {
            w += 85.0 + 10.0 * hash(seed, l / 60, 3);
        }
        // Lights, screens, chargers: with the people at home.
        w += p * (180.0 + 260.0 * smooth(seed ^ 4, l as f64 / 600.0));
        // The kettle, a few minutes at a time.
        let slot = l.div_euclid(600);
        for k in 0..2 {
            let sl = slot - k;
            let start_s = sl * 600 + (hash(seed, sl, 5) * 420.0) as i64;
            let sh = (start_s.rem_euclid(86_400)) as f64 / 3600.0;
            if hash(seed, sl, 6) < 0.09 * presence(sh, weekend) && (0..200).contains(&(l - start_s)) {
                w += 2000.0;
            }
        }
        // Breakfast toaster or coffee machine.
        w += on(h, 6.7 + hash(seed, day, 7) * 1.2, 4.0, 1200.0);
        // Cooking: dinner every day most days, lunch at the weekend.
        if hash(seed, day, 8) < 0.85 {
            let start = 17.8 + hash(seed, day, 9) * 1.5;
            let hob = 1400.0 + 900.0 * smooth(seed ^ 10, l as f64 / 240.0);
            w += on(h, start, 35.0, hob);
            if hash(seed, day, 11) < 0.35 {
                w += on(h, start - 0.2, 50.0, 2100.0); // oven
            }
        }
        if weekend && hash(seed, day, 12) < 0.7 {
            w += on(h, 11.8 + hash(seed, day, 13), 30.0, 1600.0);
        }
        // Washing machine about every other day: heating first, then the drum.
        if hash(seed, day, 14) < 0.5 {
            let start = 9.0 + hash(seed, day, 15) * 10.0;
            w += on(h, start, 18.0, 2000.0) + on(h, start + 0.3, 70.0, 220.0);
        }
        // Dishwasher after dinner.
        if hash(seed, day, 16) < 0.75 {
            let start = 20.0 + hash(seed, day, 17) * 1.5;
            w += on(h, start, 25.0, 1900.0)
                + on(h, start + 0.42, 55.0, 90.0)
                + on(h, start + 1.33, 15.0, 1900.0);
        }
        // A tumble dryer now and then.
        if hash(seed, day, 18) < 0.2 {
            w += on(h, 15.0 + hash(seed, day, 19) * 4.0, 60.0, 2300.0);
        }
        // Nothing in a house draws exactly the same from one moment to the next.
        w * (0.95 + 0.1 * smooth(seed ^ 0x77, l as f64 / 15.0))
    }

    /// The sky's cloud cover, 0 to 1. Every day is clear, mixed or grey; on mixed days
    /// clouds pass by the minute. The forecast knows the day, not the passing clouds.
    pub fn clouds(s: &WorldState, t: Timestamp, forecast: bool) -> f64 {
        if let Some(c) = s.clouds_override {
            if forecast || !s.cfg.realistic {
                return c;
            }
            let amp = 4.0 * c * (1.0 - c);
            let n = smooth(0xC10D, t.as_second() as f64 / 240.0) - 0.5;
            return (c + amp * 0.6 * n).clamp(0.0, 1.0);
        }
        if !s.cfg.realistic {
            return s.cfg.clouds.clamp(0.0, 1.0);
        }
        // The weather is the same for every house: it depends on the day, not the seed.
        let day = local(s.cfg.longitude, t).div_euclid(86_400);
        let r = hash(0x5C1E5, day, 1);
        let base = if r < 0.3 {
            0.05 + 0.15 * hash(0x5C1E5, day, 2)
        } else if r < 0.7 {
            0.3 + 0.35 * hash(0x5C1E5, day, 2)
        } else {
            0.75 + 0.2 * hash(0x5C1E5, day, 2)
        };
        // Weather changes during the day too.
        let drift = 0.15 * (smooth(0xD1F7, t.as_second() as f64 / 10_800.0) - 0.5);
        let mean = (base + drift).clamp(0.0, 1.0);
        if forecast {
            return mean;
        }
        let amp = 4.0 * mean * (1.0 - mean);
        let n = smooth(0xC10D, t.as_second() as f64 / 240.0) - 0.5;
        (mean + amp * 0.9 * n).clamp(0.0, 1.0)
    }

    /// Outside temperature, °C: the configured mean, cooler some days, warmer others, with
    /// the coldest hour at dawn and the warmest in the afternoon.
    pub fn outdoor(s: &WorldState, t: Timestamp) -> f64 {
        if !s.cfg.realistic {
            return s.cfg.outdoor;
        }
        let x = local(s.cfg.longitude, t) as f64 / 86_400.0;
        let days = 6.0 * (smooth(0x7E4F, x / 2.5) - 0.5);
        let h = (x.fract()) * 24.0;
        let daily = -3.0 * (std::f64::consts::TAU * (h - 3.0) / 24.0).cos();
        s.cfg.outdoor + days + daily
    }

    /// Hot water taken from the tank, W of heat: showers in the morning, washing up at night.
    pub fn hot_water_tap(seed: u64, longitude: f64, t: Timestamp) -> f64 {
        let (day, h, weekend) = day_and_hour(longitude, t);
        let mut w = 40.0;
        let morning = if weekend { 8.5 } else { 6.6 } + hash(seed, day, 20);
        w += on(h, morning, 9.0, 9000.0) + on(h, morning + 0.3, 7.0, 9000.0);
        if hash(seed, day, 21) < 0.5 {
            w += on(h, 20.5 + hash(seed, day, 22) * 2.0, 8.0, 9000.0);
        }
        w += presence(h, weekend) * 90.0;
        w
    }

    /// Whether the car is out: to work on most weekdays, sometimes out at the weekend.
    pub fn car_away(seed: u64, longitude: f64, t: Timestamp) -> bool {
        let (day, h, weekend) = day_and_hour(longitude, t);
        if weekend {
            hash(seed, day, 30) < 0.45
                && between(
                    h,
                    10.0 + hash(seed, day, 31) * 2.0,
                    14.5 + hash(seed, day, 32) * 3.0,
                )
        } else {
            hash(seed, day, 33) < 0.8
                && between(
                    h,
                    7.0 + hash(seed, day, 34) * 1.8,
                    16.3 + hash(seed, day, 35) * 2.7,
                )
        }
    }

    /// Energy the car used on the trip that ends now, kWh.
    pub fn trip_kwh(seed: u64, longitude: f64, t: Timestamp) -> f64 {
        let (day, _, _) = day_and_hour(longitude, t);
        5.0 + 14.0 * hash(seed, day, 36)
    }
}

fn cx_now(cx: &DriverCx, w: &World) -> Timestamp {
    let now = cx.now();
    w.advance(now);
    now
}

/// Hybrid inverter: grid meter, PV and battery.
pub struct SimInverter(pub World);

#[async_trait]
impl Driver for SimInverter {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "openHEMS".into(),
            model: "Simulated hybrid inverter".into(),
            serial: Some("SIM-INV".into()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyIn),
                        Capability::Reads(Channel::EnergyOut),
                        Capability::Reads(Channel::PhaseCurrent(Phase::L1)),
                    ],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Accepts(Control::PowerLimit(Direction::Out)),
                    ],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::Soc),
                        Capability::Accepts(Control::PowerSetpoint),
                        Capability::Accepts(Control::PowerLimit(Direction::Out)),
                        Capability::Accepts(Control::PowerLimit(Direction::In)),
                        Capability::Accepts(Control::Mode),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx_now(cx, &self.0);
        Ok(self.0.with(|s| {
            vec![
                ChannelUpdate::new("grid", Channel::Power, Value::Power(Power::watts(s.grid_w)), now),
                ChannelUpdate::new(
                    "grid",
                    Channel::EnergyIn,
                    Value::Energy(Energy::wh(s.import_wh)),
                    now,
                ),
                ChannelUpdate::new(
                    "grid",
                    Channel::EnergyOut,
                    Value::Energy(Energy::wh(s.export_wh)),
                    now,
                ),
                ChannelUpdate::new(
                    "grid",
                    Channel::PhaseCurrent(Phase::L1),
                    Value::Current(Current::amps(s.grid_w.max(0.0) / 690.0)),
                    now,
                ),
                ChannelUpdate::new("pv", Channel::Power, Value::Power(Power::watts(-s.pv_w)), now),
                ChannelUpdate::new(
                    "battery",
                    Channel::Power,
                    Value::Power(Power::watts(s.battery_w)),
                    now,
                ),
                ChannelUpdate::new(
                    "battery",
                    Channel::Soc,
                    Value::Soc(Soc::fraction(s.battery_soc)),
                    now,
                ),
            ]
        }))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        cx_now(cx, &self.0);
        self.0.with(|s| {
            s.writes.push(format!("{asset} {control} {value}"));
            match (asset, control) {
                ("battery", Control::Mode) => {
                    s.battery_mode = BatteryMode::SelfConsumption;
                    s.battery_discharge_limit = s.cfg.battery_max_w;
                    s.battery_charge_limit = s.cfg.battery_max_w;
                }
                ("battery", Control::PowerSetpoint) => {
                    s.battery_mode = BatteryMode::Setpoint(value.as_power().map_or(0.0, |p| p.w()))
                }
                ("battery", Control::PowerLimit(Direction::Out)) => {
                    s.battery_mode = BatteryMode::SelfConsumption;
                    s.battery_discharge_limit = value.as_power().map_or(0.0, |p| p.w());
                }
                ("battery", Control::PowerLimit(Direction::In)) => {
                    s.battery_charge_limit = value.as_power().map_or(0.0, |p| p.w())
                }
                ("pv", Control::PowerLimit(Direction::Out)) => {
                    s.pv_limit = value.as_power().map_or(f64::INFINITY, |p| p.w())
                }
                _ => return Err(Error::Unsupported(format!("{asset}: {control}"))),
            }
            Ok(outcome(value, None, 0.0))
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.0.with(|s| {
            s.battery_mode = BatteryMode::SelfConsumption;
            s.pv_limit = f64::INFINITY;
        });
        Ok(())
    }
}

/// Charge point with a vehicle.
pub struct SimCharger(pub World);

#[async_trait]
impl Driver for SimCharger {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "openHEMS".into(),
            model: "Simulated charger".into(),
            serial: Some("SIM-EVSE".into()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "charger".into(),
                    kind: AssetKind::Wallbox,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyIn),
                        Capability::Reads(Channel::VehicleConnected),
                        Capability::Reads(Channel::PhasesInUse),
                        Capability::Accepts(Control::CurrentLimit),
                        Capability::Accepts(Control::Phases),
                    ],
                },
                AssetDescription {
                    key: "vehicle".into(),
                    kind: AssetKind::Vehicle,
                    capabilities: vec![Capability::Reads(Channel::Soc)],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx_now(cx, &self.0);
        Ok(self.0.with(|s| {
            vec![
                ChannelUpdate::new("charger", Channel::Power, Value::Power(Power::watts(s.ev_w)), now),
                ChannelUpdate::new(
                    "charger",
                    Channel::EnergyIn,
                    Value::Energy(Energy::wh(s.ev_energy_wh)),
                    now,
                ),
                ChannelUpdate::new(
                    "charger",
                    Channel::VehicleConnected,
                    Value::Bool(s.ev_connected),
                    now,
                ),
                ChannelUpdate::new(
                    "charger",
                    Channel::PhasesInUse,
                    Value::Number(f64::from(s.ev_phases)),
                    now,
                ),
                ChannelUpdate::new("vehicle", Channel::Soc, Value::Soc(Soc::fraction(s.ev_soc)), now),
            ]
        }))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        cx_now(cx, &self.0);
        self.0.with(|s| {
            s.writes.push(format!("charger {control} {value}"));
            match control {
                Control::CurrentLimit => {
                    let a = value.as_current().map_or(0.0, |c| c.a());
                    s.ev_current = if a < 6.0 { 0.0 } else { a.min(16.0) };
                    Ok(outcome(
                        value,
                        Some(Value::Current(Current::amps(s.ev_current))),
                        0.5,
                    ))
                }
                Control::Phases => {
                    s.ev_phases = if value.as_f64().unwrap_or(3.0) <= 1.0 {
                        1
                    } else {
                        3
                    };
                    Ok(ApplyOutcome::Applied { read_back: None })
                }
                c => Err(Error::Unsupported(format!("{c}"))),
            }
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.0.with(|s| s.ev_current = 16.0);
        Ok(())
    }
}

/// Heat pump with a hot-water tank, controlled through SG-Ready and a setpoint.
pub struct SimHeatPump(pub World);

#[async_trait]
impl Driver for SimHeatPump {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "openHEMS".into(),
            model: "Simulated heat pump".into(),
            serial: Some("SIM-HP".into()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Reads(Channel::SgReadyState),
                    Capability::Accepts(Control::SgReady),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::HotWater)),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx_now(cx, &self.0);
        if self.0.with(|s| s.heat_pump_down_until.is_some_and(|t| now < t)) {
            return Err(Error::Timeout);
        }
        Ok(self.0.with(|s| {
            vec![
                ChannelUpdate::new(
                    "heat_pump",
                    Channel::Power,
                    Value::Power(Power::watts(s.hp_w)),
                    now,
                ),
                ChannelUpdate::new(
                    "heat_pump",
                    Channel::Temperature(TempRole::HotWater),
                    Value::Temperature(Temperature::celsius(s.tank_temp)),
                    now,
                ),
                ChannelUpdate::new("heat_pump", Channel::SgReadyState, Value::SgReady(s.sg), now),
            ]
        }))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        cx_now(cx, &self.0);
        self.0.with(|s| {
            s.writes.push(format!("heat_pump {control} {value}"));
            match control {
                Control::SgReady => {
                    s.sg = value
                        .as_sg_ready()
                        .ok_or_else(|| Error::Unsupported(format!("{value}")))?;
                    Ok(outcome(value, Some(Value::SgReady(s.sg)), 0.0))
                }
                Control::TemperatureSetpoint(TempRole::HotWater) => {
                    s.hot_water_setpoint = value.as_temperature().map_or(48.0, |t| t.c());
                    Ok(ApplyOutcome::Applied { read_back: None })
                }
                c => Err(Error::Unsupported(format!("{c}"))),
            }
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.0.with(|s| s.sg = SgReady::Normal);
        Ok(())
    }
}

/// Four relays with fixed loads (pool pump 800 W, heating rod 2 kW, two spare).
pub struct SimRelays(pub World);

#[async_trait]
impl Driver for SimRelays {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "openHEMS".into(),
            model: "Simulated relays".into(),
            serial: None,
            firmware: None,
            assets: (0..4)
                .map(|i| AssetDescription {
                    key: format!("relay{i}"),
                    kind: AssetKind::Load,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::SwitchState),
                        Capability::Accepts(Control::Switch),
                    ],
                })
                .collect(),
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx_now(cx, &self.0);
        Ok(self.0.with(|s| {
            (0..4)
                .flat_map(|i| {
                    let k = format!("relay{i}");
                    [
                        ChannelUpdate::new(&k, Channel::SwitchState, Value::Bool(s.relays[i]), now),
                        ChannelUpdate::new(
                            &k,
                            Channel::Power,
                            Value::Power(Power::watts(if s.relays[i] { s.relay_w[i] } else { 0.0 })),
                            now,
                        ),
                    ]
                })
                .collect()
        }))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        cx_now(cx, &self.0);
        let i: usize = asset
            .trim_start_matches("relay")
            .parse()
            .map_err(|_| Error::Unsupported(asset.into()))?;
        if control != Control::Switch || i >= 4 {
            return Err(Error::Unsupported(format!("{asset}: {control}")));
        }
        self.0.with(|s| {
            s.relays[i] = value.as_bool().unwrap_or(false);
            Ok(outcome(value, Some(Value::Bool(s.relays[i])), 0.0))
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.0.with(|s| s.relays = [false; 4]);
        Ok(())
    }
}

/// Which simulated device to create.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimKind {
    Inverter,
    Charger,
    HeatPump,
    Relays,
}

pub fn driver(kind: SimKind, w: &World) -> Box<dyn Driver> {
    match kind {
        SimKind::Inverter => Box::new(SimInverter(w.clone())),
        SimKind::Charger => Box::new(SimCharger(w.clone())),
        SimKind::HeatPump => Box::new(SimHeatPump(w.clone())),
        SimKind::Relays => Box::new(SimRelays(w.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    struct Clock(AtomicI64);
    impl openhems_driver::Clock for Clock {
        fn now(&self) -> Timestamp {
            Timestamp::from_second(self.0.load(Ordering::SeqCst)).unwrap()
        }
    }

    #[tokio::test]
    async fn battery_balances_and_follows_setpoints() {
        let w = World::new(WorldConfig {
            ev_connected: false,
            ..WorldConfig::default()
        });
        let clock = Arc::new(Clock(AtomicI64::new(
            "2026-06-21T11:00:00Z".parse::<Timestamp>().unwrap().as_second(),
        )));
        let cx = DriverCx::new(clock.clone(), Arc::new(openhems_http::ScriptedHttp::new()));
        let mut inv = SimInverter(w.clone());
        let u = inv.poll(&cx).await.unwrap();
        let grid = u[0].value.as_power().unwrap().w();
        let bat = u[5].value.as_power().unwrap().w();
        // Summer noon: the battery charges at its maximum and the rest is exported.
        assert_eq!(bat, 5000.0);
        assert!(grid < 0.0, "{grid}");
        inv.apply(
            &cx,
            "battery",
            Control::PowerSetpoint,
            &Value::Power(Power::watts(-3000.0)),
        )
        .await
        .unwrap();
        clock.0.fetch_add(3600, Ordering::SeqCst);
        inv.poll(&cx).await.unwrap();
        let soc = w.with(|s| s.battery_soc);
        assert!(soc < 0.5, "{soc}");

        let mut hp = SimHeatPump(w.clone());
        hp.apply(
            &cx,
            "heat_pump",
            Control::SgReady,
            &Value::SgReady(SgReady::Forced),
        )
        .await
        .unwrap();
        let t0 = w.with(|s| s.tank_temp);
        clock.0.fetch_add(1800, Ordering::SeqCst);
        hp.poll(&cx).await.unwrap();
        assert!(w.with(|s| s.tank_temp) > t0 + 3.0);
    }
}
