//! The plan: prices, sun, battery and device runs over the coming hours, with reasons.

use dioxus::prelude::*;
use openhems_model::AssetKind;

use super::Ctx;
use crate::backend::Backend;
use crate::fmt;
use crate::icons::Icon;

#[component]
pub fn PlanPage() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let live = ctx.live.read().clone();
    let tz = ctx.tz();
    let cur = ctx.currency();
    let now = ctx.now();
    let head = rsx! {
        div { class: "page-head",
            div {
                h1 { "{l.t(\"plan_title\")}" }
                div { class: "sub", "{l.t(\"plan_sub\")}" }
            }
            if be.can_operate() {
                button { class: "btn soft",
                    onclick: move |_| {
                        let be = be.clone();
                        spawn(async move {
                            match be.replan().await {
                                Ok(()) => ctx.say(l.t("replan")),
                                Err(e) => ctx.say(e),
                            }
                        });
                    },
                    Icon { name: "refresh" } "{l.t(\"replan\")}"
                }
            }
        }
    };
    let Some(plan) = live.plan.clone() else {
        return rsx! { {head} div { class: "card", div { class: "empty", "{l.t(\"no_plan\")}" } } };
    };
    let Some(site) = live.site.clone() else {
        return rsx! { {head} };
    };
    let steps: Vec<_> = plan
        .steps
        .iter()
        .filter(|s| s.interval.end > now)
        .cloned()
        .collect();
    if steps.is_empty() {
        return rsx! { {head} div { class: "card", div { class: "empty", "{l.t(\"no_plan\")}" } } };
    }
    let t0 = steps[0].interval.start.as_second().max(now.as_second()) as f64;
    let t1 = steps
        .last()
        .map_or(t0 + 3600.0, |s| s.interval.end.as_second() as f64);
    let (w, pad_l) = (900.0_f64, 40.0_f64);
    let x = |t: f64| pad_l + (t.clamp(t0, t1) - t0) / (t1 - t0).max(1.0) * (w - pad_l - 8.0);
    // Top band: price (step line) and PV (area); middle: battery SoC; bottom: device rows.
    let (top0, top1) = (12.0_f64, 150.0_f64);
    let pmax = steps
        .iter()
        .map(|s| s.import_price)
        .fold(0.0_f64, f64::max)
        .max(0.01);
    let pmin = steps
        .iter()
        .map(|s| s.import_price)
        .fold(f64::MAX, f64::min)
        .min(0.0);
    let pvmax = steps.iter().map(|s| s.pv_w).fold(0.0_f64, f64::max).max(500.0);
    let py = |p: f64| top1 - (p - pmin) / (pmax - pmin).max(1e-9) * (top1 - top0);
    let vy = |v: f64| top1 - v / pvmax * (top1 - top0) * 0.9;
    let mut price_d = String::new();
    let mut pv_d = format!("M{:.1},{top1}", x(t0));
    for s in &steps {
        let (a, b) = (
            x(s.interval.start.as_second() as f64),
            x(s.interval.end.as_second() as f64),
        );
        price_d.push_str(&format!(
            "{}{a:.1},{:.1} L{b:.1},{:.1} ",
            if price_d.is_empty() { "M" } else { "L" },
            py(s.import_price),
            py(s.import_price)
        ));
        pv_d.push_str(&format!(" L{a:.1},{:.1} L{b:.1},{:.1}", vy(s.pv_w), vy(s.pv_w)));
    }
    pv_d.push_str(&format!(" L{:.1},{top1} Z", x(t1)));
    let batteries: Vec<_> = site.assets_of(AssetKind::Battery).map(|a| a.id.clone()).collect();
    let (soc0, soc1) = (170.0_f64, 240.0_f64);
    let mut soc_d = String::new();
    for s in &steps {
        let v: Vec<f64> = batteries
            .iter()
            .filter_map(|id| s.devices.get(id).and_then(|d| d.state))
            .collect();
        if v.is_empty() {
            continue;
        }
        let soc = v.iter().sum::<f64>() / v.len() as f64;
        let yv = soc1 - soc.clamp(0.0, 1.0) * (soc1 - soc0);
        soc_d.push_str(&format!(
            "{}{:.1},{yv:.1} ",
            if soc_d.is_empty() { "M" } else { "L" },
            x(s.interval.end.as_second() as f64)
        ));
    }
    let rows: Vec<(String, &'static str, Vec<(f64, f64)>)> = site
        .assets
        .iter()
        .filter(|a| {
            matches!(
                a.kind,
                AssetKind::Wallbox
                    | AssetKind::HeatPump
                    | AssetKind::HeatingRod
                    | AssetKind::Appliance
                    | AssetKind::Load
            )
        })
        .map(|a| {
            let color = match a.kind {
                AssetKind::Wallbox => "#2f86eb",
                AssetKind::HeatPump | AssetKind::HeatingRod => "#ef6a4c",
                _ => "#7a5af8",
            };
            let spans: Vec<(f64, f64)> = steps
                .iter()
                .filter(|s| s.devices.get(&a.id).is_some_and(|d| d.power_w > 50.0 || d.on))
                .map(|s| {
                    (
                        x(s.interval.start.as_second() as f64),
                        x(s.interval.end.as_second() as f64),
                    )
                })
                .collect();
            (a.name.clone(), color, spans)
        })
        .filter(|r| !r.2.is_empty())
        .collect();
    let rows_top = if soc_d.is_empty() { 172.0 } else { 258.0 };
    let h = rows_top + rows.len() as f64 * 30.0 + 26.0;
    // Hour ticks every 3 h (local).
    let mut ticks = Vec::new();
    let mut t = (t0 as i64 / 3600 + 1) * 3600;
    while (t as f64) < t1 {
        let ts = jiff::Timestamp::from_second(t).unwrap_or(now);
        let hh = ts.to_zoned_datetime(tz.clone()).hour();
        if hh % 3 == 0 {
            ticks.push((
                x(t as f64),
                if hh == 0 {
                    fmt::day_label(l, ts, &tz, now)
                } else {
                    format!("{hh}:00")
                },
                hh == 0,
            ));
        }
        t += 3600;
    }
    let reasons = plan.explanation.clone();
    rsx! {
        {head}
        div { class: "bento",
            div { class: "card span-12",
                div { class: "row wrap", style: "gap:18px;margin-bottom:8px",
                    span { class: "chip sky", Icon { name: "coin" } "{l.t(\"planned_cost\")} {fmt::money(l, plan.cost, &cur)}" }
                    span { class: "legend", style: "margin:0",
                        span { span { class: "dot", style: "background:#2f86eb" } "{l.t(\"price\")}" }
                        span { span { class: "dot", style: "background:#f2a900" } "{l.t(\"pv_forecast\")}" }
                        if !soc_d.is_empty() { span { span { class: "dot", style: "background:#1f9d63" } "{l.t(\"battery_plan\")}" } }
                    }
                }
                svg { class: "chart", view_box: "0 0 {w} {h}",
                    defs {
                        linearGradient { id: "pvg", x1: "0", y1: "0", x2: "0", y2: "1",
                            stop { offset: "0%", "stop-color": "#f2a900", "stop-opacity": "0.35" }
                            stop { offset: "100%", "stop-color": "#f2a900", "stop-opacity": "0.04" }
                        }
                    }
                    for (tx, lab, midnight) in ticks.iter() {
                        line { class: "gridl", x1: "{tx}", x2: "{tx}", y1: "{top0}", y2: "{h - 22.0}", "stroke-dasharray": if *midnight { "" } else { "2 4" } }
                        text { x: "{tx}", y: "{h - 6.0}", "text-anchor": "middle", "{lab}" }
                    }
                    path { d: "{pv_d}", fill: "url(#pvg)", stroke: "none" }
                    path { d: "{price_d}", fill: "none", stroke: "#2f86eb", "stroke-width": "2", "stroke-linejoin": "round" }
                    text { x: "{pad_l - 6.0}", y: "{py(pmax) + 4.0}", "text-anchor": "end", "{pmax * 100.0:.0}" }
                    text { x: "{pad_l - 6.0}", y: "{py(pmin) + 4.0}", "text-anchor": "end", "{pmin * 100.0:.0}" }
                    if !soc_d.is_empty() {
                        line { class: "gridl", x1: "{pad_l}", x2: "{w}", y1: "{soc0}", y2: "{soc0}" }
                        line { class: "gridl", x1: "{pad_l}", x2: "{w}", y1: "{soc1}", y2: "{soc1}" }
                        text { x: "{pad_l - 6.0}", y: "{soc0 + 4.0}", "text-anchor": "end", "100%" }
                        text { x: "{pad_l - 6.0}", y: "{soc1 + 4.0}", "text-anchor": "end", "0%" }
                        path { d: "{soc_d}", fill: "none", stroke: "#1f9d63", "stroke-width": "2.5", "stroke-linecap": "round", "stroke-linejoin": "round" }
                    }
                    for (i, (name, color, spans)) in rows.iter().enumerate() {
                        {
                            let ry = rows_top + i as f64 * 30.0;
                            rsx! {
                                text { x: "{pad_l}", y: "{ry - 3.0}", style: "fill:var(--ink-2);font-weight:600", "{name}" }
                                rect { x: "{pad_l}", y: "{ry}", width: "{w - pad_l - 8.0}", height: "10", rx: "5", fill: "rgba(20,28,40,0.05)" }
                                for (a, b) in spans.iter() {
                                    rect { x: "{a}", y: "{ry}", width: "{(b - a).max(2.0)}", height: "10", rx: "5", fill: "{color}" }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "card span-12",
                h2 { "{l.t(\"why\")}" }
                if reasons.is_empty() {
                    div { class: "muted", "{l.t(\"nothing_planned\")}" }
                }
                div { class: "list",
                    for r in reasons.iter() {
                        {
                            let tz2 = tz.clone();
                            let text = l.reason(r, &move |s: &str| s.parse::<jiff::Timestamp>().map(|t| fmt::hm(t, &tz2)).unwrap_or_else(|_| s.to_owned()));
                            rsx! {
                                div { class: "li",
                                    div { class: "icon-bubble ib-sun", style: "width:34px;height:34px;border-radius:11px", Icon { name: "spark" } }
                                    div { class: "what", div { class: "t", style: "font-weight:500", "{text}" } }
                                }
                            }
                        }
                    }
                }
            }
            if !live.goals.is_empty() {
                div { class: "card span-12",
                    h2 { "{l.t(\"goals\")}" }
                    div { class: "list",
                        for g in live.goals.iter() {
                            div { class: "li",
                                div { class: "icon-bubble ib-sky", style: "width:34px;height:34px;border-radius:11px", Icon { name: "check" } }
                                div { class: "what",
                                    div { class: "t", "{ctx.asset_name(&g.asset)}" }
                                    div { class: "d", "{fmt::day_label(l, g.by, &tz, now)} {fmt::hm(g.by, &tz)}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
