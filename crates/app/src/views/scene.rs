//! The pictures of the home screen, drawn as precise charts: today's power curve, the
//! flow from sources to uses, charge gauges, and the next day's prices and plan.
//!
//! Colour is semantic and sparse: solar, battery, grid and use. Everything else is ink.

use dioxus::prelude::*;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use openhems_api::scene::{FlowLink, Sky, Slot};
use openhems_api::views::Flows;
use openhems_model::AssetKind;
use openhems_units::Interval;

use crate::fmt;
use crate::text::Locale;

pub const SOLAR: &str = "#f5a524";
pub const BATTERY: &str = "#12a571";
pub const GRID: &str = "#8a94a3";
pub const USE: &str = "#6e56cf";
pub const HEAT: &str = "#d9573c";
pub const INK: &str = "#1a1f27";
pub const RULE: &str = "#e6e8ec";

/// Colour of an asset in flows and plans: storage is battery green, everything that uses
/// power is the one "use" colour.
pub fn kind_color(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Battery => BATTERY,
        _ => USE,
    }
}

/// Price columns: cheap hours stand out in green, the rest stays neutral.
pub fn level_color(level: f64) -> &'static str {
    if level <= 0.25 {
        BATTERY
    } else if level >= 0.8 {
        "#b9c0ca"
    } else {
        "#d6dbe1"
    }
}

fn polyline(pts: &[(f64, f64)]) -> String {
    let mut d = String::new();
    for (i, (x, y)) in pts.iter().enumerate() {
        d.push_str(&format!("{}{x:.1},{y:.1} ", if i == 0 { "M" } else { "L" }));
    }
    d
}

/// Splits a 15-minute series at gaps of more than half an hour.
fn runs(pts: &[(Timestamp, f64)]) -> Vec<Vec<(Timestamp, f64)>> {
    let mut out: Vec<Vec<(Timestamp, f64)>> = Vec::new();
    for p in pts {
        match out.last_mut() {
            Some(r)
                if r.last()
                    .is_some_and(|q| p.0.as_second() - q.0.as_second() <= 1800) =>
            {
                r.push(*p)
            }
            _ => out.push(vec![*p]),
        }
    }
    out
}

// ---------------------------------------------------------------- Today's curve

#[derive(Clone, Copy, PartialEq)]
struct DayGeo {
    w: f64,
    h: f64,
    pad_l: f64,
    pad_b: f64,
    font: f64,
}

const DAY_WIDE: DayGeo = DayGeo {
    w: 760.0,
    h: 250.0,
    pad_l: 44.0,
    pad_b: 26.0,
    font: 11.5,
};
const DAY_COMPACT: DayGeo = DayGeo {
    w: 380.0,
    h: 220.0,
    pad_l: 36.0,
    pad_b: 26.0,
    font: 11.5,
};

/// Today as a chart: solar production (measured as a filled curve, expected as a dashed
/// line), consumption as a line, daylight on the axis, now as a hairline.
#[component]
pub fn DayChart(sky: Sky, now: Timestamp, tz: TimeZone, lang: Locale, wide: bool) -> Element {
    let l = lang;
    let _ = &tz;
    let g = if wide { DAY_WIDE } else { DAY_COMPACT };
    let Some(day) = sky.day else {
        return rsx! {};
    };
    let (t0, t1) = (day.start.as_second() as f64, day.end.as_second() as f64);
    let base = g.h - g.pad_b;
    let top = 26.0;
    let x = move |t: Timestamp| g.pad_l + (t.as_second() as f64 - t0) / (t1 - t0) * (g.w - g.pad_l - 6.0);
    // Scale: a round number of kW above the highest value of the day.
    let peak = sky.pv_scale_w.max(500.0) / 1000.0;
    let step = if peak > 8.0 {
        4.0
    } else if peak > 4.0 {
        2.0
    } else {
        1.0
    };
    let max_kw = (peak / step).ceil() * step;
    let y = move |w: f64| base - (w / 1000.0 / max_kw).clamp(0.0, 1.05) * (base - top);
    // Points sit in the middle of their quarter hour.
    let mid = |t: Timestamp| Timestamp::from_second(t.as_second() + 450).unwrap_or(t);
    let mut pv_area = Vec::new();
    let mut pv_lines = Vec::new();
    for r in runs(&sky.pv_actual) {
        let pts: Vec<(f64, f64)> = r.iter().map(|(t, w)| (x(mid(*t)), y(*w))).collect();
        if pts.len() < 2 {
            continue;
        }
        let mut d = polyline(&pts);
        d.push_str(&format!(
            "L{:.1},{base} L{:.1},{base} Z",
            pts[pts.len() - 1].0,
            pts[0].0
        ));
        pv_area.push(d);
        pv_lines.push(polyline(&pts));
    }
    let use_lines: Vec<String> = runs(&sky.use_actual)
        .iter()
        .filter(|r| r.len() > 1)
        .map(|r| polyline(&r.iter().map(|(t, w)| (x(mid(*t)), y(*w))).collect::<Vec<_>>()))
        .collect();
    let mut fc: Vec<(f64, f64)> = Vec::new();
    if let Some(last) = sky
        .pv_actual
        .last()
        .filter(|p| now.as_second() - p.0.as_second() <= 1800)
    {
        fc.push((x(mid(last.0)), y(last.1)));
    }
    // The forecast comes in hourly steps; draw it through the middle of each hour.
    let mut hourly: Vec<(i64, f64, u32)> = Vec::new();
    for (t, w) in &sky.pv_forecast {
        let hr = t.as_second() - t.as_second().rem_euclid(3600);
        match hourly.last_mut() {
            Some(h) if h.0 == hr => {
                h.1 += w;
                h.2 += 1;
            }
            _ => hourly.push((hr, *w, 1)),
        }
    }
    for (hr, sum, n) in hourly {
        let t = Timestamp::from_second(hr + 1800).unwrap_or(now);
        if t > now && t.as_second() as f64 <= t1 {
            fc.push((x(t), y(sum / f64::from(n))));
        }
    }
    let fc_d = polyline(&fc);
    let nx = x(now);
    let now_pv = sky.pv_actual.last().map_or(0.0, |p| p.1);
    let ticks: Vec<f64> = (0..=((max_kw / step) as usize))
        .map(|i| i as f64 * step)
        .collect();
    let hours: Vec<(f64, String)> = (0..=24)
        .step_by(if wide { 3 } else { 6 })
        .map(|h| {
            let t = Timestamp::from_second(day.start.as_second() + h * 3600).unwrap_or(day.start);
            (x(t), format!("{h:02}"))
        })
        .collect();
    let id = if wide { "w" } else { "c" };
    rsx! {
        svg { class: if wide { "daychart wide" } else { "daychart compact" }, view_box: "0 0 {g.w} {g.h}", role: "img",
            defs {
                linearGradient { id: "pvfill-{id}", x1: "0", y1: "0", x2: "0", y2: "1",
                    stop { offset: "0%", "stop-color": SOLAR, "stop-opacity": "0.30" }
                    stop { offset: "100%", "stop-color": SOLAR, "stop-opacity": "0.05" }
                }
            }
            for v in ticks.iter() {
                line { x1: "{g.pad_l}", x2: "{g.w - 6.0}", y1: "{y(*v * 1000.0)}", y2: "{y(*v * 1000.0)}", stroke: RULE }
                text { class: "ax", x: "{g.pad_l - 8.0}", y: "{y(*v * 1000.0) + 4.0}", "text-anchor": "end", font_size: "{g.font}", "{v:.0}" }
            }
            text { class: "ax", x: "{g.pad_l - 8.0}", y: "{top - 14.0}", "text-anchor": "end", font_size: "{g.font}", "kW" }
            for (hx, lab) in hours.iter() {
                text { class: "ax", x: "{hx}", y: "{g.h - 6.0}", "text-anchor": "middle", font_size: "{g.font}", "{lab}" }
            }
            if let (Some(r), Some(s)) = (sky.sunrise, sky.sunset) {
                rect { x: "{x(r)}", y: "{base - 1.0}", width: "{(x(s) - x(r)).max(0.0)}", height: "3", rx: "1.5", fill: SOLAR, "fill-opacity": "0.45" }
            }
            for d in pv_area.iter() { path { d: "{d}", fill: "url(#pvfill-{id})" } }
            for d in pv_lines.iter() { path { d: "{d}", fill: "none", stroke: SOLAR, "stroke-width": "2", "stroke-linejoin": "round" } }
            if fc.len() > 1 {
                path { d: "{fc_d}", fill: "none", stroke: SOLAR, "stroke-width": "1.6", "stroke-dasharray": "3 4", "stroke-linejoin": "round" }
            }
            for d in use_lines.iter() { path { d: "{d}", fill: "none", stroke: USE, "stroke-width": "1.6", "stroke-linejoin": "round" } }
            line { x1: "{nx}", x2: "{nx}", y1: "{top}", y2: "{base}", stroke: INK, "stroke-opacity": "0.3" }
            circle { cx: "{nx}", cy: "{y(now_pv)}", r: "4", fill: "#fff", stroke: SOLAR, "stroke-width": "2" }
            text { class: "ax", x: "{nx}", y: "{top - 6.0}", "text-anchor": "middle", font_size: "{g.font}", "{l.t(\"now\")}" }
        }
    }
}

// ---------------------------------------------------------------- Flow

struct RNode {
    key: String,
    label: String,
    color: &'static str,
    w: f64,
    y: f64,
    h: f64,
    used: f64,
}

#[derive(Clone, Copy, PartialEq)]
struct RiverGeo {
    w: f64,
    lx: f64,
    rx: f64,
    gap: f64,
    per_node: f64,
}

const RIVER_WIDE: RiverGeo = RiverGeo {
    w: 640.0,
    lx: 140.0,
    rx: 486.0,
    gap: 20.0,
    per_node: 66.0,
};
const RIVER_COMPACT: RiverGeo = RiverGeo {
    w: 360.0,
    lx: 88.0,
    rx: 270.0,
    gap: 16.0,
    per_node: 62.0,
};

/// Power from sources (left) to uses (right); each band is as wide as its power and
/// carries the colour of its source.
#[component]
pub fn River(flows: Flows, links: Vec<FlowLink>, lang: Locale, wide: bool) -> Element {
    let l = lang;
    let g = if wide { RIVER_WIDE } else { RIVER_COMPACT };
    let total: f64 = links.iter().map(|k| k.w).sum();
    if total < 5.0 {
        return rsx! { div { class: "river-still", "{l.t(\"river_still\")}" } };
    }
    let src_def = |k: &str| -> (&'static str, String) {
        match k {
            "pv" => (SOLAR, l.t("solar").into()),
            "battery" => (BATTERY, l.t("battery").into()),
            _ => (GRID, l.t("grid").into()),
        }
    };
    let dst_def = |k: &str| -> (&'static str, String) {
        match k {
            "house" => (USE, l.t("house").into()),
            "battery" => (BATTERY, l.t("battery").into()),
            "grid" => (GRID, l.t("feed_in").into()),
            id => flows
                .devices
                .iter()
                .find(|d| d.id.as_str() == id)
                .map_or((USE, id.to_string()), |d| (USE, d.name.clone())),
        }
    };
    let mut left: Vec<RNode> = Vec::new();
    let mut right: Vec<RNode> = Vec::new();
    for k in &links {
        if let Some(n) = left.iter_mut().find(|n| n.key == k.from) {
            n.w += k.w;
        } else {
            let (c, lab) = src_def(&k.from);
            left.push(RNode {
                key: k.from.clone(),
                label: lab,
                color: c,
                w: k.w,
                y: 0.0,
                h: 0.0,
                used: 0.0,
            });
        }
        if let Some(n) = right.iter_mut().find(|n| n.key == k.to) {
            n.w += k.w;
        } else {
            let (c, lab) = dst_def(&k.to);
            right.push(RNode {
                key: k.to.clone(),
                label: lab,
                color: c,
                w: k.w,
                y: 0.0,
                h: 0.0,
                used: 0.0,
            });
        }
    }
    let order = |k: &str| match k {
        "house" => 0,
        "battery" => 8,
        "grid" => 9,
        _ => 1,
    };
    right.sort_by(|a, b| order(&a.key).cmp(&order(&b.key)).then(b.w.total_cmp(&a.w)));
    let n = left.len().max(right.len()) as f64;
    let h = (n * g.per_node + 12.0).max(150.0);
    let top = 8.0;
    // One scale for both columns, so a band is equally wide at both ends.
    let gaps_l = g.gap * left.len().saturating_sub(1) as f64;
    let gaps_r = g.gap * right.len().saturating_sub(1) as f64;
    let k = (h - 2.0 * top - gaps_l.max(gaps_r)) / total.max(1.0);
    let place = |nodes: &mut Vec<RNode>, gaps: f64| {
        let used: f64 = nodes.iter().map(|n| (n.w * k).max(3.0)).sum::<f64>() + gaps;
        let mut y = top + (h - 2.0 * top - used) / 2.0;
        for nd in nodes.iter_mut() {
            nd.h = (nd.w * k).max(3.0);
            nd.y = y;
            y += nd.h + g.gap;
        }
    };
    place(&mut left, gaps_l);
    place(&mut right, gaps_r);
    let (x0, x1) = (g.lx + 3.0, g.rx - 3.0);
    let mut bands: Vec<(String, &'static str)> = Vec::new();
    for k in &links {
        let (Some(si), Some(di)) = (
            left.iter().position(|n| n.key == k.from),
            right.iter().position(|n| n.key == k.to),
        ) else {
            continue;
        };
        let s = &mut left[si];
        let sw = k.w / s.w * s.h;
        let (s0, s1) = (s.y + s.used, s.y + s.used + sw);
        s.used += sw;
        let color = s.color;
        let d = &mut right[di];
        let dw = k.w / d.w * d.h;
        let (d0, d1) = (d.y + d.used, d.y + d.used + dw);
        d.used += dw;
        let mx = (x0 + x1) / 2.0;
        // A filled band with smooth top and bottom edges.
        bands.push((
            format!(
                "M{x0:.1},{s0:.1} C{mx:.1},{s0:.1} {mx:.1},{d0:.1} {x1:.1},{d0:.1} L{x1:.1},{d1:.1} C{mx:.1},{d1:.1} {mx:.1},{s1:.1} {x0:.1},{s1:.1} Z"
            ),
            color,
        ));
    }
    rsx! {
        svg { class: if wide { "river wide" } else { "river compact" }, view_box: "0 0 {g.w} {h}", role: "img",
            for (d, c) in bands.iter() {
                path { class: "band", d: "{d}", fill: "{c}" }
            }
            for nd in left.iter() {
                rect { x: "{g.lx - 3.0}", y: "{nd.y}", width: "6", height: "{nd.h}", rx: "1.5", fill: "{nd.color}" }
                text { class: "rv", x: "{g.lx - 14.0}", y: "{nd.y + nd.h / 2.0 - 1.0}", "text-anchor": "end", "{fmt::power_str(l, nd.w)}" }
                text { class: "rn", x: "{g.lx - 14.0}", y: "{nd.y + nd.h / 2.0 + 15.0}", "text-anchor": "end", "{nd.label}" }
            }
            for nd in right.iter() {
                rect { x: "{g.rx - 3.0}", y: "{nd.y}", width: "6", height: "{nd.h}", rx: "1.5", fill: "{nd.color}" }
                text { class: "rv", x: "{g.rx + 14.0}", y: "{nd.y + nd.h / 2.0 - 1.0}", "{fmt::power_str(l, nd.w)}" }
                text { class: "rn", x: "{g.rx + 14.0}", y: "{nd.y + nd.h / 2.0 + 15.0}", "{nd.label}" }
            }
        }
    }
}

// ---------------------------------------------------------------- Gauges

/// A horizontal gauge: a track, a fill (0–1), an optional target tick and band.
#[component]
pub fn Gauge(
    value: f64,
    color: &'static str,
    #[props(default)] target: Option<f64>,
    #[props(default)] band: Option<(f64, f64)>,
    #[props(default)] live: bool,
) -> Element {
    let v = value.clamp(0.0, 1.0) * 100.0;
    rsx! {
        div { class: "gauge",
            if let Some((a, b)) = band {
                span { class: "gauge-band", style: "left:{a.clamp(0.0, 1.0) * 100.0}%;width:{(b - a).clamp(0.0, 1.0) * 100.0}%" }
            }
            span { class: if live { "gauge-fill live" } else { "gauge-fill" }, style: "width:{v:.1}%;background:{color}" }
            if let Some(t) = target {
                span { class: "gauge-target", style: "left:{t.clamp(0.0, 1.0) * 100.0}%" }
            }
        }
    }
}

/// The next 24 hours as a thin timeline with planned windows and a finish mark.
#[component]
pub fn Timeline(
    windows: Vec<Interval>,
    now: Timestamp,
    ready: Option<Timestamp>,
    tz: TimeZone,
    color: &'static str,
) -> Element {
    let span = 24.0 * 3600.0;
    let t0 = now.as_second() as f64;
    let pos = move |t: Timestamp| ((t.as_second() as f64 - t0) / span).clamp(0.0, 1.0) * 100.0;
    let marks: Vec<(f64, String)> = (1..=3)
        .map(|i| {
            let t = Timestamp::from_second(now.as_second() + i * 6 * 3600).unwrap_or(now);
            (pos(t), fmt::hm(t, &tz))
        })
        .collect();
    rsx! {
        div { class: "timeline",
            div { class: "tl-track",
                for w in windows.iter() {
                    span { class: "tl-win", style: "left:{pos(w.start):.2}%;width:{(pos(w.end) - pos(w.start)).max(0.6):.2}%;background:{color}" }
                }
                if let Some(r) = ready {
                    span { class: "tl-ready", style: "left:{pos(r):.2}%" }
                }
            }
            div { class: "tl-labels",
                for (p, lab) in marks.iter() {
                    span { style: "left:{p:.2}%", "{lab}" }
                }
            }
        }
    }
}

// ---------------------------------------------------------------- Next 24 hours

#[derive(Clone, PartialEq)]
pub struct Lane {
    pub label: String,
    pub color: &'static str,
    /// Mean planned W per slot (aligned with the slots); negative for discharge.
    pub w: Vec<f64>,
}

/// Prices as columns (cheap hours in green), expected sun as a thin curve, and below,
/// one labelled row per device with what the plan runs when.
#[component]
pub fn NextDay(slots: Vec<Slot>, lanes: Vec<Lane>, tz: TimeZone, lang: Locale, wide: bool) -> Element {
    let l = lang;
    if slots.is_empty() {
        return rsx! {};
    }
    let n = slots.len() as f64;
    let w = if wide { 1000.0 } else { 380.0 };
    let label_w = if wide { 112.0 } else { 74.0 };
    let col = (w - label_w) / n;
    let bar_top = 22.0;
    let bar_h = if wide { 92.0 } else { 80.0 };
    let base = bar_top + bar_h;
    let lane_y0 = base + 22.0;
    let lane_h = 8.0;
    let lane_gap = 14.0;
    let h = lane_y0 + lanes.len() as f64 * (lane_h + lane_gap) + 18.0;
    let hi = slots.iter().map(|s| s.price).fold(0.01, f64::max);
    let lo = slots.iter().map(|s| s.price).fold(f64::MAX, f64::min).min(0.0);
    let ymap = |p: f64| base - (p - lo) / (hi - lo).max(0.001) * bar_h;
    let pv_max = slots.iter().map(|s| s.pv_w).fold(1.0, f64::max);
    let sun: Vec<(f64, f64)> = slots
        .iter()
        .enumerate()
        .map(|(i, s)| {
            (
                label_w + (i as f64 + 0.5) * col,
                base - s.pv_w / pv_max * bar_h * 0.9,
            )
        })
        .collect();
    let sun_d = polyline(&sun);
    let has_sun = slots.iter().any(|s| s.pv_w > 50.0);
    let cheapest = slots
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.price.total_cmp(&b.1.price))
        .map_or(0, |(i, _)| i);
    let dearest = slots
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.price.total_cmp(&b.1.price))
        .map_or(0, |(i, _)| i);
    let gap = if wide { 3.0 } else { 1.5 };
    let fs = if wide { 12.0 } else { 11.0 };
    rsx! {
        svg { class: if wide { "next wide" } else { "next compact" }, view_box: "0 0 {w} {h}", role: "img",
            text { class: "lane-l", x: "0", y: "{base - 2.0}", font_size: "{fs}", "ct/kWh" }
            for (i, s) in slots.iter().enumerate() {
                {
                    let x = label_w + i as f64 * col;
                    let y = ymap(s.price);
                    let c = level_color(s.level);
                    let hour = s.interval.start.to_zoned_datetime(tz.clone()).hour();
                    let label = (i == 0 || hour % if wide { 3 } else { 6 } == 0).then(|| if i == 0 { l.t("now").to_string() } else { format!("{hour:02}") });
                    let mark = i == cheapest || i == dearest;
                    rsx! {
                        rect { x: "{x + gap / 2.0}", y: "{y}", width: "{col - gap}", height: "{(base - y).max(1.5)}", rx: "2", fill: "{c}" }
                        if i == 0 {
                            rect { x: "{x + gap / 2.0}", y: "{y}", width: "{col - gap}", height: "{(base - y).max(1.5)}", rx: "2", fill: "none", stroke: INK, "stroke-width": "1.4" }
                        }
                        if mark {
                            text { class: "pl", x: "{x + col / 2.0}", y: "{y - 6.0}", "text-anchor": "middle", font_size: "{fs}", "{s.price * 100.0:.0}" }
                        }
                        for (j, lane) in lanes.iter().enumerate() {
                            {
                                let pw = lane.w.get(i).copied().unwrap_or(0.0);
                                let ly = lane_y0 + j as f64 * (lane_h + lane_gap);
                                rsx! {
                                    if pw.abs() > 100.0 {
                                        rect { x: "{x + 0.5}", y: "{ly}", width: "{col - 1.0}", height: "{lane_h}", rx: "1.5", fill: lane.color, "fill-opacity": if pw < 0.0 { "0.35" } else { "1" } }
                                    }
                                }
                            }
                        }
                        if let Some(t) = label {
                            text { class: "hl", x: "{x + col / 2.0}", y: "{h - 3.0}", "text-anchor": "middle", font_size: "{fs}", "{t}" }
                        }
                    }
                }
            }
            if has_sun {
                path { d: "{sun_d}", fill: "none", stroke: SOLAR, "stroke-width": "1.8", "stroke-linejoin": "round" }
            }
            line { x1: "{label_w}", x2: "{w}", y1: "{base}", y2: "{base}", stroke: RULE }
            for (j, lane) in lanes.iter().enumerate() {
                {
                    let ly = lane_y0 + j as f64 * (lane_h + lane_gap);
                    rsx! {
                        line { x1: "{label_w}", x2: "{w}", y1: "{ly + lane_h / 2.0}", y2: "{ly + lane_h / 2.0}", stroke: RULE }
                        text { class: "lane-l", x: "0", y: "{ly + lane_h - 0.5}", font_size: "{fs}", "{lane.label}" }
                    }
                }
            }
        }
    }
}

/// When something happens, relative to now: "03:40", "morgen 07:00", "Di 07:00".
pub fn when(l: Locale, t: Timestamp, tz: &TimeZone, now: Timestamp) -> String {
    let d = t.to_zoned_datetime(tz.clone());
    let today = now.to_zoned_datetime(tz.clone()).date();
    let hm = d.strftime("%H:%M").to_string();
    if d.date() == today {
        return hm;
    }
    if today.tomorrow().ok() == Some(d.date()) {
        return format!("{} {hm}", l.t("tomorrow"));
    }
    let wd = d.date().weekday().to_monday_one_offset() as usize - 1;
    let de = ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"];
    let en = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    format!("{} {hm}", if l.de() { de[wd] } else { en[wd] })
}
