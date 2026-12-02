//! The wall panel: for a tablet on the wall. The time, one sentence about the house, the
//! big numbers, and every device by room; a room opens with large controls.

use dioxus::prelude::*;
use openhems_api::views::{FlowItem, Overview};
use openhems_model::{AssetId, AssetKind};

use super::{Ctx, ModeSwitch, Page, go};
use crate::fmt;
use crate::icons::{Icon, for_kind};
use crate::text::Locale;

/// One device on the panel.
#[derive(Clone, PartialEq)]
struct Thing {
    id: AssetId,
    name: String,
    kind: AssetKind,
    /// The main value (`7.4 kW`, `64 %`, `49 °C`).
    value: String,
    /// What it does right now.
    state: String,
    active: bool,
}

#[derive(Clone, PartialEq)]
struct Room {
    name: String,
    things: Vec<Thing>,
}

fn kw(l: Locale, w: f64) -> String {
    fmt::power_str(l, w.abs())
}

/// The devices of the house as the panel shows them, by room.
fn rooms(l: Locale, ctx: &Ctx, o: &Overview) -> Vec<Room> {
    let live = ctx.live.read();
    let Some(site) = live.site.as_ref() else {
        return Vec::new();
    };
    let flow = |id: &AssetId| -> Option<&FlowItem> { o.flows.devices.iter().find(|d| &d.id == id) };
    let mut out: Vec<Room> = Vec::new();
    for a in &site.assets {
        let thing = match a.kind {
            AssetKind::Pv => {
                let w = live.state.power_of(&a.id).map_or(o.flows.pv_w, |p| p.w()).abs();
                Some(Thing {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    kind: a.kind,
                    value: kw(l, w),
                    state: String::new(),
                    active: w > 50.0,
                })
            }
            AssetKind::Battery => {
                let soc = live
                    .state
                    .asset(&a.id)
                    .and_then(|s| s.soc())
                    .map(|s| s.as_percent());
                let w = o.flows.battery_w;
                Some(Thing {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    kind: a.kind,
                    value: soc.map_or_else(|| "–".into(), |s| format!("{s:.0}\u{a0}%")),
                    state: if w > 50.0 {
                        format!("{} {}", l.t("charging_with"), kw(l, w))
                    } else if w < -50.0 {
                        format!("{} {}", l.t("discharging_with"), kw(l, w))
                    } else {
                        l.t("resting").to_owned()
                    },
                    active: w.abs() > 50.0,
                })
            }
            AssetKind::Wallbox => {
                let f = flow(&a.id);
                let w = f.map_or(0.0, |f| f.w);
                let car = site
                    .assets
                    .iter()
                    .find(|v| v.kind == AssetKind::Vehicle && v.parent.as_ref() == Some(&a.id));
                let soc = car
                    .and_then(|v| live.state.asset(&v.id))
                    .and_then(|s| s.soc())
                    .map(|s| s.as_percent())
                    .or_else(|| f.and_then(|f| f.soc));
                let plugged = f.and_then(|f| f.connected);
                Some(Thing {
                    id: a.id.clone(),
                    name: car.map_or_else(|| a.name.clone(), |c| c.name.clone()),
                    kind: a.kind,
                    value: match soc {
                        Some(s) => format!("{s:.0}\u{a0}%"),
                        None => kw(l, w),
                    },
                    state: if w > 50.0 {
                        format!("{} {}", l.t("charging_with"), kw(l, w))
                    } else if plugged == Some(false) {
                        l.t("not_plugged").to_owned()
                    } else if plugged == Some(true) {
                        l.t("plugged_in").to_owned()
                    } else {
                        l.t("standby").to_owned()
                    },
                    active: w > 50.0,
                })
            }
            AssetKind::HeatPump | AssetKind::HeatingRod => {
                let f = flow(&a.id);
                let w = f.map_or(0.0, |f| f.w);
                let t = f.and_then(|f| f.temperature);
                Some(Thing {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    kind: a.kind,
                    value: t.map_or_else(|| kw(l, w), |t| format!("{t:.0}\u{a0}°C")),
                    state: if w > 50.0 {
                        format!("{} {}", l.t("heating_with"), kw(l, w))
                    } else {
                        l.t("standby").to_owned()
                    },
                    active: w > 50.0,
                })
            }
            AssetKind::Load | AssetKind::Appliance => {
                let f = flow(&a.id);
                let w = f.map_or(0.0, |f| f.w);
                let on = f.is_some_and(|f| f.active) || w > 50.0;
                Some(Thing {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    kind: a.kind,
                    value: if on { kw(l, w) } else { l.t("m_off").to_owned() },
                    state: if on {
                        l.t("running").to_owned()
                    } else {
                        String::new()
                    },
                    active: on,
                })
            }
            // A car under a charger shows on the charger; a car without one stands alone.
            AssetKind::Vehicle if a.parent.is_none() => {
                let soc = live
                    .state
                    .asset(&a.id)
                    .and_then(|s| s.soc())
                    .map(|s| s.as_percent());
                Some(Thing {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    kind: a.kind,
                    value: soc.map_or_else(|| "–".into(), |s| format!("{s:.0}\u{a0}%")),
                    state: String::new(),
                    active: false,
                })
            }
            _ => None,
        };
        let Some(thing) = thing else { continue };
        let room = a
            .area
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_default();
        match out.iter_mut().find(|r| r.name == room) {
            Some(r) => r.things.push(thing),
            None => out.push(Room {
                name: room,
                things: vec![thing],
            }),
        }
    }
    // Named rooms in order, the devices without a room last.
    out.sort_by(|a, b| (a.name.is_empty(), &a.name).cmp(&(b.name.is_empty(), &b.name)));
    out
}

#[component]
pub fn Panel() -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let o = ctx.ov.read().clone();
    let tz = ctx.tz();
    let now = ctx.now();
    let mut open = use_signal(|| None::<String>);
    let night = super::house::dark_sky(o.sky.elevation);
    let time = fmt::hm(now, &tz);
    let date = fmt::date(l, now, &tz);
    let f = &o.flows;
    let all = rooms(l, &ctx, &o);
    let any_room = all.iter().any(|r| !r.name.is_empty());
    let price = o.price.clone();
    let grid_label = if f.grid_w < -50.0 {
        format!("{}, {}", l.t("grid"), l.t("feeding_in"))
    } else if f.grid_w > 50.0 {
        format!("{}, {}", l.t("grid"), l.t("drawing"))
    } else {
        l.t("grid").to_owned()
    };
    let sheet = open
        .read()
        .clone()
        .and_then(|n| all.iter().find(|r| r.name == n).cloned());
    rsx! {
        div { class: if night { "wall night" } else { "wall" },
            header { class: "wall-top",
                div { class: "wall-clock",
                    div { class: "wall-time", "{time}" }
                    div { class: "wall-date", "{date}" }
                }
                p { class: "wall-line", "{super::home::headline(l, &o)}" }
                div { class: "wall-tools",
                    button { class: "wall-tool", aria_label: "{l.t(\"panel_full\")}",
                        onclick: move |_| {
                            let _ = document::eval(
                                "if (document.fullscreenElement) document.exitFullscreen(); else document.documentElement.requestFullscreen().catch(() => {});",
                            );
                        },
                        Icon { name: "expand" }
                    }
                    button { class: "wall-tool", aria_label: "{l.t(\"panel_exit\")}",
                        onclick: move |_| {
                            let _ = document::eval("if (document.fullscreenElement) document.exitFullscreen();");
                            go(ctx, Page::Home);
                        },
                        Icon { name: "x" }
                    }
                }
            }
            div { class: "wall-numbers",
                if f.has_pv {
                    div { class: "wall-num sun",
                        span { class: "k", "{l.t(\"sun\")}" }
                        span { class: "v", "{kw(l, f.pv_w)}" }
                    }
                }
                div { class: "wall-num use",
                    span { class: "k", "{l.t(\"panel_in_use\")}" }
                    span { class: "v", "{kw(l, f.consumption_w)}" }
                }
                div { class: "wall-num grid",
                    span { class: "k", "{grid_label}" }
                    span { class: "v", "{kw(l, f.grid_w)}" }
                }
                if let Some(soc) = f.battery_soc {
                    div { class: "wall-num battery",
                        span { class: "k", "{l.t(\"battery\")}" }
                        span { class: "v", "{soc:.0}\u{a0}%" }
                    }
                }
                if let Some(p) = price {
                    div { class: if p.now < p.mean_24h * 0.85 { "wall-num price cheap" } else if p.now > p.mean_24h * 1.15 { "wall-num price dear" } else { "wall-num price" },
                        span { class: "k", "{l.t(\"price\")}" }
                        span { class: "v", "{fmt::ct(l, p.now)}" }
                        span { class: "s", "{l.t(\"cheapest_at\")} {fmt::hm(p.cheapest_at.start, &tz)}" }
                    }
                }
            }
            div { class: "wall-rooms",
                for r in all.iter().cloned() {
                    {
                        let key = r.name.clone();
                        let title = if r.name.is_empty() { l.t("panel_no_room").to_owned() } else { r.name.clone() };
                        rsx! {
                            button { class: "wall-room", key: "{key}",
                                onclick: move |_| open.set(Some(key.clone())),
                                h2 { "{title}" }
                                for t in r.things.iter() {
                                    div { class: if t.active { "wall-thing on" } else { "wall-thing" },
                                        span { class: "ico", Icon { name: for_kind(t.kind).0 } }
                                        span { class: "n", "{t.name}" }
                                        span { class: "v", "{t.value}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !any_room && !all.is_empty() {
                p { class: "wall-hint", "{l.t(\"panel_rooms_hint\")}" }
            }
            if let Some(r) = sheet {
                div { class: "wall-veil", onclick: move |_| open.set(None) }
                div { class: "wall-sheet", role: "dialog", aria_modal: "true",
                    div { class: "wall-sheet-head",
                        h2 { if r.name.is_empty() { "{l.t(\"panel_no_room\")}" } else { "{r.name}" } }
                        button { class: "wall-tool", aria_label: "{l.t(\"panel_close\")}", onclick: move |_| open.set(None),
                            Icon { name: "x" }
                        }
                    }
                    for t in r.things.iter().cloned() {
                        div { class: "wall-control", key: "{t.id}",
                            div { class: "wall-control-head",
                                span { class: "ico", Icon { name: for_kind(t.kind).0 } }
                                div {
                                    div { class: "n", "{t.name}" }
                                    if !t.state.is_empty() { div { class: "s", "{t.state}" } }
                                }
                                span { class: "v", "{t.value}" }
                            }
                            if t.kind != AssetKind::Pv {
                                ModeSwitch { id: t.id.clone(), kind: t.kind }
                            }
                        }
                    }
                }
            }
        }
    }
}
