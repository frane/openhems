//! Statistics: where the energy came from and went, per day, week, month or year.

use dioxus::prelude::*;
use jiff::civil::Date;
use openhems_api::views::{EnergyTotals, Period, Stats};

use super::Ctx;
use crate::backend::Backend;
use crate::fmt;
use crate::icons::Icon;
use crate::text::Locale;

use super::scene::{BATTERY as LEAF, GRID, SOLAR as SUN};

fn shift(d: Date, p: Period, n: i64) -> Date {
    let span = match p {
        Period::Day => jiff::Span::new().days(n),
        Period::Week => jiff::Span::new().weeks(n),
        Period::Month => jiff::Span::new().months(n),
        Period::Year => jiff::Span::new().years(n),
    };
    d.checked_add(span).unwrap_or(d)
}

fn title(l: Locale, p: Period, d: Date) -> String {
    match p {
        Period::Day => {
            if l.de() {
                format!(
                    "{}. {} {}",
                    d.day(),
                    fmt::month_long(l, d.month() as u8),
                    d.year()
                )
            } else {
                format!(
                    "{} {}, {}",
                    fmt::month_long(l, d.month() as u8),
                    d.day(),
                    d.year()
                )
            }
        }
        Period::Week => {
            let wk = d.iso_week_date().week();
            if l.de() {
                format!("KW {wk} · {}", d.year())
            } else {
                format!("Week {wk} · {}", d.year())
            }
        }
        Period::Month => format!("{} {}", fmt::month_long(l, d.month() as u8), d.year()),
        Period::Year => format!("{}", d.year()),
    }
}

fn delta(now: f64, prev: f64) -> Option<String> {
    (prev > 0.05).then(|| {
        let p = (now / prev - 1.0) * 100.0;
        format!("{}{:.0} %", if p >= 0.0 { "+" } else { "" }, p)
    })
}

#[component]
pub fn StatsPage() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut period = use_signal(|| Period::Day);
    let today = ctx.now().to_zoned_datetime(ctx.tz()).date();
    let mut date = use_signal(|| today);
    let mut data = use_signal(|| None::<Stats>);
    let _load = use_resource(move || {
        let be = be.clone();
        let p = *period.read();
        let d = *date.read();
        async move {
            let s = be.stats(p, Some(d)).await;
            data.set(s);
        }
    });
    let p = *period.read();
    let d = *date.read();
    let cur = ctx.currency();
    let s = data.read().clone();
    rsx! {
        div { class: "page-head",
            div {
                h1 { "{l.t(\"nav_stats\")}" }
                div { class: "sub row",
                    button { class: "btn soft small", onclick: move |_| { let n = shift(*date.read(), *period.read(), -1); date.set(n); }, Icon { name: "left" } }
                    span { style: "min-width:150px;text-align:center;font-weight:600;color:var(--ink)", "{title(l, p, d)}" }
                    button { class: "btn soft small", disabled: shift(d, p, 1) > today, onclick: move |_| { let n = shift(*date.read(), *period.read(), 1); date.set(n); }, Icon { name: "right" } }
                }
            }
            div { class: "seg",
                for (key, pp) in [("day", Period::Day), ("week", Period::Week), ("month", Period::Month), ("year", Period::Year)] {
                    button { class: if p == pp { "on" } else { "" }, onclick: move |_| period.set(pp), "{l.t(key)}" }
                }
            }
        }
        match s {
            None => rsx! { div { class: "card", div { class: "empty", "…" } } },
            Some(s) => {
                let t = s.totals;
                let empty = t.consumption < 0.01 && t.pv < 0.01;
                rsx! {
                    div { class: "bento",
                        div { class: "span-12",
                            div { class: "kpis",
                                Kpi { label: l.t("produced"), value: format!("{} kWh", fmt::kwh(l, t.pv)), note: delta(t.pv, s.previous.pv).map(|d| format!("{d} {}", l.t("vs_previous"))) }
                                Kpi { label: l.t("consumed"), value: format!("{} kWh", fmt::kwh(l, t.consumption)), note: delta(t.consumption, s.previous.consumption).map(|d| format!("{d} {}", l.t("vs_previous"))) }
                                Kpi { label: l.t("self_sufficiency"), value: s.self_sufficiency.map_or("–".into(), |v| format!("{} %", fmt::pct(v))), note: None }
                                Kpi { label: l.t("self_consumption"), value: s.self_consumption.map_or("–".into(), |v| format!("{} %", fmt::pct(v))), note: None }
                                Kpi { label: l.t("cost"), value: fmt::money(l, s.money.cost, &cur), note: None }
                                Kpi { label: l.t("saved"), value: fmt::money(l, s.money.saved, &cur), note: Some(l.t("export_revenue").to_string() + " " + &fmt::money(l, s.money.export_revenue, &cur)) }
                            }
                        }
                        div { class: "card span-8",
                            h2 { "{l.t(\"energy_mix\")}" }
                            if empty {
                                div { class: "empty", "{l.t(\"no_data\")}" }
                            } else {
                                Bars { stats: s.clone(), lang: l, compact: false, on_pick: move |day: Date| { period.set(Period::Day); date.set(day); } }
                                Bars { stats: s.clone(), lang: l, compact: true, on_pick: move |day: Date| { period.set(Period::Day); date.set(day); } }
                                div { class: "legend",
                                    span { span { class: "dot", style: "background:{SUN}" } "{l.t(\"production\")}" }
                                    span { span { class: "dot", style: "background:{SUN};opacity:.55" } "{l.t(\"direct_solar\")}" }
                                    span { span { class: "dot", style: "background:{LEAF}" } "{l.t(\"from_battery\")}" }
                                    span { span { class: "dot", style: "background:{GRID}" } "{l.t(\"from_grid\")}" }
                                }
                            }
                        }
                        div { class: "card span-4",
                            h2 { "{l.t(\"consumed\")}" }
                            Mix { t: t, lang: l }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn Kpi(label: &'static str, value: String, note: Option<String>) -> Element {
    rsx! {
        div { class: "kpi",
            div { class: "l", "{label}" }
            div { class: "v", "{value}" }
            if let Some(n) = note { div { class: "d", "{n}" } }
        }
    }
}

/// Composition of consumption by source, as one bar and numbers.
#[component]
fn Mix(t: EnergyTotals, lang: Locale) -> Element {
    let l = lang;
    let c = t.consumption.max(1e-9);
    let grid = t.import.min(c);
    let bat = t.discharge.min(c - grid);
    let sun = (c - grid - bat).max(0.0);
    let w = |x: f64| format!("{:.1}%", x / c * 100.0);
    rsx! {
        div { class: "big num", "{fmt::kwh(l, t.consumption)}" small { "kWh" } }
        div { style: "height:14px" }
        div { class: "bar",
            span { style: "width:{w(sun)};background:{SUN};opacity:.55" }
            span { style: "width:{w(bat)};background:{LEAF}" }
            span { style: "width:{w(grid)};background:{GRID}" }
        }
        div { style: "height:16px" }
        div { class: "kv",
            span { class: "k", span { class: "dot", style: "background:{SUN};opacity:.55" } "{l.t(\"direct_solar\")}" }
            span { class: "v", "{fmt::kwh(l, sun)} kWh" }
            span { class: "k", span { class: "dot", style: "background:{LEAF}" } "{l.t(\"from_battery\")}" }
            span { class: "v", "{fmt::kwh(l, bat)} kWh" }
            span { class: "k", span { class: "dot", style: "background:{GRID}" } "{l.t(\"from_grid\")}" }
            span { class: "v", "{fmt::kwh(l, grid)} kWh" }
            span { class: "k", Icon { name: "leaf" } "{l.t(\"to_grid\")}" }
            span { class: "v", "{fmt::kwh(l, t.export)} kWh" }
            span { class: "k", Icon { name: "battery" } "{l.t(\"charged\")}" }
            span { class: "v", "{fmt::kwh(l, t.charge)} kWh" }
        }
    }
}

/// A mirror: production rises above the line, consumption hangs below it, split by where it
/// came from (sun directly, battery, grid). A tap on a day of a week or month opens it.
#[component]
fn Bars(stats: Stats, lang: Locale, on_pick: EventHandler<Date>, compact: bool) -> Element {
    let ctx = use_context::<Ctx>();
    let l = lang;
    let tz = ctx.tz();
    let (w, h, pad_l, pad_b) = if compact {
        (400.0_f64, 300.0_f64, 70.0_f64, 26.0_f64)
    } else {
        (760.0_f64, 320.0_f64, 76.0_f64, 26.0_f64)
    };
    let n = stats.buckets.len().max(1);
    let slots = match stats.period {
        Period::Day => 24,
        Period::Week => 7,
        Period::Month => n.max(28),
        Period::Year => 12,
    }
    .max(n);
    let up = stats
        .buckets
        .iter()
        .map(|b| b.energy.pv)
        .fold(0.0_f64, f64::max)
        .max(0.05);
    let down = stats
        .buckets
        .iter()
        .map(|b| b.energy.consumption)
        .fold(0.0_f64, f64::max)
        .max(0.05);
    let avail = h - pad_b - 22.0;
    let k = avail / (up + down);
    let mid = 10.0 + up * k;
    let step = (w - pad_l) / slots as f64;
    let bw = (step * 0.64).max(2.0);
    let r = (bw * 0.28).min(5.0);
    let start = stats.interval.start;
    rsx! {
        svg { class: if compact { "chart mirror compact" } else { "chart mirror wide" }, view_box: "0 0 {w} {h}",
            defs {
                linearGradient { id: "prod", x1: "0", y1: "0", x2: "0", y2: "1",
                    stop { offset: "0%", "stop-color": "#f2a12e" }
                    stop { offset: "100%", "stop-color": "#f2a12e", "stop-opacity": "0.75" }
                }
            }
            text { class: "side", x: "{pad_l - 8.0}", y: "{mid - 8.0}", "text-anchor": "end", "{l.t(\"produced\")}" }
            text { class: "side", x: "{pad_l - 8.0}", y: "{mid + 18.0}", "text-anchor": "end", "{l.t(\"consumed\")}" }
            if up * k > 40.0 {
                text { x: "{pad_l - 8.0}", y: "{mid - up * k + 10.0}", "text-anchor": "end", "{fmt::kwh(l, up)}" }
            }
            if down * k > 40.0 {
                text { x: "{pad_l - 8.0}", y: "{mid + down * k}", "text-anchor": "end", "{fmt::kwh(l, down)}" }
            }
            for b in stats.buckets.iter() {
                {
                    let idx = match stats.period {
                        Period::Day => ((b.interval.start.as_second() - start.as_second()) / 3600) as usize,
                        Period::Week | Period::Month => ((b.interval.start.as_second() - start.as_second() + 7200) / 86_400) as usize,
                        Period::Year => b.interval.start.to_zoned_datetime(tz.clone()).month() as usize - 1,
                    };
                    let x = pad_l + step * idx as f64 + (step - bw) / 2.0;
                    let e = b.energy;
                    let c = e.consumption;
                    let grid = e.import.min(c);
                    let bat = e.discharge.min(c - grid);
                    let sun = (c - grid - bat).max(0.0);
                    let (hs, hb, hg) = (sun * k, bat * k, grid * k);
                    let hp = e.pv * k;
                    let day = b.interval.start.to_zoned_datetime(tz.clone()).date();
                    let pickable = matches!(stats.period, Period::Week | Period::Month);
                    let label = match stats.period {
                        Period::Day => (idx % if compact { 6 } else { 3 } == 0).then(|| format!("{idx:02}")),
                        Period::Week => Some(format!("{}", day.day())),
                        Period::Month => (day.day() == 1 || day.day() % if compact { 10 } else { 5 } == 0).then(|| format!("{}", day.day())),
                        Period::Year => Some(fmt::month_short(l, day.month() as u8).to_string()),
                    };
                    rsx! {
                        g { class: if pickable { "col pick" } else { "col" },
                            onclick: move |_| if pickable { on_pick.call(day) },
                            if hp > 0.5 {
                                rect { class: "b", x: "{x}", y: "{mid - hp - 2.0}", width: "{bw}", height: "{hp}", rx: "{r}", fill: "url(#prod)" }
                            }
                            if hs > 0.3 { rect { class: "b", x: "{x}", y: "{mid + 2.0}", width: "{bw}", height: "{hs}", fill: "{SUN}", "fill-opacity": "0.55" } }
                            if hb > 0.3 { rect { class: "b", x: "{x}", y: "{mid + 2.0 + hs}", width: "{bw}", height: "{hb}", fill: "{LEAF}" } }
                            if hg > 0.3 { rect { class: "b", x: "{x}", y: "{mid + 2.0 + hs + hb}", width: "{bw}", height: "{hg}", fill: "{GRID}" } }
                            if let Some(t) = label {
                                text { x: "{x + bw / 2.0}", y: "{h - 6.0}", "text-anchor": "middle", "{t}" }
                            }
                        }
                    }
                }
            }
            line { class: "axis", x1: "{pad_l}", x2: "{w}", y1: "{mid}", y2: "{mid}" }
        }
    }
}
