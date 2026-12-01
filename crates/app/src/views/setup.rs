//! Everything that is set up in the app: the first-run wizard and the settings forms for
//! the home, the electricity price, the grid operator, the network and integrations.
//! The configuration file is only where these settings are kept.

use std::collections::BTreeMap;
use std::time::Duration;

use dioxus::prelude::*;
use serde_json::{Value as Json, json};

use super::Ctx;
use crate::backend::Backend;

/// The configuration that runs against the built-in simulated house.
const SIMULATION: &str = include_str!("../../../../examples/simulation.toml");

#[derive(Clone, PartialEq)]
pub enum Kind {
    Text,
    Secret,
    /// Number with unit label.
    Number(&'static str),
    Select(Vec<(&'static str, &'static str)>),
    Bool,
}

#[derive(Clone, PartialEq)]
pub struct Field {
    /// Dotted path in the configuration.
    pub path: &'static str,
    /// Text key of the label.
    pub label: &'static str,
    pub kind: Kind,
    /// Value used when the configuration has none.
    pub default: Json,
    /// Shown only while another field has one of these values.
    pub show_if: Option<(&'static str, &'static [&'static str])>,
}

impl Field {
    pub fn new(path: &'static str, label: &'static str, kind: Kind) -> Self {
        Self {
            path,
            label,
            kind,
            default: Json::Null,
            show_if: None,
        }
    }
    pub fn default(mut self, v: Json) -> Self {
        self.default = v;
        self
    }
    pub fn show_if(mut self, path: &'static str, values: &'static [&'static str]) -> Self {
        self.show_if = Some((path, values));
        self
    }
}

fn as_text(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        Json::String(s) => s.clone(),
        Json::Bool(b) => b.to_string(),
        v => v.to_string(),
    }
}

/// A card with fields that are saved together.
#[component]
pub fn Form(title: &'static str, sub: &'static str, fields: Vec<Field>, span: &'static str) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut values = use_signal(BTreeMap::<&'static str, Json>::new);
    let mut dirty = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let fields2 = fields.clone();
    let be2 = be.clone();
    use_future(move || {
        let be = be2.clone();
        let fields = fields2.clone();
        async move {
            let mut m = BTreeMap::new();
            for f in &fields {
                let v = be.get(f.path).await;
                m.insert(f.path, if v.is_null() { f.default.clone() } else { v });
            }
            values.set(m);
        }
    });
    let visible = |f: &Field| match f.show_if {
        Some((p, vs)) => vs.contains(&as_text(values.read().get(p).unwrap_or(&Json::Null)).as_str()),
        None => true,
    };
    let save = {
        let fields = fields.clone();
        move |_| {
            let be = be.clone();
            let fields = fields.clone();
            busy.set(true);
            spawn(async move {
                let vals = values.read().clone();
                let shown = |f: &Field| match f.show_if {
                    Some((p, vs)) => vs.contains(&as_text(vals.get(p).unwrap_or(&Json::Null)).as_str()),
                    None => true,
                };
                let out: Vec<(String, Json)> = fields
                    .iter()
                    .filter(|f| shown(f))
                    .map(|f| {
                        let v = vals.get(f.path).cloned().unwrap_or(Json::Null);
                        // Empty optional fields are removed from the configuration.
                        let v = match v {
                            Json::String(s) if s.is_empty() => Json::Null,
                            v => v,
                        };
                        (f.path.to_owned(), v)
                    })
                    .collect();
                match be.set_many(out).await {
                    Ok(()) => {
                        dirty.set(false);
                        ctx.say(l.t("saved_settings"));
                    }
                    Err(e) => ctx.say(e),
                }
                busy.set(false);
            });
        }
    };
    rsx! {
        div { class: "card {span}",
            h2 { "{l.t(title)}" }
            if !sub.is_empty() {
                div { class: "muted", style: "margin-bottom:12px; max-width:60ch", "{l.t(sub)}" }
            }
            div { class: "form-grid",
                for f in fields.iter().filter(|f| visible(f)).cloned() {
                    FieldInput {
                        key: "{f.path}",
                        field: f.clone(),
                        value: values.read().get(f.path).cloned().unwrap_or(Json::Null),
                        on_change: move |v: Json| {
                            values.write().insert(f.path, v);
                            dirty.set(true);
                        },
                    }
                }
            }
            div { class: "row", style: "margin-top:14px",
                button { class: "btn", disabled: !*dirty.read() || *busy.read(), onclick: save,
                    if *busy.read() { "…" } else { "{l.t(\"save\")}" }
                }
            }
        }
    }
}

#[component]
fn FieldInput(field: Field, value: Json, on_change: EventHandler<Json>) -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let text = as_text(&value);
    // Labels are text keys; raw configuration keys (device settings) are shown readable.
    let label = match l.t(field.label) {
        "" => field.label.replace('_', " "),
        t => t.to_owned(),
    };
    match field.kind.clone() {
        Kind::Bool => rsx! {
            div { class: "field toggle",
                label { "{label}" }
                div {
                    class: if value.as_bool().unwrap_or(false) { "switch on" } else { "switch" },
                    style: "cursor:pointer",
                    onclick: move |_| on_change.call(Json::Bool(!value.as_bool().unwrap_or(false))),
                }
            }
        },
        Kind::Select(opts) => {
            let numeric = opts.iter().all(|(v, _)| v.parse::<i64>().is_ok());
            rsx! {
                div { class: "field",
                    label { "{label}" }
                    select { class: "input", value: "{text}",
                        onchange: move |e| {
                            let v = e.value();
                            on_change.call(match v.parse::<i64>() {
                                Ok(n) if numeric => json!(n),
                                _ => Json::String(v),
                            });
                        },
                        for (v, k) in opts {
                            option { value: "{v}", selected: text == v,
                                // Option labels are text keys or, for names, the text itself.
                                if l.t(k).is_empty() { "{k}" } else { "{l.t(k)}" }
                            }
                        }
                    }
                }
            }
        }
        Kind::Number(unit) => rsx! {
            div { class: "field",
                label { if unit.is_empty() { "{label}" } else { "{label} ({unit})" } }
                input { class: "input num", r#type: "number", step: "any", value: "{text}",
                    oninput: move |e| {
                        let v = e.value();
                        on_change.call(match v.trim().parse::<f64>() {
                            Ok(n) => json!(n),
                            Err(_) => Json::String(String::new()),
                        });
                    },
                }
            }
        },
        Kind::Text | Kind::Secret => rsx! {
            div { class: "field",
                label { "{label}" }
                input {
                    class: "input",
                    r#type: if field.kind == Kind::Secret { "password" } else { "text" },
                    value: "{text}",
                    autocomplete: "off",
                    oninput: move |e| on_change.call(Json::String(e.value())),
                }
            }
        },
    }
}

pub fn home_fields() -> Vec<Field> {
    vec![
        Field::new("site.name", "f_home_name", Kind::Text).default(json!("Home")),
        Field::new("site.location.latitude", "f_latitude", Kind::Number("°")),
        Field::new("site.location.longitude", "f_longitude", Kind::Number("°")),
        Field::new("site.timezone", "f_timezone", Kind::Text).default(json!("Europe/Berlin")),
        Field::new(
            "site.currency",
            "f_currency",
            Kind::Select(
                ["EUR", "CHF", "GBP", "SEK", "NOK", "DKK", "PLN", "CZK", "HUF"]
                    .into_iter()
                    .map(|c| (c, c))
                    .collect(),
            ),
        )
        .default(json!("EUR")),
        Field::new(
            "site.grid.phases",
            "f_phases",
            Kind::Select(vec![("3", "three_phase"), ("1", "one_phase")]),
        )
        .default(json!(3)),
        Field::new("site.grid.fuse", "f_fuse", Kind::Number("A")).default(json!(35.0)),
        Field::new("site.grid.import_limit", "f_import_limit", Kind::Number("W")),
        Field::new("site.grid.export_limit", "f_export_limit", Kind::Number("W")),
    ]
}

pub fn price_fields() -> Vec<Field> {
    const SPOT: &[&str] = &["spot", "all_in"];
    vec![
        Field::new(
            "tariff.energy.type",
            "f_price_kind",
            Kind::Select(vec![
                ("fixed", "price_fixed"),
                ("spot", "price_dynamic"),
                ("all_in", "price_supplier"),
            ]),
        )
        .default(json!("fixed")),
        Field::new("tariff.energy.price", "f_price_kwh", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["fixed"]),
        Field::new("tariff.energy.markup", "f_markup", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["spot"]),
        Field::new("tariff.vat", "f_vat", Kind::Number("0–1")).show_if("tariff.energy.type", &["spot"]),
        Field::new(
            "tariff.export.type",
            "f_feed_in_kind",
            Kind::Select(vec![("fixed", "price_fixed"), ("spot", "price_dynamic")]),
        )
        .default(json!("fixed")),
        Field::new("tariff.export.price", "f_feed_in", Kind::Number("/kWh"))
            .show_if("tariff.export.type", &["fixed"]),
        Field::new(
            "tariff.export.zero_when_spot_negative",
            "f_no_feed_in_negative",
            Kind::Bool,
        ),
        Field::new(
            "prices.0.provider",
            "f_price_source",
            Kind::Select(vec![
                ("energy_charts", "Energy-Charts (EU)"),
                ("awattar", "aWATTar (DE/AT)"),
                ("entsoe", "ENTSO-E (EU)"),
                ("nord_pool", "Nord Pool"),
                ("energi_data_service", "Energi Data Service (DK)"),
                ("elering", "Elering (EE/LV/LT/FI)"),
                ("esios", "REE ESIOS (ES)"),
                ("tibber", "Tibber"),
                ("octopus", "Octopus Energy"),
                ("amber", "Amber (AU)"),
                ("smart_energy", "smartENERGY (AT)"),
                ("ekz", "EKZ (CH)"),
                ("groupe_e", "Groupe E (CH)"),
                ("nomos", "Nomos"),
            ]),
        )
        .default(json!("energy_charts"))
        .show_if("tariff.energy.type", SPOT),
        Field::new("prices.0.zone", "f_zone", Kind::Text)
            .default(json!("DE-LU"))
            .show_if("prices.0.provider", &["energy_charts", "entsoe"]),
        Field::new("prices.0.country", "f_country", Kind::Text)
            .show_if("prices.0.provider", &["awattar", "elering"]),
        Field::new("prices.0.area", "f_area", Kind::Text)
            .show_if("prices.0.provider", &["nord_pool", "energi_data_service"]),
        Field::new("prices.0.token", "f_token", Kind::Secret)
            .show_if("prices.0.provider", &["entsoe", "tibber", "amber", "esios"]),
    ]
}

pub fn grid_fields() -> Vec<Field> {
    vec![
        Field::new("grid.export.cap_fraction", "f_export_cap", Kind::Number("0–1")),
        Field::new(
            "grid.export.no_tariff_when_negative",
            "f_no_feed_in_negative",
            Kind::Bool,
        ),
        Field::new("grid.contact_limit_w", "f_contact_limit", Kind::Number("W")),
    ]
}

pub fn network_fields() -> Vec<Field> {
    vec![
        Field::new("api.listen", "f_listen", Kind::Text).default(json!("0.0.0.0:8080")),
        Field::new("api.ui", "f_web_app", Kind::Bool).default(json!(true)),
        Field::new("ocpp.listen", "f_ocpp", Kind::Text),
        Field::new("eebus.port", "f_eebus_port", Kind::Number("")),
    ]
}

pub fn mqtt_fields() -> Vec<Field> {
    vec![
        Field::new("mqtt.host", "f_mqtt_host", Kind::Text),
        Field::new("mqtt.port", "f_mqtt_port", Kind::Number("")).default(json!(1883)),
        Field::new("mqtt.username", "f_username", Kind::Text),
        Field::new("mqtt.password", "f_password", Kind::Secret),
        Field::new("mqtt.topic", "f_mqtt_topic", Kind::Text).default(json!("openhems")),
        Field::new("mqtt.discovery", "f_ha_discovery", Kind::Bool).default(json!(true)),
    ]
}

/// Settings forms on the settings page.
#[component]
pub fn SettingsForms() -> Element {
    rsx! {
        Form { title: "s_home", sub: "s_home_sub", fields: home_fields(), span: "span-6" }
        PriceForm { span: "span-6" }
        Form { title: "s_grid_operator", sub: "s_grid_operator_sub", fields: grid_fields(), span: "span-6" }
        Form { title: "s_network", sub: "s_network_sub", fields: network_fields(), span: "span-6" }
        Form { title: "s_mqtt", sub: "s_mqtt_sub", fields: mqtt_fields(), span: "span-6" }
    }
}

/// The price form: the tariff plus the market price source (`[[prices]]`).
#[component]
pub fn PriceForm(span: &'static str) -> Element {
    rsx! {
        Form { title: "s_price", sub: "s_price_sub", fields: price_fields(), span }
    }
}

/// Restart notice: reloads the app once OpenHEMS is back.
#[component]
pub fn RestartNotice() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut on = use_signal(|| false);
    use_future(move || {
        let be = be.clone();
        async move {
            loop {
                if be.restarting() {
                    on.set(true);
                    let _ = document::eval(
                        "setTimeout(function wait(){fetch('/api/health').then(r=>{if(r.ok)location.reload();else setTimeout(wait,1000)}).catch(()=>setTimeout(wait,1000))},2500)",
                    );
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    });
    if !*on.read() {
        return rsx! {};
    }
    rsx! {
        div { class: "restart-notice", "{l.t(\"restarting\")}" }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Home,
    Devices,
    Price,
    Done,
}

/// First start: a few steps, each saved as it is completed.
#[component]
pub fn Wizard(on_done: EventHandler<()>) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut step = use_signal(|| Step::Home);
    let steps = [
        (Step::Home, "w_step_home"),
        (Step::Devices, "w_step_devices"),
        (Step::Price, "w_step_price"),
        (Step::Done, "w_step_done"),
    ];
    let cur = *step.read();
    let be_sim = be.clone();
    let be_done = be.clone();
    rsx! {
        div { class: "page-head",
            div {
                h1 { "{l.t(\"w_title\")}" }
                div { class: "sub", "{l.t(\"w_sub\")}" }
            }
        }
        ol { class: "steps",
            for (s, k) in steps {
                li { class: if s == cur { "on" } else { "" }, onclick: move |_| step.set(s), "{l.t(k)}" }
            }
        }
        div { class: "bento",
            match cur {
                Step::Home => rsx! {
                    Form { title: "w_step_home", sub: "w_home_sub", fields: home_fields(), span: "span-8" }
                    div { class: "card span-4",
                        h2 { "{l.t(\"w_try_title\")}" }
                        div { class: "muted", style: "margin-bottom:12px", "{l.t(\"w_try_sub\")}" }
                        button { class: "btn soft",
                            onclick: move |_| {
                                let be = be_sim.clone();
                                spawn(async move {
                                    if let Err(e) = be.set_config(SIMULATION.to_owned()).await {
                                        ctx.say(e);
                                    }
                                });
                            },
                            "{l.t(\"w_try\")}"
                        }
                    }
                },
                Step::Devices => rsx! { super::settings::FindDevices {} super::settings::YourDevices {} },
                Step::Price => rsx! { PriceForm { span: "span-12" } },
                Step::Done => rsx! {
                    div { class: "card span-12",
                        h2 { "{l.t(\"w_done_title\")}" }
                        div { class: "muted", style: "margin-bottom:14px; max-width:60ch", "{l.t(\"w_done_sub\")}" }
                        button { class: "btn",
                            onclick: move |_| {
                                let be = be_done.clone();
                                spawn(async move {
                                    match be.set("setup.done", json!(true)).await {
                                        Ok(()) => on_done.call(()),
                                        Err(e) => ctx.say(e),
                                    }
                                });
                            },
                            "{l.t(\"w_finish\")}"
                        }
                    }
                },
            }
        }
        div { class: "row between", style: "margin-top:16px",
            if cur != Step::Home {
                button { class: "btn soft",
                    onclick: move |_| step.set(match cur { Step::Devices => Step::Home, Step::Price => Step::Devices, _ => Step::Price }),
                    "{l.t(\"back\")}"
                }
            } else { span {} }
            if cur != Step::Done {
                button { class: "btn",
                    onclick: move |_| step.set(match cur { Step::Home => Step::Devices, Step::Devices => Step::Price, _ => Step::Done }),
                    "{l.t(\"next\")}"
                }
            }
        }
    }
}
