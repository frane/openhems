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
    /// Brackets of a stepped charge, written `2=120; 5=190; =420` (up to kW = amount).
    Steps,
    /// Time windows with a price each (time of use, time-variable grid fees).
    Windows,
    /// Asset ids, written comma-separated.
    Ids,
    /// Time windows without a price (when peaks count, when a contracted block applies).
    When,
    /// A duration kept in seconds, entered in minutes.
    Minutes,
    /// A heading between groups of fields; holds no value.
    Heading,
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
    /// Emptying this field removes the whole section at this path.
    pub clears: Option<&'static str>,
    /// Numbers are shown divided by this: Wh as kWh (1000), fractions as % (0.01).
    pub scale: f64,
    /// A sentence under the field.
    pub hint: &'static str,
}

impl Field {
    pub fn new(path: &'static str, label: &'static str, kind: Kind) -> Self {
        Self {
            path,
            label,
            kind,
            default: Json::Null,
            show_if: None,
            clears: None,
            scale: 1.0,
            hint: "",
        }
    }
    /// A heading between groups of fields.
    pub fn heading(label: &'static str) -> Self {
        Self::new("", label, Kind::Heading)
    }
    pub fn scale(mut self, s: f64) -> Self {
        self.scale = s;
        self
    }
    pub fn hint(mut self, h: &'static str) -> Self {
        self.hint = h;
        self
    }
    pub fn clears(mut self, path: &'static str) -> Self {
        self.clears = Some(path);
        self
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
        Json::Array(a) if a.iter().all(|x| x.get("amount").is_some()) => a
            .iter()
            .map(|x| {
                let up = x.get("up_to_kw").map(num_text).unwrap_or_default();
                format!("{up}={}", num_text(&x["amount"]))
            })
            .collect::<Vec<_>>()
            .join("; "),
        Json::String(s) => s.clone(),
        Json::Bool(b) => b.to_string(),
        v => v.to_string(),
    }
}

/// A number without a trailing `.0`.
fn num_text(v: &Json) -> String {
    match v.as_f64() {
        Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
        Some(f) => f.to_string(),
        None => as_text(v),
    }
}

fn ids_text(v: &Json) -> String {
    match v {
        Json::Array(a) => a.iter().map(as_text).collect::<Vec<_>>().join(", "),
        v => as_text(v),
    }
}

/// Whether a field is shown: its condition holds and the field it depends on is shown too.
fn shown_in(fields: &[Field], vals: &BTreeMap<&'static str, Json>, f: &Field, depth: u8) -> bool {
    let Some((p, vs)) = f.show_if else {
        return true;
    };
    if !vs.contains(&as_text(vals.get(p).unwrap_or(&Json::Null)).as_str()) {
        return false;
    }
    match fields.iter().find(|x| x.path == p) {
        Some(parent) if depth < 4 => shown_in(fields, vals, parent, depth + 1),
        _ => true,
    }
}

/// A card with fields that are saved together.
#[component]
pub fn Form(title: &'static str, sub: &'static str, fields: Vec<Field>, span: &'static str) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut values = use_signal(BTreeMap::<&'static str, Json>::new);
    let mut orig = use_signal(BTreeMap::<&'static str, Json>::new);
    let mut dirty = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let fields2 = fields.clone();
    let be2 = be.clone();
    use_future(move || {
        let be = be2.clone();
        let fields = fields2.clone();
        async move {
            let mut m = BTreeMap::new();
            for f in fields.iter().filter(|f| f.kind != Kind::Heading) {
                let v = be.get(f.path).await;
                m.insert(f.path, if v.is_null() { f.default.clone() } else { v });
            }
            orig.set(m.clone());
            values.set(m);
        }
    });
    let visible = |f: &Field| shown_in(&fields, &values.read(), f, 0);
    let save = {
        let fields = fields.clone();
        move |_| {
            let be = be.clone();
            let fields = fields.clone();
            busy.set(true);
            spawn(async move {
                let vals = values.read().clone();
                let shown = |f: &Field| shown_in(&fields, &vals, f, 0);
                let out: Vec<(String, Json)> = fields
                    .iter()
                    .filter(|f| f.kind != Kind::Heading && shown(f))
                    .map(|f| {
                        let v = vals.get(f.path).cloned().unwrap_or(Json::Null);
                        // Empty optional fields are removed from the configuration.
                        let v = match v {
                            Json::String(s) if s.is_empty() => Json::Null,
                            v => v,
                        };
                        match (f.clears, v.is_null()) {
                            (Some(section), true) => (section.to_owned(), Json::Null),
                            _ => (f.path.to_owned(), v),
                        }
                    })
                    .collect();
                match be.set_many(out).await {
                    Ok(()) => {
                        dirty.set(false);
                        orig.set(vals);
                        ctx.say(l.t("saved_settings"));
                    }
                    Err(e) => ctx.say(e),
                }
                busy.set(false);
            });
        }
    };
    let title_text = match l.t(title) {
        "" => title,
        t => t,
    };
    rsx! {
        div { class: "card {span}",
            if !title_text.is_empty() {
                h2 { "{title_text}" }
            }
            if !sub.is_empty() {
                div { class: "muted", style: "margin-bottom:12px; max-width:60ch", "{l.t(sub)}" }
            }
            div { class: "form-grid",
                for (n, f) in fields.iter().filter(|f| visible(f)).cloned().enumerate() {
                    FieldInput {
                        key: "{n}{f.path}{f.label}",
                        field: f.clone(),
                        value: values.read().get(f.path).cloned().unwrap_or(Json::Null),
                        on_change: move |v: Json| {
                            values.write().insert(f.path, v);
                            dirty.set(true);
                        },
                    }
                }
            }
            div { class: if *dirty.read() { "form-actions dirty" } else { "form-actions" },
                if *dirty.read() {
                    span { class: "muted", "{l.t(\"unsaved\")}" }
                    button { class: "btn soft",
                        onclick: move |_| {
                            values.set(orig.read().clone());
                            dirty.set(false);
                        },
                        "{l.t(\"discard\")}"
                    }
                }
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
    // Labels are text keys; raw configuration keys (device settings) are shown readable.
    let label = match l.t(field.label) {
        "" => field.label.replace('_', " "),
        t => t.to_owned(),
    };
    let hint = match field.hint {
        "" => "",
        h => match l.t(h) {
            "" => h,
            t => t,
        },
    };
    let input = field_input(field, value, on_change, label, l);
    if hint.is_empty() {
        return input;
    }
    rsx! {
        div { class: "field-wrap",
            {input}
            div { class: "field-hint", "{hint}" }
        }
    }
}

fn field_input(
    field: Field,
    value: Json,
    on_change: EventHandler<Json>,
    label: String,
    l: crate::text::Locale,
) -> Element {
    let text = as_text(&value);
    match field.kind.clone() {
        Kind::Heading => rsx! {
            h3 { class: "form-heading", "{label}" }
        },
        Kind::Minutes => {
            let secs = match &value {
                Json::Number(n) => n.as_f64(),
                Json::String(t) => openhems_model::asset::humantime_secs::parse(t)
                    .ok()
                    .map(|d| d.as_secs_f64()),
                _ => None,
            };
            let shown = secs.map(|s| num_text(&json!(s / 60.0))).unwrap_or_default();
            rsx! {
                div { class: "field",
                    label { "{label} (min)" }
                    input { class: "input num", r#type: "number", step: "any", min: "0", value: "{shown}",
                        oninput: move |e| {
                            on_change.call(match e.value().trim().replace(',', ".").parse::<f64>() {
                                Ok(m) => json!((m * 60.0).round() as u64),
                                Err(_) => Json::Null,
                            });
                        },
                    }
                }
            }
        }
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
        Kind::Number(unit) => {
            let scale = field.scale;
            let shown = match value.as_f64() {
                Some(v) if scale != 1.0 => num_text(&json!(((v / scale) * 1000.0).round() / 1000.0)),
                Some(_) => num_text(&value),
                None => text.clone(),
            };
            rsx! {
                div { class: "field",
                    label { if unit.is_empty() { "{label}" } else { "{label} ({unit})" } }
                    input { class: "input num", r#type: "number", step: "any", value: "{shown}",
                        oninput: move |e| {
                            let v = e.value();
                            on_change.call(match v.trim().replace(',', ".").parse::<f64>() {
                                Ok(n) if scale != 1.0 => json!(((n * scale) * 1e6).round() / 1e6),
                                Ok(n) => json!(n),
                                Err(_) => Json::String(String::new()),
                            });
                        },
                    }
                }
            }
        }
        Kind::Ids => rsx! {
            div { class: "field",
                label { "{label}" }
                input {
                    class: "input",
                    r#type: "text",
                    value: "{ids_text(&value)}",
                    placeholder: if field.path.ends_with("devices") { "heat-pump, boiler" } else { "" },
                    oninput: move |e| {
                        let ids: Vec<Json> = e
                            .value()
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| json!(s))
                            .collect();
                        on_change.call(if ids.is_empty() { Json::Null } else { Json::Array(ids) });
                    },
                }
            }
        },
        Kind::Windows => rsx! {
            div { class: "field", style: "grid-column:1/-1",
                label { "{label}" }
                WindowsInput { value: value.clone(), on_change, priced: true }
            }
        },
        Kind::When => rsx! {
            div { class: "field", style: "grid-column:1/-1",
                label { "{label}" }
                WindowsInput { value: value.clone(), on_change, priced: false }
            }
        },
        Kind::Steps => rsx! {
            div { class: "field",
                label { "{label}" }
                input {
                    class: "input",
                    r#type: "text",
                    value: "{text}",
                    placeholder: "2=120; 5=190; =420",
                    oninput: move |e| on_change.call(parse_steps(&e.value())),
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

const DAYS: [(&str, &[u8]); 3] = [
    ("days_all", &[]),
    ("days_weekdays", &[1, 2, 3, 4, 5]),
    ("days_weekend", &[6, 7]),
];
const SEASONS: [(&str, &[u8]); 3] = [
    ("season_all", &[]),
    ("season_winter", &[10, 11, 12, 1, 2, 3]),
    ("season_summer", &[4, 5, 6, 7, 8, 9]),
];

fn list_u8(v: &Json) -> Vec<u8> {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u8)).collect())
        .unwrap_or_default()
}

/// Rows of `from`–`to` = price, on all days, weekdays or weekends, all year, in winter or in
/// summer. The first matching row wins; outside all rows the default price applies.
#[component]
fn WindowsInput(value: Json, on_change: EventHandler<Json>, priced: bool) -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let rows: Vec<Json> = value.as_array().cloned().unwrap_or_default();
    let set = move |rows: Vec<Json>| {
        on_change.call(if rows.is_empty() {
            Json::Null
        } else {
            Json::Array(rows)
        })
    };
    rsx! {
        div { class: "windows",
            for (i, w) in rows.iter().enumerate() {
                {
                    let rows_a = rows.clone();
                    let rows_b = rows.clone();
                    let rows_c = rows.clone();
                    let rows_d = rows.clone();
                    let rows_e = rows.clone();
                    let rows_f = rows.clone();
                    let days = list_u8(&w["weekdays"]);
                    let months = list_u8(&w["months"]);
                    let edit = move |mut rows: Vec<Json>, k: &str, v: Json| {
                        if v.is_null() || v.as_array().is_some_and(Vec::is_empty) {
                            if let Some(o) = rows[i].as_object_mut() {
                                o.remove(k);
                            }
                        } else {
                            rows[i][k] = v;
                        }
                        set(rows);
                    };
                    rsx! {
                        div { class: "window-row",
                            input { class: "input", r#type: "time", value: "{as_text(&w[\"from\"])}",
                                oninput: move |e| edit(rows_a.clone(), "from", json!(e.value())) }
                            span { class: "faint", "–" }
                            input { class: "input", r#type: "time", value: "{as_text(&w[\"to\"])}",
                                oninput: move |e| edit(rows_b.clone(), "to", json!(e.value())) }
                            if priced {
                            input { class: "input num", r#type: "number", step: "any", value: "{num_text(&w[\"price\"])}",
                                aria_label: "{l.t(\"f_price_kwh\")}",
                                oninput: move |e| edit(rows_e.clone(), "price", e.value().trim().parse::<f64>().map_or(Json::Null, |n| json!(n))) }
                            }
                            button { class: "btn soft small", aria_label: "{l.t(\"remove\")}",
                                onclick: move |_| {
                                    let mut r = rows_f.clone();
                                    r.remove(i);
                                    set(r);
                                },
                                "×"
                            }
                            select { class: "input days",
                                onchange: move |e| {
                                    let d = DAYS.iter().find(|(k, _)| *k == e.value()).map_or(&[][..], |(_, d)| d);
                                    edit(rows_c.clone(), "weekdays", json!(d));
                                },
                                for (k, d) in DAYS {
                                    option { value: k, selected: days == d, "{l.t(k)}" }
                                }
                            }
                            select { class: "input season",
                                onchange: move |e| {
                                    let m = SEASONS.iter().find(|(k, _)| *k == e.value()).map_or(&[][..], |(_, m)| m);
                                    edit(rows_d.clone(), "months", json!(m));
                                },
                                for (k, m) in SEASONS {
                                    option { value: k, selected: months == m, "{l.t(k)}" }
                                }
                            }
                        }
                    }
                }
            }
            button { class: "btn soft small",
                onclick: {
                    let rows = rows.clone();
                    move |_| {
                        let mut r = rows.clone();
                        r.push(if priced {
                            json!({ "from": "22:00", "to": "06:00", "price": 0.0 })
                        } else {
                            json!({ "from": "07:00", "to": "21:00" })
                        });
                        set(r);
                    }
                },
                "+ {l.t(\"add_window\")}"
            }
        }
    }
}

/// `2=120; 5=190; =420` → brackets of a stepped charge; unreadable input stays text.
fn parse_steps(s: &str) -> Json {
    let mut out = Vec::new();
    for part in s.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let Some((up, amount)) = part.split_once('=') else {
            return Json::String(s.to_owned());
        };
        let Ok(amount) = amount.trim().replace(',', ".").parse::<f64>() else {
            return Json::String(s.to_owned());
        };
        let mut o = serde_json::Map::new();
        if !up.trim().is_empty() {
            let Ok(kw) = up.trim().replace(',', ".").parse::<f64>() else {
                return Json::String(s.to_owned());
            };
            o.insert("up_to_kw".into(), json!(kw));
        }
        o.insert("amount".into(), json!(amount));
        out.push(Json::Object(o));
    }
    if out.is_empty() {
        Json::Null
    } else {
        Json::Array(out)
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
                [
                    "EUR", "CHF", "GBP", "SEK", "NOK", "DKK", "PLN", "CZK", "HUF", "RON",
                ]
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
    let mut v = price_fields_base();
    v.extend(SECOND_SOURCE.iter().cloned());
    v
}

/// A second market price source: used where the first one has no prices (its fallback and
/// its extension beyond what it has published).
static SECOND_SOURCE: std::sync::LazyLock<Vec<Field>> = std::sync::LazyLock::new(|| {
    let to1 = |p: &'static str| -> &'static str {
        match p.strip_prefix("prices.0.") {
            Some(rest) => Box::leak(format!("prices.1.{rest}").into_boxed_str()),
            None => p,
        }
    };
    price_fields_base()
        .into_iter()
        .filter(|f| f.path.starts_with("prices.0."))
        .map(|mut f| {
            if f.path == "prices.0.provider" {
                if let Kind::Select(opts) = &mut f.kind {
                    opts.insert(0, ("", "price_no_second"));
                }
                f.label = "f_second_source";
                f.default = Json::Null;
                f.clears = Some("prices.1");
            }
            f.path = to1(f.path);
            f.show_if = f.show_if.map(|(p, v)| (to1(p), v));
            f
        })
        .collect()
});

fn price_fields_base() -> Vec<Field> {
    const SPOT: &[&str] = &["spot", "all_in"];
    vec![
        Field::new(
            "tariff.energy.type",
            "f_price_kind",
            Kind::Select(vec![
                ("fixed", "price_fixed"),
                ("time_of_use", "price_tou"),
                ("tempo", "price_tempo"),
                ("ejp", "price_ejp"),
                ("spot", "price_dynamic"),
                ("all_in", "price_supplier"),
            ]),
        )
        .default(json!("fixed")),
        Field::new("tariff.energy.price", "f_price_kwh", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["fixed"]),
        Field::new(
            "tariff.energy.schedule.default",
            "f_price_other",
            Kind::Number("/kWh"),
        )
        .default(json!(0.0))
        .show_if("tariff.energy.type", &["time_of_use"]),
        Field::new("tariff.energy.schedule.windows", "f_price_windows", Kind::Windows)
            .show_if("tariff.energy.type", &["time_of_use"]),
        Field::new("tariff.energy.blue_offpeak", "f_blue_off", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["tempo"]),
        Field::new("tariff.energy.blue_peak", "f_blue_peak", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["tempo"]),
        Field::new("tariff.energy.white_offpeak", "f_white_off", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["tempo"]),
        Field::new("tariff.energy.white_peak", "f_white_peak", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["tempo"]),
        Field::new("tariff.energy.red_offpeak", "f_red_off", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["tempo"]),
        Field::new("tariff.energy.red_peak", "f_red_peak", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["tempo"]),
        Field::new("tariff.energy.normal", "f_ejp_normal", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["ejp"]),
        Field::new("tariff.energy.peak", "f_ejp_peak", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["ejp"]),
        Field::new("tariff.energy.markup", "f_markup", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["spot"]),
        Field::new("tariff.vat", "f_vat", Kind::Number("%"))
            .scale(0.01)
            .show_if("tariff.energy.type", &["spot"]),
        Field::new("tariff.grid_fee.default", "f_grid_fee", Kind::Number("/kWh"))
            .default(json!(0.0))
            .show_if("tariff.energy.type", &["spot", "all_in"]),
        Field::new("tariff.grid_fee.windows", "f_grid_fee_windows", Kind::Windows)
            .show_if("tariff.energy.type", &["spot", "all_in"]),
        Field::new("tariff.levies", "f_levies", Kind::Number("/kWh"))
            .show_if("tariff.energy.type", &["spot", "all_in"]),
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
        Field::new("tariff.export.fee", "f_feed_in_fee", Kind::Number("/kWh")),
        Field::new(
            "tariff.settlement.type",
            "f_settlement",
            Kind::Select(vec![
                ("instant", "settle_instant"),
                ("net_metering", "settle_net_metering"),
                ("net_billing", "settle_net_billing"),
            ]),
        )
        .default(json!("instant")),
        Field::new(
            "tariff.settlement.period",
            "f_settle_period",
            Kind::Select(vec![("month", "per_month"), ("year", "per_year")]),
        )
        .show_if("tariff.settlement.type", &["net_metering", "net_billing"]),
        Field::new("tariff.settlement.ratio", "f_nm_ratio", Kind::Number("%"))
            .scale(0.01)
            .default(json!(1.0))
            .show_if("tariff.settlement.type", &["net_metering"]),
        Field::new("tariff.settlement.refund", "f_nb_refund", Kind::Number("%"))
            .scale(0.01)
            .show_if("tariff.settlement.type", &["net_billing"]),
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
                ("pse_rce", "PSE RCE (PL)"),
                ("tibber", "Tibber"),
                ("octopus", "Octopus Energy (UK)"),
                ("octopus_de", "Octopus Energy Deutschland"),
                ("octopus_it", "Octopus Energy Italia"),
                ("amber", "Amber (AU)"),
                ("localvolts", "Localvolts (AU)"),
                ("smart_energy", "smartENERGY (AT)"),
                ("ekz", "EKZ (CH)"),
                ("groupe_e", "Groupe E (CH)"),
                ("nomos", "Nomos"),
                ("primeo", "Primeo Energie (CH)"),
                ("ckw", "CKW (CH)"),
                ("bkw", "BKW feed-in (CH)"),
                ("ews", "EWS Schönau (DE)"),
                ("smard", "SMARD (DE/AT/BE/NL/CZ)"),
                ("corrently", "Corrently (DE)"),
                ("hassfurt", "Stadtwerke Haßfurt haStrom FLEX (DE)"),
                ("swisspower", "Swisspower (CH)"),
                ("ostrom", "Ostrom (DE)"),
                ("energy_forecast", "energyforecast.de (DE)"),
                ("spotty", "Spotty Energie (AT)"),
                ("epexprijzen", "epexprijzen (NL/BE)"),
                ("enever", "Enever (NL)"),
                ("frank_energie", "Frank Energie (NL)"),
                ("stekker", "Stekker (NL/BE, with forecast)"),
                ("pun", "GME PUN / zonal (IT)"),
                ("omie", "OMIE (ES/PT)"),
                ("lekker", "lekker Energie (NL)"),
                ("all_in_power", "All in Power (NL)"),
                (
                    "energy_price_forecast",
                    "energypriceforecast.eu / stroomprijsprognose.nl",
                ),
                ("elpriser", "elpriser.org (Nordics)"),
                ("stromligning", "Strømligning (DK)"),
                ("spotovaelektrina", "spotovaelektrina.cz (CZ)"),
                ("spotovyradar", "Spotový Radar (CZ)"),
                ("pstryk", "Pstryk (PL)"),
                ("voltcast", "Voltcast (EU forecast)"),
                ("epex_predictor", "EPEX Predictor"),
            ]),
        )
        .default(json!("energy_charts"))
        .show_if("tariff.energy.type", SPOT),
        Field::new("prices.0.zone", "f_zone", Kind::Text)
            .default(json!("DE-LU"))
            .show_if(
                "prices.0.provider",
                &[
                    "energy_charts",
                    "entsoe",
                    "smard",
                    "voltcast",
                    "elpriser",
                    "energy_forecast",
                ],
            ),
        Field::new("prices.0.country", "f_country", Kind::Text).show_if(
            "prices.0.provider",
            &["awattar", "elering", "epexprijzen", "omie"],
        ),
        Field::new("prices.0.area", "f_area", Kind::Text)
            .show_if("prices.0.provider", &["nord_pool", "energi_data_service"]),
        Field::new("prices.0.region", "f_price_region", Kind::Text).show_if(
            "prices.0.provider",
            &["epex_predictor", "energy_price_forecast", "epexprijzen", "esios"],
        ),
        Field::new("prices.0.url", "f_url", Kind::Text).show_if("prices.0.provider", &["epex_predictor"]),
        Field::new("prices.0.tariff", "f_tariff_name", Kind::Text)
            .show_if("prices.0.provider", &["ekz", "primeo", "ckw", "octopus"]),
        Field::new("prices.0.product", "f_product", Kind::Text)
            .show_if("prices.0.provider", &["octopus", "stromligning"]),
        Field::new("prices.0.supplier", "f_supplier", Kind::Text)
            .show_if("prices.0.provider", &["epexprijzen", "enever", "stromligning"]),
        Field::new("prices.0.contract", "f_contract", Kind::Text).show_if("prices.0.provider", &["spotty"]),
        Field::new("prices.0.site", "f_site", Kind::Text).show_if("prices.0.provider", &["amber"]),
        Field::new("prices.0.partner", "f_partner", Kind::Text).show_if("prices.0.provider", &["localvolts"]),
        Field::new("prices.0.nmi", "f_nmi", Kind::Text).show_if("prices.0.provider", &["localvolts"]),
        Field::new("prices.0.channel", "f_circuit", Kind::Text)
            .default(json!("E1"))
            .show_if("prices.0.provider", &["localvolts"]),
        Field::new("prices.0.home", "f_home_id", Kind::Text).show_if("prices.0.provider", &["tibber"]),
        Field::new("prices.0.currency", "f_price_currency", Kind::Text).show_if(
            "prices.0.provider",
            &[
                "nord_pool",
                "energy_price_forecast",
                "elpriser",
                "spotovaelektrina",
            ],
        ),
        Field::new("prices.0.quarterly", "f_quarterly", Kind::Bool)
            .show_if("prices.0.provider", &["epexprijzen", "enever"]),
        Field::new("prices.0.prosumer", "f_prosumer", Kind::Bool).show_if("prices.0.provider", &["pstryk"]),
        Field::new("prices.0.market", "f_market_price", Kind::Bool)
            .show_if("prices.0.provider", &["frank_energie"]),
        Field::new("prices.0.zip", "f_zip", Kind::Text).show_if("prices.0.provider", &["corrently"]),
        Field::new("prices.0.pro", "f_flex_pro", Kind::Bool).show_if("prices.0.provider", &["hassfurt"]),
        Field::new("prices.0.metering_code", "f_metering_code", Kind::Text)
            .show_if("prices.0.provider", &["swisspower"]),
        Field::new("prices.0.final_price", "f_final_price", Kind::Bool)
            .show_if("prices.0.provider", &["spotovyradar"]),
        Field::new("prices.0.token", "f_token", Kind::Secret).show_if(
            "prices.0.provider",
            &[
                "entsoe",
                "tibber",
                "amber",
                "esios",
                "ews",
                "swisspower",
                "energy_forecast",
                "enever",
                "lekker",
                "energy_price_forecast",
                "stromligning",
                "spotovyradar",
                "pstryk",
                "voltcast",
                "localvolts",
            ],
        ),
        Field::new("prices.0.email", "f_email", Kind::Text)
            .show_if("prices.0.provider", &["octopus_de", "octopus_it"]),
        Field::new("prices.0.password", "f_password", Kind::Secret)
            .show_if("prices.0.provider", &["octopus_de", "octopus_it"]),
        Field::new("prices.0.account", "f_account_number", Kind::Text)
            .show_if("prices.0.provider", &["octopus_de", "octopus_it"]),
        Field::new("prices.0.client_id", "f_client_id", Kind::Text).show_if("prices.0.provider", &["nomos"]),
        Field::new("prices.0.client_secret", "f_client_secret", Kind::Secret)
            .show_if("prices.0.provider", &["nomos"]),
        Field::new("prices.0.subscription", "f_subscription", Kind::Text)
            .show_if("prices.0.provider", &["nomos"]),
    ]
}

/// Weather, PV and CO2 forecast sources (`[forecast]`).
pub fn forecast_fields() -> Vec<Field> {
    const PV: &str = "forecast.pv.0.provider";
    const CO2: &str = "forecast.co2.provider";
    vec![
        Field::new(
            "forecast.weather.0.provider",
            "f_weather_source",
            Kind::Select(vec![
                ("", "fc_auto"),
                ("open_meteo", "Open-Meteo"),
                ("dwd", "DWD MOSMIX (Bright Sky)"),
            ]),
        )
        .clears("forecast.weather"),
        Field::new("forecast.weather.0.models", "f_models", Kind::Text)
            .show_if("forecast.weather.0.provider", &["open_meteo"]),
        Field::new("forecast.weather.0.api_key", "f_token", Kind::Secret)
            .show_if("forecast.weather.0.provider", &["open_meteo"]),
        Field::new(
            "forecast.temperature.provider",
            "f_temp_source",
            Kind::Select(vec![("", "fc_temp_weather"), ("pvnode", "pvnode")]),
        )
        .clears("forecast.temperature"),
        Field::new("forecast.temperature.site", "f_site", Kind::Text)
            .show_if("forecast.temperature.provider", &["pvnode"]),
        Field::new("forecast.temperature.api_key", "f_token", Kind::Secret)
            .show_if("forecast.temperature.provider", &["pvnode"]),
        Field::new(
            PV,
            "f_pv_source",
            Kind::Select(vec![
                ("", "fc_pv_model"),
                ("forecast_solar", "Forecast.Solar"),
                ("solcast", "Solcast"),
                ("pvnode", "pvnode"),
                ("akkudoktor", "Akkudoktor"),
                ("solarprognose", "Solarprognose.de"),
                ("vrm", "Victron VRM"),
                ("home_assistant", "Home Assistant"),
            ]),
        )
        .clears("forecast.pv"),
        Field::new("forecast.pv.0.api_key", "f_token", Kind::Secret)
            .show_if(PV, &["forecast_solar", "solcast", "pvnode"]),
        Field::new("forecast.pv.0.sites", "f_sites", Kind::Ids).show_if(PV, &["solcast"]),
        Field::new("forecast.pv.0.site", "f_site", Kind::Text).show_if(PV, &["pvnode", "vrm"]),
        Field::new("forecast.pv.0.url", "f_ha_url", Kind::Text).show_if(PV, &["home_assistant"]),
        Field::new("forecast.pv.0.token", "f_token", Kind::Secret)
            .show_if(PV, &["solarprognose", "vrm", "home_assistant"]),
        Field::new("forecast.pv.0.item", "f_item", Kind::Text).show_if(PV, &["solarprognose"]),
        Field::new("forecast.pv.0.id", "f_item_id", Kind::Text).show_if(PV, &["solarprognose"]),
        Field::new(
            CO2,
            "f_co2_source",
            Kind::Select(vec![
                ("", "fc_co2_country"),
                ("energy_charts", "Energy-Charts"),
                ("electricity_maps", "Electricity Maps"),
                ("uk_carbon_intensity", "Carbon Intensity (GB)"),
                ("corrently", "Corrently GrünstromIndex (DE)"),
                ("energinet", "Energinet (DK)"),
                ("green_grid_compass", "Green Grid Compass"),
                ("ned", "NED (NL)"),
                ("fingrid", "Fingrid (FI)"),
                ("spotovyradar", "Spotový Radar (CZ)"),
                ("energy_price_forecast", "energypriceforecast.eu"),
            ]),
        )
        .clears("forecast.co2"),
        Field::new("forecast.co2.country", "f_country", Kind::Text)
            .default(json!("de"))
            .show_if(CO2, &["energy_charts"]),
        Field::new("forecast.co2.zone", "f_zone", Kind::Text)
            .show_if(CO2, &["electricity_maps", "green_grid_compass"]),
        Field::new("forecast.co2.postcode", "f_postcode", Kind::Text).show_if(CO2, &["uk_carbon_intensity"]),
        Field::new("forecast.co2.zip", "f_postcode", Kind::Text).show_if(CO2, &["corrently"]),
        Field::new("forecast.co2.area", "f_area", Kind::Text).show_if(CO2, &["energinet"]),
        Field::new("forecast.co2.region", "f_price_region", Kind::Text)
            .show_if(CO2, &["energy_price_forecast"]),
        Field::new("forecast.co2.token", "f_token", Kind::Secret).show_if(
            CO2,
            &[
                "electricity_maps",
                "ned",
                "fingrid",
                "spotovyradar",
                "energy_price_forecast",
            ],
        ),
    ]
}

pub fn capacity_fields() -> Vec<Field> {
    const MEASURED: &[&str] = &["peak", "steps"];
    vec![
        Field::new(
            "tariff.capacity.0.type",
            "f_cap_kind",
            Kind::Select(vec![
                ("", "cap_none"),
                ("peak", "cap_peak"),
                ("steps", "cap_steps"),
                ("contracted", "cap_contracted"),
            ]),
        )
        .clears("tariff.capacity"),
        Field::new("tariff.capacity.0.price", "f_cap_price", Kind::Number("/kW"))
            .show_if("tariff.capacity.0.type", &["peak", "contracted"]),
        Field::new(
            "tariff.capacity.0.per",
            "f_cap_per",
            Kind::Select(vec![("month", "per_month"), ("year", "per_year")]),
        )
        .default(json!("month"))
        .show_if("tariff.capacity.0.type", &["peak", "steps", "contracted"]),
        Field::new("tariff.capacity.0.steps", "f_cap_steps", Kind::Steps)
            .show_if("tariff.capacity.0.type", &["steps"]),
        Field::new("tariff.capacity.0.kw", "f_cap_kw", Kind::Number("kW"))
            .show_if("tariff.capacity.0.type", &["contracted"]),
        Field::new(
            "tariff.capacity.0.interval_minutes",
            "f_cap_interval",
            Kind::Select(vec![("15", "15 min"), ("30", "30 min"), ("60", "60 min")]),
        )
        .default(json!(15))
        .show_if("tariff.capacity.0.type", MEASURED),
        Field::new(
            "tariff.capacity.0.top",
            "f_cap_top",
            Kind::Select(vec![("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5")]),
        )
        .default(json!(1))
        .show_if("tariff.capacity.0.type", MEASURED),
        Field::new("tariff.capacity.0.distinct_days", "f_cap_days", Kind::Bool)
            .show_if("tariff.capacity.0.type", MEASURED),
        Field::new("tariff.capacity.0.min_kw", "f_cap_min", Kind::Number("kW"))
            .show_if("tariff.capacity.0.type", MEASURED),
        Field::new("tariff.capacity.0.when", "f_cap_when", Kind::When)
            .show_if("tariff.capacity.0.type", &["peak", "steps", "contracted"]),
        // A second contracted block (another power in other hours).
        Field::new(
            "tariff.capacity.1.type",
            "f_cap_second",
            Kind::Select(vec![("", "cap_none"), ("contracted", "cap_contracted")]),
        )
        .clears("tariff.capacity.1")
        .show_if("tariff.capacity.0.type", &["contracted"]),
        Field::new("tariff.capacity.1.kw", "f_cap_kw", Kind::Number("kW"))
            .show_if("tariff.capacity.1.type", &["contracted"]),
        Field::new("tariff.capacity.1.price", "f_cap_price", Kind::Number("/kW"))
            .show_if("tariff.capacity.1.type", &["contracted"]),
        Field::new(
            "tariff.capacity.1.per",
            "f_cap_per",
            Kind::Select(vec![("month", "per_month"), ("year", "per_year")]),
        )
        .default(json!("year"))
        .show_if("tariff.capacity.1.type", &["contracted"]),
        Field::new("tariff.capacity.1.when", "f_cap_when", Kind::When)
            .show_if("tariff.capacity.1.type", &["contracted"]),
    ]
}

pub fn grid_fields() -> Vec<Field> {
    vec![
        Field::new("grid.export.cap_fraction", "f_export_cap", Kind::Number("%")).scale(0.01),
        Field::new(
            "grid.export.no_tariff_when_negative",
            "f_no_feed_in_negative",
            Kind::Bool,
        ),
        Field::new("grid.contact_limit_w", "f_contact_limit", Kind::Number("W")),
        Field::new("grid.blocks.0.asset", "f_block_signal", Kind::Text).clears("grid.blocks"),
        Field::new("grid.blocks.0.devices", "f_block_devices", Kind::Ids),
        Field::new("grid.blocks.0.inverted", "f_block_inverted", Kind::Bool),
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

pub fn notify_fields() -> Vec<Field> {
    const ANY: &[&str] = &["ntfy", "webhook"];
    vec![
        Field::new(
            "notify.0.kind",
            "f_notify_kind",
            Kind::Select(vec![
                ("", "cap_none"),
                ("ntfy", "notify_ntfy"),
                ("webhook", "notify_webhook"),
            ]),
        )
        .clears("notify"),
        Field::new("notify.0.url", "f_url", Kind::Text)
            .default(json!("https://ntfy.sh"))
            .show_if("notify.0.kind", ANY),
        Field::new("notify.0.topic", "f_topic", Kind::Text).show_if("notify.0.kind", &["ntfy"]),
        Field::new("notify.0.token", "f_token", Kind::Secret).show_if("notify.0.kind", &["ntfy"]),
        Field::new("notify.0.bearer", "f_bearer", Kind::Secret).show_if("notify.0.kind", &["webhook"]),
        Field::new(
            "notify.0.min_severity",
            "f_min_severity",
            Kind::Select(vec![
                ("info", "sev_info"),
                ("notice", "sev_notice"),
                ("warning", "sev_warning"),
                ("error", "sev_error"),
            ]),
        )
        .default(json!("notice"))
        .show_if("notify.0.kind", ANY),
        Field::new(
            "notify.0.language",
            "language",
            Kind::Select(
                openhems_ui::i18n::Lang::ALL
                    .iter()
                    .map(|l| (l.code(), l.name()))
                    .collect(),
            ),
        )
        .default(json!("en"))
        .show_if("notify.0.kind", &["ntfy"]),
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

/// Where the house is: applies the country's template (time zone, currency, price source,
/// settlement and power charge structure), then reloads the forms.
#[component]
pub fn CountryCard(span: &'static str) -> Element {
    use openhems_api::countries::{COUNTRIES, find};
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut sel = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let be2 = be.clone();
    use_future(move || {
        let be = be2.clone();
        async move {
            if let Some(c) = be.get("site.country").await.as_str() {
                sel.set(c.to_owned());
            }
        }
    });
    let apply = move |_| {
        let be = be.clone();
        busy.set(true);
        spawn(async move {
            let Some(c) = find(&sel()) else { return };
            match be.set_many(c.settings()).await {
                Ok(()) => {
                    ctx.say(l.t("country_applied"));
                    // The app may restart to apply the price source; reload once it answers.
                    let _ = document::eval(
                        "setTimeout(function wait(){fetch('/api/health').then(r=>{if(r.ok)location.reload();else setTimeout(wait,1000)}).catch(()=>setTimeout(wait,1000))},1500)",
                    );
                }
                Err(e) => {
                    ctx.say(e);
                    busy.set(false);
                }
            }
        });
    };
    rsx! {
        div { class: "card {span}",
            h2 { "{l.t(\"s_country\")}" }
            div { class: "muted", style: "margin-bottom:12px; max-width:60ch", "{l.t(\"s_country_sub\")}" }
            div { class: "row",
                select { class: "input", style: "flex:1", aria_label: "{l.t(\"s_country\")}",
                    onchange: move |e| sel.set(e.value()),
                    option { value: "", selected: sel().is_empty(), "—" }
                    for c in COUNTRIES {
                        option { value: c.code, selected: sel() == c.code, "{c.name}" }
                    }
                }
                button { class: "btn", disabled: sel().is_empty() || busy(), onclick: apply,
                    "{l.t(\"apply_country\")}"
                }
            }
        }
    }
}

/// Settings forms on the settings page.
#[component]
pub fn SettingsForms() -> Element {
    rsx! {
        CountryCard { span: "span-6" }
        Form { title: "s_home", sub: "s_home_sub", fields: home_fields(), span: "span-6" }
        PriceForm { span: "span-6" }
        Form { title: "s_forecast", sub: "s_forecast_sub", fields: forecast_fields(), span: "span-6" }
        Form { title: "s_capacity", sub: "s_capacity_sub", fields: capacity_fields(), span: "span-6" }
        Form { title: "s_grid_operator", sub: "s_grid_operator_sub", fields: grid_fields(), span: "span-6" }
        Form { title: "s_network", sub: "s_network_sub", fields: network_fields(), span: "span-6" }
        Form { title: "s_mqtt", sub: "s_mqtt_sub", fields: mqtt_fields(), span: "span-6" }
        Form { title: "s_notify", sub: "s_notify_sub", fields: notify_fields(), span: "span-6" }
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
                    CountryCard { span: "span-12" }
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
                Step::Devices => rsx! {
                    super::settings::FindDevices {}
                    div { class: "span-12 s-stack", super::prefs::DeviceList { nav: false } }
                    super::settings::AddDevice {}
                },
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
