//! Every asset with its live values and mode; experts also see raw readings.

use dioxus::prelude::*;
use openhems_model::{AssetKind, Channel, Value};

use super::{Ctx, ModeSwitch};
use crate::fmt;
use crate::icons::{Icon, for_kind};

fn group(kind: AssetKind) -> (u8, &'static str, &'static str) {
    match kind {
        AssetKind::Pv | AssetKind::Inverter => (0, "Erzeugung", "Production"),
        AssetKind::Battery => (1, "Speicher", "Storage"),
        AssetKind::Wallbox | AssetKind::Vehicle => (2, "Mobilität", "Mobility"),
        AssetKind::HeatPump | AssetKind::HeatingRod => (3, "Wärme", "Heat"),
        AssetKind::Grid | AssetKind::Meter => (5, "Netz & Zähler", "Grid & meters"),
        _ => (4, "Verbraucher", "Consumers"),
    }
}

fn value_text(l: crate::text::Locale, v: &Value) -> String {
    match v {
        Value::Power(p) => fmt::power_str(l, p.w()),
        Value::Energy(e) => format!("{} kWh", fmt::kwh(l, e.as_wh() / 1000.0)),
        Value::Soc(s) => format!("{:.0} %", s.as_percent()),
        Value::Temperature(t) => format!("{:.1} °C", t.c()),
        Value::Current(c) => format!("{:.1} A", c.a()),
        Value::Bool(b) => {
            if *b {
                "✓".into()
            } else {
                "–".into()
            }
        }
        other => other.to_string(),
    }
}

#[component]
pub fn Devices() -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let expert = *ctx.expert.read();
    let live = ctx.live.read().clone();
    let Some(site) = live.site.clone() else {
        return rsx! { div { class: "empty", "…" } };
    };
    let mut assets: Vec<_> = site
        .assets
        .iter()
        .filter(|a| !a.id.as_str().starts_with('_'))
        .cloned()
        .collect();
    assets.sort_by_key(|a| (group(a.kind).0, a.name.clone()));
    let mut groups: Vec<(u8, String, Vec<openhems_model::Asset>)> = Vec::new();
    for a in assets {
        let (n, de, en) = group(a.kind);
        let title = if l.de() { de } else { en }.to_string();
        match groups.last_mut() {
            Some(g) if g.0 == n => g.2.push(a),
            _ => groups.push((n, title, vec![a])),
        }
    }
    rsx! {
        div { class: "page-head",
            div {
                h1 { "{l.t(\"nav_devices\")}" }
                div { class: "sub", "{live.devices.iter().filter(|d| d.online).count()} / {live.devices.len()} {l.t(\"online\")}" }
            }
        }
        if groups.is_empty() {
            div { class: "card", div { class: "muted", "{l.t(\"no_devices\")}" } }
        }
        div { class: "devices",
        for (_, _title, items) in groups {
                for a in items {
                    {
                        let st = live.state.asset(&a.id).cloned();
                        let (icon, bubble) = for_kind(a.kind);
                        let raw_power = st.as_ref().and_then(|s| s.power()).map(|p| p.w());
                        // Production shows as a positive number; direction goes into words.
                        let power = raw_power.map(|w| if matches!(a.kind, AssetKind::Pv | AssetKind::Inverter | AssetKind::Battery | AssetKind::Grid | AssetKind::Meter) { w.abs() } else { w });
                        let dir = raw_power.and_then(|w| match a.kind {
                            AssetKind::Battery if w > 20.0 => Some(l.t("charging")),
                            AssetKind::Battery if w < -20.0 => Some(l.t("discharging")),
                            AssetKind::Grid | AssetKind::Meter if w > 20.0 => Some(l.t("drawing")),
                            AssetKind::Grid | AssetKind::Meter if w < -20.0 => Some(l.t("feeding_in")),
                            _ => None,
                        });
                        let soc = st.as_ref().and_then(|s| s.soc()).map(|s| s.as_percent());
                        let temp = st.as_ref().and_then(|s| {
                            [openhems_model::TempRole::HotWater, openhems_model::TempRole::Buffer, openhems_model::TempRole::Room, openhems_model::TempRole::Device]
                                .into_iter()
                                .find_map(|r| s.temperature(r))
                        });
                        let seen = st.as_ref().and_then(|s| s.last_seen);
                        let fresh = seen.is_some_and(|t| ctx.now().as_second() - t.as_second() < 120);
                        let readings: Vec<(Channel, Value)> = st.as_ref().map(|s| s.readings.iter().map(|(c, r)| (*c, r.value.clone())).collect()).unwrap_or_default();
                        let kind_label = format!("{:?}", a.kind);
                        let vehicle = (a.kind == AssetKind::Vehicle).then(|| ctx.ov.read().vehicles.iter().find(|v| v.id == a.id).cloned()).flatten();
                        rsx! {
                            div { class: if vehicle.is_some() { "card dev dev-wide" } else { "card dev" },
                                div { class: "dev-head",
                                    div { class: "icon-bubble {bubble}", Icon { name: icon } }
                                    div { style: "flex:1;min-width:0",
                                        div { class: "dev-name", "{a.name}" }
                                        div { class: "dev-sub",
                                            if let Some(t) = seen { "{fmt::ago(l, t, ctx.now())}" } else { "–" }
                                        }
                                    }
                                    div { class: if fresh { "status-dot" } else { "status-dot off" } }
                                }
                                div { class: "row between",
                                    div { class: "big num", style: "font-size:32px",
                                        if let Some(w) = power {
                                            {
                                                let (v, u) = fmt::power(l, w);
                                                rsx! { "{v}" small { "{u}" } }
                                            }
                                        } else if a.kind == AssetKind::Vehicle && soc.is_some() {
                                            "{soc.unwrap_or(0.0):.0}" small { "%" }
                                        } else if let Some(t) = temp {
                                            "{t.c():.1}" small { "°C" }
                                        } else { "–" }
                                    }
                                    if let (Some(_), Some(t)) = (power, temp) {
                                        span { class: "chip heat", "{t.c():.1} °C" }
                                    }
                                    if let Some(d) = dir {
                                        span { class: "chip", "{d}" }
                                    }
                                }
                                if let Some(v) = vehicle.clone() {
                                    if let Some(sv) = v.soc {
                                        super::scene::Gauge { value: sv / 100.0, color: super::scene::USE, target: v.goal_soc.map(|g| g / 100.0), live: v.charging_w > 50.0 }
                                    }
                                    super::scene::Timeline { windows: v.windows.clone(), now: ctx.now(), ready: v.ready_at, tz: ctx.tz(), color: super::scene::USE }
                                }
                                if let (Some(s), true) = (soc, vehicle.is_none()) {
                                    div { class: "row",
                                        div { class: "soc-bar", style: "flex:1",
                                            span { style: "width:{s.clamp(0.0, 100.0)}%;background:linear-gradient(90deg,#36c07e,#1f9d63)" }
                                        }
                                        span { class: "num muted", "{s:.0} %" }
                                    }
                                }
                                // A car at a charger is steered through the charger.
                                if !(a.kind == AssetKind::Vehicle && a.parent.is_some()) {
                                    ModeSwitch { id: a.id.clone(), kind: a.kind }
                                }
                                if expert {
                                    div { class: "kv", style: "font-size:13px;border-top:1px solid var(--line);padding-top:12px",
                                        span { class: "k", "id" } span { class: "v", "{a.id}" }
                                        span { class: "k", "kind" } span { class: "v", "{kind_label}" }
                                        for (c, v) in readings {
                                            span { class: "k", "{c}" }
                                            span { class: "v", "{value_text(l, &v)}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
        }
        }
        if expert {
            div { class: "day-sep", "{l.t(\"device\")} · {l.t(\"driver\")}" }
            div { class: "card",
                div { class: "list",
                    for d in live.devices.iter() {
                        div { class: "li",
                            div { class: if d.online { "status-dot" } else { "status-dot off" }, style: "margin-top:6px" }
                            div { class: "what",
                                div { class: "t", "{d.id} · {d.description.vendor} {d.description.model}" }
                                div { class: "d",
                                    "{l.t(\"driver\")}: {d.driver}"
                                    if d.read_only { " · {l.t(\"read_only\")}" }
                                    if let Some(e) = &d.last_error { " · {l.t(\"last_error\")}: {e}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
