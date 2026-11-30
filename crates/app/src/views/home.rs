//! The home screen: what is happening, what it costs, what comes next.

use dioxus::prelude::*;
use openhems_api::views::Overview;
use openhems_model::{AssetKind, Severity};

use super::{Ctx, ModeSwitch, Page, Ring, go};
use crate::fmt;
use crate::icons::{Icon, for_kind};
use crate::text::Locale;

/// One sentence about the moment, with the key number highlighted.
fn headline(l: Locale, o: &Overview) -> (String, String, String, &'static str) {
    let f = &o.flows;
    let pv = f.pv_w.max(0.0);
    let use_w = f.consumption_w.max(1.0);
    if pv > 80.0 && f.grid_w < -100.0 {
        let to = if f.battery_w > 100.0 {
            l.t("hl_into_battery")
        } else {
            l.t("hl_to_grid")
        };
        return (l.t("hl_sun_exports").into(), String::new(), to.into(), "");
    }
    if pv > 80.0 && f.battery_w > 100.0 && f.grid_w.abs() < 100.0 {
        return (
            l.t("hl_sun_exports").into(),
            String::new(),
            l.t("hl_into_battery").into(),
            "",
        );
    }
    if pv > 80.0 {
        let share = (pv / use_w).min(1.0);
        return (
            l.t("hl_sun_covers").into(),
            format!("{} %", fmt::pct(share)),
            l.t("hl_of_use").into(),
            "",
        );
    }
    if f.battery_w < -100.0 {
        return (
            l.t("hl_battery_night").into(),
            String::new(),
            String::new(),
            "leaf",
        );
    }
    if let Some(p) = &o.price
        && p.now < p.mean_24h * 0.85
    {
        return (
            format!("{} –", l.t("hl_cheap_grid")),
            fmt::ct(l, p.now),
            String::new(),
            "sky",
        );
    }
    if f.grid_w > 100.0 {
        return (l.t("hl_grid").into(), String::new(), String::new(), "");
    }
    (l.t("hl_quiet").into(), String::new(), String::new(), "")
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
    let (pre, hi, post, hi_class) = headline(l, &o);
    let cur = ctx.currency();
    let tz = ctx.tz();
    let t = o.today;
    let ss = t.self_sufficiency().unwrap_or(0.0);
    let has_today = t.consumption > 0.01;
    rsx! {
        div { class: "page-head",
            div {
                h1 { "{greeting(l, &ctx)}" }
                div { class: "sub", "{o.site_name}" }
            }
            if o.alerts.is_empty() {
                span { class: "chip leaf", Icon { name: "check" } "{l.t(\"all_good\")}" }
            } else {
                span { class: "chip warn", Icon { name: "alert" } "{o.alerts.len()} · {l.t(\"needs_look\")}" }
            }
        }
        div { class: "bento",
            div { class: "card hero span-8",
                p { class: "headline",
                    "{pre} "
                    if !hi.is_empty() { em { class: "{hi_class}", "{hi}" } " " }
                    "{post}"
                }
                if o.off_grid {
                    div { class: "notice warn", "{l.t(\"off_grid\")}" }
                }
                if let Some(w) = o.grid_limit_w {
                    div { class: "notice", "{l.t(\"grid_limit_active\")} {fmt::power_str(l, w)}" }
                }
                super::flow::FlowDiagram { flows: o.flows.clone(), lang: l }
            }
            div { class: "card span-4",
                h2 { "{l.t(\"today\")}" }
                div { class: "ring-wrap",
                    Ring { value: ss, color: "#1f9d63", label: if has_today { format!("{} %", fmt::pct(ss)) } else { "–".into() } }
                    div { class: "stack",
                        div { class: "mid", "{l.t(\"self_sufficiency\")}" }
                        div { class: "muted", "{fmt::kwh(l, t.consumption)} kWh {l.t(\"consumed\")}" }
                    }
                }
                div { style: "height:16px" }
                div { class: "kv",
                    span { class: "k", span { class: "dot", style: "background:#f2a900" } "{l.t(\"produced\")}" }
                    span { class: "v", "{fmt::kwh(l, t.pv)} kWh" }
                    span { class: "k", span { class: "dot", style: "background:#8a94a6" } "{l.t(\"from_grid\")}" }
                    span { class: "v", "{fmt::kwh(l, t.import)} kWh" }
                    span { class: "k", span { class: "dot", style: "background:#1f9d63" } "{l.t(\"to_grid\")}" }
                    span { class: "v", "{fmt::kwh(l, t.export)} kWh" }
                }
            }
            div { class: "card span-4",
                h2 { "{l.t(\"saved\")}" }
                div { class: "big good num", "{fmt::money(l, o.today_money.saved, &cur)}" }
                div { class: "muted", "{l.t(\"saved_today\")}" }
                div { style: "height:14px" }
                div { class: "kv",
                    if let Some(s) = o.saved_30d {
                        span { class: "k", Icon { name: "leaf" } "{l.t(\"saved_30d\")}" }
                        span { class: "v good", "{fmt::money(l, s, &cur)}" }
                    }
                    span { class: "k", Icon { name: "coin" } "{l.t(\"cost_today\")}" }
                    span { class: "v", "{fmt::money(l, o.today_money.cost, &cur)}" }
                    if let Some(m) = o.month_projection {
                        span { class: "k", Icon { name: "plan" } "{l.t(\"month_forecast\")}" }
                        span { class: "v", "{fmt::money(l, m, &cur)}" }
                    }
                }
            }
            div { class: "card span-4",
                h2 { "{l.t(\"price\")}" }
                if let Some(p) = &o.price {
                    div { class: "row between",
                        div {
                            div { class: "big num", "{fmt::ct(l, p.now)}" }
                            div { class: "muted", "{l.t(\"price_now\")} · {l.t(\"avg_24h\")} {fmt::ct(l, p.mean_24h)}" }
                        }
                    }
                    div { style: "height:12px" }
                    PriceSpark {}
                    div { class: "row", style: "margin-top:10px",
                        span { class: "chip leaf", Icon { name: "bolt" }
                            "{l.t(\"cheapest\")} {fmt::hm(p.cheapest_at.start, &tz)} · {fmt::ct(l, p.cheapest)}"
                        }
                    }
                } else {
                    div { class: "empty", "–" }
                }
            }
            div { class: "card span-4",
                h2 { "{l.t(\"next_up\")}" }
                if o.upcoming.is_empty() {
                    div { class: "muted", "{l.t(\"nothing_planned\")}" }
                } else {
                    div { class: "list",
                        for u in o.upcoming.iter().take(4) {
                            {
                                let tz2 = tz.clone();
                                let text = l.reason(&u.reason, &move |s: &str| s.parse::<jiff::Timestamp>().map(|t| fmt::hm(t, &tz2)).unwrap_or_else(|_| s.to_owned()));
                                rsx! {
                                    div { class: "li",
                                        div { class: "icon-bubble ib-sun", style: "width:34px;height:34px;border-radius:11px", Icon { name: "spark" } }
                                        div { class: "what", div { class: "d", style: "color:var(--ink)", "{text}" } }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !o.alerts.is_empty() {
                div { class: "card span-12",
                    h2 { "{l.t(\"needs_look\")}" }
                    div { class: "list",
                        for a in o.alerts.iter() {
                            {
                                let (title, detail) = alert_text(l, &a.code, &a.subject, &a.detail);
                                let cls = if matches!(a.severity, Severity::Warning | Severity::Error) { "icon-bubble ib-heat" } else { "icon-bubble ib-sky" };
                                rsx! {
                                    div { class: "li",
                                        div { class: cls, style: "width:34px;height:34px;border-radius:11px", Icon { name: "alert" } }
                                        div { class: "what",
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
            for d in o.flows.devices.iter().filter(|d| matches!(d.kind, AssetKind::Wallbox | AssetKind::HeatPump | AssetKind::HeatingRod)) {
                {
                    let (icon, bubble) = for_kind(d.kind);
                    let status = if d.kind == AssetKind::Wallbox {
                        if d.w > 50.0 { l.t("charging") } else if d.connected == Some(true) { l.t("connected") } else { l.t("not_connected") }
                    } else if d.w > 50.0 || d.active { l.t("running") } else { l.t("idle") };
                    rsx! {
                        div { class: "card span-6 dev",
                            div { class: "dev-head",
                                div { class: "icon-bubble {bubble}", Icon { name: icon } }
                                div { style: "flex:1",
                                    div { class: "dev-name", "{d.name}" }
                                    div { class: "dev-sub", "{status}" }
                                }
                                div { class: "mid num", "{fmt::power_str(l, d.w.max(0.0))}" }
                            }
                            if let Some(s) = d.soc {
                                div { class: "row",
                                    div { class: "soc-bar", style: "flex:1", span { style: "width:{s.clamp(0.0, 100.0)}%;background:linear-gradient(90deg,#56a6ff,#2f86eb)" } }
                                    span { class: "num muted", "{s:.0} %" }
                                }
                            }
                            if let Some(t) = d.temperature {
                                div { class: "muted num", "{l.t(\"temperature\")} {t:.1} °C" }
                            }
                            ModeSwitch { id: d.id.clone(), kind: d.kind }
                        }
                    }
                }
            }
            if o.flows.devices.is_empty() {
                div { class: "card span-12",
                    div { class: "row between",
                        div { class: "muted", "{l.t(\"no_devices\")}" }
                        button { class: "btn sun", onclick: move |_| go(ctx, Page::Settings), Icon { name: "search" } "{l.t(\"find_devices\")}" }
                    }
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

/// The next 24 hours of import prices as a soft area.
#[component]
fn PriceSpark() -> Element {
    let ctx = use_context::<Ctx>();
    let live = ctx.live.read();
    let now = ctx.now();
    let end = now.as_second() + 24 * 3600;
    let pts: Vec<(i64, i64, f64)> = live
        .import_prices
        .points()
        .iter()
        .filter(|p| p.interval.end.as_second() > now.as_second() && p.interval.start.as_second() < end)
        .map(|p| {
            (
                p.interval.start.as_second(),
                p.interval.end.as_second(),
                p.price.as_per_kwh(),
            )
        })
        .collect();
    if pts.len() < 2 {
        return rsx! {};
    }
    let (w, h) = (300.0, 64.0);
    let t0 = pts[0].0.max(now.as_second()) as f64;
    let t1 = pts.last().map_or(t0 + 1.0, |p| p.1 as f64);
    let lo = pts.iter().map(|p| p.2).fold(f64::MAX, f64::min).min(0.0);
    let hi = pts.iter().map(|p| p.2).fold(f64::MIN, f64::max).max(lo + 0.01);
    let x = |t: f64| (t - t0) / (t1 - t0).max(1.0) * w;
    let y = |v: f64| h - 4.0 - (v - lo) / (hi - lo) * (h - 10.0);
    let mut d = format!("M0,{h}");
    for (s, e, v) in &pts {
        let sx = x((*s as f64).max(t0));
        d.push_str(&format!(
            " L{:.1},{:.1} L{:.1},{:.1}",
            sx,
            y(*v),
            x(*e as f64),
            y(*v)
        ));
    }
    d.push_str(&format!(" L{w},{h} Z"));
    let line = d.replacen(&format!("M0,{h}"), "M0,0", 1);
    let _ = line;
    let mean = pts.iter().map(|p| p.2).sum::<f64>() / pts.len() as f64;
    let my = y(mean);
    rsx! {
        svg { class: "chart", view_box: "0 0 {w} {h}", preserve_aspect_ratio: "none", style: "height:64px",
            defs {
                linearGradient { id: "pg", x1: "0", y1: "0", x2: "0", y2: "1",
                    stop { offset: "0%", "stop-color": "#2f86eb", "stop-opacity": "0.28" }
                    stop { offset: "100%", "stop-color": "#2f86eb", "stop-opacity": "0.02" }
                }
            }
            path { d: "{d}", fill: "url(#pg)", stroke: "#2f86eb", "stroke-width": "1.5", "vector-effect": "non-scaling-stroke" }
            line { x1: "0", x2: "{w}", y1: "{my}", y2: "{my}", class: "gridl", "stroke-dasharray": "3 4" }
        }
    }
}
