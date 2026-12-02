//! Views for apps: the overview ("what is happening, what does it cost, what comes
//! next"), energy statistics per period, the activity feed and logs. Built from the live
//! state and the store, shared by the HTTP API and the in-process app.

use jiff::Timestamp;
use jiff::civil::Date;
use openhems_model::{AssetId, AssetKind, Channel, Event, Reason, Severity};
use openhems_tariff::CostSummary;
use openhems_units::{Calendar, Interval, interval};
use serde::{Deserialize, Serialize};

use crate::{AppState, Live};

/// Synthetic series the runtime records for site energy flows (W, non-negative).
pub const BALANCE_PV: &str = "_pv";
pub const BALANCE_CONSUMPTION: &str = "_consumption";
pub const BALANCE_IMPORT: &str = "_grid_import";
pub const BALANCE_EXPORT: &str = "_grid_export";
pub const BALANCE_CHARGE: &str = "_battery_charge";
pub const BALANCE_DISCHARGE: &str = "_battery_discharge";

/// Live power of one asset for the flow picture.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlowItem {
    pub id: AssetId,
    pub name: String,
    pub kind: AssetKind,
    /// W, positive into the asset.
    pub w: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soc: Option<f64>,
    /// Running / charging / heating.
    #[serde(default)]
    pub active: bool,
    /// A vehicle is connected (chargers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
}

/// Site energy flows right now.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Flows {
    pub pv_w: f64,
    /// Positive = import.
    pub grid_w: f64,
    /// Positive = charging.
    pub battery_w: f64,
    pub battery_soc: Option<f64>,
    /// Everything consumed in the house (including the devices below).
    pub consumption_w: f64,
    /// Consumption without the controllable devices.
    pub house_w: f64,
    pub devices: Vec<FlowItem>,
    pub has_pv: bool,
    pub has_battery: bool,
}

/// Energy over a period, kWh; shares 0–1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EnergyTotals {
    pub pv: f64,
    pub consumption: f64,
    pub import: f64,
    pub export: f64,
    pub charge: f64,
    pub discharge: f64,
}

impl EnergyTotals {
    fn add(&mut self, o: &EnergyTotals) {
        self.pv += o.pv;
        self.consumption += o.consumption;
        self.import += o.import;
        self.export += o.export;
        self.charge += o.charge;
        self.discharge += o.discharge;
    }
    /// Share of consumption not drawn from the grid.
    pub fn self_sufficiency(&self) -> Option<f64> {
        (self.consumption > 1e-6).then(|| (1.0 - self.import / self.consumption).clamp(0.0, 1.0))
    }
    /// Share of PV used on site (house and battery).
    pub fn self_consumption(&self) -> Option<f64> {
        (self.pv > 1e-6).then(|| (1.0 - self.export / self.pv).clamp(0.0, 1.0))
    }
}

/// Money over a period (site currency).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Money {
    /// Paid for import incl. fees, minus export revenue.
    pub cost: f64,
    pub export_revenue: f64,
    /// Estimate: what the energy you did not buy would have cost at your average price,
    /// plus export revenue.
    pub saved: f64,
}

/// Something coming up in the plan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Upcoming {
    pub reason: Reason,
    pub asset: Option<AssetId>,
}

/// Something that needs a look.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub severity: Severity,
    /// Message key: `device_offline`, `finding:<code>`, `grid_limit`, `off_grid`, `goal_unreachable`.
    pub code: String,
    pub subject: String,
    #[serde(default)]
    pub detail: String,
}

/// The cheapest stretch ahead.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PriceHint {
    /// Price now, per kWh (all-in where known).
    pub now: f64,
    pub cheapest: f64,
    pub cheapest_at: Interval,
    /// Mean over the next 24 h.
    pub mean_24h: f64,
}

/// Everything the home screen shows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Overview {
    pub at: Option<Timestamp>,
    pub site_name: String,
    pub currency: String,
    pub flows: Flows,
    pub today: EnergyTotals,
    pub today_money: Money,
    /// Savings over the last 30 days against a house without PV and battery.
    pub saved_30d: Option<f64>,
    pub month_projection: Option<f64>,
    pub price: Option<PriceHint>,
    pub co2_g_per_kwh: Option<f64>,
    pub upcoming: Vec<Upcoming>,
    pub alerts: Vec<Alert>,
    /// Consumption or production limit by the grid operator in force, W.
    pub grid_limit_w: Option<f64>,
    pub off_grid: bool,
    #[serde(default)]
    pub sky: crate::scene::Sky,
    #[serde(default)]
    pub vehicles: Vec<crate::scene::VehicleView>,
    /// Power from each source to each use right now.
    #[serde(default)]
    pub links: Vec<crate::scene::FlowLink>,
    /// The next 24 hours: price and what the plan does.
    #[serde(default)]
    pub next: Vec<crate::scene::Slot>,
    /// Today in quarter hours, measured and planned (for the time scrubber).
    #[serde(default)]
    pub day: Vec<crate::scene::Moment>,
}

fn soc_of(l: &Live, id: &AssetId) -> Option<f64> {
    l.state.asset(id).and_then(|s| s.soc()).map(|s| s.as_percent())
}

/// Builds the overview from the live state; `today` comes from the store.
pub fn overview(s: &AppState, l: &Live) -> Overview {
    let Some(site) = &l.site else {
        return Overview::default();
    };
    let now = l.at.unwrap_or_else(Timestamp::now);
    let b = &l.balance;
    let mut devices = Vec::new();
    for a in &site.assets {
        if !matches!(
            a.kind,
            AssetKind::Wallbox
                | AssetKind::HeatPump
                | AssetKind::HeatingRod
                | AssetKind::Load
                | AssetKind::Appliance
                | AssetKind::Vehicle
        ) {
            continue;
        }
        let st = l.state.asset(&a.id);
        // A vehicle under a charger shows its SoC on the charger.
        if a.kind == AssetKind::Vehicle && a.parent.is_some() {
            continue;
        }
        let vehicle = site
            .assets
            .iter()
            .find(|v| v.kind == AssetKind::Vehicle && v.parent.as_ref() == Some(&a.id));
        devices.push(FlowItem {
            id: a.id.clone(),
            name: a.name.clone(),
            kind: a.kind,
            w: l.state.power_of(&a.id).map_or(0.0, |p| p.w()),
            soc: vehicle
                .and_then(|v| soc_of(l, &v.id))
                .or_else(|| soc_of(l, &a.id)),
            active: st.and_then(|s| s.flag(Channel::Active)).unwrap_or(false),
            connected: (a.kind == AssetKind::Wallbox).then(|| {
                st.and_then(|s| s.flag(Channel::VehicleConnected))
                    .unwrap_or(false)
            }),
            temperature: st.and_then(|s| {
                s.temperature(openhems_model::TempRole::HotWater)
                    .or_else(|| s.temperature(openhems_model::TempRole::Buffer))
                    .map(|t| t.c())
            }),
        });
    }
    let flexible: f64 = devices
        .iter()
        .filter(|d| d.kind != AssetKind::Vehicle)
        .map(|d| d.w.max(0.0))
        .sum();
    let batteries: Vec<_> = site.assets_of(AssetKind::Battery).collect();
    let (cap, weighted) = batteries.iter().fold((0.0, 0.0), |(c, w), a| {
        let kwh = a.battery().map_or(1.0, |p| p.capacity.as_kwh());
        match soc_of(l, &a.id) {
            Some(s) => (c + kwh, w + s * kwh),
            None => (c, w),
        }
    });
    let flows = Flows {
        pv_w: b.pv.w(),
        grid_w: b.grid.w(),
        battery_w: b.battery.w(),
        battery_soc: (cap > 0.0).then(|| weighted / cap),
        consumption_w: b.consumption.w(),
        house_w: (b.consumption.w() - flexible).max(0.0),
        devices,
        has_pv: site.assets_of(AssetKind::Pv).next().is_some(),
        has_battery: !batteries.is_empty(),
    };
    let cal = Calendar::named(&site.timezone).unwrap_or_else(|_| Calendar::utc());
    let day = cal.day(now);
    let today = totals(s, Interval::new(day.start, now), now);
    let price = price_hint(l, now);
    let fallback = price.as_ref().map_or(0.0, |p| p.mean_24h);
    let today_money = l
        .costs_today
        .as_ref()
        .map(|c| money(c, &today, fallback))
        .unwrap_or_default();
    let saved_30d = {
        let actual = l.comparisons.first().map(|c| c.cost.total.amount());
        let baseline = l
            .comparisons
            .iter()
            .find(|c| c.label.contains("without PV"))
            .map(|c| c.cost.total.amount());
        actual.zip(baseline).map(|(a, b)| b - a).filter(|v| *v > 0.005)
    };
    let co2 = None;
    let mut upcoming: Vec<Upcoming> = l
        .plan
        .iter()
        .flat_map(|p| p.explanation.iter())
        .filter(|r| {
            r.params
                .iter()
                .find(|(k, _)| k == "to")
                .and_then(|(_, v)| v.parse::<Timestamp>().ok())
                .is_none_or(|t| t > now)
        })
        .map(|r| Upcoming {
            asset: r
                .params
                .iter()
                .find(|(k, _)| k == "asset")
                .map(|(_, v)| AssetId::new(v.clone())),
            reason: r.clone(),
        })
        .collect();
    upcoming.truncate(6);
    let mut alerts = Vec::new();
    for d in &l.devices {
        // Simulated devices fail only in the demo, when a visitor makes them.
        if !d.online && (d.driver != "sim" || crate::demo_mode()) {
            alerts.push(Alert {
                severity: Severity::Warning,
                code: "device_offline".into(),
                subject: d.id.clone(),
                detail: d.last_error.clone().unwrap_or_default(),
            });
        }
    }
    for f in &l.findings {
        alerts.push(Alert {
            severity: Severity::Info,
            code: format!("finding:{}", f.code),
            subject: f.asset.clone(),
            detail: format!("{} — {}", f.evidence, f.action),
        });
    }
    if let Some(p) = &l.plan {
        for sf in &p.shortfalls {
            alerts.push(Alert {
                severity: Severity::Warning,
                code: sf.reason.code.clone(),
                subject: sf.asset.to_string(),
                detail: String::new(),
            });
        }
    }
    let grid_limit_w = l.eebus.as_ref().and_then(|e| e.lpc_limit_w.or(e.lpp_limit_w));
    if let Some(w) = grid_limit_w {
        alerts.push(Alert {
            severity: Severity::Info,
            code: "grid_limit".into(),
            subject: format!("{:.1} kW", w / 1000.0),
            detail: String::new(),
        });
    }
    let off_grid = l.grid_phase.as_deref() == Some("off_grid");
    Overview {
        at: Some(now),
        site_name: site.name.clone(),
        currency: site.currency.clone(),
        today,
        today_money,
        saved_30d,
        month_projection: l.month.as_ref().map(|m| m.total.amount()),
        price,
        co2_g_per_kwh: co2,
        upcoming,
        alerts,
        grid_limit_w,
        off_grid,
        sky: crate::scene::sky(s, l, now),
        vehicles: crate::scene::vehicles(l, now),
        links: crate::scene::links(&flows),
        next: crate::scene::next_day(l, now),
        day: crate::scene::day_moments(s, l, now),
        flows,
    }
}

fn money(c: &CostSummary, t: &EnergyTotals, fallback_price: f64) -> Money {
    // What a kWh from the grid costs today: the energy price of what was drawn when enough
    // was drawn to say (base fees are paid either way and are not saved by own power).
    let priced = (c.import - c.unpriced_import).as_kwh();
    let avg = if priced >= 0.5 {
        c.import_cost.amount() / priced
    } else {
        fallback_price
    };
    let own = (t.consumption - t.import).max(0.0);
    Money {
        cost: c.total.amount(),
        export_revenue: c.export_revenue.amount(),
        saved: own * avg + c.export_revenue.amount(),
    }
}

fn price_hint(l: &Live, now: Timestamp) -> Option<PriceHint> {
    let pts = l.import_prices.points();
    let cur = pts.iter().find(|p| p.interval.contains(now))?;
    let end = interval::add(now, core::time::Duration::from_secs(24 * 3600));
    let ahead: Vec<_> = pts
        .iter()
        .filter(|p| p.interval.end > now && p.interval.start < end)
        .collect();
    let cheapest = ahead
        .iter()
        .min_by(|a, b| a.price.as_per_kwh().total_cmp(&b.price.as_per_kwh()))?;
    let mean = ahead.iter().map(|p| p.price.as_per_kwh()).sum::<f64>() / ahead.len().max(1) as f64;
    Some(PriceHint {
        now: cur.price.as_per_kwh(),
        cheapest: cheapest.price.as_per_kwh(),
        cheapest_at: cheapest.interval,
        mean_24h: mean,
    })
}

/// Energy of one synthetic series over `w`, kWh (from 15-minute rollups; the current
/// bucket counts only up to now).
fn series_kwh(
    s: &AppState,
    id: &str,
    w: Interval,
    res: i64,
    now: Timestamp,
    out: &mut Vec<(Timestamp, f64)>,
) {
    let Ok(rows) = s.store.rollups(&AssetId::new(id), Channel::Power, res, w) else {
        return;
    };
    for (t, avg, ..) in rows {
        let end = (t.as_second() + res).min(now.as_second()).min(w.end.as_second());
        let dur = (end - t.as_second().max(w.start.as_second())).max(0) as f64;
        out.push((t, avg * dur / 3_600_000.0));
    }
}

fn bucketed(s: &AppState, w: Interval, res: i64, now: Timestamp) -> Vec<(Timestamp, EnergyTotals)> {
    let mut all: std::collections::BTreeMap<Timestamp, EnergyTotals> = Default::default();
    for (id, slot) in [
        (BALANCE_PV, 0usize),
        (BALANCE_CONSUMPTION, 1),
        (BALANCE_IMPORT, 2),
        (BALANCE_EXPORT, 3),
        (BALANCE_CHARGE, 4),
        (BALANCE_DISCHARGE, 5),
    ] {
        let mut v = Vec::new();
        series_kwh(s, id, w, res, now, &mut v);
        for (t, kwh) in v {
            let e = all.entry(t).or_default();
            match slot {
                0 => e.pv += kwh,
                1 => e.consumption += kwh,
                2 => e.import += kwh,
                3 => e.export += kwh,
                4 => e.charge += kwh,
                _ => e.discharge += kwh,
            }
        }
    }
    all.into_iter().collect()
}

/// Energy totals over `w`.
pub fn totals(s: &AppState, w: Interval, now: Timestamp) -> EnergyTotals {
    let mut t = EnergyTotals::default();
    for (_, e) in bucketed(s, w, 900, now) {
        t.add(&e);
    }
    t
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    #[default]
    Day,
    Week,
    Month,
    Year,
}

/// One bar of a statistics chart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bucket {
    pub interval: Interval,
    pub energy: EnergyTotals,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub money: Option<Money>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub period: Period,
    pub interval: Interval,
    pub totals: EnergyTotals,
    pub self_sufficiency: Option<f64>,
    pub self_consumption: Option<f64>,
    pub money: Money,
    pub buckets: Vec<Bucket>,
    /// The same period one step earlier, for comparison.
    pub previous: EnergyTotals,
}

fn period_interval(cal: &Calendar, p: Period, date: Date) -> Interval {
    let t = cal.day_start(date);
    match p {
        Period::Day => cal.day(t),
        Period::Week => {
            let wd = i64::from(cal.weekday(t)) - 1;
            let start = cal.day_start(date.checked_sub(jiff::Span::new().days(wd)).unwrap_or(date));
            let end = cal.day_start(date.checked_add(jiff::Span::new().days(7 - wd)).unwrap_or(date));
            Interval::new(start, end)
        }
        Period::Month => cal.month(t),
        Period::Year => cal.year(t),
    }
}

/// Statistics for the period containing `date` (site time zone).
pub fn stats(s: &AppState, l: &Live, period: Period, date: Option<Date>) -> Stats {
    let tz = l.site.as_ref().map_or("UTC", |x| x.timezone.as_str());
    let cal = Calendar::named(tz).unwrap_or_else(|_| Calendar::utc());
    let now = l.at.unwrap_or_else(Timestamp::now);
    let date = date.unwrap_or_else(|| cal.date(now));
    let iv = period_interval(&cal, period, date);
    let res = if period == Period::Year { 3600 } else { 900 };
    let raw = bucketed(s, iv, res, now);
    // Group into bars: hours for a day, days for a week or month, months for a year.
    let mut bars: Vec<Bucket> = Vec::new();
    for (t, e) in raw {
        let bar = match period {
            Period::Day => {
                let h = t.as_second() - t.as_second().rem_euclid(3600);
                let st = Timestamp::from_second(h).unwrap_or(t);
                Interval::new(st, interval::add(st, core::time::Duration::from_secs(3600)))
            }
            Period::Week | Period::Month => cal.day(t),
            Period::Year => cal.month(t),
        };
        match bars.last_mut() {
            Some(b) if b.interval == bar => b.energy.add(&e),
            _ => bars.push(Bucket {
                interval: bar,
                energy: e,
                money: None,
            }),
        }
    }
    // Daily money from the stored day summaries.
    let mut money_total = Money::default();
    // Days without a known average price use the period's.
    let mut fallback = 0.0;
    {
        let (mut cost, mut kwh) = (0.0, 0.0);
        let mut d = cal.date(iv.start);
        while cal.day_start(d) < iv.end {
            if let Ok(Some(c)) = s.store.get::<CostSummary>(&format!("cost:{d}")) {
                cost += c.import_cost.amount();
                kwh += (c.import - c.unpriced_import).as_kwh();
            }
            let Ok(n) = d.tomorrow() else { break };
            d = n;
        }
        if kwh > 0.5 {
            fallback = cost / kwh;
        } else {
            // Hardly anything drawn: what the grid would have cost, from the price curve.
            let pts = l.import_prices.points();
            let inside: Vec<f64> = pts
                .iter()
                .filter(|p| p.interval.start < iv.end && p.interval.end > iv.start)
                .map(|p| p.price.as_per_kwh())
                .collect();
            let all: Vec<f64> = pts.iter().map(|p| p.price.as_per_kwh()).collect();
            let v = if inside.is_empty() { &all } else { &inside };
            if !v.is_empty() {
                fallback = v.iter().sum::<f64>() / v.len() as f64;
            }
        }
    }
    let mut d = cal.date(iv.start);
    while cal.day_start(d) < iv.end {
        if let Ok(Some(c)) = s.store.get::<CostSummary>(&format!("cost:{d}")) {
            let day = cal.day(cal.day_start(d));
            let mut e = EnergyTotals::default();
            for b in bars.iter().filter(|b| day.contains(b.interval.start)) {
                e.add(&b.energy);
            }
            let m = money(&c, &e, fallback);
            money_total.cost += m.cost;
            money_total.export_revenue += m.export_revenue;
            money_total.saved += m.saved;
            if matches!(period, Period::Week | Period::Month)
                && let Some(b) = bars.iter_mut().find(|b| b.interval == day)
            {
                b.money = Some(m);
            }
        }
        let Ok(n) = d.tomorrow() else { break };
        d = n;
    }
    let mut totals_ = EnergyTotals::default();
    for b in &bars {
        totals_.add(&b.energy);
    }
    let prev_date = cal.date(interval::sub(iv.start, core::time::Duration::from_secs(3600)));
    let prev = period_interval(&cal, period, prev_date);
    let previous = totals(s, prev, now);
    Stats {
        period,
        interval: iv,
        self_sufficiency: totals_.self_sufficiency(),
        self_consumption: totals_.self_consumption(),
        totals: totals_,
        money: money_total,
        buckets: bars,
        previous,
    }
}

/// One entry of the activity feed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub at: Timestamp,
    /// decision, event, session, config
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<AssetId>,
    pub severity: Severity,
    /// Machine-readable code (reason or event kind) for translation.
    pub code: String,
    /// Parameters for the text (reason parameters, value, outcome).
    #[serde(default)]
    pub params: Vec<(String, String)>,
}

/// Decisions (changes only), events and charging sessions, newest first.
pub fn activities(s: &AppState, w: Interval, limit: usize) -> Vec<Activity> {
    let mut out = Vec::new();
    if let Ok(ds) = s.store.decisions(w, None, limit * 4) {
        // Keep only changes: the same control with the same value repeats every cycle.
        let mut last: std::collections::BTreeMap<(String, String), String> = Default::default();
        let mut ds = ds;
        ds.sort_by_key(|d| d.at);
        for d in ds {
            let key = (d.command.asset.to_string(), format!("{}", d.command.control));
            let val = format!("{}", d.command.value);
            if last.get(&key) == Some(&val) {
                continue;
            }
            last.insert(key, val.clone());
            let mut params = d.command.reason.params.clone();
            params.push(("value".into(), val));
            params.push(("control".into(), format!("{}", d.command.control)));
            if let Some(o) = &d.outcome {
                params.push(("outcome".into(), format!("{o:?}")));
            }
            out.push(Activity {
                at: d.at,
                kind: "decision".into(),
                asset: Some(d.command.asset.clone()),
                severity: Severity::Info,
                code: d.command.reason.code.clone(),
                params,
            });
        }
    }
    if let Ok(es) = s.store.events(w, limit) {
        for e in es {
            out.push(event_activity(&e));
        }
    }
    if let Ok(ss) = s.store.sessions(w) {
        for x in ss {
            out.push(Activity {
                at: x.end.or(x.start).unwrap_or(w.start),
                kind: "session".into(),
                asset: Some(x.charger.clone()),
                severity: Severity::Info,
                code: if x.end.is_some() {
                    "session_ended"
                } else {
                    "session_started"
                }
                .into(),
                params: vec![
                    ("kwh".into(), format!("{:.1}", x.energy_wh / 1000.0)),
                    ("own_pct".into(), format!("{:.0}", x.own_share() * 100.0)),
                    ("cost".into(), format!("{:.2}", x.cost)),
                ],
            });
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.at));
    out.truncate(limit);
    out
}

fn event_activity(e: &Event) -> Activity {
    let v = serde_json::to_value(&e.kind).unwrap_or_default();
    let code = v
        .get("type")
        .or_else(|| v.get("kind"))
        .and_then(|k| k.as_str())
        .map(str::to_owned)
        .or_else(|| v.as_str().map(str::to_owned))
        .or_else(|| v.as_object().and_then(|o| o.keys().next().cloned()))
        .unwrap_or_else(|| "event".into());
    let params = v
        .as_object()
        .map(|o| {
            o.iter()
                .filter(|(k, _)| *k != "kind" && *k != "type" && *k != "at" && *k != "severity")
                .map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_owned)))
                .collect()
        })
        .unwrap_or_default();
    Activity {
        at: e.at,
        kind: "event".into(),
        asset: None,
        severity: e.severity,
        code,
        params,
    }
}
