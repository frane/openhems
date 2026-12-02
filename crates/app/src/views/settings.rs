//! Settings: finding and adding devices, data retention and logs, expert mode and the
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

fn kind_name(l: Locale, k: AssetKind) -> String {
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

#[component]
pub fn SettingsPage() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let expert = *ctx.expert.read();
    rsx! {
        div { class: "page-head",
            div {
                h1 { "{l.t(\"nav_settings\")}" }
                div { class: "sub", "{l.t(\"settings_sub\")}" }
            }
        }
        div { class: "bento",
            if be.is_admin() {
                FindDevices {}
                AddDevice {}
                AddMeter {}
                YourDevices {}
                Vehicles {}
                Users {}
                super::setup::SettingsForms {}
            }
            div { class: "card span-6",
                h2 { "{l.t(\"expert_mode\")}" }
                div { class: "row between",
                    div { class: "muted", style: "max-width:40ch", "{l.t(\"simple_mode_sub\")}" }
                    div {
                        class: if expert { "switch on" } else { "switch" },
                        style: "cursor:pointer",
                        onclick: move |_| {
                            let mut e = ctx.expert;
                            let v = !*e.read();
                            e.set(v);
                            let _ = be.set_setting("expert", if v { "true" } else { "false" });
                        },
                    }
                }
            }
            div { class: "card span-6",
                h2 { "{l.t(\"language\")}" }
                div { class: "row between",
                    div { class: "muted", style: "max-width:40ch", "{l.t(\"language_sub\")}" }
                    select {
                        class: "input",
                        aria_label: "{l.t(\"language\")}",
                        onchange: move |e| {
                            let code = e.value();
                            if Lang::from_code(&code).is_some() {
                                let _ = document::eval(&format!(
                                    "document.cookie='lang={code}; path=/; max-age=31536000; SameSite=Lax';location.reload();"
                                ));
                            }
                        },
                        for lang in Lang::ALL {
                            option {
                                value: "{lang.code()}",
                                selected: lang == l.lang(),
                                lang: "{lang.code()}",
                                "{lang.name()}"
                            }
                        }
                    }
                }
            }
            div { class: "card span-6",
                h2 { "{l.t(\"help\")}" }
                div { class: "muted", style: "max-width:60ch", "{l.t(\"help_sub\")}" }
                div { class: "row", style: "margin-top:12px; flex-wrap:wrap",
                    a { class: "btn soft small", target: "_blank", rel: "noopener",
                        href: "https://github.com/frane/openhems/blob/main/docs/getting-started.md",
                        "{l.t(\"help_start\")}"
                    }
                    a { class: "btn soft small", target: "_blank", rel: "noopener",
                        href: if l.lang() == Lang::En {
                            "https://github.com/frane/openhems/blob/main/docs/countries.md".to_string()
                        } else {
                            format!("https://github.com/frane/openhems/blob/main/docs/countries.{}.md", l.lang().code())
                        },
                        "{l.t(\"help_countries\")}"
                    }
                    a { class: "btn soft small", target: "_blank", rel: "noopener",
                        href: "https://github.com/frane/openhems/issues",
                        "{l.t(\"help_issue\")}"
                    }
                }
            }
            div { class: "card span-6",
                h2 { "{l.t(\"api\")}" }
                div { class: "muted", "{l.t(\"api_sub\")}" }
                div { class: "row", style: "margin-top:12px",
                    a { class: "btn soft small", href: "/api/openapi.json", target: "_blank", "OpenAPI" }
                    a { class: "btn soft small", href: "/classic", "{l.t(\"classic_view\")}" }
                }
            }
            if use_context::<Backend>().is_admin() {
                ReportProblem {}
                DataLogs {}
            }
            if expert && use_context::<Backend>().is_admin() {
                ConfigEditor {}
            }
        }
    }
}

/// Bug reports: record everything for a while, then download one file to attach.
#[component]
fn ReportProblem() -> Element {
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
                                let dev = NewDevice { id: id.clone(), driver, read_only: false };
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

/// Label of a built-in driver setting.
fn field_label(l: Locale, k: &str) -> String {
    match k {
        "host" => l.t("f_host").to_owned(),
        "password" => l.t("f_password").to_owned(),
        "username" => l.t("f_username").to_owned(),
        "port" => l.t("f_port").to_owned(),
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
fn AddDevice() -> Element {
    use openhems_drivers::catalog;
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut query = use_signal(String::new);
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
    let hits: Vec<(usize, String)> = if query().trim().len() < 2 {
        Vec::new()
    } else {
        catalog()
            .iter()
            .enumerate()
            .filter(|(_, e)| e.matches(&query()))
            .take(12)
            .map(|(i, e)| (i, format!("{} {}", e.vendor, e.model)))
            .collect()
    };
    let mut choose = move |i: usize| {
        let e = &catalog()[i];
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
            if let Some(t) = e.defaults.get("transport").and_then(|v| v.as_str()) {
                t.into()
            } else if e.defaults.contains_key("baud") && !e.defaults.contains_key("port") {
                "rtu".into()
            } else {
                "tcp".into()
            },
        );
    };
    let add = move |_| {
        let Some(i) = chosen() else { return };
        let e = &catalog()[i];
        let be = be.clone();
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
                        "solarman" | "aa55" => 8899,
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
            };
            match be.add_device(dev).await {
                Ok(()) => ctx.say(format!("{} · {}", l.t("added"), id())),
                Err(e) => ctx.say(e),
            }
        });
    };
    let entry = chosen().map(|i| &catalog()[i]);
    rsx! {
        div { class: "card span-6",
            h2 { "{l.t(\"add_device\")}" }
            div { class: "muted", style: "margin-bottom:12px; max-width:60ch", "{l.t(\"add_device_sub\")}" }
            input { class: "input", r#type: "search", placeholder: "{l.t(\"f_search_profile\")}",
                value: "{query}", oninput: move |e| query.set(e.value()) }
            if !hits.is_empty() && entry.is_none_or(|e| !e.matches(&query())) {
                div { class: "list", style: "margin-top:8px",
                    for (i, name) in hits {
                        div { class: "li", style: "cursor:pointer", onclick: move |_| choose(i),
                            div { class: "what", div { class: "t", "{name}" } }
                        }
                    }
                }
            } else if query().trim().len() >= 2 && entry.is_none() {
                div { class: "faint", style: "margin-top:8px", "{l.t(\"no_profile_match\")}" }
            }
            if let Some(e) = entry {
                div { class: "dev-sub", style: "margin:10px 0", "{e.vendor} {e.model}" }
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
                    if e.driver == "modbus" {
                        div { class: "field",
                            label { "{l.t(\"f_transport\")}" }
                            select { class: "input",
                                onchange: move |e| {
                                    let t = e.value();
                                    // Solarman loggers listen on 8899, Modbus TCP on 502.
                                    match (t.as_str(), port().trim()) {
                                        ("solarman" | "aa55", "" | "502") => port.set("8899".into()),
                                        ("tcp", "8899") => port.set("502".into()),
                                        _ => {}
                                    }
                                    transport.set(t);
                                },
                                for (v, k) in [("tcp", "transport_tcp"), ("rtu", "transport_serial"), ("rtu_over_tcp", "transport_rtu_tcp"), ("solarman", "transport_solarman"), ("ascii", "transport_ascii"), ("ascii_over_tcp", "transport_ascii_tcp"), ("aa55", "transport_aa55")] {
                                    option { value: v, selected: transport() == v, "{l.t(k)}" }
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
                                div { class: "muted", style: "max-width:60ch", "{l.t(\"oauth_steps\")}" }
                                a { class: "btn soft", href: "{oauth_url}", target: "_blank", rel: "noopener", "{l.t(\"oauth_open\")}" }
                                input { class: "input", placeholder: "https://…?code=…", value: "{oauth_back}", oninput: move |ev| oauth_back.set(ev.value()) }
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
                            input { class: "input", value: "{params().get(&k).cloned().unwrap_or_default()}",
                                oninput: move |ev| { params.write().insert(k.clone(), ev.value()); } }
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
fn AddMeter() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut id = use_signal(|| "grid-meter".to_string());
    let mut protocol = use_signal(|| "p1".to_string());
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
            };
            match be.add_device(dev).await {
                Ok(()) => ctx.say(format!("{} · {}", l.t("added"), id())),
                Err(e) => ctx.say(e),
            }
        });
    };
    rsx! {
        div { class: "card span-6",
            h2 { "{l.t(\"add_meter\")}" }
            div { class: "muted", style: "margin-bottom:12px; max-width:60ch", "{l.t(\"add_meter_sub\")}" }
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
fn Users() -> Element {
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
pub fn YourDevices() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut assigned = use_signal(Vec::<(String, String)>::new);
    let be2 = be.clone();
    let _r = use_resource(move || {
        let be = be2.clone();
        let _ = ctx.live.read().devices.len();
        async move { assigned.set(be.assigned().await) }
    });
    let live = ctx.live.read().clone();
    let site_ids: Vec<String> = live
        .site
        .as_ref()
        .map(|s| s.assets.iter().map(|a| a.id.to_string()).collect())
        .unwrap_or_default();
    rsx! {
        div { class: "card span-12",
            h2 { "{l.t(\"your_devices\")}" }
            if live.devices.is_empty() { div { class: "muted", "{l.t(\"no_devices\")}" } }
            div { class: "list",
                for dev in live.devices.iter() {
                    {
                        let open: Vec<_> = dev.description.assets.iter()
                            .filter(|a| !assigned.read().iter().any(|(d, k)| d == &dev.id && k == &a.key))
                            .cloned().collect();
                        let dev_id = dev.id.clone();
                        rsx! {
                            div { class: "li",
                                div { class: if dev.online { "status-dot" } else { "status-dot off" }, style: "margin-top:7px" }
                                div { class: "what",
                                    div { class: "row between dev-head",
                                        div { class: "t", "{dev.id}" span { class: "faint", " · {dev.description.vendor} {dev.description.model}" } }
                                        DeviceActions { id: dev.id.clone() }
                                    }
                                    if dev.description.assets.iter().any(|a| a.kind == AssetKind::Vehicle
                                        && a.capabilities.contains(&openhems_model::Capability::Accepts(openhems_model::Control::CurrentLimit)))
                                    {
                                        {
                                            let be = be.clone();
                                            let id = dev.id.clone();
                                            rsx! {
                                                div { class: "row wrap", style: "margin-top:8px;gap:8px",
                                                    span { class: "faint", style: "font-size:13px; max-width:52ch", "{l.t(\"vehicle_as_charger_sub\")}" }
                                                    button { class: "btn small soft",
                                                        onclick: move |_| {
                                                            let be = be.clone();
                                                            let id = id.clone();
                                                            spawn(async move {
                                                                let devs = be.get("device").await;
                                                                let Some(mut old) = devs.as_array().and_then(|d| d.iter().find(|x| x["id"].as_str() == Some(id.as_str())).cloned()) else { return };
                                                                if let Some(o) = old.as_object_mut() {
                                                                    o.remove("id");
                                                                    o.remove("read_only");
                                                                }
                                                                let cfg = serde_json::json!({ "driver": "vehicle_charger", "vehicle": old, "home_only": true });
                                                                let driver = match serde_json::from_value(cfg) {
                                                                    Ok(d) => d,
                                                                    Err(e) => return ctx.say(e.to_string()),
                                                                };
                                                                match be.update_device(NewDevice { id: id.clone(), driver, read_only: false }).await {
                                                                    Ok(()) => ctx.say(l.t("vehicle_as_charger_done")),
                                                                    Err(e) => ctx.say(e),
                                                                }
                                                            });
                                                        },
                                                        Icon { name: "plus" } "{l.t(\"vehicle_as_charger\")}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some(e) = &dev.last_error { div { class: "d", "{e}" } }
                                    if !open.is_empty() {
                                        div { class: "row wrap", style: "margin-top:8px;gap:8px",
                                            span { class: "faint", style: "font-size:13px", "{l.t(\"unassigned\")}:" }
                                            for a in open {
                                                {
                                                    let be = be.clone();
                                                    let dev_id = dev_id.clone();
                                                    let base = slug(&format!("{}-{}", dev_id, a.key));
                                                    let mut id = base.clone();
                                                    let mut n = 2;
                                                    while site_ids.contains(&id) { id = format!("{base}-{n}"); n += 1; }
                                                    let name = kind_name(l, a.kind);
                                                    rsx! {
                                                        button { class: "btn small soft",
                                                            onclick: move |_| {
                                                                let be = be.clone();
                                                                let params = (a.kind == AssetKind::Vehicle).then(|| serde_json::json!({ "type": "vehicle", "capacity": 60000.0 }));
                                                                let na = NewAsset { id: AssetId::new(id.clone()), name: name.clone(), kind: a.kind, device: Some(dev_id.clone()), key: Some(a.key.clone()), parent: None, params };
                                                                spawn(async move {
                                                                    match be.add_asset(na).await {
                                                                        Ok(()) => ctx.say(l.t("added")),
                                                                        Err(e) => ctx.say(e),
                                                                    }
                                                                });
                                                            },
                                                            Icon { name: "plus" } "{l.t(\"use_as\")} {kind_name(l, a.kind)} ({a.key})"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Edit and remove buttons of a configured device, with an inline editor for its
/// connection settings and the parts it feeds.
#[component]
fn DeviceActions(id: String) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut open = use_signal(|| false);
    let mut confirm = use_signal(|| false);
    let be_rm = be.clone();
    let id_rm = id.clone();
    rsx! {
        div { class: "row", style: "gap:6px",
            button { class: "btn small soft", onclick: move |_| { let v = !*open.read(); open.set(v); }, "{l.t(\"edit\")}" }
            button {
                class: if *confirm.read() { "btn small danger" } else { "btn small soft" },
                onclick: move |_| {
                    if !*confirm.read() {
                        confirm.set(true);
                        return;
                    }
                    let be = be_rm.clone();
                    let id = id_rm.clone();
                    spawn(async move {
                        match be.remove_device(&id).await {
                            Ok(()) => ctx.say(l.t("removed")),
                            Err(e) => ctx.say(e),
                        }
                    });
                },
                if *confirm.read() { "{l.t(\"remove_confirm\")}" } else { "{l.t(\"remove\")}" }
            }
        }
        if *open.read() {
            div { class: "editor-pop", DeviceEditor { id: id.clone() } }
        }
    }
}

/// Plain values of a `[[device]]` entry and of the assets it feeds, as editable fields.
#[component]
fn DeviceEditor(id: String) -> Element {
    let be = use_context::<Backend>();
    let l = use_context::<Ctx>().l;
    let mut fields = use_signal(Vec::<super::setup::Field>::new);
    let id2 = id.clone();
    use_future(move || {
        let be = be.clone();
        let id = id2.clone();
        async move {
            let mut out = Vec::new();
            let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
            let scalar = |v: &serde_json::Value| {
                matches!(
                    v,
                    serde_json::Value::String(_) | serde_json::Value::Number(_) | serde_json::Value::Bool(_)
                )
            };
            let kind = |v: &serde_json::Value, k: &str| match v {
                serde_json::Value::Bool(_) => super::setup::Kind::Bool,
                serde_json::Value::Number(_) => super::setup::Kind::Number(""),
                _ if k.contains("password") || k.contains("token") || k.contains("secret") => {
                    super::setup::Kind::Secret
                }
                _ => super::setup::Kind::Text,
            };
            let devs = be.get("device").await;
            if let Some((i, d)) = devs.as_array().and_then(|devs| {
                devs.iter()
                    .enumerate()
                    .find(|(_, d)| d.get("id").and_then(|v| v.as_str()) == Some(id.as_str()))
            }) {
                let label = |k: &str| -> &'static str {
                    let p = format!("p_{k}");
                    if l.t(&p).is_empty() {
                        leak(k.to_owned())
                    } else {
                        leak(p)
                    }
                };
                for (k, v) in d.as_object().into_iter().flatten() {
                    if k == "id" || k == "driver" || !scalar(v) {
                        continue;
                    }
                    out.push(super::setup::Field::new(
                        leak(format!("device.{i}.{k}")),
                        label(k),
                        kind(v, k),
                    ));
                }
                // Settings of the driver that are still empty (e.g. a code asked for later).
                let driver = d.get("driver").and_then(|v| v.as_str()).unwrap_or("");
                let entry_id = match d.get("brand").and_then(|v| v.as_str()) {
                    Some(b) if driver == "vehicle" => format!("vehicle-{b}"),
                    _ => driver.to_owned(),
                };
                if let Some(e) = openhems_drivers::catalog().iter().find(|e| e.id == entry_id) {
                    for f in e
                        .fields
                        .iter()
                        .filter(|f| f.kind != "fixed" && f.kind != "hidden")
                    {
                        if d.get(f.key).is_some() {
                            continue;
                        }
                        let k = match f.kind {
                            "number" => super::setup::Kind::Number(""),
                            "password" => super::setup::Kind::Secret,
                            "bool" => super::setup::Kind::Bool,
                            _ => super::setup::Kind::Text,
                        };
                        out.push(super::setup::Field::new(
                            leak(format!("device.{i}.{}", f.key)),
                            label(f.key),
                            k,
                        ));
                    }
                }
            }
            if let Some(assets) = be.get("asset").await.as_array() {
                for (i, a) in assets.iter().enumerate() {
                    if a.get("device").and_then(|v| v.as_str()) != Some(id.as_str()) {
                        continue;
                    }
                    let an = a.get("name").and_then(|v| v.as_str()).unwrap_or("").to_owned();
                    out.push(super::setup::Field::new(
                        leak(format!("asset.{i}.name")),
                        leak(format!("{an}: name")),
                        super::setup::Kind::Text,
                    ));
                    for (k, v) in a.get("params").and_then(|p| p.as_object()).into_iter().flatten() {
                        if k == "type" || !scalar(v) {
                            continue;
                        }
                        out.push(super::setup::Field::new(
                            leak(format!("asset.{i}.params.{k}")),
                            leak(format!("{an}: {k}")),
                            kind(v, k),
                        ));
                    }
                }
            }
            fields.set(out);
        }
    });
    if fields.read().is_empty() {
        return rsx! {};
    }
    rsx! {
        super::setup::Form { title: "edit", sub: "", fields: fields.read().clone(), span: "span-12 flat" }
    }
}

#[component]
fn DataLogs() -> Element {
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
fn ConfigEditor() -> Element {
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

/// The household's vehicles: battery size, the charger they use, where their data comes
/// from. A vehicle needs no data source; without one the planner works with the size.
#[component]
fn Vehicles() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let live = ctx.live.read().clone();
    let mut name = use_signal(String::new);
    let mut capacity = use_signal(|| "60".to_string());
    let mut charger = use_signal(String::new);
    let mut source = use_signal(String::new);
    let mut editors = use_signal(Vec::<(String, Vec<super::setup::Field>)>::new);
    let mut used = use_signal(Vec::<(String, String)>::new);
    let be_e = be.clone();
    let _r = use_resource(move || {
        let be = be_e.clone();
        async move {
            let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
            let assets = be.get("asset").await;
            let list = assets.as_array().cloned().unwrap_or_default();
            let chargers: Vec<(&'static str, &'static str)> = std::iter::once(("", ""))
                .chain(
                    list.iter()
                        .filter(|a| a["kind"].as_str() == Some("wallbox"))
                        .filter_map(|a| a["id"].as_str())
                        .map(|id| (leak(id.to_owned()), leak(id.to_owned()))),
                )
                .collect();
            used.set(
                list.iter()
                    .filter_map(|a| Some((a["device"].as_str()?.to_owned(), a["key"].as_str()?.to_owned())))
                    .collect(),
            );
            let mut out = Vec::new();
            for (i, a) in list.iter().enumerate() {
                if a["kind"].as_str() != Some("vehicle") {
                    continue;
                }
                let p = |k: &str| leak(format!("asset.{i}.{k}"));
                use super::setup::{Field, Kind};
                out.push((
                    a["name"].as_str().unwrap_or("").to_owned(),
                    vec![
                        Field::new(p("name"), "f_name", Kind::Text),
                        Field::new(p("parent"), "f_charger", Kind::Select(chargers.clone())),
                        Field::new(p("params.capacity"), "f_capacity_wh", Kind::Number("Wh")),
                        Field::new(
                            p("params.phases"),
                            "f_phases",
                            Kind::Select(vec![("1", "1"), ("2", "2"), ("3", "3")]),
                        ),
                        Field::new(p("params.max_current"), "f_max_current", Kind::Number("A")),
                        Field::new(p("params.identifiers"), "f_identifiers", Kind::Ids),
                        Field::new(p("params.welcome_charge"), "f_welcome_charge", Kind::Bool),
                        Field::new(p("params.coarse_current"), "f_coarse_current", Kind::Bool),
                        Field::new(p("params.bidirectional"), "f_bidirectional", Kind::Bool),
                    ],
                ));
            }
            editors.set(out);
        }
    });
    let chargers: Vec<String> = live
        .site
        .as_ref()
        .map(|s| {
            s.assets
                .iter()
                .filter(|a| a.kind == AssetKind::Wallbox)
                .map(|a| a.id.to_string())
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
            h2 { "{l.t(\"vehicles\")}" }
            div { class: "muted", style: "margin-bottom:12px; max-width:60ch", "{l.t(\"vehicles_sub\")}" }
            for (n, fields) in editors.read().iter().cloned() {
                div { key: "{n}",
                    super::setup::Form { title: "edit", sub: "", fields, span: "span-12 flat" }
                }
            }
            div { class: "form-grid", style: "margin-top:12px",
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
                        for c in chargers {
                            option { value: "{c}", selected: charger() == c, "{c}" }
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
