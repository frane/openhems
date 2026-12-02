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
    let pcheap = steps.iter().map(|s| s.import_price).fold(f64::MAX, f64::min);
    let pvmax = steps.iter().map(|s| s.pv_w).fold(0.0_f64, f64::max).max(500.0);
    // Prices as columns in their own band, coloured by how dear they are.
    let (pr0, pr1) = (top1 + 22.0, top1 + 102.0);
    let py = |p: f64| pr1 - (p - pmin) / (pmax - pmin).max(1e-9) * (pr1 - pr0);
    let vy = |v: f64| top1 - v / pvmax * (top1 - top0) * 0.9;
    let mut price_cols: Vec<(f64, f64, f64, String)> = Vec::new();
    let mut pv_d = format!("M{:.1},{top1}", x(t0));
    for s in &steps {
        let (a, b) = (
            x(s.interval.start.as_second() as f64),
            x(s.interval.end.as_second() as f64),
        );
        let level = (s.import_price - pcheap) / (pmax - pcheap).max(1e-9);
        price_cols.push((
            a,
            b,
            py(s.import_price),
            super::scene::level_color(level).to_string(),
        ));
        pv_d.push_str(&format!(" L{a:.1},{:.1} L{b:.1},{:.1}", vy(s.pv_w), vy(s.pv_w)));
    }
    pv_d.push_str(&format!(" L{:.1},{top1} Z", x(t1)));
    let batteries: Vec<_> = site.assets_of(AssetKind::Battery).map(|a| a.id.clone()).collect();
    let (soc0, soc1) = (pr1 + 30.0, pr1 + 100.0);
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
            let color = super::scene::kind_color(a.kind);
            // Contiguous steps become one run.
            let mut spans: Vec<(f64, f64)> = Vec::new();
            for s in steps
                .iter()
                .filter(|s| s.devices.get(&a.id).is_some_and(|d| d.power_w > 50.0 || d.on))
            {
                let (sa, sb) = (
                    x(s.interval.start.as_second() as f64),
                    x(s.interval.end.as_second() as f64),
                );
                match spans.last_mut() {
                    Some(last) if (last.1 - sa).abs() < 0.5 => last.1 = sb,
                    _ => spans.push((sa, sb)),
                }
            }
            (a.name.clone(), color, spans)
        })
        .filter(|r| !r.2.is_empty())
        .collect();
    let rows_top = if soc_d.is_empty() { pr1 + 36.0 } else { soc1 + 40.0 };
    let soc_area = if soc_d.is_empty() {
        String::new()
    } else {
        let first_x = soc_d
            .trim_start_matches('M')
            .split(',')
            .next()
            .unwrap_or("0")
            .to_string();
        let last_x = soc_d
            .split_whitespace()
            .last()
            .and_then(|p| p.trim_start_matches(['M', 'L']).split(',').next())
            .unwrap_or("0")
            .to_string();
        format!("{soc_d} L{last_x},{soc1} L{first_x},{soc1} Z")
    };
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
    // Each reason once, in the planner's order: several slots often share one.
    let mut why: Vec<String> = Vec::new();
    for r in &reasons {
        let tz2 = tz.clone();
        let text = l.reason(r, &move |s: &str| {
            s.parse::<jiff::Timestamp>()
                .map(|t| fmt::hm(t, &tz2))
                .unwrap_or_else(|_| s.to_owned())
        });
        if !why.contains(&text) {
            why.push(text);
        }
    }
    // What the pointer shows over each step: the time, the price, the sun, the battery,
    // the grid and every device that runs.
    let named: Vec<(openhems_model::AssetId, String)> = site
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
        .map(|a| (a.id.clone(), a.name.clone()))
        .collect();
    let hover: Vec<(f64, f64, Vec<String>)> = steps
        .iter()
        .map(|st| {
            let (a, b) = (
                x(st.interval.start.as_second().max(now.as_second()) as f64),
                x(st.interval.end.as_second() as f64),
            );
            let mut lines = vec![format!(
                "{}–{}",
                super::scene::when(l, st.interval.start, &tz, now),
                fmt::hm(st.interval.end, &tz)
            )];
            lines.push(format!("{} {}", l.t("price"), fmt::ct(l, st.import_price)));
            if st.pv_w > 20.0 {
                lines.push(format!("{} {}", l.t("sun"), fmt::power_str(l, st.pv_w)));
            }
            let bw: f64 = batteries
                .iter()
                .filter_map(|id| st.devices.get(id))
                .map(|d| d.power_w)
                .sum();
            let soc: Vec<f64> = batteries
                .iter()
                .filter_map(|id| st.devices.get(id).and_then(|d| d.state))
                .collect();
            if !soc.is_empty() {
                let pct = soc.iter().sum::<f64>() / soc.len() as f64 * 100.0;
                let mut t = format!("{} {pct:.0} %", l.t("battery"));
                if bw > 50.0 {
                    t.push_str(&format!(", {} {}", l.t("charging"), fmt::power_str(l, bw)));
                } else if bw < -50.0 {
                    t.push_str(&format!(", {} {}", l.t("discharging"), fmt::power_str(l, -bw)));
                }
                lines.push(t);
            }
            let g = st.net_grid_w();
            if g.abs() > 50.0 {
                lines.push(format!(
                    "{} {} {}",
                    l.t("grid"),
                    fmt::power_str(l, g.abs()),
                    l.t(if g > 0.0 { "drawing" } else { "feeding_in" })
                ));
            }
            for (id, name) in &named {
                if let Some(d) = st.devices.get(id).filter(|d| d.power_w > 50.0) {
                    lines.push(format!("{name} {}", fmt::power_str(l, d.power_w)));
                }
            }
            (a, b, lines)
        })
        .collect();
    rsx! {
        {head}
        div { class: "bento",
            div { class: "card span-12",
                div { class: "row wrap", style: "gap:18px;margin-bottom:8px",
                    span { class: "chip sky", Icon { name: "coin" } "{l.t(\"planned_cost\")} {fmt::money(l, plan.cost, &cur)}" }
                    span { class: "legend", style: "margin:0",
                        span { span { class: "dot", style: "background:#f2a12e" } "{l.t(\"pv_forecast\")}" }
                        span { span { class: "dot", style: "background:#1a9a6c" } "{l.t(\"cheap_hours\")}" }
                        if !soc_d.is_empty() { span { span { class: "dot", style: "background:#1a9a6c;height:3px;width:14px" } "{l.t(\"battery_plan\")}" } }
                    }
                }
                svg { class: "chart", view_box: "0 0 {w} {h}",
                    defs {
                        linearGradient { id: "pvg", x1: "0", y1: "0", x2: "0", y2: "1",
                            stop { offset: "0%", "stop-color": "#f2a12e", "stop-opacity": "0.35" }
                            stop { offset: "100%", "stop-color": "#f2a12e", "stop-opacity": "0.06" }
                        }
                        linearGradient { id: "socg", x1: "0", y1: "0", x2: "0", y2: "1",
                            stop { offset: "0%", "stop-color": "#1a9a6c", "stop-opacity": "0.16" }
                            stop { offset: "100%", "stop-color": "#1a9a6c", "stop-opacity": "0.02" }
                        }
                    }
                    for (tx, lab, midnight) in ticks.iter() {
                        line { class: "gridl", x1: "{tx}", x2: "{tx}", y1: "{top0}", y2: "{h - 22.0}", "stroke-dasharray": if *midnight { "" } else { "2 4" } }
                        text { x: "{tx}", y: "{h - 6.0}", "text-anchor": "middle", "{lab}" }
                    }
                    path { d: "{pv_d}", fill: "url(#pvg)", stroke: "#f2a12e", "stroke-width": "1.5" }
                    for (a, b, y, c) in price_cols.iter() {
                        rect { x: "{a + 0.6}", y: "{y}", width: "{(b - a - 1.2).max(0.8)}", height: "{(pr1 - y).max(1.5)}", rx: "1.5", fill: "{c}" }
                    }
                    text { x: "{pad_l - 6.0}", y: "{py(pmax) + 4.0}", "text-anchor": "end", "{pmax * 100.0:.0} ct" }
                    text { x: "{pad_l - 6.0}", y: "{py(pmin) + 4.0}", "text-anchor": "end", "{pmin * 100.0:.0}" }
                    if !soc_d.is_empty() {
                        line { class: "gridl", x1: "{pad_l}", x2: "{w}", y1: "{soc0}", y2: "{soc0}" }
                        line { class: "gridl", x1: "{pad_l}", x2: "{w}", y1: "{soc1}", y2: "{soc1}" }
                        text { x: "{pad_l - 6.0}", y: "{soc0 + 4.0}", "text-anchor": "end", "100%" }
                        text { x: "{pad_l - 6.0}", y: "{soc1 + 4.0}", "text-anchor": "end", "0%" }
                        path { d: "{soc_area}", fill: "url(#socg)" }
                        path { d: "{soc_d}", fill: "none", stroke: "#1a9a6c", "stroke-width": "2.5", "stroke-linecap": "round", "stroke-linejoin": "round" }
                    }
                    for (i, (name, color, spans)) in rows.iter().enumerate() {
                        {
                            let ry = rows_top + i as f64 * 30.0;
                            rsx! {
                                text { x: "{pad_l}", y: "{ry - 3.0}", style: "fill:var(--ink-2);font-weight:600", "{name}" }
                                line { x1: "{pad_l}", x2: "{w - 8.0}", y1: "{ry + 4.0}", y2: "{ry + 4.0}", stroke: "#e6e8ec" }
                                for (a, b) in spans.iter() {
                                    rect { x: "{a}", y: "{ry}", width: "{(b - a).max(2.0)}", height: "8", rx: "2", fill: "{color}" }
                                }
                            }
                        }
                    }
                    // Hover (or tap) a moment: a line through all bands and what happens then.
                    for (a, b, lines) in hover.iter() {
                        {
                            let mid = (a + b) / 2.0;
                            let box_w = 196.0;
                            let box_h = 12.0 + lines.len() as f64 * 17.0;
                            let bx = if mid > w / 2.0 { mid - box_w - 10.0 } else { mid + 10.0 };
                            rsx! {
                                g { class: "hov", tabindex: "0",
                                    rect { class: "hit", x: "{a}", y: "{top0}", width: "{(b - a).max(1.0)}", height: "{h - 22.0 - top0}" }
                                    line { class: "cross", x1: "{mid}", x2: "{mid}", y1: "{top0}", y2: "{h - 22.0}" }
                                    g { class: "tip",
                                        rect { x: "{bx}", y: "{top0}", width: "{box_w}", height: "{box_h}", rx: "8" }
                                        for (i, t) in lines.iter().enumerate() {
                                            text { class: if i == 0 { "t0" } else { "" }, x: "{bx + 10.0}", y: "{top0 + 20.0 + i as f64 * 17.0}", "{t}" }
                                        }
                                    }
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
                    for text in why.iter() {
                        div { class: "li",
                            div { class: "icon-bubble ib-sun", style: "width:34px;height:34px;border-radius:11px", Icon { name: "spark" } }
                            div { class: "what", div { class: "t", style: "font-weight:500", "{text}" } }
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
