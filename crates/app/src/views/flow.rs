//! The live energy flow: sun, grid, battery and devices around the house, with animated
//! lines whose direction and speed follow the power.

use dioxus::prelude::*;
use openhems_api::views::Flows;
use openhems_model::AssetKind;

use crate::fmt;
use crate::text::Locale;

/// Canvas and positions of one layout.
#[derive(Clone, Copy, PartialEq)]
struct Layout {
    w: f64,
    h: f64,
    left_x: f64,
    sun_y: f64,
    grid_y: f64,
    right_x: f64,
    right_top: f64,
    right_bottom: f64,
}

const WIDE: Layout = Layout {
    w: 640.0,
    h: 330.0,
    left_x: 104.0,
    sun_y: 76.0,
    grid_y: 256.0,
    right_x: 536.0,
    right_top: 56.0,
    right_bottom: 262.0,
};

const COMPACT: Layout = Layout {
    w: 360.0,
    h: 440.0,
    left_x: 70.0,
    sun_y: 78.0,
    grid_y: 352.0,
    right_x: 290.0,
    right_top: 78.0,
    right_bottom: 352.0,
};

struct Node {
    x: f64,
    y: f64,
    r: f64,
    icon: &'static str,
    color: &'static str,
    label: String,
    value: String,
    /// Ring (SoC 0–1).
    ring: Option<f64>,
}

/// One connection to the house; `w` > 0 flows towards the house.
struct Link {
    from: (f64, f64),
    w: f64,
    color: &'static str,
}

fn dur(w: f64) -> String {
    // 50 W → slow, 10 kW → fast.
    let s = 3.2 - (w.abs().max(50.0).log10() - 1.7) * 1.05;
    format!("{:.2}s", s.clamp(0.45, 3.2))
}

/// Compact layout: leave the node sideways, then bend into the house from above or below,
/// so the line never crosses the labels under the node.
fn curve_compact(a: (f64, f64), b: (f64, f64)) -> String {
    format!(
        "M{:.1},{:.1} C{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}",
        a.0, a.1, b.0, a.1, b.0, a.1, b.0, b.1
    )
}

fn curve(a: (f64, f64), b: (f64, f64)) -> String {
    // Horizontal tangents at both ends.
    let mx = (a.0 + b.0) / 2.0;
    format!(
        "M{:.1},{:.1} C{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}",
        a.0, a.1, mx, a.1, mx, b.1, b.0, b.1
    )
}

#[component]
pub fn FlowDiagram(flows: Flows, lang: Locale) -> Element {
    rsx! {
        Diagram { flows: flows.clone(), lang, wide: true }
        Diagram { flows, lang, wide: false }
    }
}

#[component]
fn Diagram(flows: Flows, lang: Locale, wide: bool) -> Element {
    let lay = if wide { WIDE } else { COMPACT };
    let (w, h) = (lay.w, lay.h);
    let l = lang;
    let house = (w / 2.0, h / 2.0 + 6.0);
    let mut nodes: Vec<Node> = Vec::new();
    let mut links: Vec<Link> = Vec::new();
    let pv = flows.pv_w.max(0.0);
    if flows.has_pv || pv > 0.0 {
        let p = (lay.left_x, lay.sun_y);
        nodes.push(Node {
            x: p.0,
            y: p.1,
            r: 30.0,
            icon: "sun",
            color: "#f2a900",
            label: l.t("solar").into(),
            value: fmt::power_str(l, pv),
            ring: None,
        });
        links.push(Link {
            from: p,
            w: pv,
            color: "#f2a900",
        });
    }
    let g = (lay.left_x, lay.grid_y);
    nodes.push(Node {
        x: g.0,
        y: g.1,
        r: 30.0,
        icon: "grid",
        color: "#8a94a6",
        label: l.t("grid").into(),
        value: fmt::power_str(l, flows.grid_w.abs()),
        ring: None,
    });
    links.push(Link {
        from: g,
        w: flows.grid_w,
        color: if flows.grid_w < 0.0 { "#1f9d63" } else { "#8a94a6" },
    });
    // Right side: battery, then the busiest devices.
    let mut right: Vec<(Node, f64, &'static str)> = Vec::new();
    if flows.has_battery {
        right.push((
            Node {
                x: 0.0,
                y: 0.0,
                r: 30.0,
                icon: "battery",
                color: "#1f9d63",
                label: l.t("battery").into(),
                value: fmt::power_str(l, flows.battery_w.abs()),
                ring: flows.battery_soc.map(|s| s / 100.0),
            },
            // Discharging flows to the house.
            -flows.battery_w,
            "#1f9d63",
        ));
    }
    let mut devs: Vec<_> = flows
        .devices
        .iter()
        .filter(|d| d.kind != AssetKind::Vehicle)
        .collect();
    devs.sort_by(|a, b| b.w.abs().total_cmp(&a.w.abs()));
    for d in devs.into_iter().take(if flows.has_battery { 2 } else { 3 }) {
        let (icon, color) = match d.kind {
            AssetKind::Wallbox => ("car", "#2f86eb"),
            AssetKind::HeatPump | AssetKind::HeatingRod => ("heat", "#ef6a4c"),
            _ => ("plug", "#7a5af8"),
        };
        right.push((
            Node {
                x: 0.0,
                y: 0.0,
                r: 26.0,
                icon,
                color,
                label: d.name.clone(),
                value: fmt::power_str(l, d.w.max(0.0)),
                ring: d.soc.map(|s| s / 100.0).filter(|_| d.kind == AssetKind::Wallbox),
            },
            -d.w.max(0.0),
            color,
        ));
    }
    let n = right.len().max(1) as f64;
    for (i, (mut node, w, color)) in right.into_iter().enumerate() {
        node.x = lay.right_x;
        node.y = if n <= 1.0 {
            lay.right_top
        } else {
            lay.right_top + (lay.right_bottom - lay.right_top) * i as f64 / (n - 1.0)
        };
        links.push(Link {
            from: (node.x, node.y),
            w,
            color,
        });
        nodes.push(node);
    }
    let house_w = fmt::power_str(l, flows.house_w);
    rsx! {
        svg { class: if wide { "flow wide" } else { "flow compact" }, view_box: "0 0 {w} {h}", role: "img",
            for lk in links.iter() {
                {
                    let d = if wide || (lk.from.1 - house.1).abs() < 60.0 { curve(lk.from, house) } else { curve_compact(lk.from, house) };
                    let active = lk.w.abs() > 25.0;
                    let rev = lk.w < 0.0;
                    let style = format!("--dur:{}", dur(lk.w));
                    rsx! {
                        path { class: "track", d: "{d}" }
                        if active {
                            path { class: if rev { "live rev" } else { "live" }, d: "{d}", stroke: "{lk.color}", style: "{style}" }
                        }
                    }
                }
            }
            // The house in the middle.
            g { class: "node",
                circle { class: "bg", cx: "{house.0}", cy: "{house.1}", r: "50" }
                g { transform: "translate({house.0 - 15.0},{house.1 - 36.0}) scale(1.25)",
                    fill: "none", stroke: "#7a5af8", "stroke-width": "1.8", "stroke-linecap": "round", "stroke-linejoin": "round",
                    for d in crate::icons::paths("home").iter() { path { d: "{d}" } }
                }
                text { class: "v", x: "{house.0}", y: "{house.1 + 16.0}", "text-anchor": "middle", "{house_w}" }
                text { class: "l", x: "{house.0}", y: "{house.1 + 31.0}", "text-anchor": "middle", "{l.t(\"house\")}" }
            }
            for nd in nodes.iter() {
                g { class: "node",
                    circle { class: "bg", cx: "{nd.x}", cy: "{nd.y}", r: "{nd.r}" }
                    if let Some(s) = nd.ring {
                        {
                            let rr = nd.r - 4.0;
                            let c = 2.0 * std::f64::consts::PI * rr;
                            let dash = format!("{:.1} {:.1}", c * s.clamp(0.0, 1.0), c);
                            rsx! {
                                circle { class: "ring-bg", cx: "{nd.x}", cy: "{nd.y}", r: "{rr}" }
                                circle { class: "ring", cx: "{nd.x}", cy: "{nd.y}", r: "{rr}", stroke: "{nd.color}", "stroke-dasharray": "{dash}" }
                            }
                        }
                    }
                    g { transform: "translate({nd.x - 12.0},{nd.y - 12.0})",
                        fill: "none", stroke: "{nd.color}", "stroke-width": "1.8", "stroke-linecap": "round", "stroke-linejoin": "round",
                        for d in crate::icons::paths(nd.icon).iter() { path { d: "{d}" } }
                    }
                    text { class: "v", x: "{nd.x}", y: "{nd.y + nd.r + 20.0}", "text-anchor": "middle",
                        "{nd.value}"
                        if let Some(s) = nd.ring {
                            tspan { fill: "#8d97a6", " · {s * 100.0:.0} %" }
                        }
                    }
                    text { class: "l", x: "{nd.x}", y: "{nd.y + nd.r + 35.0}", "text-anchor": "middle", "{nd.label}" }
                }
            }
        }
    }
}
