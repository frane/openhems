//! The devices: what openHEMS plans with each one and whether its data arrives.
//! What happens right now is on the home page; this page is about each device.

use dioxus::prelude::*;
use jiff::Timestamp;
use openhems_api::DeviceStatus;
use openhems_api::scene::Slot;
use openhems_model::{Asset, AssetKind, Channel, Value};
use openhems_ui::i18n::fill;

use super::{Ctx, ModeSwitch, mode_choices, scene};
use crate::fmt;
use crate::icons::{Icon, for_kind};
use crate::text::Locale;

/// Below this the plan counts a device as idle, W.
const IDLE_W: f64 = 100.0;
/// A reading older than this counts as missing, s.
const STALE_S: i64 = 180;

fn order(kind: AssetKind) -> u8 {
    match kind {
        AssetKind::Wallbox | AssetKind::Vehicle => 0,
        AssetKind::HeatPump | AssetKind::HeatingRod => 1,
        AssetKind::Battery => 2,
        AssetKind::Pv | AssetKind::Inverter => 4,
        AssetKind::Grid | AssetKind::Meter => 5,
        _ => 3,
    }
}

fn colour(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Battery => scene::BATTERY,
        AssetKind::HeatPump | AssetKind::HeatingRod => scene::HEAT,
        AssetKind::Pv | AssetKind::Inverter => scene::SOLAR,
        AssetKind::Grid | AssetKind::Meter => scene::GRID,
        _ => scene::USE,
    }
}

/// Whether openHEMS steers this asset (a car at a charger is steered through the charger).
fn steered(a: &Asset) -> bool {
    !a.read_only
        && !(a.kind == AssetKind::Vehicle && a.parent.is_some())
        && !mode_choices(a.kind, false).is_empty()
}

fn value_text(l: Locale, v: &Value) -> String {
    match v {
        Value::Power(p) => fmt::power_str(l, p.w()),
        Value::Energy(e) => format!("{} kWh", fmt::kwh(l, e.as_wh() / 1000.0)),
        Value::Soc(s) => format!("{:.0} %", s.as_percent()),
        Value::Temperature(t) => format!("{:.1} °C", t.c()),
        Value::Current(c) => format!("{:.1} A", c.a()),
        Value::Bool(b) => if *b { "✓" } else { "–" }.into(),
        other => other.to_string(),
    }
}

/// One sentence on what the plan does with the device in the next 24 hours, and whether
/// it is doing it now.
fn plan_text(
    l: Locale,
    kind: AssetKind,
    w: &[f64],
    slots: &[Slot],
    tz: &jiff::tz::TimeZone,
    now: Timestamp,
) -> (String, bool) {
    let on = |x: f64| x.abs() > IDLE_W;
    let run_end = |i: usize| {
        let sign = w[i].signum();
        w[i..]
            .iter()
            .position(|x| !on(*x) || x.signum() != sign)
            .map_or(w.len(), |n| i + n)
    };
    let Some(i) = w.iter().position(|x| on(*x)) else {
        return (l.t("dev_nothing").into(), false);
    };
    let j = run_end(i);
    let end = slots[j - 1].interval.end;
    if i == 0 {
        let key = match kind {
            AssetKind::Battery if w[0] < 0.0 => "dev_discharges_until",
            AssetKind::Battery | AssetKind::Wallbox | AssetKind::Vehicle => "dev_charges_until",
            _ => "dev_runs_until",
        };
        let t = scene::when(l, end, tz, now);
        return (fill(l.t(key), &|_| t.clone()), true);
    }
    let kwh: f64 = (i..j)
        .map(|k| w[k].abs() * slots[k].interval.duration().as_secs_f64() / 3_600_000.0)
        .sum();
    let mut what = format!(
        "{}–{}, ",
        scene::when(l, slots[i].interval.start, tz, now),
        fmt::hm(end, tz)
    );
    if kind == AssetKind::Battery {
        what.push_str(l.t(if w[i] < 0.0 { "discharging" } else { "charging" }));
        what.push(' ');
    }
    what.push_str(&format!("{} kWh", fmt::kwh(l, kwh)));
    (fill(l.t("dev_next"), &|_| what.clone()), false)
}

/// The device's next 24 hours as columns; storage discharging hangs below the line.
#[component]
fn Strip(
    w: Vec<f64>,
    slots: Vec<Slot>,
    color: &'static str,
    two_way: bool,
    tz: jiff::tz::TimeZone,
    lang: Locale,
) -> Element {
    let l = lang;
    let n = w.len().max(1) as f64;
    let max = w.iter().fold(IDLE_W, |m, x| m.max(x.abs()));
    let (h, base) = if two_way { (40.0, 20.0) } else { (28.0, 28.0) };
    let room = if two_way { 19.0 } else { 27.0 };
    let marks: Vec<(f64, String)> = slots
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let hour = s.interval.start.to_zoned_datetime(tz.clone()).hour();
            (i == 0 || (hour % 6 == 0 && i > 1)).then(|| {
                let label = if i == 0 {
                    l.t("now").to_string()
                } else {
                    format!("{hour:02}:00")
                };
                ((i as f64) / n * 100.0, label)
            })
        })
        .collect();
    rsx! {
        div { class: "d-strip",
            svg { view_box: "0 0 {n} {h}", preserve_aspect_ratio: "none", role: "img",
                line { x1: "0", x2: "{n}", y1: "{base}", y2: "{base}", stroke: scene::RULE, "stroke-width": "1", "vector-effect": "non-scaling-stroke" }
                for (i, x) in w.iter().enumerate() {
                    if x.abs() > IDLE_W {
                        {
                            let len = (x.abs() / max * room).max(2.0);
                            let y = if *x >= 0.0 { base - len } else { base };
                            rsx! {
                                rect { x: "{i as f64 + 0.08}", y: "{y}", width: "0.84", height: "{len}", fill: color, "fill-opacity": if *x < 0.0 { "0.45" } else { "1" } }
                            }
                        }
                    }
                }
            }
            div { class: "d-hours",
                for (p, lab) in marks {
                    span { style: "left:{p:.2}%", "{lab}" }
                }
            }
        }
    }
}

/// Where the data comes from and whether it still arrives.
#[component]
fn Source(asset: Asset, device: Option<DeviceStatus>) -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let live = ctx.live.read().clone();
    let now = ctx.now();
    let seen = live.state.asset(&asset.id).and_then(|s| s.last_seen);
    let online = device.as_ref().is_none_or(|d| d.online);
    let fresh = online && seen.is_some_and(|t| now.as_second() - t.as_second() < STALE_S);
    let what = match &device {
        Some(d) if d.driver == "sim" => l.t("dev_simulated").to_string(),
        Some(d) => format!("{} {}", d.description.vendor, d.description.model)
            .trim()
            .to_string(),
        None => String::new(),
    };
    let status = match (fresh, seen) {
        (true, Some(t)) => fill(l.t("dev_data"), &|_| fmt::ago(l, t, now)),
        (false, Some(t)) => {
            let at = scene::when(l, t, &ctx.tz(), now);
            fill(l.t("dev_no_data"), &|_| at.clone())
        }
        _ => l.t("device_offline").to_string(),
    };
    let error = device
        .as_ref()
        .and_then(|d| d.last_error.clone())
        .filter(|_| !fresh);
    rsx! {
        div { class: if fresh { "d-src" } else { "d-src bad" },
            span { class: if fresh { "status-dot" } else { "status-dot off" } }
            if !what.is_empty() { span { class: "d-hw", "{what}" } }
            span { class: "d-age", "{status}" }
            if let Some(e) = error { span { class: "d-err", "{e}" } }
        }
    }
}

#[component]
pub fn Devices() -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let expert = *ctx.expert.read();
    let live = ctx.live.read().clone();
    let ov = ctx.ov.read().clone();
    let tz = ctx.tz();
    let now = ctx.now();
    let Some(site) = live.site.clone() else {
        return rsx! { div { class: "empty", "…" } };
    };
    let mut assets: Vec<Asset> = site
        .assets
        .iter()
        .filter(|a| !a.id.as_str().starts_with('_') && a.kind != AssetKind::HouseRest)
        .cloned()
        .collect();
    assets.sort_by_key(|a| (order(a.kind), a.name.clone()));
    let (steer, measure): (Vec<Asset>, Vec<Asset>) = assets.into_iter().partition(steered);
    let device_of = |a: &Asset| live.devices.iter().find(|d| d.assets.contains(&a.id)).cloned();
    let batteries = site.assets_of(AssetKind::Battery).count();
    // Planned W per slot for one asset.
    let series = |a: &Asset| -> Vec<f64> {
        if a.kind == AssetKind::Battery && batteries == 1 {
            return ov.next.iter().map(|s| s.battery_w).collect();
        }
        ov.next
            .iter()
            .map(|s| s.uses.iter().find(|(x, _)| *x == a.id).map_or(0.0, |(_, w)| *w))
            .collect()
    };
    let online = live.devices.iter().filter(|d| d.online).count();
    rsx! {
        div { class: "page-head",
            div {
                h1 { "{l.t(\"nav_devices\")}" }
                div { class: "sub", "{online} / {live.devices.len()} {l.t(\"online\")}" }
            }
        }
        if steer.is_empty() && measure.is_empty() {
            div { class: "card", div { class: "muted", "{l.t(\"no_devices\")}" } }
        }
        if !steer.is_empty() {
            h2 { class: "d-group", "{l.t(\"dev_controlled\")}" }
            section { class: "panel d-list",
                for a in steer {
                    {
                        let (icon, bubble) = for_kind(a.kind);
                        let w = series(&a);
                        let (text, running) = if ov.next.is_empty() { (String::new(), false) } else { plan_text(l, a.kind, &w, &ov.next, &tz, now) };
                        let car = (a.kind == AssetKind::Wallbox).then(|| ov.vehicles.iter().find(|v| v.charger.as_ref() == Some(&a.id)).cloned()).flatten();
                        let goal = car.as_ref().and_then(|v| Some((v.goal_soc?, v.goal_by?)));
                        let device = device_of(&a);
                        let readings = if expert { readings(l, &live, &a) } else { Vec::new() };
                        rsx! {
                            div { class: "d-row",
                                div { class: "icon-bubble {bubble}", Icon { name: icon } }
                                div { class: "d-main",
                                    div { class: "d-name", "{a.name}" }
                                    div { class: if running { "d-plan live" } else { "d-plan" },
                                        "{text}"
                                        if let Some((g, by)) = goal {
                                            span { class: "d-goal", "{l.t(\"goal\")} {g:.0} % {l.t(\"until\")} {scene::when(l, by, &tz, now)}" }
                                        }
                                    }
                                }
                                div { class: "d-mode", ModeSwitch { id: a.id.clone(), kind: a.kind } }
                                if w.iter().any(|x| x.abs() > IDLE_W) {
                                    Strip { w: w.clone(), slots: ov.next.clone(), color: colour(a.kind), two_way: a.kind == AssetKind::Battery, tz: tz.clone(), lang: l }
                                }
                                Source { asset: a.clone(), device }
                                if !readings.is_empty() { Readings { items: readings } }
                            }
                        }
                    }
                }
            }
        }
        if !measure.is_empty() {
            h2 { class: "d-group", "{l.t(\"dev_measured\")}" }
            section { class: "panel d-list",
                for a in measure {
                    {
                        let (icon, bubble) = for_kind(a.kind);
                        let device = device_of(&a);
                        let readings = if expert { readings(l, &live, &a) } else { Vec::new() };
                        rsx! {
                            div { class: "d-row small",
                                div { class: "icon-bubble {bubble}", Icon { name: icon } }
                                div { class: "d-main",
                                    div { class: "d-name", "{a.name}" }
                                }
                                Source { asset: a.clone(), device }
                                if !readings.is_empty() { Readings { items: readings } }
                            }
                        }
                    }
                }
            }
        }
        if expert {
            h2 { class: "d-group", "{l.t(\"device\")} / {l.t(\"driver\")}" }
            section { class: "panel d-list",
                for d in live.devices.iter() {
                    div { class: "d-row small",
                        div { class: if d.online { "status-dot" } else { "status-dot off" } }
                        div { class: "d-main",
                            div { class: "d-name", "{d.id}" }
                            div { class: "d-plan",
                                "{d.description.vendor} {d.description.model}, {l.t(\"driver\")} {d.driver}"
                                if d.read_only { ", {l.t(\"read_only\")}" }
                            }
                            if let Some(e) = &d.last_error { div { class: "d-err", "{e}" } }
                        }
                    }
                }
            }
        }
    }
}

fn readings(l: Locale, live: &openhems_api::Live, a: &Asset) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = vec![("id".into(), a.id.to_string())];
    if let Some(s) = live.state.asset(&a.id) {
        v.extend(
            s.readings
                .iter()
                .map(|(c, r): (&Channel, _)| (c.to_string(), value_text(l, &r.value))),
        );
    }
    v
}

#[component]
fn Readings(items: Vec<(String, String)>) -> Element {
    rsx! {
        div { class: "kv d-kv",
            for (k, v) in items {
                span { class: "k", "{k}" }
                span { class: "v", "{v}" }
            }
        }
    }
}
