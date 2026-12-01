//! Line icons (24 × 24, stroke 1.8).

use dioxus::prelude::*;

pub fn paths(name: &str) -> &'static [&'static str] {
    match name {
        "home" => &["M4 11.2 12 4l8 7.2", "M6 9.8V20h12V9.8", "M10 20v-5h4v5"],
        "sun" => &[
            "M12 8.2a3.8 3.8 0 1 0 0 7.6 3.8 3.8 0 0 0 0-7.6z",
            "M12 2.8v2",
            "M12 19.2v2",
            "M2.8 12h2",
            "M19.2 12h2",
            "M5.5 5.5l1.4 1.4",
            "M17.1 17.1l1.4 1.4",
            "M5.5 18.5l1.4-1.4",
            "M17.1 6.9l1.4-1.4",
        ],
        "battery" => &[
            "M5 7.5h12.5a1.5 1.5 0 0 1 1.5 1.5v6a1.5 1.5 0 0 1-1.5 1.5H5A1.5 1.5 0 0 1 3.5 15V9A1.5 1.5 0 0 1 5 7.5z",
            "M21 10.5v3",
            "M7 10.5v3",
            "M10 10.5v3",
        ],
        "grid" => &[
            "M8 21 12 3l4 18",
            "M6.2 8h11.6",
            "M5 13h14",
            "M9.4 15.5 14.6 21",
            "M14.6 15.5 9.4 21",
        ],
        "car" => &[
            "M5 16.5h14",
            "M3.8 16.5v-3.2l1.8-4.6A2 2 0 0 1 7.5 7.5h9a2 2 0 0 1 1.9 1.2l1.8 4.6v3.2",
            "M7 16.5v1.8",
            "M17 16.5v1.8",
            "M7.3 13.2h.01",
            "M16.7 13.2h.01",
        ],
        "heat" => &[
            "M12 3.5c.6 3-3.8 5-3.8 9.3a3.8 3.8 0 0 0 7.6 0c0-1.8-.9-3.1-1.6-4 .1 1.4-.6 2.4-1.5 2.6.4-2.4-.1-5.6-.7-7.9z",
        ],
        "plug" => &[
            "M9 3.5v4",
            "M15 3.5v4",
            "M6.5 7.5h11v3a5.5 5.5 0 0 1-11 0v-3z",
            "M12 16v4.5",
        ],
        "chart" => &["M4 20h16", "M7 16.5v-5", "M12 16.5V7", "M17 16.5v-8"],
        "activity" => &["M3.5 12h3.5l2.2-5.5 4.6 11 2.2-5.5h4.5"],
        "plan" => &[
            "M4.5 6.5h15v13h-15z",
            "M4.5 10.5h15",
            "M8.5 4v4",
            "M15.5 4v4",
            "M8 14h3",
            "M8 17h6",
        ],
        "settings" => &[
            "M5 7h9", "M18 7h1", "M5 17h1", "M10 17h9", "M14 5v4", "M6 15v4", "M5 12h4", "M13 12h6",
            "M9 10v4",
        ],
        "bolt" => &["M13 2.8 5.5 13.5H12l-1 7.7 7.5-10.7H12z"],
        "search" => &[
            "M10.8 5a5.8 5.8 0 1 0 0 11.6 5.8 5.8 0 0 0 0-11.6z",
            "M15 15l4.5 4.5",
        ],
        "plus" => &["M12 5v14", "M5 12h14"],
        "check" => &["M5 12.5 9.8 17 19 7.5"],
        "alert" => &["M12 4 2.8 19.5h18.4z", "M12 10v4.2", "M12 17h.01"],
        "left" => &["M14.5 6 8.5 12l6 6"],
        "right" => &["M9.5 6l6 6-6 6"],
        "leaf" => &["M5 19c0-8 5.5-13 14-14-1 8.5-6 14-14 14z", "M5 19 13 11"],
        "coin" => &[
            "M12 4.5a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15z",
            "M14.6 9.2a3 3 0 1 0 0 5.6",
            "M8.6 11h5",
            "M8.6 13h5",
        ],
        "logs" => &["M6 5.5h12", "M6 9.5h12", "M6 13.5h8", "M6 17.5h10"],
        "refresh" => &["M19 12a7 7 0 1 1-2.1-5", "M19 5v4h-4"],
        "load" => &["M12 3.5v8.5", "M7 6.8a7 7 0 1 0 10 0"],
        "spark" => &["M12 3.5l1.9 5.6 5.6 1.9-5.6 1.9L12 18.5l-1.9-5.6-5.6-1.9 5.6-1.9z"],
        "info" => &[
            "M12 4.5a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15z",
            "M12 11v5",
            "M12 8h.01",
        ],
        "x" => &["M6 6l12 12", "M18 6L6 18"],
        "wifi" => &[
            "M3.5 9.5a12 12 0 0 1 17 0",
            "M6.5 12.5a7.8 7.8 0 0 1 11 0",
            "M9.5 15.5a3.6 3.6 0 0 1 5 0",
            "M12 18.5h.01",
        ],
        _ => &["M12 4.5a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15z"],
    }
}

#[component]
pub fn Icon(name: String) -> Element {
    let ps = paths(&name);
    rsx! {
        svg {
            class: "ic",
            view_box: "0 0 24 24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "1.8",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            for d in ps.iter() {
                path { d: "{d}" }
            }
        }
    }
}

/// Icon and colour class for an asset kind.
pub fn for_kind(kind: openhems_model::AssetKind) -> (&'static str, &'static str) {
    use openhems_model::AssetKind as K;
    match kind {
        K::Pv | K::Inverter => ("sun", "ib-sun"),
        K::Battery => ("battery", "ib-leaf"),
        K::Grid | K::Meter => ("grid", "ib-grid"),
        K::Wallbox | K::Vehicle => ("car", "ib-sky"),
        K::HeatPump | K::HeatingRod => ("heat", "ib-heat"),
        K::HouseRest => ("home", "ib-house"),
        _ => ("plug", "ib-house"),
    }
}
