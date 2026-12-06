//! Settings building blocks: finding and adding devices, users, data retention and logs and the
//! configuration file.

use dioxus::prelude::*;
use openhems_api::config_edit::{NewAsset, NewDevice};
use openhems_api::{Discovery, Storage};
use openhems_drivers::discovery::{Found, slug};
use openhems_model::{AssetId, AssetKind};
use openhems_store::LogLevel;

use super::Ctx;
use crate::backend::Backend;
use crate::icons::{Icon, for_kind};
use crate::text::Locale;
use openhems_ui::i18n::Lang;

pub fn kind_name(l: Locale, k: AssetKind) -> String {
    let key = match k {
        AssetKind::Pv => "kind_pv",
        AssetKind::Inverter => "kind_inverter",
        AssetKind::Battery => "kind_battery",
        AssetKind::Grid => "kind_grid",
        AssetKind::Meter => "kind_meter",
        AssetKind::Wallbox => "kind_wallbox",
        AssetKind::Vehicle => "kind_vehicle",
        AssetKind::HeatPump => "kind_heat_pump",
        AssetKind::HeatingRod => "kind_heating_rod",
        AssetKind::Appliance => "kind_appliance",
        AssetKind::Load => "kind_load",
        _ => "kind_device",
    };
    l.t(key).into()
}

/// Bug reports: record everything for a while, then download one file to attach.
#[component]
pub fn ReportProblem() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut until = use_signal(|| be.diagnose_until());
    let be2 = be.clone();
    use_future(move || {
        let be = be2.clone();
        async move {
            loop {
                until.set(be.diagnose_until());
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        }
    });
    let running = until().is_some();
    let till = until().map(|t| crate::fmt::hm(t, &ctx.tz())).unwrap_or_default();
    rsx! {
        div { class: "card span-6",
            h2 { "{l.t(\"report_problem\")}" }
            div { class: "muted", style: "max-width:60ch", "{l.t(\"report_problem_sub\")}" }
            if running {
                div { class: "notice", style: "margin-top:12px", "{l.t(\"diagnose_running\")} {till}" }
            }
            div { class: "row", style: "margin-top:12px; flex-wrap:wrap",
                button { class: if running { "btn soft small" } else { "btn small" },
                    onclick: move |_| {
                        let be = be.clone();
                        let minutes = if until().is_some() { 0 } else { 60 };
                        spawn(async move {
                            match be.diagnose(minutes).await {
                                Ok(()) => {
                                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                                    until.set(be.diagnose_until());
                                }
                                Err(e) => ctx.say(e),
                            }
                        });
                    },
                    if running { "{l.t(\"diagnose_stop\")}" } else { "{l.t(\"diagnose_start\")}" }
                }
                a { class: "btn soft small", href: "/api/support/bundle", download: "",
                    "{l.t(\"diagnose_download\")}"
                }
                a { class: "btn soft small", target: "_blank", rel: "noopener",
                    href: if l.lang() == Lang::De {
                        "https://github.com/frane/openhems/blob/main/docs/bug-reports.de.md"
                    } else {
                        "https://github.com/frane/openhems/blob/main/docs/bug-reports.md"
                    },
                    "{l.t(\"diagnose_how\")}"
                }
            }
        }
    }
}

#[component]
pub fn FindDevices() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut d = use_signal(Discovery::default);
    let mut added = use_signal(Vec::<String>::new);
    let be_poll = be.clone();
    // Follow a running search.
    use_future(move || {
        let be = be_poll.clone();
        async move {
            loop {
                let v = be.discovery().await;
                let running = v.running;
                d.set(v);
                tokio::time::sleep(std::time::Duration::from_millis(if running { 700 } else { 3000 })).await;
            }
        }
    });
    let cur = d.read().clone();
    let be_scan = be.clone();
    rsx! {
        div { class: "card span-12",
            div { class: "row", style: "gap:18px;align-items:flex-start",
                div { class: if cur.running { "scan on" } else { "scan" }, Icon { name: "wifi" } }
                div { style: "flex:1",
                    div { class: "mid", "{l.t(\"find_devices\")}" }
                    div { class: "muted", style: "max-width:60ch", "{l.t(\"find_devices_sub\")}" }
                }
                button { class: "btn sun", disabled: cur.running,
                    onclick: move |_| {
                        let be = be_scan.clone();
                        spawn(async move { be.start_discovery().await; });
                    },
                    Icon { name: "search" }
                    if cur.running { "{l.t(\"scanning\")}" } else { "{l.t(\"scan\")}" }
                }
            }
            if cur.finished.is_some() && !cur.running {
                div { style: "height:10px" }
                if cur.found.is_empty() {
                    div { class: "notice", "{l.t(\"nothing_found\")}" }
                } else {
                    div { class: "faint", style: "margin:8px 0", "{cur.found.len()} {l.t(\"found_n\")}" }
                    div {
                        for f in cur.found.iter() {
                            FoundRow { f: f.clone(), done: added.read().contains(&f.key), on_added: move |k: String| added.write().push(k) }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn FoundRow(f: Found, done: bool, on_added: EventHandler<String>) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let (icon, bubble) = f.kind.map_or(("plug", "ib-grid"), for_kind);
    let what = [f.vendor.clone(), f.model.clone()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let can_add = f.driver.is_some() && !done;
    let f2 = f.clone();
    rsx! {
        div { class: "found",
            div { class: "icon-bubble {bubble}", Icon { name: icon } }
            div { style: "min-width:0",
                div { class: "dev-name", "{f.name}" }
                div { class: "dev-sub", "{what} · {f.address}" }
                if let Some(n) = &f.note { div { class: "dev-sub", style: "color:var(--warn)", "{n}" } }
            }
            div { class: "act",
                if done {
                    span { class: "chip leaf", Icon { name: "check" } "{l.t(\"added\")}" }
                } else if can_add {
                    button { class: "btn small leaf",
                        onclick: move |_| {
                            let be = be.clone();
                            let f = f2.clone();
                            spawn(async move {
                                let Some(driver) = f.driver.clone() else { return };
                                let mut id = if f.suggested_id.is_empty() { slug(&f.name) } else { f.suggested_id.clone() };
                                if id.is_empty() { id = "device".into(); }
                                let dev = NewDevice { id: id.clone(), driver, read_only: false, catalog: None };
                                match be.add_device(dev).await {
                                    Ok(()) => {
                                        ctx.say(format!("{} · {id}", l.t("added")));
                                        on_added.call(f.key.clone());
                                    }
                                    Err(e) => ctx.say(e),
                                }
                            });
                        },
                        Icon { name: "plus" } "{l.t(\"add\")}"
                    }
                }
            }
        }
    }
}

/// Meter interfaces: (protocol, label, words a search finds them by).
const METERS: &[(&str, &str, &str)] = &[
    (
        "p1",
        "proto_p1",
        "meter smart p1 dsmr slimme meter zähler homey energy dongle",
    ),
    (
        "dlms",
        "proto_dlms",
        "meter smart han dlms cosem aidon kaifa kamstrup zähler",
    ),
    (
        "sml",
        "proto_sml",
        "meter smart sml ir optical lesekopf zähler moderne messeinrichtung",
    ),
    ("tic", "proto_tic", "meter smart linky tic teleinfo compteur"),
    ("d0", "proto_d0", "meter iec 62056 d0 ir optical zähler"),
];

/// Name of a way to reach a Modbus device; for serial devices TCP means a gateway.
fn transport_label(t: &str, serial: bool) -> &'static str {
    match t {
        "tcp" if serial => "transport_gateway",
        "tcp" => "transport_tcp",
        "rtu" => "transport_usb",
        "rtu_over_tcp" => "transport_rtu_tcp",
        "solarman" => "transport_solarman",
        "ascii" => "transport_ascii",
        "ascii_over_tcp" => "transport_ascii_tcp",
        "aa55" => "transport_aa55",
        "eybond" => "transport_eybond",
        _ => "transport_tcp",
    }
}

/// Label of a built-in driver setting.
fn field_label(l: Locale, k: &str) -> String {
    match k {
        "host" => l.t("f_host").to_owned(),
        "password" => l.t("f_password").to_owned(),
        "username" => l.t("f_username").to_owned(),
        "port" => l.t("f_port").to_owned(),
        "url" => l.t("f_url").to_owned(),
        _ => param_label(l, k),
    }
}

/// Label of a profile placeholder: a translated one for the common names, else the name.
fn param_label(l: Locale, k: &str) -> String {
    match l.t(&format!("p_{k}")) {
        "" => k.replace('_', " "),
        t => t.to_owned(),
    }
}

/// Any bundled profile, chosen by hand: for devices a search does not find.
#[component]
pub fn AddDevice() -> Element {
    use openhems_drivers::catalog;
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut query = use_signal(String::new);
    // Browse by kind of device, alone or together with the search words.
    let mut kind_filter = use_signal(|| None::<AssetKind>);
    let mut show_all = use_signal(|| false);
    let mut chosen = use_signal(|| None::<usize>);
    let mut id = use_signal(String::new);
    let mut transport = use_signal(|| "tcp".to_string());
    let mut host = use_signal(String::new);
    let mut port = use_signal(String::new);
    let mut unit = use_signal(String::new);
    let mut device = use_signal(|| "/dev/ttyUSB0".to_string());
    let mut baud = use_signal(String::new);
    let mut logger = use_signal(String::new);
    let mut mqtt_tls = use_signal(|| "plain".to_string());
    let mut secret = use_signal(String::new);
    // OAuth sign-in: the address to open, the PKCE verifier, the address pasted back.
    let mut oauth_url = use_signal(String::new);
    let mut oauth_verifier = use_signal(String::new);
    let mut oauth_back = use_signal(String::new);
    let mut username = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut params = use_signal(std::collections::BTreeMap::<String, String>::new);
    // Matches: (catalog index, name, how it connects and the products it covers).
    let kind_of = |e: &openhems_drivers::CatalogEntry| -> Vec<AssetKind> {
        openhems_drivers::catalog_kinds(e)
            .iter()
            .filter_map(|k| serde_json::from_value::<AssetKind>(serde_json::json!(k)).ok())
            .collect()
    };
    let found: Vec<(usize, &'static openhems_drivers::CatalogEntry)> = if query().trim().len() >= 2 {
        openhems_drivers::search(&query())
    } else if kind_filter().is_some() {
        let mut v: Vec<_> = catalog().iter().enumerate().collect();
        v.sort_by_key(|(_, e)| (e.vendor.to_lowercase(), e.model.to_lowercase()));
        v
    } else {
        Vec::new()
    };
    let found: Vec<_> = found
        .into_iter()
        .filter(|(_, e)| kind_filter().is_none_or(|k| kind_of(e).contains(&k)))
        .collect();
    let total = found.len();
    let hits: Vec<(usize, String, String)> = found
        .into_iter()
        .take(if show_all() { usize::MAX } else { 30 })
        .map(|(i, e)| {
            let how = match e.driver {
                "modbus" => "Modbus",
                _ if e.cloud => l.t("via_cloud"),
                "http" => l.t("via_network"),
                "mqtt" => "MQTT",
                "eebus" => "EEBUS",
                "vehicle" => l.t("via_cloud"),
                _ => l.t("via_network"),
            };
            let kinds: Vec<String> = openhems_drivers::catalog_kinds(e)
                .iter()
                .filter_map(|k| serde_json::from_value::<AssetKind>(serde_json::json!(k)).ok())
                .map(|k| kind_name(l, k))
                .collect();
            let products = e.products.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
            let sub = [kinds.join(", "), how.to_owned(), products]
                .into_iter()
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            (i, format!("{} {}", e.vendor, e.model), sub)
        })
        .collect();
    let hits_len = hits.len();
    let count_text = l.t("n_devices").replace("{n}", &total.to_string());
    let all_text = l.t("show_all").replace("{n}", &total.to_string());
    // Meters on a serial port or a reader: found by their interface.
    let meter_hits: Vec<(&'static str, &'static str)> = if query().trim().len() < 2 {
        Vec::new()
    } else {
        METERS
            .iter()
            .filter(|(_, label, words)| {
                let hay = format!("{} {words}", l.t(label)).to_lowercase();
                let hay: Vec<&str> = hay
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                    .collect();
                query()
                    .to_lowercase()
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                    .all(|w| hay.iter().any(|h| h.starts_with(w)))
            })
            .map(|(p, label, _)| (*p, *label))
            .collect()
    };
    let mut meter = use_signal(|| None::<&'static str>);
    let mut choose = move |i: usize| {
        let e = &catalog()[i];
        meter.set(None);
        chosen.set(Some(i));
        params.set(
            e.fields
                .iter()
                .filter_map(|f| f.default.map(|d| (f.key.to_owned(), d.to_owned())))
                .collect(),
        );
        id.set(e.id.to_owned());
        unit.set(e.unit.to_string());
        port.set(e.defaults.get("port").map(|v| v.to_string()).unwrap_or_default());
        baud.set(e.defaults.get("baud").map(|v| v.to_string()).unwrap_or_default());
        transport.set(
            openhems_drivers::modbus_transports(e)
                .first()
                .copied()
                .unwrap_or("tcp")
                .to_owned(),
        );
        // A serial device reached through a gateway: the gateway's Modbus TCP port.
        if e.defaults.contains_key("baud") && !e.defaults.contains_key("port") {
            port.set("502".into());
        }
    };
    let add = move |_| {
        let Some(i) = chosen() else { return };
        let e = &catalog()[i];
        let be = be.clone();
        // The demo simulates the device: nothing to connect to, nothing to enter.
        if openhems_api::demo_mode() {
            let driver = match serde_json::from_value(openhems_drivers::demo_config(e)) {
                Ok(d) => d,
                Err(err) => return ctx.say(err.to_string()),
            };
            let dev = NewDevice {
                id: slug(&id()),
                driver,
                read_only: false,
                catalog: Some(e.id.to_owned()),
            };
            spawn(async move {
                match be.add_device(dev).await {
                    Ok(()) => ctx.say(format!("{} · {}", l.t("added"), id())),
                    Err(err) => ctx.say(err),
                }
            });
            return;
        }
        let mut cfg = serde_json::json!({ "driver": e.driver, "profile": e.id });
        if !e.fields.is_empty() {
            cfg = serde_json::json!({ "driver": e.driver });
            for f in &e.fields {
                if f.kind == "fixed" {
                    cfg[f.key] = f.default.unwrap_or_default().into();
                    continue;
                }
                // Filled by the browser sign-in.
                if f.kind == "hidden" {
                    let t = secret();
                    if !t.trim().is_empty() {
                        cfg[f.key] = t.trim().into();
                    }
                    continue;
                }
                let v = params()
                    .get(f.key)
                    .map(|v| v.trim().to_owned())
                    .unwrap_or_default();
                if v.is_empty() {
                    if f.required {
                        return ctx.say(format!("{}: {}", l.t("f_param_missing"), field_label(l, f.key)));
                    }
                    continue;
                }
                cfg[f.key] = if f.kind == "bool" {
                    (v == "true").into()
                } else if f.kind == "number" {
                    match v.parse::<f64>() {
                        Ok(n) if n.fract() == 0.0 => serde_json::json!(n as i64),
                        Ok(n) => serde_json::json!(n),
                        Err(_) => {
                            return ctx.say(format!("{}: {}", l.t("f_param_missing"), field_label(l, f.key)));
                        }
                    }
                } else {
                    v.into()
                };
            }
        } else if e.driver == "mqtt" {
            let mut broker = serde_json::json!({
                "host": host().trim(),
                "port": port().trim().parse::<u16>().unwrap_or(1883),
            });
            if !username().trim().is_empty() {
                broker["username"] = username().trim().into();
                broker["password"] = password().into();
            }
            match mqtt_tls().as_str() {
                "tls" => broker["tls"] = true.into(),
                "tls_insecure" => {
                    broker["tls"] = true.into();
                    broker["insecure"] = true.into();
                }
                _ => {}
            }
            cfg["broker"] = broker;
            if e.params.iter().any(|k| k == "prefix") {
                match params().get("prefix").map(|v| v.trim().to_owned()) {
                    Some(v) if !v.is_empty() => cfg["prefix"] = v.into(),
                    _ => return ctx.say(format!("{}: prefix", l.t("f_param_missing"))),
                }
            }
        } else if e.driver == "http" {
            if !e.cloud {
                cfg["host"] = host().trim().into();
            }
            if !secret().trim().is_empty() {
                cfg["secret"] = secret().trim().into();
            }
            if e.login && !(username().trim().is_empty() && password().is_empty()) {
                cfg["username"] = username().trim().into();
                cfg["password"] = password().into();
            }
            let ps: serde_json::Map<String, serde_json::Value> = params()
                .into_iter()
                .filter(|(k, v)| e.params.contains(k) && !v.trim().is_empty())
                .map(|(k, v)| (k, v.trim().into()))
                .collect();
            if let Some(missing) = e
                .params
                .iter()
                .find(|k| !ps.contains_key(*k) && !e.optional.contains(k))
            {
                return ctx.say(format!("{}: {missing}", l.t("f_param_missing")));
            }
            if !ps.is_empty() {
                cfg["params"] = ps.into();
            }
        } else {
            cfg["transport"] = transport().into();
            match transport().as_str() {
                "rtu" | "ascii" => {
                    cfg["device"] = device().into();
                    if let Ok(b) = baud().trim().parse::<u32>() {
                        cfg["baud"] = b.into();
                    }
                    if let Some(p) = e.defaults.get("parity").and_then(|v| v.as_str()) {
                        cfg["parity"] = p.into();
                    }
                }
                t => {
                    cfg["host"] = host().trim().into();
                    let default_port = match t {
                        "solarman" | "aa55" | "eybond" => 8899,
                        "rtu_over_tcp" | "ascii_over_tcp" => 8899,
                        _ => 502,
                    };
                    cfg["port"] = port().trim().parse::<u16>().unwrap_or(default_port).into();
                    if t == "solarman" {
                        match logger().trim().parse::<u32>() {
                            Ok(n) => cfg["logger_serial"] = n.into(),
                            Err(_) => return ctx.say(l.t("f_logger_serial")),
                        }
                    }
                }
            }
            if let Ok(u) = unit().trim().parse::<u8>() {
                cfg["unit"] = u.into();
            }
            let ps = params();
            if e.params.iter().any(|k| k == "circuit")
                && let Some(c) = ps.get("circuit").and_then(|v| v.trim().parse::<u16>().ok())
            {
                cfg["circuit"] = c.into();
            }
            if e.params.iter().any(|k| k == "nominal_power") {
                match ps
                    .get("nominal_power")
                    .and_then(|v| v.trim().replace(',', ".").parse::<f64>().ok())
                {
                    Some(w) if w > 0.0 => cfg["nominal_power"] = w.into(),
                    _ => {
                        return ctx.say(format!(
                            "{}: {}",
                            l.t("f_param_missing"),
                            param_label(l, "nominal_power")
                        ));
                    }
                }
            }
        }
        spawn(async move {
            let driver = match serde_json::from_value(cfg) {
                Ok(d) => d,
                Err(e) => return ctx.say(e.to_string()),
            };
            let dev = NewDevice {
                id: slug(&id()),
                driver,
                read_only: false,
                catalog: Some(e.id.to_owned()),
            };
            match be.add_device(dev).await {
                Ok(()) => ctx.say(format!("{} · {}", l.t("added"), id())),
                Err(e) => ctx.say(e),
            }
        });
    };
    let entry = chosen().map(|i| &catalog()[i]);
    let demo = openhems_api::demo_mode();
    rsx! {
        div { class: "card span-6",
            h2 { "{l.t(\"set_by_brand\")}" }
            div { class: "muted", style: "margin-bottom:12px; max-width:60ch", "{l.t(\"add_device_sub\")}" }
            input { class: "input", r#type: "search", placeholder: "{l.t(\"f_search_profile\")}",
                value: "{query}",
                oninput: move |e| {
                    query.set(e.value());
                    chosen.set(None);
                    meter.set(None);
                    show_all.set(false);
                } }
            if entry.is_none() && meter().is_none() {
                div { class: "seg", style: "margin-top:8px",
                    for k in [
                        AssetKind::Wallbox,
                        AssetKind::Battery,
                        AssetKind::Pv,
                        AssetKind::Inverter,
                        AssetKind::HeatPump,
                        AssetKind::HeatingRod,
                        AssetKind::Meter,
                        AssetKind::Load,
                        AssetKind::Vehicle,
                    ] {
                        button {
                            class: if kind_filter() == Some(k) { "on" } else { "" },
                            onclick: move |_| {
                                kind_filter.set(if kind_filter() == Some(k) { None } else { Some(k) });
                                show_all.set(false);
                                chosen.set(None);
                            },
                            "{kind_name(l, k)}"
                        }
                    }
                }
                if total > 0 {
                    div { class: "faint", style: "margin-top:6px", "{count_text}" }
                }
            }
            if entry.is_none() && meter().is_none() && (!hits.is_empty() || !meter_hits.is_empty()) {
                div { class: "list", style: "margin-top:8px",
                    for (i, name, sub) in hits {
                        div { class: "li", style: "cursor:pointer", onclick: move |_| choose(i),
                            div { class: "what",
                                div { class: "t", "{name}" }
                                if !sub.is_empty() { div { class: "d", "{sub}" } }
                            }
                        }
                    }
                    if total > hits_len && !show_all() {
                        div { class: "li", style: "cursor:pointer", onclick: move |_| show_all.set(true),
                            div { class: "what", div { class: "t", "{all_text}" } }
                        }
                    }
                    for (p, label) in meter_hits {
                        div { class: "li", style: "cursor:pointer",
                            onclick: move |_| { chosen.set(None); meter.set(Some(p)); },
                            div { class: "what",
                                div { class: "t", "{l.t(label)}" }
                                div { class: "d", "{kind_name(l, AssetKind::Meter)} · {l.t(\"meter_interface\")}" }
                            }
                        }
                    }
                }
            } else if (query().trim().len() >= 2 || kind_filter().is_some()) && entry.is_none() && meter().is_none() {
                div { class: "faint", style: "margin-top:8px", "{l.t(\"no_profile_match\")}" }
            }
            if let Some(p) = meter() {
                AddMeter { key: "{p}", start: p.to_owned() }
            }
            if let Some(e) = entry {
                div { class: "picked",
                    div { class: "picked-name", "{e.vendor} {e.model}" }
                    button { class: "btn soft small", onclick: move |_| chosen.set(None), "{l.t(\"change\")}" }
                }
                if demo {
                    div { class: "form-grid",
                        div { class: "field",
                            label { "{l.t(\"f_device_id\")}" }
                            input { class: "input", value: "{id}", oninput: move |e| id.set(e.value()) }
                        }
                        div { class: "field-hint", style: "grid-column:1/-1", "{l.t(\"demo_add_hint\")}" }
                    }
                } else {
                div { class: "form-grid",
                    div { class: "field",
                        label { "{l.t(\"f_device_id\")}" }
                        input { class: "input", value: "{id}", oninput: move |e| id.set(e.value()) }
                    }
                    for nf in e.fields.iter().copied().filter(|f| f.kind != "fixed" && f.kind != "hidden") {
                        div { class: "field", key: "{nf.key}",
                            label {
                                "{field_label(l, nf.key)}"
                                if !nf.required { span { class: "faint", " · {l.t(\"optional_hint\")}" } }
                            }
                            if nf.kind == "bool" {
                                select { class: "input",
                                    onchange: move |ev| { params.write().insert(nf.key.to_owned(), ev.value()); },
                                    option { value: "false", selected: params().get(nf.key).is_none_or(|v| v != "true"), "{l.t(\"no\")}" }
                                    option { value: "true", selected: params().get(nf.key).is_some_and(|v| v == "true"), "{l.t(\"yes\")}" }
                                }
                            } else {
                            input {
                                class: if nf.kind == "number" { "input num" } else { "input" },
                                r#type: match nf.kind { "password" => "password", "number" => "number", _ => "text" },
                                autocomplete: "off",
                                value: "{params().get(nf.key).cloned().unwrap_or_default()}",
                                oninput: move |ev| { params.write().insert(nf.key.to_owned(), ev.value()); }
                            }
                            }
                        }
                    }
                    if e.driver == "eebus" {
                        div { class: "field-hint", style: "grid-column:1/-1", "{l.t(\"eebus_add_hint\")}" }
                    }
                    if e.driver == "ocpp" {
                        div { class: "field-hint", style: "grid-column:1/-1", "{l.t(\"ocpp_add_hint\")}" }
                    }
                    if e.driver == "modbus" && e.defaults.contains_key("baud") {
                        div { class: "field-hint", style: "grid-column:1/-1", "{l.t(\"rs485_hint\")}" }
                    }
                    if e.driver == "modbus" {
                        div { class: "field",
                            label { "{l.t(\"f_transport\")}" }
                            select { class: "input",
                                onchange: move |e| {
                                    let t = e.value();
                                    // Solarman loggers listen on 8899, Modbus TCP on 502.
                                    match (t.as_str(), port().trim()) {
                                        ("solarman" | "aa55" | "eybond", "" | "502") => port.set("8899".into()),
                                        ("tcp", "8899") => port.set("502".into()),
                                        _ => {}
                                    }
                                    transport.set(t);
                                },
                                for v in openhems_drivers::modbus_transports(e) {
                                    option { value: v, selected: transport() == v,
                                        "{l.t(transport_label(v, e.defaults.contains_key(\"baud\")))}"
                                    }
                                }
                            }
                        }
                        div { class: "field",
                            label { "{l.t(\"f_unit\")}" }
                            input { class: "input num", r#type: "number", value: "{unit}", oninput: move |e| unit.set(e.value()) }
                        }
                    }
                    if e.driver == "modbus" && matches!(transport().as_str(), "rtu" | "ascii") {
                        div { class: "field",
                            label { "{l.t(\"f_serial_device\")}" }
                            input { class: "input", value: "{device}", oninput: move |e| device.set(e.value()) }
                        }
                        div { class: "field",
                            label { "{l.t(\"f_baud\")}" }
                            input { class: "input num", r#type: "number", value: "{baud}", oninput: move |e| baud.set(e.value()) }
                        }
                    } else if !e.cloud && e.fields.is_empty() {
                        div { class: "field",
                            label { if e.driver == "mqtt" { "{l.t(\"f_broker_host\")}" } else { "{l.t(\"f_host\")}" } }
                            input { class: "input", value: "{host}", placeholder: "192.168.1.50", oninput: move |e| host.set(e.value()) }
                        }
                        if e.driver == "modbus" || e.driver == "mqtt" {
                            div { class: "field",
                                label { "{l.t(\"f_port\")}" }
                                input { class: "input num", r#type: "number", value: "{port}", oninput: move |e| port.set(e.value()) }
                            }
                        }
                        if e.driver == "mqtt" {
                            div { class: "field",
                                label { "{l.t(\"f_mqtt_tls\")}" }
                                select { class: "input",
                                    onchange: move |ev| {
                                        let t = ev.value();
                                        match (t.as_str(), port().trim()) {
                                            ("tls" | "tls_insecure", "" | "1883") => port.set("8883".into()),
                                            ("plain", "8883") => port.set("1883".into()),
                                            _ => {}
                                        }
                                        mqtt_tls.set(t);
                                    },
                                    for (v, k) in [("plain", "mqtt_plain"), ("tls", "mqtt_tls"), ("tls_insecure", "mqtt_tls_insecure")] {
                                        option { value: v, selected: mqtt_tls() == v, "{l.t(k)}" }
                                    }
                                }
                            }
                        }
                    }
                    if e.driver == "modbus" && transport() == "eybond" {
                        div { class: "field-hint", style: "grid-column:1/-1", "{l.t(\"eybond_hint\")}" }
                    }
                    if e.driver == "modbus" && transport() == "solarman" {
                        div { class: "field",
                            label { "{l.t(\"f_logger_serial\")}" }
                            input { class: "input num", r#type: "number", value: "{logger}", oninput: move |e| logger.set(e.value()) }
                        }
                    }
                    if e.oauth {
                        div { class: "field", style: "grid-column: 1 / -1; display: grid; gap: 8px",
                            label { "{l.t(\"oauth_account\")}" }
                            if !secret().is_empty() {
                                div { class: "notice ok", "{l.t(\"oauth_signed_in\")}" }
                            } else if oauth_url().is_empty() {
                                button { class: "btn soft",
                                    onclick: move |_| {
                                        let Some(i) = chosen() else { return };
                                        let e = &catalog()[i];
                                        let id = e.id;
                                        let mut ps = params();
                                        for f in e.fields.iter().filter(|f| f.kind == "fixed") {
                                            ps.insert(f.key.to_owned(), f.default.unwrap_or_default().to_owned());
                                        }
                                        if openhems_api::demo_mode() {
                                            ctx.say(l.t("demo_unavailable").to_string());
                                            return;
                                        }
                                        spawn(async move {
                                            match openhems_drivers::oauth_start(id, &ps).await {
                                                Ok((u, v)) => {
                                                    oauth_url.set(u);
                                                    oauth_verifier.set(v);
                                                }
                                                Err(err) => ctx.say(err),
                                            }
                                        });
                                    },
                                    "{l.t(\"oauth_start\")}"
                                }
                            } else {
                                if oauth_url() == openhems_drivers::CODE_SIGN_IN {
                                    div { class: "muted", style: "max-width:60ch", "{l.t(\"code_steps\")}" }
                                    input { class: "input", inputmode: "numeric", autocomplete: "one-time-code", placeholder: "{l.t(\"code_placeholder\")}", value: "{oauth_back}", oninput: move |ev| oauth_back.set(ev.value()) }
                                } else if oauth_url().starts_with("data:image/") {
                                    div { class: "muted", style: "max-width:60ch", "{l.t(\"captcha_steps\")}" }
                                    img { src: "{oauth_url}", alt: "", style: "max-width: 240px; background: #fff; border-radius: 4px" }
                                    input { class: "input", autocomplete: "off", value: "{oauth_back}", oninput: move |ev| oauth_back.set(ev.value()) }
                                } else {
                                    if oauth_url().contains("redirect_uri=msauth") {
                                        div { class: "muted", style: "max-width:60ch", "{l.t(\"oauth_steps_app\")}" }
                                    } else {
                                        div { class: "muted", style: "max-width:60ch", "{l.t(\"oauth_steps\")}" }
                                    }
                                    a { class: "btn soft", href: "{oauth_url}", target: "_blank", rel: "noopener", "{l.t(\"oauth_open\")}" }
                                    input { class: "input", placeholder: "https://…?code=…", value: "{oauth_back}", oninput: move |ev| oauth_back.set(ev.value()) }
                                }
                                button { class: "btn",
                                    onclick: move |_| {
                                        let Some(i) = chosen() else { return };
                                        let e = &catalog()[i];
                                        let id = e.id;
                                        let mut ps = params();
                                        for f in e.fields.iter().filter(|f| f.kind == "fixed") {
                                            ps.insert(f.key.to_owned(), f.default.unwrap_or_default().to_owned());
                                        }
                                        let back = oauth_back();
                                        let v = oauth_verifier();
                                        if openhems_api::demo_mode() {
                                            ctx.say(l.t("demo_unavailable").to_string());
                                            return;
                                        }
                                        spawn(async move {
                                            match openhems_drivers::oauth_finish(id, &ps, &back, &v).await {
                                                Ok(t) => {
                                                    secret.set(t);
                                                    oauth_url.set(String::new());
                                                }
                                                Err(err) => ctx.say(err),
                                            }
                                        });
                                    },
                                    "{l.t(\"oauth_finish\")}"
                                }
                            }
                        }
                    }
                    if e.secret {
                        div { class: "field",
                            label { "{l.t(\"f_secret\")}" }
                            input { class: "input", r#type: "password", autocomplete: "off", value: "{secret}", oninput: move |e| secret.set(e.value()) }
                        }
                    }
                    if e.login {
                        div { class: "field",
                            label { "{l.t(\"f_username\")}" }
                            input { class: "input", autocomplete: "off", value: "{username}", oninput: move |e| username.set(e.value()) }
                        }
                        div { class: "field",
                            label { "{l.t(\"f_password\")}" }
                            input { class: "input", r#type: "password", autocomplete: "off", value: "{password}", oninput: move |e| password.set(e.value()) }
                        }
                    }
                    for k in e.params.iter().cloned() {
                        div { class: "field", key: "{k}",
                            label {
                                "{param_label(l, &k)}"
                                if e.optional.contains(&k) { span { class: "faint", " · {l.t(\"optional_hint\")}" } }
                            }
                            input { class: "input",
                                r#type: if k.contains("secret") || k.contains("password") { "password" } else { "text" },
                                autocomplete: "off",
                                value: "{params().get(&k).cloned().unwrap_or_default()}",
                                oninput: move |ev| { params.write().insert(k.clone(), ev.value()); } }
                        }
                    }
                }
                }
                div { class: "row", style: "margin-top:14px",
                    button { class: "btn", onclick: add, Icon { name: "plus" } "{l.t(\"add\")}" }
                }
            }
        }
    }
}

/// A utility meter on a serial port or a TCP bridge: these do not show up in a search.
#[component]
pub fn AddMeter(start: String) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut id = use_signal(|| "grid-meter".to_string());
    let mut protocol = use_signal(|| {
        if start.is_empty() {
            "p1".to_string()
        } else {
            start.clone()
        }
    });
    let mut transport = use_signal(|| "serial".to_string());
    let mut device = use_signal(|| "/dev/ttyUSB0".to_string());
    let mut host = use_signal(String::new);
    let mut port = use_signal(|| "23".to_string());
    let mut baud = use_signal(String::new);
    let mut key = use_signal(String::new);
    // The usual interface in the house's country.
    let be_c = be.clone();
    use_future(move || {
        let be = be_c.clone();
        async move {
            if protocol() != "p1" {
                return;
            }
            if let Some(c) = be
                .get("site.country")
                .await
                .as_str()
                .and_then(openhems_api::countries::find)
            {
                protocol.set(c.meter.to_owned());
            }
        }
    });
    let protocols = [
        ("p1", "proto_p1"),
        ("dlms", "proto_dlms"),
        ("sml", "proto_sml"),
        ("tic", "proto_tic"),
        ("d0", "proto_d0"),
    ];
    let add = move |_| {
        let be = be.clone();
        spawn(async move {
            let mut cfg =
                serde_json::json!({ "driver": "meter", "protocol": protocol(), "transport": transport() });
            if transport() == "serial" {
                cfg["device"] = device().into();
                if let Ok(b) = baud().trim().parse::<u32>() {
                    cfg["baud"] = b.into();
                }
            } else if transport() == "websocket" {
                let h = host();
                let h = h.trim();
                cfg["url"] = if h.contains("://") {
                    h.to_owned()
                } else {
                    format!("ws://{h}/ws")
                }
                .into();
            } else {
                cfg["host"] = host().into();
                cfg["port"] = port().trim().parse::<u16>().unwrap_or(23).into();
            }
            if protocol() == "dlms" && !key().trim().is_empty() {
                cfg["key"] = key().trim().into();
            }
            let driver = match serde_json::from_value(cfg) {
                Ok(d) => d,
                Err(e) => return ctx.say(e.to_string()),
            };
            let dev = NewDevice {
                id: slug(&id()),
                driver,
                read_only: false,
                catalog: None,
            };
            match be.add_device(dev).await {
                Ok(()) => ctx.say(format!("{} · {}", l.t("added"), id())),
                Err(e) => ctx.say(e),
            }
        });
    };
    rsx! {
        div {
            div { class: "muted", style: "margin:10px 0 12px; max-width:60ch", "{l.t(\"add_meter_sub\")}" }
            div { class: "form-grid",
                div { class: "field",
                    label { "{l.t(\"f_protocol\")}" }
                    select { class: "input", onchange: move |e| protocol.set(e.value()),
                        for (v, k) in protocols {
                            option { value: v, selected: protocol() == v, "{l.t(k)}" }
                        }
                    }
                }
                div { class: "field",
                    label { "{l.t(\"f_device_id\")}" }
                    input { class: "input", value: "{id}", oninput: move |e| id.set(e.value()) }
                }
                div { class: "field",
                    label { "{l.t(\"f_transport\")}" }
                    select { class: "input", onchange: move |e| transport.set(e.value()),
                        option { value: "serial", selected: transport() == "serial", "{l.t(\"transport_serial\")}" }
                        option { value: "tcp", selected: transport() == "tcp", "{l.t(\"transport_tcp\")}" }
                        option { value: "websocket", selected: transport() == "websocket", "{l.t(\"transport_ws\")}" }
                    }
                }
                if transport() == "websocket" {
                    div { class: "field",
                        label { "{l.t(\"f_ws_address\")}" }
                        input { class: "input", value: "{host}", oninput: move |e| host.set(e.value()) }
                    }
                } else if transport() == "serial" {
                    div { class: "field",
                        label { "{l.t(\"f_serial_device\")}" }
                        input { class: "input", value: "{device}", oninput: move |e| device.set(e.value()) }
                    }
                    div { class: "field",
                        label { "{l.t(\"f_baud\")}" }
                        input { class: "input num", r#type: "number", value: "{baud}", oninput: move |e| baud.set(e.value()) }
                    }
                } else {
                    div { class: "field",
                        label { "{l.t(\"f_host\")}" }
                        input { class: "input", value: "{host}", oninput: move |e| host.set(e.value()) }
                    }
                    div { class: "field",
                        label { "{l.t(\"f_port\")}" }
                        input { class: "input num", r#type: "number", value: "{port}", oninput: move |e| port.set(e.value()) }
                    }
                }
                if protocol() == "dlms" {
                    div { class: "field",
                        label { "{l.t(\"f_key\")}" }
                        input { class: "input", r#type: "password", autocomplete: "off", value: "{key}", oninput: move |e| key.set(e.value()) }
                    }
                }
            }
            div { class: "row", style: "margin-top:14px",
                button { class: "btn", onclick: add, Icon { name: "plus" } "{l.t(\"add\")}" }
            }
        }
    }
}

/// Who may use the app. Without users everyone on the network has full access.
#[component]
pub fn Users() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut users = use_signal(Vec::<serde_json::Value>::new);
    let mut name = use_signal(String::new);
    let mut role = use_signal(|| "operator".to_string());
    let mut password = use_signal(String::new);
    let be_load = be.clone();
    let reload = move || {
        let be = be_load.clone();
        spawn(async move {
            users.set(be.get("api.users").await.as_array().cloned().unwrap_or_default());
        });
    };
    let reload2 = reload.clone();
    use_hook(reload2);
    // Rewrites the whole list (the settings file keeps users as one list).
    let save = {
        let be = be.clone();
        move |list: Vec<serde_json::Value>, msg: &'static str| {
            let be = be.clone();
            let reload = reload.clone();
            spawn(async move {
                let v = if list.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::Value::Array(list)
                };
                match be.set("api.users", v).await {
                    Ok(()) => {
                        ctx.say(l.t(msg));
                        reload();
                    }
                    Err(e) => ctx.say(e),
                }
            });
        }
    };
    let add = {
        let save = save.clone();
        move |_| {
            let n = name().trim().to_owned();
            if n.is_empty() {
                return;
            }
            if password().chars().count() < 8 {
                return ctx.say(l.t("pw_short"));
            }
            let mut list: Vec<serde_json::Value> = users()
                .into_iter()
                .filter(|u| u["name"].as_str() != Some(n.as_str()))
                .collect();
            list.push(serde_json::json!({
                "name": n,
                "password_hash": openhems_api::auth::hash(&password()),
                "role": role(),
            }));
            password.set(String::new());
            name.set(String::new());
            save(list, "user_added");
        }
    };
    let roles = [
        ("viewer", "role_viewer"),
        ("operator", "role_operator"),
        ("admin", "role_admin"),
    ];
    rsx! {
        div { class: "card span-6",
            h2 { "{l.t(\"s_users\")}" }
            div { class: "muted", style: "margin-bottom:12px; max-width:60ch", "{l.t(\"s_users_sub\")}" }
            div { class: "list",
                for u in users().into_iter() {
                    {
                        let n = u["name"].as_str().unwrap_or("").to_owned();
                        let r = u["role"].as_str().unwrap_or("").to_owned();
                        let label = roles.iter().find(|(v, _)| *v == r).map_or(r.clone(), |(_, k)| l.t(k).to_owned());
                        let save = save.clone();
                        rsx! {
                            div { class: "li",
                                div { class: "what", div { class: "t", "{n}" } div { class: "d", "{label}" } }
                                button { class: "btn soft small",
                                    onclick: move |_| {
                                        let list: Vec<serde_json::Value> = users().into_iter().filter(|x| x["name"].as_str() != Some(n.as_str())).collect();
                                        // Keep someone who can change settings.
                                        if !list.is_empty() && !list.iter().any(|x| x["role"] == "admin") {
                                            return ctx.say(l.t("last_admin"));
                                        }
                                        save(list, "user_removed");
                                    },
                                    "{l.t(\"remove\")}"
                                }
                            }
                        }
                    }
                }
            }
            div { class: "form-grid", style: "margin-top:12px",
                div { class: "field",
                    label { "{l.t(\"f_user_name\")}" }
                    input { class: "input", value: "{name}", autocomplete: "off", oninput: move |e| name.set(e.value()) }
                }
                div { class: "field",
                    label { "{l.t(\"f_role\")}" }
                    select { class: "input", onchange: move |e| role.set(e.value()),
                        for (v, k) in roles {
                            option { value: v, selected: role() == v, "{l.t(k)}" }
                        }
                    }
                }
                div { class: "field",
                    label { "{l.t(\"f_new_password\")}" }
                    input { class: "input", r#type: "password", autocomplete: "new-password", value: "{password}", oninput: move |e| password.set(e.value()) }
                }
            }
            div { class: "row", style: "margin-top:14px",
                button { class: "btn", disabled: name().trim().is_empty(), onclick: add, Icon { name: "plus" } "{l.t(\"add_user\")}" }
            }
        }
    }
}

/// Configured devices and the parts they report that are not yet in the house model.
#[component]
pub fn DataLogs() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut s = use_signal(|| None::<Storage>);
    let be2 = be.clone();
    let _r = use_resource(move || {
        let be = be2.clone();
        async move { s.set(Some(be.storage().await)) }
    });
    let Some(cur) = s.read().clone() else {
        return rsx! { div { class: "card span-12", div { class: "empty", "…" } } };
    };
    let r = cur.retention.clone();
    let bytes = cur
        .sizes
        .iter()
        .find(|(t, _)| t == "bytes")
        .map_or(0, |(_, n)| *n);
    let fields: Vec<(&'static str, u64)> = vec![
        ("r_samples", r.samples),
        ("r_minute", r.minute_rollups),
        ("r_logs", r.logs),
        ("r_events", r.events),
        ("r_decisions", r.decisions),
        ("r_journal", r.journal),
        ("r_plans", r.plans),
    ];
    rsx! {
        div { class: "card span-12",
            h2 { "{l.t(\"data_logs\")}" span { class: "hint", "{l.t(\"db_size\")} {bytes as f64 / 1_048_576.0:.1} MB" } }
            div { class: "muted", style: "margin-bottom:14px", "{l.t(\"data_logs_sub\")}" }
            div { class: "grid-form",
                for (key, v) in fields {
                    div { class: "field",
                        label { "{l.t(key)} ({l.t(\"days\")})" }
                        input { class: "input num", r#type: "number", min: "0", value: "{v}",
                            oninput: move |e| {
                                let n: u64 = e.value().parse().unwrap_or(0);
                                if let Some(st) = s.write().as_mut() {
                                    let r = &mut st.retention;
                                    match key {
                                        "r_samples" => r.samples = n,
                                        "r_minute" => r.minute_rollups = n,
                                        "r_logs" => r.logs = n,
                                        "r_events" => r.events = n,
                                        "r_decisions" => r.decisions = n,
                                        "r_journal" => r.journal = n,
                                        _ => r.plans = n,
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "field",
                    label { "{l.t(\"log_level\")}" }
                    select { class: "input",
                        onchange: move |e| {
                            let lv = match e.value().as_str() { "error" => LogLevel::Error, "warn" => LogLevel::Warn, "debug" => LogLevel::Debug, "trace" => LogLevel::Trace, _ => LogLevel::Info };
                            if let Some(st) = s.write().as_mut() { st.log_level = lv; }
                        },
                        for (v, t) in [("error", "Error"), ("warn", "Warn"), ("info", "Info"), ("debug", "Debug"), ("trace", "Trace")] {
                            option { value: v, selected: format!("{:?}", cur.log_level).to_lowercase() == v, "{t}" }
                        }
                    }
                }
            }
            div { class: "row between", style: "margin-top:16px",
                span { class: "faint", "{l.t(\"forever\")}" }
                button { class: "btn",
                    onclick: move |_| {
                        let be = be.clone();
                        let Some(st) = s.read().clone() else { return };
                        spawn(async move {
                            match be.set_storage(&st).await {
                                Ok(()) => ctx.say(l.t("saved_ok")),
                                Err(e) => ctx.say(e),
                            }
                        });
                    },
                    Icon { name: "check" } "{l.t(\"save\")}"
                }
            }
        }
    }
}

#[component]
pub fn ConfigEditor() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut text = use_signal(String::new);
    let be2 = be.clone();
    let _r = use_resource(move || {
        let be = be2.clone();
        async move { text.set(be.config().await) }
    });
    rsx! {
        div { class: "card span-12",
            h2 { "{l.t(\"configuration\")}" }
            div { class: "muted", style: "margin-bottom:12px", "{l.t(\"configuration_sub\")}" }
            textarea { class: "input code", spellcheck: "false", value: "{text}", oninput: move |e| text.set(e.value()) }
            div { class: "row", style: "justify-content:flex-end;margin-top:12px",
                button { class: "btn",
                    onclick: move |_| {
                        let be = be.clone();
                        let t = text.read().clone();
                        spawn(async move {
                            match be.set_config(t).await {
                                Ok(()) => ctx.say(l.t("saved_ok")),
                                Err(e) => ctx.say(e),
                            }
                        });
                    },
                    Icon { name: "check" } "{l.t(\"save\")}"
                }
            }
        }
    }
}

/// Adds a vehicle: its battery size, the charger it uses and where its data comes from. A
/// vehicle needs no data source; without one the planner works with the size.
#[component]
pub fn AddVehicle() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let live = ctx.live.read().clone();
    let mut name = use_signal(String::new);
    let mut capacity = use_signal(|| "60".to_string());
    let mut charger = use_signal(String::new);
    let mut source = use_signal(String::new);
    let mut used = use_signal(Vec::<(String, String)>::new);
    let be_e = be.clone();
    let _r = use_resource(move || {
        let be = be_e.clone();
        let _ = ctx.live.read().devices.len();
        async move {
            let list = be.get("asset").await.as_array().cloned().unwrap_or_default();
            used.set(
                list.iter()
                    .filter_map(|a| Some((a["device"].as_str()?.to_owned(), a["key"].as_str()?.to_owned())))
                    .collect(),
            );
        }
    });
    let chargers: Vec<(String, String)> = live
        .site
        .as_ref()
        .map(|s| {
            s.assets
                .iter()
                .filter(|a| a.kind == AssetKind::Wallbox)
                .map(|a| (a.id.to_string(), a.name.clone()))
                .collect()
        })
        .unwrap_or_default();
    // Vehicle data sources of configured devices that no vehicle uses yet.
    let used = used.read().clone();
    let sources: Vec<(String, String)> = live
        .devices
        .iter()
        .flat_map(|d| {
            d.description
                .assets
                .iter()
                .filter(|a| a.kind == AssetKind::Vehicle)
                .map(|a| (d.id.clone(), a.key.clone()))
                .collect::<Vec<_>>()
        })
        .filter(|x| !used.contains(x))
        .collect();
    let add = move |_| {
        let be = be.clone();
        let n = name().trim().to_owned();
        if n.is_empty() {
            return ctx.say(format!("{}: {}", l.t("f_param_missing"), l.t("f_name")));
        }
        let Ok(kwh) = capacity().trim().replace(',', ".").parse::<f64>() else {
            return ctx.say(format!("{}: {}", l.t("f_param_missing"), l.t("f_capacity_kwh")));
        };
        let (device, key) = match source().split_once('/') {
            Some((d, k)) => (Some(d.to_owned()), Some(k.to_owned())),
            None => (None, None),
        };
        let parent = Some(charger()).filter(|c| !c.is_empty()).map(AssetId::new);
        let a = NewAsset {
            id: AssetId::new(slug(&n)),
            name: n,
            kind: AssetKind::Vehicle,
            device,
            key,
            parent,
            params: Some(serde_json::json!({ "type": "vehicle", "capacity": (kwh * 1000.0).round() })),
        };
        spawn(async move {
            match be.add_asset(a).await {
                Ok(()) => ctx.say(l.t("added")),
                Err(e) => ctx.say(e),
            }
        });
    };
    rsx! {
        div { class: "card span-12",
            h2 { "{l.t(\"add_vehicle\")}" }
            div { class: "form-grid",
                div { class: "field",
                    label { "{l.t(\"f_name\")}" }
                    input { class: "input", value: "{name}", placeholder: "ID.3", oninput: move |e| name.set(e.value()) }
                }
                div { class: "field",
                    label { "{l.t(\"f_capacity_kwh\")}" }
                    input { class: "input num", r#type: "number", value: "{capacity}", oninput: move |e| capacity.set(e.value()) }
                }
                div { class: "field",
                    label { "{l.t(\"f_charger\")}" }
                    select { class: "input", onchange: move |e| charger.set(e.value()),
                        option { value: "", selected: charger().is_empty(), "–" }
                        for (c, n) in chargers {
                            option { value: "{c}", selected: charger() == c, "{n}" }
                        }
                    }
                }
                div { class: "field",
                    label { "{l.t(\"f_vehicle_source\")}" }
                    select { class: "input", onchange: move |e| source.set(e.value()),
                        option { value: "", selected: source().is_empty(), "{l.t(\"vehicle_no_source\")}" }
                        for (d, k) in sources {
                            option { value: "{d}/{k}", selected: source() == format!("{d}/{k}"), "{d} · {k}" }
                        }
                    }
                }
            }
            div { class: "row", style: "margin-top:14px",
                button { class: "btn", onclick: add, Icon { name: "plus" } "{l.t(\"add_vehicle\")}" }
            }
        }
    }
}
