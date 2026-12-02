//! The home screen: the sky over the house, where the power goes, the car, storage and
//! heat, and what the next 24 hours bring.

use dioxus::prelude::*;
use openhems_api::scene::{Moment, VehicleView};
use openhems_api::views::{Flows, Overview, PriceHint};
use openhems_model::{AssetKind, Severity};

use super::scene::{self, Lane};
use super::{Ctx, ModeSwitch, Page, go};
use crate::fmt;
use crate::icons::Icon;
use crate::text::Locale;

/// One sentence about the moment.
pub fn headline(l: Locale, o: &Overview) -> String {
    headline_for(l, &o.flows, o.price.as_ref())
}

fn headline_for(l: Locale, f: &Flows, price: Option<&PriceHint>) -> String {
    let pv = f.pv_w.max(0.0);
    let use_w = f.consumption_w.max(1.0);
    if pv > 80.0 && f.grid_w < -100.0 && f.battery_w <= 100.0 {
        return format!("{} {}", l.t("hl_sun_exports"), l.t("hl_to_grid"));
    }
    if pv > 80.0 && f.battery_w > 100.0 {
        return format!("{} {}", l.t("hl_sun_exports"), l.t("hl_into_battery"));
    }
    if pv > 80.0 {
        let share = (pv / use_w).min(1.0);
        return format!(
            "{} {}\u{a0}% {}",
            l.t("hl_sun_covers"),
            fmt::pct(share),
            l.t("hl_of_use")
        );
    }
    if f.battery_w < -100.0 {
        return l.t("hl_battery_night").into();
    }
    if let Some(p) = price
        && p.now < p.mean_24h * 0.85
    {
        return format!("{}: {}.", l.t("hl_cheap_grid"), fmt::ct(l, p.now));
    }
    if f.grid_w > 100.0 {
        return l.t("hl_grid").into();
    }
    l.t("hl_quiet").into()
}

/// The site as it was (or is planned to be) at a moment of the day.
fn flows_at(live: &Flows, m: &Moment) -> Flows {
    let mut f = live.clone();
    f.pv_w = m.pv_w;
    f.grid_w = m.grid_w;
    f.battery_w = m.battery_w;
    if m.battery_soc.is_some() {
        f.battery_soc = m.battery_soc;
    }
    f.consumption_w = m.use_w;
    let mut devices_w = 0.0;
    for d in &mut f.devices {
        d.w = m
            .devices
            .iter()
            .find(|(id, _)| id == &d.id)
            .map_or(0.0, |(_, w)| *w);
        devices_w += d.w.max(0.0);
    }
    f.house_w = (m.use_w - devices_w).max(0.0);
    f
}

fn vehicles_at(live: &[VehicleView], m: &Moment) -> Vec<VehicleView> {
    live.iter()
        .map(|v| {
            let mut v = v.clone();
            v.charging_w = v
                .charger
                .as_ref()
                .and_then(|c| m.devices.iter().find(|(id, _)| id == c))
                .map_or(0.0, |(_, w)| *w);
            // Planned: the car's charge by then, from the planned charging windows.
            if m.planned
                && let (Some(soc), Some(cap)) = (v.soc, v.capacity_kwh)
                && cap > 0.0
            {
                let added: f64 = v
                    .slots
                    .iter()
                    .map(|sl| {
                        let (a, b) = (sl.interval.start.as_second(), sl.interval.end.as_second());
                        let t = m.at.as_second() + 900;
                        if t >= b {
                            sl.kwh
                        } else if t > a {
                            sl.kwh * (t - a) as f64 / (b - a).max(1) as f64
                        } else {
                            0.0
                        }
                    })
                    .sum();
                v.soc = Some((soc + added * 0.9 / cap * 100.0).min(100.0));
            }
            v
        })
        .collect()
}

fn greeting(l: Locale, ctx: &Ctx) -> &'static str {
    let h = ctx.now().to_zoned_datetime(ctx.tz()).hour();
    match h {
        5..=10 => l.t("good_morning"),
        18..=23 | 0..=4 => l.t("good_evening"),
        _ => l.t("good_day"),
    }
}

#[component]
pub fn Home() -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let o = ctx.ov.read().clone();
    let tz = ctx.tz();
    let now = ctx.now();
    // The time scrubber: a quarter hour of today, or none for now.
    let mut scrub = use_signal(|| None::<usize>);
    let picked: Option<Moment> = scrub.read().and_then(|i| o.day.get(i).cloned());
    let shown_flows = picked
        .as_ref()
        .map_or_else(|| o.flows.clone(), |m| flows_at(&o.flows, m));
    let shown_vehicles = picked
        .as_ref()
        .map_or_else(|| o.vehicles.clone(), |m| vehicles_at(&o.vehicles, m));
    let f = &shown_flows;
    let night = super::house::dark_sky(o.sky.elevation);
    let (sky_top, sky_bottom) = super::house::sky(o.sky.elevation);
    let (pv_v, pv_u) = fmt::power(l, f.pv_w.max(0.0));
    let (use_v, use_u) = fmt::power(l, f.consumption_w.max(0.0));
    let sunrise = o.sky.sunrise.filter(|r| *r > now).map(|r| fmt::hm(r, &tz));
    rsx! {
        section { class: if night { "hero night" } else { "hero" }, style: "--sky-top:{sky_top};--sky-bottom:{sky_bottom}",
            div { class: "hero-text",
                div { class: "ov-top",
                    if let Some(m) = picked.clone() {
                        button { class: "status when", onclick: move |_| scrub.set(None),
                            "{fmt::hm(m.at, &tz)} " span { if m.planned { "{l.t(\"planned\")}" } else { "{l.t(\"measured\")}" } }
                            Icon { name: "x" }
                        }
                    } else {
                        span { class: "greet", "{greeting(l, &ctx)}" }
                    }
                    if picked.is_some() {
                    } else if o.alerts.is_empty() {
                        span { class: "status ok", Icon { name: "check" } "{l.t(\"all_good\")}" }
                    } else {
                        button { class: "status warn", onclick: move |_| go(ctx, Page::Activity), Icon { name: "alert" } "{o.alerts.len()} {l.t(\"needs_look\")}" }
                    }
                }
                h1 { class: "hero-line", if picked.is_some() { "{headline_for(l, f, None)}" } else { "{headline(l, &o)}" } }
                div { class: "hero-big",
                    if f.has_pv && (f.pv_w > 10.0 || o.sky.elevation > -1.0 || picked.is_some()) {
                        div { class: "hero-num", "{pv_v}" span { "{pv_u}" } }
                        div { class: "hero-cap",
                            match picked.as_ref() {
                                Some(m) if m.planned => l.t("from_sun_planned"),
                                Some(_) => l.t("from_sun_then"),
                                None => l.t("from_sun_now"),
                            }
                        }
                    } else if f.has_pv && sunrise.is_some() {
                        div { class: "hero-num", "{sunrise.clone().unwrap_or_default()}" }
                        div { class: "hero-cap", "{l.t(\"sunrise_at\")}" }
                    } else {
                        div { class: "hero-num", "{use_v}" span { "{use_u}" } }
                        div { class: "hero-cap", "{l.t(\"use_now\")}" }
                    }
                }
                if o.off_grid {
                    div { class: "ov-note", "{l.t(\"off_grid\")}" }
                }
                if let Some(w) = o.grid_limit_w {
                    div { class: "ov-note", "{l.t(\"grid_limit_active\")} {fmt::power_str(l, w)}" }
                }
            }
            super::house::HouseScene { flows: shown_flows.clone(), vehicles: shown_vehicles, elevation: o.sky.elevation, lang: l }
            if !o.day.is_empty() {
                Scrubber { day: o.day.clone(), sky: o.sky.clone(), value: *scrub.read(), on_pick: move |v| scrub.set(v) }
            }
        }
        if !o.alerts.is_empty() {
            Alerts {}
        }
        div { class: "home-grid",
            Today {}
            for v in o.vehicles.iter() {
                Garage { v: v.clone() }
            }
            Storage {}
            NextBlock {}
            More {}
            if o.flows.devices.is_empty() && !o.flows.has_battery {
                section { class: "panel invite",
                    p { "{l.t(\"no_devices\")}" }
                    button { class: "btn", onclick: move |_| super::go_to(ctx, Page::Settings, "devices/add"), Icon { name: "search" } "{l.t(\"find_devices\")}" }
                }
            }
        }
    }
}

/// One live figure: a coloured mark, a label, the value and a note.
#[component]
fn Figure(color: &'static str, label: &'static str, value: String, note: String) -> Element {
    rsx! {
        div { class: "fig",
            div { class: "fig-l", i { style: "background:{color}" } "{label}" }
            div { class: "fig-v num", "{value}" }
            div { class: "fig-n", "{note}" }
        }
    }
}

#[component]
fn Alerts() -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let o = ctx.ov.read();
    rsx! {
        div { class: "alerts",
            for a in o.alerts.iter() {
                {
                    let (title, detail) = alert_text(l, &a.code, &a.subject, &a.detail);
                    let cls = if matches!(a.severity, Severity::Warning | Severity::Error) { "alert warn" } else { "alert" };
                    rsx! {
                        div { class: cls,
                            Icon { name: "alert" }
                            div {
                                div { class: "t", "{title}" }
                                if !detail.is_empty() { div { class: "d", "{detail}" } }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Today, this week and this month side by side: how much came from your own energy, what
/// it saved and cost, and how that compares with the period before.
#[component]
fn Today() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<crate::backend::Backend>();
    let l = ctx.l;
    let cur = ctx.currency();
    let o = ctx.ov.read().clone();
    let be2 = be.clone();
    let periods = use_resource(move || {
        let be = be2.clone();
        // Refresh every few minutes with the live state.
        let _ = ctx.live.read().at.map(|t| t.as_second() / 300);
        async move {
            let d = be.stats(openhems_api::views::Period::Day, None).await;
            let w = be.stats(openhems_api::views::Period::Week, None).await;
            let m = be.stats(openhems_api::views::Period::Month, None).await;
            (d, w, m)
        }
    });
    let ss = |t: &openhems_api::views::EnergyTotals| {
        (t.consumption > 0.01).then(|| ((t.consumption - t.import) / t.consumption).clamp(0.0, 1.0))
    };
    let r = periods.read().clone();
    let cols: Vec<(
        &'static str,
        openhems_api::views::EnergyTotals,
        Option<openhems_api::views::EnergyTotals>,
        f64,
        f64,
    )> = match r {
        Some((d, w, m)) => vec![
            (
                "today",
                o.today,
                d.as_ref().map(|s| s.previous),
                o.today_money.saved,
                o.today_money.cost,
            ),
            (
                "this_week",
                w.as_ref().map(|s| s.totals).unwrap_or_default(),
                w.as_ref().map(|s| s.previous),
                w.as_ref().map_or(0.0, |s| s.money.saved),
                w.as_ref().map_or(0.0, |s| s.money.cost),
            ),
            (
                "this_month",
                m.as_ref().map(|s| s.totals).unwrap_or_default(),
                m.as_ref().map(|s| s.previous),
                m.as_ref().map_or(0.0, |s| s.money.saved),
                m.as_ref().map_or(0.0, |s| s.money.cost),
            ),
        ],
        None => vec![("today", o.today, None, o.today_money.saved, o.today_money.cost)],
    };
    rsx! {
        section { class: "ribbon",
            for (key, t, prev, saved, cost) in cols {
                {
                    let now_ss = ss(&t);
                    let delta = now_ss.zip(prev.as_ref().and_then(&ss)).map(|(a, b)| (a - b) * 100.0);
                    let battery = t.discharge.min(t.consumption);
                    let grid = t.import.min(t.consumption);
                    let direct = (t.consumption - battery - grid).max(0.0);
                    let total = t.consumption.max(0.001);
                    rsx! {
                        div { class: "rb",
                            div { class: "rb-l", "{l.t(key)}" }
                            div { class: "rb-big",
                                if let Some(v) = now_ss { "{fmt::pct(v)}" span { " %" } } else { "–" }
                            }
                            div { class: "rb-cap",
                                "{l.t(\"own_energy\")}"
                                if let Some(dv) = delta.filter(|d| d.abs() >= 1.0) {
                                    span { class: if dv > 0.0 { "trend up" } else { "trend down" },
                                        if dv > 0.0 { "↑ {dv:.0}" } else { "↓ {-dv:.0}" }
                                    }
                                }
                            }
                            div { class: "rb-mix",
                                span { style: "width:{direct / total * 100.0}%;background:{scene::SOLAR}" }
                                span { style: "width:{battery / total * 100.0}%;background:{scene::BATTERY}" }
                                span { style: "width:{grid / total * 100.0}%;background:{scene::GRID}" }
                            }
                            div { class: "rb-money",
                                span { class: "saved", "{fmt::money(l, saved, &cur)}" " " em { "{l.t(\"saved_lc\")}" } }
                                if cost >= 0.0 {
                                    span { "{fmt::money(l, cost, &cur)}" " " em { "{l.t(\"cost_lc\")}" } }
                                } else {
                                    span { "{fmt::money(l, -cost, &cur)}" " " em { "{l.t(\"earned_lc\")}" } }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn car_status(l: Locale, v: &VehicleView) -> String {
    if v.charging_w > 50.0 {
        let mut s = format!("{} {}", l.t("charging_with"), fmt::power_str(l, v.charging_w));
        if let Some(p) = v.phases.filter(|p| *p > 0) {
            s.push_str(&format!(", {p}-{}", l.t("phase_n").trim_start_matches('-')));
        }
        s
    } else if v.connected {
        l.t("plugged_in").into()
    } else if v.charger.is_some() && v.soc.is_none() && v.name.is_empty() {
        l.t("no_car").into()
    } else {
        l.t("not_plugged").into()
    }
}

/// The car with its charge, target, plan and charging mode.
#[component]
fn Garage(v: VehicleView) -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let tz = ctx.tz();
    let now = ctx.now();
    let name = if v.name.is_empty() {
        l.t("car").to_string()
    } else {
        v.name.clone()
    };
    let charger = v.charger_name.clone().unwrap_or_default();
    let reached = matches!((v.soc, v.goal_soc), (Some(s), Some(g)) if s >= g - 0.5);
    let live = v.charging_w > 50.0;
    rsx! {
        section { class: "panel garage",
            div { class: "panel-head",
                div {
                    h2 { Icon { name: "car" } "{name}" }
                    div { class: if live { "status-line live" } else { "status-line" },
                        "{car_status(l, &v)}"
                        if !charger.is_empty() && v.connected { " {l.t(\"at_charger\")} {charger}" }
                    }
                }
                if let Some(s) = v.soc {
                    div { class: "big-v num", "{s:.0}" span { " %" } }
                }
            }
            if let Some(s) = v.soc {
                scene::Gauge { value: s / 100.0, color: scene::USE, target: v.goal_soc.map(|g| g / 100.0), live }
                div { class: "gauge-meta",
                    span { class: "num",
                        if let Some(r) = v.range_km { "≈ {r:.0} km" } else if let Some(c) = v.capacity_kwh { "{fmt::kwh(l, s / 100.0 * c)} {l.t(\"of_kwh\")} {fmt::kwh(l, c)} kWh" }
                    }
                    if let (Some(g), Some(by)) = (v.goal_soc, v.goal_by) {
                        span { class: "num", "{l.t(\"goal\")} {g:.0} % {l.t(\"until\")} {scene::when(l, by, &tz, now)}" }
                    }
                }
            }
            div { class: "sub-head",
                span { "{l.t(\"planned_24h\")}" }
                span { class: "num",
                    if reached { "{l.t(\"goal_reached\")}" } else if let Some(r) = v.ready_at { "{l.t(\"ready_at\")} {scene::when(l, r, &tz, now)}" } else if v.windows.is_empty() { "{l.t(\"no_windows\")}" }
                }
            }
            scene::Timeline { windows: v.windows.clone(), now, ready: v.ready_at, tz: tz.clone(), color: scene::USE }
            if !v.slots.is_empty() {
                div { class: "slots",
                    for sl in v.slots.iter().take(4) {
                        div { class: "slot",
                            span { class: "t", "{scene::when(l, sl.interval.start, &tz, now)}–{fmt::hm(sl.interval.end, &tz)}" }
                            span { class: "s", if let Some(e) = sl.soc_end { "→ {e:.0} %" } }
                            span { class: "k", "{fmt::kwh(l, sl.kwh)} kWh" }
                            span { class: "c", if sl.cost > 0.005 { "{fmt::money(l, sl.cost, &ctx.currency())}" } else { "{l.t(\"free_sun\")}" } }
                        }
                    }
                }
            }
            if let Some(c) = v.charger.clone() {
                div { class: "panel-foot", ModeSwitch { id: c, kind: AssetKind::Wallbox } }
            }
        }
    }
}

/// The battery and hot water as gauges.
#[component]
fn Storage() -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let o = ctx.ov.read().clone();
    let live = ctx.live.read().clone();
    let f = &o.flows;
    let heat: Vec<_> = f
        .devices
        .iter()
        .filter(|d| matches!(d.kind, AssetKind::HeatPump | AssetKind::HeatingRod))
        .cloned()
        .collect();
    if !f.has_battery && heat.is_empty() {
        return rsx! {};
    }
    let battery_id = live
        .site
        .as_ref()
        .and_then(|s| s.assets_of(AssetKind::Battery).next())
        .map(|a| a.id.clone());
    let bw = f.battery_w;
    // A battery that waits says what for: the next hours the plan discharges it in.
    let now = ctx.now();
    let kept_for = o
        .next
        .iter()
        .find(|s| s.battery_w < -100.0)
        .map(|s| s.interval.start)
        .filter(|t| t.as_second() - now.as_second() > 15 * 60);
    let bstate = if bw > 50.0 {
        format!("{} {}", l.t("charging_cap"), fmt::power_str(l, bw))
    } else if bw < -50.0 {
        format!("{} {}", l.t("discharging_with"), fmt::power_str(l, -bw))
    } else if let Some(t) = kept_for {
        let at = scene::when(l, t, &ctx.tz(), now);
        openhems_ui::i18n::fill(l.t("battery_kept"), &|_| at.clone())
    } else {
        l.t("resting").to_string()
    };
    let soc = f.battery_soc.unwrap_or(0.0);
    let (lo, hi) = (20.0, 65.0);
    let frac = move |c: f64| ((c - lo) / (hi - lo)).clamp(0.0, 1.0);
    rsx! {
        section { class: "panel storage",
            h2 { "{l.t(\"storage\")}" }
            if f.has_battery {
                div { class: "meter",
                    div { class: "meter-head",
                        span { class: "meter-name", "{l.t(\"battery\")}" }
                        span { class: "meter-state", "{bstate}" }
                        span { class: "meter-v num", "{soc:.0} %" }
                    }
                    scene::Gauge { value: soc / 100.0, color: scene::BATTERY, live: bw.abs() > 50.0 }
                    if let Some(id) = battery_id.clone() {
                        ModeSwitch { id, kind: AssetKind::Battery }
                    }
                }
            }
            for d in heat.iter() {
                {
                    let band = live.site.as_ref().and_then(|s| s.asset(&d.id)).and_then(|a| a.heat_pump()).and_then(|p| p.hot_water.as_ref()).map(|hw| (hw.min.c(), hw.max.c()));
                    let state = if d.w > 50.0 { format!("{} {}", l.t("heating_with"), fmt::power_str(l, d.w)) } else { l.t("standby").to_string() };
                    let tval = d.temperature.map(|t| if l.lang().decimal_comma() { format!("{t:.1} °C").replace('.', ",") } else { format!("{t:.1} °C") });
                    rsx! {
                        div { class: "meter",
                            div { class: "meter-head",
                                span { class: "meter-name", if d.temperature.is_some() { "{l.t(\"hot_water\")}" } else { "{d.name}" } }
                                span { class: "meter-state", "{state}" }
                                span { class: "meter-v num", if let Some(t) = tval.clone() { "{t}" } else { "{fmt::power_str(l, d.w.max(0.0))}" } }
                            }
                            if let Some(t) = d.temperature {
                                scene::Gauge { value: frac(t), color: scene::HEAT, live: d.w > 50.0 }
                                div { class: "gauge-scale",
                                    span { "{lo:.0} °C" }
                                    if let Some((a, b)) = band { span { "{l.t(\"comfort\")} {a:.0}–{b:.0} °C" } }
                                    span { "{hi:.0} °C" }
                                }
                            }
                            ModeSwitch { id: d.id.clone(), kind: d.kind }
                        }
                    }
                }
            }
        }
    }
}

/// The next 24 hours: price, sun and what the plan runs.
#[component]
fn NextBlock() -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let o = ctx.ov.read().clone();
    let tz = ctx.tz();
    let now = ctx.now();
    if o.next.is_empty() {
        return rsx! {};
    }
    // Lanes: one per planned use (cars first), then the battery.
    let kinds = |id: &openhems_model::AssetId| {
        o.flows
            .devices
            .iter()
            .find(|d| &d.id == id)
            .map(|d| (d.kind, d.name.clone()))
    };
    let mut ids: Vec<openhems_model::AssetId> = Vec::new();
    for s in &o.next {
        for (id, _) in &s.uses {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
    let rank = |k: AssetKind| match k {
        AssetKind::Wallbox | AssetKind::Vehicle => 0,
        AssetKind::HeatPump | AssetKind::HeatingRod => 1,
        _ => 2,
    };
    ids.sort_by_key(|id| kinds(id).map_or(9, |(k, _)| rank(k)));
    let mut lanes: Vec<Lane> = ids
        .iter()
        .map(|id| {
            let (kind, name) = kinds(id).unwrap_or((AssetKind::Load, id.to_string()));
            let label = if kind == AssetKind::Wallbox {
                o.vehicles
                    .iter()
                    .find(|v| v.charger.as_ref() == Some(id) && !v.name.is_empty())
                    .map_or(name, |v| v.name.clone())
            } else {
                name
            };
            Lane {
                label,
                color: scene::kind_color(kind),
                w: o.next
                    .iter()
                    .map(|s| s.uses.iter().find(|(x, _)| x == id).map_or(0.0, |(_, w)| *w))
                    .collect(),
            }
        })
        .collect();
    if o.flows.has_battery && o.next.iter().any(|s| s.battery_w.abs() > 100.0) {
        lanes.push(Lane {
            label: l.t("battery").into(),
            color: scene::BATTERY,
            w: o.next.iter().map(|s| s.battery_w).collect(),
        });
    }
    let cheapest = o.next.iter().min_by(|a, b| a.price.total_cmp(&b.price));
    let mut summary = String::new();
    if let Some(c) = cheapest {
        summary = format!(
            "{} {} {} {}.",
            l.t("cheapest_at"),
            scene::when(l, c.interval.start, &tz, now),
            l.t("with"),
            fmt::ct(l, c.price)
        );
    }
    for v in &o.vehicles {
        if let Some(w) = v.windows.first() {
            let name = if v.name.is_empty() {
                l.t("car").to_string()
            } else {
                v.name.clone()
            };
            summary.push_str(&format!(
                " {name} {} {}–{}.",
                l.t("car_charges"),
                scene::when(l, w.start, &tz, now),
                fmt::hm(w.end, &tz)
            ));
        }
    }
    rsx! {
        section { class: "next-block",
            div { class: "next-head",
                h2 { "{l.t(\"next_24h\")}" }
                p { "{summary}" }
            }
            scene::NextDay { slots: o.next.clone(), lanes: lanes.clone(), tz: tz.clone(), lang: l, wide: true }
            scene::NextDay { slots: o.next.clone(), lanes: lanes.clone(), tz: tz.clone(), lang: l, wide: false }
            div { class: "key",
                span { i { style: "background:{scene::BATTERY}" } "{l.t(\"cheap_hours\")}" }
                span { i { class: "line", style: "background:{scene::SOLAR}" } "{l.t(\"pv_forecast\")}" }
            }
        }
    }
}

/// Everything else that can be switched.
#[component]
fn More() -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let o = ctx.ov.read().clone();
    let others: Vec<_> = o
        .flows
        .devices
        .iter()
        .filter(|d| matches!(d.kind, AssetKind::Load | AssetKind::Appliance))
        .cloned()
        .collect();
    if others.is_empty() {
        return rsx! {};
    }
    rsx! {
        section { class: "panel more",
            h2 { "{l.t(\"more_devices\")}" }
            for d in others.iter() {
                div { class: "more-row",
                    i { class: if d.w > 20.0 { "pulse on" } else { "pulse" } }
                    span { class: "name", "{d.name}" }
                    span { class: "w num", "{fmt::power_str(l, d.w.max(0.0))}" }
                    ModeSwitch { id: d.id.clone(), kind: d.kind }
                }
            }
        }
    }
}

pub fn alert_text(l: Locale, code: &str, subject: &str, detail: &str) -> (String, String) {
    if let Some(f) = code.strip_prefix("finding:") {
        let (title, _) = l.finding(f);
        let title = if title.is_empty() {
            f.replace('_', " ")
        } else {
            title.to_string()
        };
        return (format!("{subject}: {title}"), detail.to_owned());
    }
    match code {
        "device_offline" => (format!("{}: {subject}", l.t("device_offline")), detail.to_owned()),
        "grid_limit" => (format!("{} {subject}", l.t("grid_limit_active")), String::new()),
        "goal_unreachable" | "energy_need_unreachable" => (
            format!("{}: {subject}", l.t("goal_unreachable")),
            detail.to_owned(),
        ),
        c => (format!("{}: {subject}", c.replace('_', " ")), detail.to_owned()),
    }
}

/// Today as a strip under the house: solar (measured, then planned) and use, with a
/// handle to move through the day. Dragging shows the house at that quarter hour.
#[component]
fn Scrubber(
    day: Vec<Moment>,
    sky: openhems_api::scene::Sky,
    value: Option<usize>,
    on_pick: EventHandler<Option<usize>>,
) -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let tz = ctx.tz();
    let now = ctx.now();
    let Some(d) = sky.day else {
        return rsx! {};
    };
    let (t0, t1) = (d.start.as_second() as f64, d.end.as_second() as f64);
    let (w, h) = (1000.0_f64, 64.0_f64);
    let x = move |t: jiff::Timestamp| (t.as_second() as f64 + 450.0 - t0) / (t1 - t0) * w;
    let peak = day.iter().map(|m| m.pv_w.max(m.use_w)).fold(500.0, f64::max);
    let y = move |v: f64| h - 4.0 - (v / peak).clamp(0.0, 1.0) * (h - 10.0);
    let mut past = format!("M{:.1},{h}", day.first().map_or(0.0, |m| x(m.at)));
    let mut plan = String::new();
    let mut use_d = String::new();
    let mut last_past = 0.0;
    // The plan comes in hourly weather steps; a running hour average draws it smoothly.
    let smooth: Vec<f64> = (0..day.len())
        .map(|i| {
            if !day[i].planned {
                return day[i].pv_w;
            }
            let lo = i.saturating_sub(2);
            let hi = (i + 2).min(day.len() - 1);
            let win: Vec<f64> = (lo..=hi)
                .filter(|&k| day[k].planned)
                .map(|k| day[k].pv_w)
                .collect();
            win.iter().sum::<f64>() / win.len().max(1) as f64
        })
        .collect();
    for (k, m) in day.iter().enumerate() {
        let p = (x(m.at), y(smooth[k]));
        if m.planned {
            if plan.is_empty() {
                plan = format!("M{last_past:.1},{h} L{last_past:.1},{:.1} ", p.1);
            }
            plan.push_str(&format!("L{:.1},{:.1} ", p.0, p.1));
        } else {
            past.push_str(&format!(" L{:.1},{:.1}", p.0, p.1));
            last_past = p.0;
        }
        use_d.push_str(&format!(
            "{}{:.1},{:.1} ",
            if use_d.is_empty() { "M" } else { "L" },
            p.0,
            y(m.use_w)
        ));
    }
    past.push_str(&format!(" L{last_past:.1},{h} Z"));
    if !plan.is_empty() {
        let end = day.last().map_or(w, |m| x(m.at));
        plan.push_str(&format!("L{end:.1},{h} Z"));
    }
    // The handle: the picked quarter hour, or now.
    let at = value.and_then(|i| day.get(i)).map_or(now, |m| m.at);
    let hx = if value.is_some() {
        x(at)
    } else {
        (now.as_second() as f64 - t0) / (t1 - t0) * w
    };
    let quarter = ((now.as_second() as f64 - t0) / 900.0).floor() as i64;
    let pick = move |q: i64| {
        // The moment closest to this quarter hour of the day.
        let target = t0 as i64 + q * 900;
        day.iter()
            .enumerate()
            .min_by_key(|(_, m)| (m.at.as_second() - target).abs())
            .map(|(i, _)| i)
    };
    let cur_q = ((at.as_second() as f64 - t0) / 900.0).round() as i64;
    rsx! {
        div { class: "scrub",
            svg { class: "scrub-chart", view_box: "0 0 {w} {h}", preserve_aspect_ratio: "none",
                path { d: "{past}", class: "pv-past" }
                if !plan.is_empty() { path { d: "{plan}", class: "pv-plan" } }
                path { d: "{use_d}", class: "use" }
            }
            div { class: "scrub-now", style: "left:{(now.as_second() as f64 - t0) / (t1 - t0) * 100.0:.2}%" }
            div { class: "scrub-knob", style: "left:{hx / w * 100.0:.2}%",
                span { "{fmt::hm(at, &tz)}" }
            }
            input { r#type: "range", min: "0", max: "95", step: "1", value: "{cur_q}",
                aria_label: "{l.t(\"scrub\")}",
                oninput: move |e| {
                    let q: i64 = e.value().parse().unwrap_or(quarter);
                    if q == quarter { on_pick.call(None) } else { on_pick.call(pick(q)) }
                },
            }
            div { class: "scrub-hours",
                for hh in [0, 6, 12, 18, 24] { span { style: "left:{f64::from(hh) / 24.0 * 100.0}%", "{hh:02}" } }
            }
        }
    }
}
