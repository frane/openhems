//! What the home screen draws: the sky over the site (sun on its arc, today's solar
//! production so far and to come), every vehicle with its charging state and plan, how
//! power flows from sources to uses right now, and the next 24 hours of prices with what
//! the plan does in them.

use jiff::Timestamp;
use openhems_model::{AssetId, AssetKind, Channel, Goal, Target, Value};
use openhems_units::{Calendar, Interval, interval};
use serde::{Deserialize, Serialize};

use crate::views::{BALANCE_PV, Flows};
use crate::{AppState, Live};

/// The sky over the site today.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sky {
    /// The local day.
    pub day: Option<Interval>,
    pub sunrise: Option<Timestamp>,
    pub sunset: Option<Timestamp>,
    /// Sun elevation now, degrees (negative below the horizon).
    pub elevation: f64,
    /// Solar power so far today, mean W per 15 minutes.
    pub pv_actual: Vec<(Timestamp, f64)>,
    /// Consumption so far today, mean W per 15 minutes.
    #[serde(default)]
    pub use_actual: Vec<(Timestamp, f64)>,
    /// Solar power expected for the rest of today, W (from the plan's forecast).
    pub pv_forecast: Vec<(Timestamp, f64)>,
    /// Installed peak (or the highest value of the day), W — the scale of the picture.
    pub pv_scale_w: f64,
}

/// One quarter hour of the day, measured (past) or planned (future): what the scrubber
/// on the home screen shows when it is moved to this time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Moment {
    pub at: Timestamp,
    /// Planned rather than measured.
    pub planned: bool,
    pub pv_w: f64,
    /// Everything the site uses (house and devices), W.
    pub use_w: f64,
    /// + import, − export.
    pub grid_w: f64,
    /// + charging, − discharging.
    pub battery_w: f64,
    pub battery_soc: Option<f64>,
    /// Import price per kWh, when known.
    pub price: Option<f64>,
    /// Power of each controllable device, W.
    pub devices: Vec<(AssetId, f64)>,
    /// Planned state after the quarter hour (charger: the car's state of charge, 0–1).
    #[serde(default)]
    pub states: Vec<(AssetId, f64)>,
}

/// A car: the thing people care about; the charger is how it gets energy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VehicleView {
    /// The vehicle asset, or the charger when no vehicle is configured.
    pub id: AssetId,
    pub name: String,
    pub soc: Option<f64>,
    pub capacity_kwh: Option<f64>,
    pub range_km: Option<f64>,
    pub connected: bool,
    pub at_home: Option<bool>,
    /// W into the car.
    pub charging_w: f64,
    pub charger: Option<AssetId>,
    pub charger_name: Option<String>,
    pub phases: Option<u8>,
    pub current_a: Option<f64>,
    /// Target SoC in percent and when.
    pub goal_soc: Option<f64>,
    pub goal_by: Option<Timestamp>,
    /// When the plan reaches the goal (or the car is full).
    pub ready_at: Option<Timestamp>,
    /// Planned charging in the next 24 hours.
    pub windows: Vec<Interval>,
    /// The same windows with what they bring: SoC at the end, energy, grid cost.
    #[serde(default)]
    pub slots: Vec<ChargeSlot>,
    /// Stop SoC (vehicle limit), percent.
    pub limit_soc: Option<f64>,
}

/// A planned charging window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChargeSlot {
    pub interval: Interval,
    /// Expected state of charge at the end, percent.
    pub soc_end: Option<f64>,
    pub kwh: f64,
    /// Cost of the part drawn from the grid, at the import price.
    pub cost: f64,
}

/// One stream of power from a source to a use, W.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlowLink {
    /// `pv`, `battery` or `grid`.
    pub from: String,
    /// `house`, `battery`, `grid` (export) or an asset id.
    pub to: String,
    pub w: f64,
}

/// One hour of the next day.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub interval: Interval,
    /// Import price per kWh (all-in).
    pub price: f64,
    /// 0 = cheapest of the window, 1 = dearest.
    pub level: f64,
    /// Expected solar power, W.
    pub pv_w: f64,
    /// What the plan runs, with mean W.
    pub uses: Vec<(AssetId, f64)>,
    /// Planned battery power, W (+ charge).
    pub battery_w: f64,
    pub forecast: bool,
}

fn num(l: &Live, id: &AssetId, ch: Channel) -> Option<f64> {
    l.state.asset(id)?.get(ch).and_then(|r| r.value.as_f64())
}

fn soc(l: &Live, id: &AssetId) -> Option<f64> {
    l.state.asset(id)?.soc().map(|s| s.as_percent())
}

pub fn sky(s: &AppState, l: &Live, now: Timestamp) -> Sky {
    let Some(site) = &l.site else {
        return Sky::default();
    };
    let cal = Calendar::named(&site.timezone).unwrap_or_else(|_| Calendar::utc());
    let day = cal.day(now);
    let (lat, lon) = (site.location.latitude, site.location.longitude);
    let elev = |t: Timestamp| openhems_forecast::sun::position(t, lat, lon).elevation();
    // Sunrise and sunset to the minute, by scanning the day.
    let (mut sunrise, mut sunset) = (None, None);
    let mut t = day.start;
    let mut prev = elev(t);
    while t < day.end {
        let n = interval::add(t, core::time::Duration::from_secs(60));
        let e = elev(n);
        if prev <= -0.833 && e > -0.833 && sunrise.is_none() {
            sunrise = Some(n);
        }
        if prev > -0.833 && e <= -0.833 {
            sunset = Some(n);
        }
        prev = e;
        t = n;
    }
    let mut pv_actual = Vec::new();
    if let Ok(rows) = s.store.rollups(
        &AssetId::new(BALANCE_PV),
        Channel::Power,
        900,
        Interval::new(day.start, now),
    ) {
        for (t, avg, ..) in rows {
            pv_actual.push((t, avg.max(0.0)));
        }
    }
    let mut use_actual = Vec::new();
    if let Ok(rows) = s.store.rollups(
        &AssetId::new(crate::views::BALANCE_CONSUMPTION),
        Channel::Power,
        900,
        Interval::new(day.start, now),
    ) {
        for (t, avg, ..) in rows {
            use_actual.push((t, avg.max(0.0)));
        }
    }
    let pv_forecast: Vec<(Timestamp, f64)> = l
        .plan
        .iter()
        .flat_map(|p| p.steps.iter())
        .filter(|st| st.interval.end > now && st.interval.start < day.end)
        .map(|st| (st.interval.start.max(now), st.pv_w.max(0.0)))
        .collect();
    let peak: f64 = site
        .assets_of(AssetKind::Pv)
        .filter_map(|a| a.pv())
        .map(|p| p.arrays.iter().map(|x| x.peak_power.w()).sum::<f64>())
        .sum();
    let seen = pv_actual
        .iter()
        .chain(pv_forecast.iter())
        .chain(use_actual.iter())
        .map(|(_, w)| *w)
        .fold(0.0, f64::max);
    Sky {
        day: Some(day),
        sunrise,
        sunset,
        elevation: elev(now),
        pv_actual,
        use_actual,
        pv_forecast,
        pv_scale_w: peak.max(seen).max(1000.0),
    }
}

fn goal_of<'a>(goals: &'a [Goal], ids: &[&AssetId], now: Timestamp) -> Option<&'a Goal> {
    goals
        .iter()
        .filter(|g| ids.contains(&&g.asset) && g.by > now)
        .min_by_key(|g| g.by)
}

pub fn vehicles(l: &Live, now: Timestamp) -> Vec<VehicleView> {
    let Some(site) = &l.site else {
        return Vec::new();
    };
    let horizon = interval::add(now, core::time::Duration::from_secs(24 * 3600));
    let mut out = Vec::new();
    let chargers: Vec<_> = site.assets_of(AssetKind::Wallbox).collect();
    let mut seen_vehicles = Vec::new();
    for c in &chargers {
        let car = site.children_of(&c.id).find(|x| x.kind == AssetKind::Vehicle);
        if let Some(v) = car {
            seen_vehicles.push(v.id.clone());
        }
        let cst = l.state.asset(&c.id);
        let vp = car.and_then(|v| v.vehicle());
        let soc_now = car.and_then(|v| soc(l, &v.id)).or_else(|| soc(l, &c.id));
        let capacity = vp.map(|p| p.capacity.as_kwh());
        let ids: Vec<&AssetId> = std::iter::once(&c.id).chain(car.map(|v| &v.id)).collect();
        let goal = goal_of(&l.goals, &ids, now);
        let goal_soc = goal.and_then(|g| match &g.target {
            Target::Soc { soc } => Some(soc.as_percent()),
            _ => None,
        });
        // Planned charging: windows and when the goal (or full) is reached.
        let mut windows: Vec<Interval> = Vec::new();
        let mut slots: Vec<ChargeSlot> = Vec::new();
        let mut ready_at = None;
        let target = goal_soc
            .or(vp.and_then(|p| p.limit_soc).map(|s| s.as_percent()))
            .unwrap_or(100.0);
        let mut level_kwh = soc_now.zip(capacity).map(|(s, c)| s / 100.0 * c);
        let eta = vp.map_or(0.9, |p| p.charge_efficiency);
        if let Some(p) = &l.plan {
            for st in p.steps.iter().filter(|st| st.interval.end > now) {
                let w = st.devices.get(&c.id).map_or(0.0, |d| d.power_w);
                let h = st.interval.duration().as_secs_f64() / 3600.0;
                if w > 100.0 && st.interval.start < horizon {
                    match windows.last_mut() {
                        Some(last) if last.end == st.interval.start => last.end = st.interval.end,
                        _ => windows.push(st.interval),
                    }
                    let kwh = w * h / 1000.0;
                    let grid_kwh = w.min(st.import_w.max(0.0)) * h / 1000.0;
                    match slots.last_mut() {
                        Some(last) if last.interval.end == st.interval.start => {
                            last.interval.end = st.interval.end;
                            last.kwh += kwh;
                            last.cost += grid_kwh * st.import_price;
                        }
                        _ => slots.push(ChargeSlot {
                            interval: st.interval,
                            soc_end: None,
                            kwh,
                            cost: grid_kwh * st.import_price,
                        }),
                    }
                }
                if let (Some(lv), Some(cap)) = (level_kwh.as_mut(), capacity) {
                    *lv += w * h * eta / 1000.0;
                    if w > 100.0
                        && let Some(last) = slots.last_mut()
                    {
                        last.soc_end = Some((*lv / cap * 100.0).min(100.0));
                    }
                }
                if let (Some(lv), Some(cap)) = (level_kwh, capacity)
                    && ready_at.is_none()
                    && lv / cap * 100.0 >= target - 0.5
                    && w > 0.0
                {
                    ready_at = Some(st.interval.end);
                }
            }
        }
        if soc_now.is_some_and(|s| s >= target - 0.5) {
            ready_at = None;
        }
        let range_km = car
            .and_then(|v| num(l, &v.id, Channel::Range))
            .or_else(|| num(l, &c.id, Channel::Range))
            .map(|m| m / 1000.0);
        out.push(VehicleView {
            id: car.map_or_else(|| c.id.clone(), |v| v.id.clone()),
            name: car.map_or_else(String::new, |v| v.name.clone()),
            soc: soc_now,
            capacity_kwh: capacity,
            range_km,
            connected: cst
                .and_then(|s| s.flag(Channel::VehicleConnected))
                .unwrap_or(false),
            at_home: car
                .and_then(|v| l.state.asset(&v.id))
                .and_then(|s| s.flag(Channel::AtHome)),
            charging_w: l.state.power_of(&c.id).map_or(0.0, |p| p.w()).max(0.0),
            charger: Some(c.id.clone()),
            charger_name: Some(c.name.clone()),
            phases: num(l, &c.id, Channel::PhasesInUse).map(|p| p as u8),
            current_a: cst
                .and_then(|s| s.get(Channel::CurrentLimit))
                .and_then(|r| match &r.value {
                    Value::Current(c) => Some(c.a()),
                    v => v.as_f64(),
                }),
            goal_soc,
            goal_by: goal.map(|g| g.by),
            ready_at,
            windows,
            slots,
            limit_soc: vp.and_then(|p| p.limit_soc).map(|s| s.as_percent()),
        });
    }
    // Vehicles without a charger of their own (reached through their cloud).
    for v in site.assets_of(AssetKind::Vehicle) {
        if seen_vehicles.contains(&v.id) {
            continue;
        }
        let vp = v.vehicle();
        let st = l.state.asset(&v.id);
        let goal = goal_of(&l.goals, &[&v.id], now);
        out.push(VehicleView {
            id: v.id.clone(),
            name: v.name.clone(),
            soc: soc(l, &v.id),
            capacity_kwh: vp.map(|p| p.capacity.as_kwh()),
            range_km: num(l, &v.id, Channel::Range).map(|m| m / 1000.0),
            connected: st
                .and_then(|s| s.flag(Channel::VehicleConnected))
                .unwrap_or(false),
            at_home: st.and_then(|s| s.flag(Channel::AtHome)),
            charging_w: l.state.power_of(&v.id).map_or(0.0, |p| p.w()).max(0.0),
            charger: None,
            charger_name: None,
            phases: None,
            current_a: None,
            goal_soc: goal.and_then(|g| match &g.target {
                Target::Soc { soc } => Some(soc.as_percent()),
                _ => None,
            }),
            goal_by: goal.map(|g| g.by),
            ready_at: None,
            windows: Vec::new(),
            slots: Vec::new(),
            limit_soc: vp.and_then(|p| p.limit_soc).map(|s| s.as_percent()),
        });
    }
    out
}

/// Splits the site balance into streams: loads take solar first, then the battery, then
/// the grid; the battery charges from what solar has left, then from the grid; what
/// remains of solar (and battery discharge) is exported.
pub fn links(f: &Flows) -> Vec<FlowLink> {
    let mut sources = [
        ("pv", f.pv_w.max(0.0)),
        ("battery", (-f.battery_w).max(0.0)),
        ("grid", f.grid_w.max(0.0)),
    ];
    let mut loads: Vec<(String, f64)> = vec![("house".into(), f.house_w.max(0.0))];
    for d in &f.devices {
        if d.w > 1.0 {
            loads.push((d.id.to_string(), d.w));
        }
    }
    let mut out: Vec<FlowLink> = Vec::new();
    let mut take = |to: &str, mut need: f64, order: &[usize], out: &mut Vec<FlowLink>| {
        for &i in order {
            if need <= 0.5 {
                break;
            }
            let give = sources[i].1.min(need);
            if give > 0.5 {
                sources[i].1 -= give;
                need -= give;
                out.push(FlowLink {
                    from: sources[i].0.into(),
                    to: to.into(),
                    w: give,
                });
            }
        }
    };
    for (to, w) in &loads {
        take(to, *w, &[0, 1, 2], &mut out);
    }
    take("battery", f.battery_w.max(0.0), &[0, 2], &mut out);
    take("grid", (-f.grid_w).max(0.0), &[0, 1], &mut out);
    out
}

pub fn next_day(l: &Live, now: Timestamp) -> Vec<Slot> {
    let end = interval::add(now, core::time::Duration::from_secs(24 * 3600));
    let hour = Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(3600)).unwrap_or(now);
    let battery_ids: Vec<AssetId> = l
        .site
        .iter()
        .flat_map(|s| s.assets_of(AssetKind::Battery))
        .map(|a| a.id.clone())
        .collect();
    let mut slots = Vec::new();
    let mut t = hour;
    while t < end {
        let iv = Interval::new(t, interval::add(t, core::time::Duration::from_secs(3600)));
        let pts: Vec<_> = l
            .import_prices
            .points()
            .iter()
            .filter(|p| p.interval.start < iv.end && p.interval.end > iv.start)
            .collect();
        if pts.is_empty() {
            t = iv.end;
            continue;
        }
        let price = pts.iter().map(|p| p.price.as_per_kwh()).sum::<f64>() / pts.len() as f64;
        let forecast = pts.iter().any(|p| p.quality == openhems_units::Quality::Forecast);
        let steps: Vec<_> = l
            .plan
            .iter()
            .flat_map(|p| p.steps.iter())
            .filter(|s| s.interval.start < iv.end && s.interval.end > iv.start)
            .collect();
        let n = steps.len().max(1) as f64;
        let pv_w = steps.iter().map(|s| s.pv_w).sum::<f64>() / n;
        let mut uses: std::collections::BTreeMap<AssetId, f64> = Default::default();
        let mut battery_w = 0.0;
        for s in &steps {
            for (id, d) in &s.devices {
                if battery_ids.contains(id) {
                    battery_w += d.power_w / n;
                } else if d.power_w > 0.0 {
                    *uses.entry(id.clone()).or_default() += d.power_w / n;
                }
            }
        }
        slots.push(Slot {
            interval: iv,
            price,
            level: 0.0,
            pv_w,
            uses: uses.into_iter().filter(|(_, w)| *w > 100.0).collect(),
            battery_w,
            forecast,
        });
        t = iv.end;
    }
    let (lo, hi) = slots
        .iter()
        .fold((f64::MAX, f64::MIN), |(a, b), s| (a.min(s.price), b.max(s.price)));
    for s in &mut slots {
        s.level = if hi > lo { (s.price - lo) / (hi - lo) } else { 0.5 };
    }
    slots
}

/// The local day in quarter hours: measured until now, planned from now on.
pub fn day_moments(s: &AppState, l: &Live, now: Timestamp) -> Vec<Moment> {
    let Some(site) = &l.site else {
        return Vec::new();
    };
    let cal = Calendar::named(&site.timezone).unwrap_or_else(|_| Calendar::utc());
    let day = cal.day(now);
    let q = 900i64;
    let past = Interval::new(day.start, now);
    let series = |id: &AssetId, ch: Channel| -> std::collections::BTreeMap<i64, f64> {
        s.store
            .rollups(id, ch, q, past)
            .map(|rows| {
                rows.into_iter()
                    .map(|(t, avg, ..)| (t.as_second(), avg))
                    .collect()
            })
            .unwrap_or_default()
    };
    let bal = |name: &str| series(&AssetId::new(name), Channel::Power);
    let pv = bal(BALANCE_PV);
    let used = bal(crate::views::BALANCE_CONSUMPTION);
    let imp = bal(crate::views::BALANCE_IMPORT);
    let exp = bal(crate::views::BALANCE_EXPORT);
    let chg = bal(crate::views::BALANCE_CHARGE);
    let dis = bal(crate::views::BALANCE_DISCHARGE);
    let battery = site.assets_of(AssetKind::Battery).next().map(|a| a.id.clone());
    let soc = battery
        .as_ref()
        .map(|b| series(b, Channel::Soc))
        .unwrap_or_default();
    let devices: Vec<AssetId> = site
        .assets
        .iter()
        .filter(|a| {
            matches!(
                a.kind,
                AssetKind::Wallbox
                    | AssetKind::HeatPump
                    | AssetKind::HeatingRod
                    | AssetKind::Load
                    | AssetKind::Appliance
            )
        })
        .map(|a| a.id.clone())
        .collect();
    let dev_series: Vec<(AssetId, std::collections::BTreeMap<i64, f64>)> = devices
        .iter()
        .map(|id| (id.clone(), series(id, Channel::Power)))
        .collect();
    let price_at = |t: Timestamp| {
        l.import_prices
            .points()
            .iter()
            .find(|p| p.interval.contains(t))
            .map(|p| p.price.as_per_kwh())
    };
    let mut out = Vec::new();
    let mut t = day.start.as_second();
    let now_q = now.as_second() - now.as_second().rem_euclid(q);
    while t < now_q {
        let at = Timestamp::from_second(t).unwrap_or(now);
        let g = |m: &std::collections::BTreeMap<i64, f64>| m.get(&t).copied();
        if g(&pv).is_some() || g(&used).is_some() {
            out.push(Moment {
                at,
                planned: false,
                pv_w: g(&pv).unwrap_or(0.0),
                use_w: g(&used).unwrap_or(0.0),
                grid_w: g(&imp).unwrap_or(0.0) - g(&exp).unwrap_or(0.0),
                battery_w: g(&chg).unwrap_or(0.0) - g(&dis).unwrap_or(0.0),
                // Stored as a fraction or in percent, depending on the source.
                battery_soc: g(&soc).map(|v| if v <= 1.0 { v * 100.0 } else { v }),
                price: price_at(at),
                devices: dev_series
                    .iter()
                    .map(|(id, m)| (id.clone(), m.get(&t).copied().unwrap_or(0.0).max(0.0)))
                    .collect(),
                states: Vec::new(),
            });
        }
        t += q;
    }
    if let Some(p) = &l.plan {
        for st in p
            .steps
            .iter()
            .filter(|st| st.interval.end > now && st.interval.start < day.end)
        {
            let bw = battery
                .as_ref()
                .and_then(|b| st.devices.get(b))
                .map_or(0.0, |d| d.power_w);
            let soc = battery
                .as_ref()
                .and_then(|b| st.devices.get(b))
                .and_then(|d| d.state)
                .map(|v| v * 100.0);
            let devs: Vec<(AssetId, f64)> = devices
                .iter()
                .map(|id| (id.clone(), st.devices.get(id).map_or(0.0, |d| d.power_w.max(0.0))))
                .collect();
            let use_w = st.base_load_w.max(0.0) + devs.iter().map(|(_, w)| w).sum::<f64>();
            out.push(Moment {
                at: st
                    .interval
                    .start
                    .max(Timestamp::from_second(now_q).unwrap_or(now)),
                planned: true,
                pv_w: st.pv_w.max(0.0),
                use_w,
                grid_w: st.net_grid_w(),
                battery_w: bw,
                battery_soc: soc,
                price: Some(st.import_price),
                devices: devs,
                states: st
                    .devices
                    .iter()
                    .filter_map(|(id, d)| d.state.map(|v| (id.clone(), v)))
                    .collect(),
            });
        }
    }
    out
}
