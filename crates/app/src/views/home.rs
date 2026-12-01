//! The home screen: the sky over the house, where the power goes, the car, storage and
//! heat, and what the next 24 hours bring.

use dioxus::prelude::*;
use openhems_api::scene::VehicleView;
use openhems_api::views::Overview;
use openhems_model::{AssetKind, Severity};

use super::scene::{self, Lane};
use super::{Ctx, ModeSwitch, Page, go};
use crate::fmt;
use crate::icons::Icon;
use crate::text::Locale;

/// One sentence about the moment.
fn headline(l: Locale, o: &Overview) -> String {
    let f = &o.flows;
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
            "{} {} % {}",
            l.t("hl_sun_covers"),
            fmt::pct(share),
            l.t("hl_of_use")
        );
    }
    if f.battery_w < -100.0 {
        return l.t("hl_battery_night").into();
    }
    if let Some(p) = &o.price
        && p.now < p.mean_24h * 0.85
    {
        return format!("{}: {}.", l.t("hl_cheap_grid"), fmt::ct(l, p.now));
    }
    if f.grid_w > 100.0 {
        return l.t("hl_grid").into();
    }
    l.t("hl_quiet").into()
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
    let f = &o.flows;
    let night = super::house::daylight(o.sky.elevation) < 0.45;
    let (sky_top, sky_bottom) = super::house::sky(o.sky.elevation);
    let (pv_v, pv_u) = fmt::power(l, f.pv_w.max(0.0));
    let (use_v, use_u) = fmt::power(l, f.consumption_w.max(0.0));
    let sunrise = o.sky.sunrise.filter(|r| *r > now).map(|r| fmt::hm(r, &tz));
    rsx! {
        section { class: if night { "hero night" } else { "hero" }, style: "--sky-top:{sky_top};--sky-bottom:{sky_bottom}",
            div { class: "hero-text",
                div { class: "ov-top",
                    span { class: "greet", "{greeting(l, &ctx)}" }
                    if o.alerts.is_empty() {
                        span { class: "status ok", Icon { name: "check" } "{l.t(\"all_good\")}" }
                    } else {
                        button { class: "status warn", onclick: move |_| go(ctx, Page::Activity), Icon { name: "alert" } "{o.alerts.len()} {l.t(\"needs_look\")}" }
                    }
                }
                h1 { class: "hero-line", "{headline(l, &o)}" }
                div { class: "hero-big",
                    if f.has_pv && (f.pv_w > 10.0 || o.sky.elevation > -1.0) {
                        div { class: "hero-num", "{pv_v}" span { "{pv_u}" } }
                        div { class: "hero-cap", "{l.t(\"from_sun_now\")}" }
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
            super::house::HouseScene { flows: o.flows.clone(), vehicles: o.vehicles.clone(), elevation: o.sky.elevation, lang: l }
        }
        if !o.alerts.is_empty() {
            Alerts {}
        }
        div { class: "home-grid",
            section { class: "panel daycurve",
                div { class: "chart-head",
                    h2 { "{l.t(\"today_curve\")}" }
                    div { class: "key",
                        span { i { style: "background:{scene::SOLAR}" } "{l.t(\"production\")}" }
                        span { i { class: "dash", style: "border-color:{scene::SOLAR}" } "{l.t(\"forecast\")}" }
                        span { i { style: "background:{scene::USE}" } "{l.t(\"use_now\")}" }
                    }
                }
                scene::DayChart { sky: o.sky.clone(), now, tz: tz.clone(), lang: l, wide: true }
                scene::DayChart { sky: o.sky.clone(), now, tz: tz.clone(), lang: l, wide: false }
            }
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
                    button { class: "btn", onclick: move |_| go(ctx, Page::Settings), Icon { name: "search" } "{l.t(\"find_devices\")}" }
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

/// Today in one number, where the energy came from, and what it cost.
#[component]
fn Today() -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let o = ctx.ov.read();
    let cur = ctx.currency();
    let t = o.today;
    let has = t.consumption > 0.01;
    let ss = t.self_sufficiency().unwrap_or(0.0);
    let battery = t.discharge.min(t.consumption);
    let grid = t.import.min(t.consumption);
    let direct = (t.consumption - battery - grid).max(0.0);
    let total = t.consumption.max(0.001);
    let parts = [
        (direct, scene::SOLAR, l.t("direct_solar")),
        (battery, scene::BATTERY, l.t("from_battery")),
        (grid, scene::GRID, l.t("from_grid")),
    ];
    rsx! {
        section { class: "panel today",
            h2 { "{l.t(\"today\")}" }
            div { class: "today-big",
                span { class: "big-v num", if has { "{fmt::pct(ss)}" } else { "–" } span { " %" } }
                span { class: "cap", "{l.t(\"own_energy\")}" }
            }
            div { class: "mixbar",
                for (v, c, _) in parts {
                    if v > 0.0 { span { style: "width:{v / total * 100.0}%;background:{c}" } }
                }
            }
            div { class: "mixlegend",
                for (v, c, name) in parts {
                    div {
                        i { style: "background:{c}" }
                        span { "{name}" }
                        b { class: "num", "{fmt::kwh(l, v)} kWh" }
                    }
                }
            }
            div { class: "money",
                div { class: "saved",
                    span { class: "num", "{fmt::money(l, o.today_money.saved, &cur)}" }
                    span { "{l.t(\"saved_today\")}" }
                }
                dl {
                    dt { "{l.t(\"cost_today\")}" } dd { class: "num", "{fmt::money(l, o.today_money.cost, &cur)}" }
                    if let Some(m) = o.month_projection {
                        dt { "{l.t(\"month_forecast\")}" } dd { class: "num", "{fmt::money(l, m, &cur)}" }
                    }
                    if let Some(s) = o.saved_30d {
                        dt { "{l.t(\"saved_30d\")}" } dd { class: "num", "{fmt::money(l, s, &cur)}" }
                    }
                    dt { "{l.t(\"produced\")}" } dd { class: "num", "{fmt::kwh(l, t.pv)} kWh" }
                    dt { "{l.t(\"to_grid\")}" } dd { class: "num", "{fmt::kwh(l, t.export)} kWh" }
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
    let bstate = if bw > 50.0 {
        format!("{} {}", l.t("charging_cap"), fmt::power_str(l, bw))
    } else if bw < -50.0 {
        format!("{} {}", l.t("discharging_with"), fmt::power_str(l, -bw))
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
                    let tval = d.temperature.map(|t| if l.de() { format!("{t:.1} °C").replace('.', ",") } else { format!("{t:.1} °C") });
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
        section { class: "panel next-block",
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
