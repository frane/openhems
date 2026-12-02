//! The settings page: an overview of every section with what is set now, and one page per
//! section. Devices and vehicles get a list and a page each; nothing is edited inline.

use dioxus::prelude::*;
use openhems_api::DeviceStatus;
use openhems_api::config_edit::{NewAsset, NewDevice};
use openhems_drivers::discovery::slug;
use openhems_model::{AssetId, AssetKind};
use openhems_ui::i18n::{Lang, fill};
use serde_json::{Value as Json, json};

use super::setup::{self, Field, Kind};
use super::{Ctx, Page, go_to};
use crate::backend::Backend;
use crate::icons::{Icon, for_kind};
use crate::text::Locale;

/// Seconds without a reading after which a device counts as silent.
const STALE_S: i64 = 180;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sec {
    Home,
    Devices,
    Vehicles,
    Price,
    Capacity,
    Grid,
    Forecast,
    Mqtt,
    Notify,
    Network,
    Users,
    Display,
    Data,
    Help,
    Config,
}

impl Sec {
    const GROUPS: [(&'static str, &'static [Sec]); 4] = [
        ("set_group_home", &[Sec::Home, Sec::Devices, Sec::Vehicles]),
        ("set_group_costs", &[Sec::Price, Sec::Capacity, Sec::Grid]),
        (
            "set_group_links",
            &[Sec::Forecast, Sec::Mqtt, Sec::Notify, Sec::Network],
        ),
        (
            "set_group_app",
            &[Sec::Users, Sec::Display, Sec::Data, Sec::Help, Sec::Config],
        ),
    ];

    fn slug(self) -> &'static str {
        match self {
            Sec::Home => "home",
            Sec::Devices => "devices",
            Sec::Vehicles => "vehicles",
            Sec::Price => "price",
            Sec::Capacity => "power-charges",
            Sec::Grid => "grid-operator",
            Sec::Forecast => "forecasts",
            Sec::Mqtt => "mqtt",
            Sec::Notify => "notifications",
            Sec::Network => "network",
            Sec::Users => "users",
            Sec::Display => "display",
            Sec::Data => "data",
            Sec::Help => "help",
            Sec::Config => "configuration",
        }
    }

    fn from_slug(s: &str) -> Option<Sec> {
        Sec::GROUPS
            .iter()
            .flat_map(|(_, s)| s.iter().copied())
            .find(|x| x.slug() == s)
    }

    fn title(self) -> &'static str {
        match self {
            Sec::Home => "s_home",
            Sec::Devices => "nav_devices",
            Sec::Vehicles => "vehicles",
            Sec::Price => "s_price",
            Sec::Capacity => "s_capacity",
            Sec::Grid => "s_grid_operator",
            Sec::Forecast => "s_forecast",
            Sec::Mqtt => "s_mqtt",
            Sec::Notify => "s_notify",
            Sec::Network => "s_network",
            Sec::Users => "s_users",
            Sec::Display => "set_display",
            Sec::Data => "data_logs",
            Sec::Help => "set_help",
            Sec::Config => "configuration",
        }
    }

    fn sub(self) -> &'static str {
        match self {
            Sec::Home => "s_home_sub",
            Sec::Devices => "set_devices_sub",
            Sec::Vehicles => "vehicles_sub",
            Sec::Price => "s_price_sub",
            Sec::Capacity => "s_capacity_sub",
            Sec::Grid => "s_grid_operator_sub",
            Sec::Forecast => "s_forecast_sub",
            Sec::Mqtt => "s_mqtt_sub",
            Sec::Notify => "s_notify_sub",
            Sec::Network => "s_network_sub",
            Sec::Users => "s_users_sub",
            Sec::Display => "set_display_sub",
            Sec::Data => "data_logs_sub",
            Sec::Help => "help_sub",
            Sec::Config => "configuration_sub",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Sec::Home => "home",
            Sec::Devices => "plug",
            Sec::Vehicles => "car",
            Sec::Price => "coin",
            Sec::Capacity => "bolt",
            Sec::Grid => "grid",
            Sec::Forecast => "sun",
            Sec::Mqtt => "link",
            Sec::Notify => "bell",
            Sec::Network => "wifi",
            Sec::Users => "users",
            Sec::Display => "globe",
            Sec::Data => "database",
            Sec::Help => "help",
            Sec::Config => "code",
        }
    }

    /// Sections everyone may open; the rest need the admin role.
    fn open_to_all(self) -> bool {
        matches!(self, Sec::Display | Sec::Help)
    }
}

/// The settings page: the overview, or one section of it.
#[component]
pub fn SettingsPage() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let sub = ctx.sub.read().clone();
    let (head, rest) = sub.split_once('/').unwrap_or((sub.as_str(), ""));
    let sec = Sec::from_slug(head).filter(|s| s.open_to_all() || be.is_admin());
    match (sec, rest) {
        (None, _) => rsx! { Overview {} },
        (Some(Sec::Devices), "add") => rsx! { AddDevicePage {} },
        (Some(Sec::Devices), id) if !id.is_empty() => rsx! { DevicePage { key: "{id}", id: id.to_owned() } },
        (Some(Sec::Vehicles), id) if !id.is_empty() => {
            rsx! { VehiclePage { key: "{id}", id: id.to_owned() } }
        }
        (Some(s), _) => rsx! { Section { sec: s } },
    }
}

/// What is set now, in a few words, for the overview.
#[derive(Clone, Default, PartialEq)]
struct Summaries(Vec<(Sec, String)>);

impl Summaries {
    fn of(&self, s: Sec) -> String {
        self.0
            .iter()
            .find(|(x, _)| *x == s)
            .map(|(_, t)| t.clone())
            .unwrap_or_default()
    }
}

/// The label of a choice in one of the settings forms (`spot` → "Dynamic (market price)").
fn choice(l: Locale, fields: &[Field], path: &str, v: &Json) -> Option<String> {
    let v = match v {
        Json::String(s) if !s.is_empty() => s.clone(),
        Json::Number(n) => n.to_string(),
        _ => return None,
    };
    fields
        .iter()
        .find(|f| f.path == path)
        .and_then(|f| match &f.kind {
            Kind::Select(opts) => opts
                .iter()
                .find(|(k, _)| *k == v)
                .map(|(_, label)| match l.t(label) {
                    "" => (*label).to_owned(),
                    t => t.to_owned(),
                }),
            _ => None,
        })
}

fn joined(parts: impl IntoIterator<Item = Option<String>>) -> String {
    parts
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Name of a device as people know it: brand and model; simulated ones by what they are.
pub fn device_title(d: &DeviceStatus) -> String {
    let v = d.description.vendor.trim();
    let m = d.description.model.trim();
    if v.eq_ignore_ascii_case("openhems") || v.is_empty() {
        m.to_owned()
    } else {
        format!("{v} {m}").trim().to_owned()
    }
}

/// Whether a device sent data recently.
fn fresh(d: &DeviceStatus, now: jiff::Timestamp) -> bool {
    d.online
        && d.last_poll
            .is_some_and(|t| now.as_second() - t.as_second() < STALE_S)
}

#[component]
fn Overview() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let admin = be.is_admin();
    let expert = *ctx.expert.read();
    let mut sums = use_signal(Summaries::default);
    let be2 = be.clone();
    let _r = use_resource(move || {
        let be = be2.clone();
        let _ = ctx.live.read().devices.len();
        async move {
            if !be.is_admin() {
                return;
            }
            let g = |p: &'static str| {
                let be = be.clone();
                async move { be.get(p).await }
            };
            let price = setup::price_fields();
            let fc = setup::forecast_fields();
            let cap = setup::capacity_fields();
            let notify = setup::notify_fields();
            let home = setup::home_fields();
            let num = |v: &Json| v.as_f64().map(|f| format!("{f}"));
            let s = |v: Json| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            let off = l.t("set_off").to_owned();
            let mut out = vec![
                (
                    Sec::Home,
                    joined([
                        s(g("site.name").await),
                        match num(&g("site.grid.fuse").await) {
                            Some(f) => Some(
                                match choice(l, &home, "site.grid.phases", &g("site.grid.phases").await) {
                                    Some(ph) => format!("{ph}, {f} A"),
                                    None => format!("{f} A"),
                                },
                            ),
                            None => None,
                        },
                    ]),
                ),
                (
                    Sec::Price,
                    joined([
                        choice(l, &price, "tariff.energy.type", &g("tariff.energy.type").await),
                        choice(l, &price, "prices.0.provider", &g("prices.0.provider").await),
                    ]),
                ),
                (
                    Sec::Capacity,
                    choice(
                        l,
                        &cap,
                        "tariff.capacity.0.type",
                        &g("tariff.capacity.0.type").await,
                    )
                    .unwrap_or_else(|| l.t("cap_none").to_owned()),
                ),
                (
                    Sec::Forecast,
                    joined([
                        choice(
                            l,
                            &fc,
                            "forecast.weather.0.provider",
                            &g("forecast.weather.0.provider").await,
                        ),
                        choice(
                            l,
                            &fc,
                            "forecast.pv.0.provider",
                            &g("forecast.pv.0.provider").await,
                        ),
                    ]),
                ),
                (Sec::Mqtt, s(g("mqtt.host").await).unwrap_or_else(|| off.clone())),
                (
                    Sec::Notify,
                    choice(l, &notify, "notify.0.kind", &g("notify.0.kind").await)
                        .unwrap_or_else(|| off.clone()),
                ),
                (Sec::Network, s(g("api.listen").await).unwrap_or_default()),
            ];
            let users = g("api.users").await.as_array().map_or(0, Vec::len);
            out.push((
                Sec::Users,
                if users == 0 {
                    l.t("set_users_none").to_owned()
                } else {
                    fill(l.t("set_users_n"), &|_| users.to_string())
                },
            ));
            let grid_set = !g("grid.export.cap_fraction").await.is_null()
                || !g("grid.contact_limit_w").await.is_null()
                || !g("grid.blocks").await.is_null();
            out.push((
                Sec::Grid,
                if grid_set {
                    l.t("set_on").to_owned()
                } else {
                    off.clone()
                },
            ));
            sums.set(Summaries(out));
        }
    });
    let live = ctx.live.read().clone();
    let now = ctx.now();
    let n = live.devices.len();
    let silent = live.devices.iter().filter(|d| !fresh(d, now)).count();
    let devices = match (n, silent) {
        (0, _) => l.t("set_devices_none").to_owned(),
        (n, 0) => fill(l.t("set_devices_ok"), &|_| n.to_string()),
        (n, k) => fill(l.t("set_devices_silent"), &|p| {
            if p == "k" { k.to_string() } else { n.to_string() }
        }),
    };
    let vehicles: Vec<String> = live
        .site
        .as_ref()
        .map(|s| {
            s.assets
                .iter()
                .filter(|a| a.kind == AssetKind::Vehicle)
                .map(|a| a.name.clone())
                .collect()
        })
        .unwrap_or_default();
    let display = joined([
        Some(l.lang().name().to_owned()),
        expert.then(|| l.t("expert_mode").to_owned()),
    ]);
    let sums = sums.read().clone();
    let summary = move |s: Sec| -> (String, bool) {
        match s {
            Sec::Devices => (devices.clone(), silent > 0),
            Sec::Vehicles if vehicles.is_empty() => (l.t("set_vehicles_none").to_owned(), false),
            Sec::Vehicles => (vehicles.join(", "), false),
            Sec::Display => (display.clone(), false),
            s => (sums.of(s), false),
        }
    };
    rsx! {
        div { class: "page-head",
            div {
                h1 { "{l.t(\"nav_settings\")}" }
            }
        }
        div { class: "s-groups",
            for (group, secs) in Sec::GROUPS {
                {
                    let shown: Vec<Sec> = secs
                        .iter()
                        .copied()
                        .filter(|s| admin || s.open_to_all())
                        .filter(|s| *s != Sec::Config || expert)
                        .collect();
                    if shown.is_empty() {
                        rsx! {}
                    } else {
                        rsx! {
                            section { class: "s-group",
                                h2 { "{l.t(group)}" }
                                div { class: "card s-list",
                                    for s in shown {
                                        {
                                            let (text, bad) = summary(s);
                                            rsx! {
                                                button { class: "s-row", onclick: move |_| go_to(ctx, Page::Settings, s.slug()),
                                                    span { class: "s-ico", Icon { name: s.icon() } }
                                                    span { class: "s-txt",
                                                        span { class: "s-title", "{l.t(s.title())}" }
                                                        if !text.is_empty() {
                                                            span { class: if bad { "s-sum bad" } else { "s-sum" }, "{text}" }
                                                        }
                                                    }
                                                    span { class: "s-chev", Icon { name: "right" } }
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

/// Head of a section page: the way back, the title and what the section is for.
#[component]
fn Head(back: &'static str, back_to: String, title: String, sub: String) -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    rsx! {
        div { class: "s-head",
            button { class: "s-back", onclick: move |_| go_to(ctx, Page::Settings, &back_to),
                Icon { name: "left" }
                "{l.t(back)}"
            }
            h1 { "{title}" }
            if !sub.is_empty() {
                p { class: "sub", "{sub}" }
            }
        }
    }
}

#[component]
fn Section(sec: Sec) -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let body = match sec {
        Sec::Home => rsx! {
            setup::CountryCard { span: "" }
            setup::Form { title: "set_home_place", sub: "", fields: setup::home_fields(), span: "" }
        },
        Sec::Devices => rsx! { DeviceList { nav: true } },
        Sec::Vehicles => rsx! { VehicleList {} },
        Sec::Price => rsx! { setup::PriceForm { span: "" } },
        Sec::Capacity => {
            rsx! { setup::Form { title: "", sub: "", fields: setup::capacity_fields(), span: "" } }
        }
        Sec::Grid => rsx! { setup::Form { title: "", sub: "", fields: setup::grid_fields(), span: "" } },
        Sec::Forecast => {
            rsx! { setup::Form { title: "", sub: "", fields: setup::forecast_fields(), span: "" } }
        }
        Sec::Mqtt => rsx! { setup::Form { title: "", sub: "", fields: setup::mqtt_fields(), span: "" } },
        Sec::Notify => rsx! { setup::Form { title: "", sub: "", fields: setup::notify_fields(), span: "" } },
        Sec::Network => {
            rsx! { setup::Form { title: "", sub: "", fields: setup::network_fields(), span: "" } }
        }
        Sec::Users => rsx! { super::settings::Users {} },
        Sec::Display => rsx! { Display {} },
        Sec::Data => rsx! { super::settings::DataLogs {} },
        Sec::Help => rsx! { Help {} },
        Sec::Config => rsx! { super::settings::ConfigEditor {} },
    };
    // These cards say what they are for themselves.
    let sub = match sec {
        Sec::Price | Sec::Users | Sec::Data | Sec::Config => "",
        s => l.t(s.sub()),
    };
    rsx! {
        div { class: "s-page",
            Head { back: "nav_settings", back_to: String::new(), title: l.t(sec.title()).to_owned(), sub: sub.to_owned() }
            div {
                // Cards that bring their own title under the page's title show it once.
                class: if matches!(sec, Sec::Price | Sec::Users | Sec::Data | Sec::Config) { "s-stack s-titled" } else { "s-stack" },
                {body}
            }
        }
    }
}

#[component]
fn Display() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let expert = *ctx.expert.read();
    rsx! {
        div { class: "card s-list",
            div { class: "s-item",
                div { class: "s-txt",
                    span { class: "s-title", "{l.t(\"language\")}" }
                    span { class: "s-sum", "{l.t(\"language_sub\")}" }
                }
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
                        option { value: "{lang.code()}", selected: lang == l.lang(), lang: "{lang.code()}", "{lang.name()}" }
                    }
                }
            }
            div { class: "s-item",
                div { class: "s-txt",
                    span { class: "s-title", "{l.t(\"expert_mode\")}" }
                    span { class: "s-sum", "{l.t(\"simple_mode_sub\")}" }
                }
                button {
                    class: if expert { "switch on" } else { "switch" },
                    role: "switch",
                    aria_checked: "{expert}",
                    aria_label: "{l.t(\"expert_mode\")}",
                    onclick: move |_| {
                        let mut e = ctx.expert;
                        let v = !*e.read();
                        e.set(v);
                        let _ = be.set_setting("expert", if v { "true" } else { "false" });
                    },
                }
            }
            button { class: "s-row", onclick: move |_| super::go(ctx, Page::Panel),
                span { class: "s-ico", Icon { name: "panel" } }
                span { class: "s-txt",
                    span { class: "s-title", "{l.t(\"nav_panel\")}" }
                    span { class: "s-sum", "{l.t(\"panel_sub\")}" }
                }
                span { class: "s-chev", Icon { name: "right" } }
            }
        }
    }
}

#[component]
fn Help() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let countries = if l.lang() == Lang::En {
        "https://github.com/frane/openhems/blob/main/docs/countries.md".to_string()
    } else {
        format!(
            "https://github.com/frane/openhems/blob/main/docs/countries.{}.md",
            l.lang().code()
        )
    };
    let links = [
        (
            "help_start",
            "https://github.com/frane/openhems/blob/main/docs/getting-started.md".to_string(),
        ),
        ("help_countries", countries),
        ("api", "/api/openapi.json".to_string()),
    ];
    // Admins report problems with the diagnostics card below; everyone else gets the link.
    let issue = (!be.is_admin()).then(|| {
        (
            "help_issue",
            "https://github.com/frane/openhems/issues".to_string(),
        )
    });
    let links: Vec<_> = links.into_iter().chain(issue).collect();
    rsx! {
        div { class: "card s-list",
            for (k, href) in links {
                a { class: "s-row", href: "{href}", target: "_blank", rel: "noopener",
                    span { class: "s-txt", span { class: "s-title", "{l.t(k)}" } }
                    span { class: "s-chev", Icon { name: "right" } }
                }
            }
        }
        if be.is_admin() {
            super::settings::ReportProblem {}
        }
    }
}

/// Which parts (`device`, `key`) of devices are in use by an asset.
fn use_assigned() -> Signal<Vec<(String, String)>> {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let mut assigned = use_signal(Vec::<(String, String)>::new);
    let _r = use_resource(move || {
        let be = be.clone();
        let _ = ctx.live.read().devices.len();
        async move { assigned.set(be.assigned().await) }
    });
    assigned
}

/// Configured devices; with `nav` each opens its page.
#[component]
pub fn DeviceList(nav: bool) -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    let live = ctx.live.read().clone();
    let now = ctx.now();
    let assigned = use_assigned();
    rsx! {
        if nav {
            div { class: "row",
                button { class: "btn", onclick: move |_| go_to(ctx, Page::Settings, "devices/add"),
                    Icon { name: "plus" } "{l.t(\"add_device\")}"
                }
            }
        }
        if live.devices.is_empty() {
            div { class: "card", div { class: "muted", "{l.t(\"set_devices_none\")}" } }
        } else {
            div { class: "card s-list",
                for d in live.devices.iter() {
                    {
                        let ok = fresh(d, now);
                        let parts: Vec<String> = d.assets.iter().map(|a| ctx.asset_name(a)).collect();
                        let unused = d
                            .description
                            .assets
                            .iter()
                            .filter(|a| !assigned.read().iter().any(|(dv, k)| dv == &d.id && k == &a.key))
                            .count();
                        let state = match (ok, d.last_poll) {
                            (true, Some(t)) => fill(l.t("dev_data"), &|_| crate::fmt::ago(l, t, now)),
                            (false, Some(t)) => {
                                let at = super::scene::when(l, t, &ctx.tz(), now);
                                fill(l.t("dev_no_data"), &|_| at.clone())
                            }
                            _ => l.t("device_offline").to_owned(),
                        };
                        let id = d.id.clone();
                        let kind = d.description.assets.first().map_or(AssetKind::Meter, |a| a.kind);
                        rsx! {
                            button { class: "s-row", key: "{d.id}", disabled: !nav,
                                onclick: move |_| go_to(ctx, Page::Settings, &format!("devices/{id}")),
                                span { class: "s-ico", Icon { name: for_kind(kind).0 } }
                                span { class: "s-txt",
                                    span { class: "s-title", "{device_title(d)}" }
                                    span { class: "s-sum",
                                        if parts.is_empty() { "{l.t(\"set_no_parts\")}" } else { "{parts.join(\", \")}" }
                                        if unused > 0 {
                                            span { class: "s-tag", "{fill(l.t(\"set_unused_n\"), &|_| unused.to_string())}" }
                                        }
                                    }
                                }
                                span { class: if ok { "s-state" } else { "s-state bad" },
                                    span { class: if ok { "status-dot" } else { "status-dot off" } }
                                    "{state}"
                                }
                                if nav {
                                    span { class: "s-chev", Icon { name: "right" } }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn AddDevicePage() -> Element {
    let ctx = use_context::<Ctx>();
    let l = ctx.l;
    rsx! {
        div { class: "s-page",
            Head { back: "nav_devices", back_to: "devices".to_string(), title: l.t("add_device").to_owned(), sub: String::new() }
            div { class: "s-stack",
                super::settings::FindDevices {}
                super::settings::AddDevice {}
                super::settings::AddMeter {}
            }
        }
    }
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// Label of a connection setting of a device.
fn connection_label(l: Locale, k: &str) -> &'static str {
    let key = match k {
        "host" => "f_host",
        "port" => "f_port",
        "unit" => "f_unit",
        "device" => "f_serial_device",
        "baud" => "f_baud",
        "transport" => "f_transport",
        "logger_serial" => "f_logger_serial",
        "username" | "user" => "f_username",
        "password" => "f_password",
        "token" => "f_token",
        "secret" => "f_secret",
        "key" => "f_key",
        "poll" => "f_poll",
        _ => "",
    };
    if !key.is_empty() {
        return key;
    }
    let p = leak(format!("p_{k}"));
    if l.t(p).is_empty() {
        leak(k.replace('_', " "))
    } else {
        p
    }
}

fn connection_kind(k: &str, v: &Json) -> Kind {
    match v {
        Json::Bool(_) => Kind::Bool,
        Json::Number(_) if k == "nominal_power" => Kind::Number("W"),
        Json::Number(_) => Kind::Number(""),
        _ if k.contains("password") || k.contains("token") || k.contains("secret") || k == "key" => {
            Kind::Secret
        }
        _ => Kind::Text,
    }
}

/// Settings that are not the user's business: how the configuration links things.
const INTERNAL: &[&str] = &["id", "driver", "sim", "profile", "read_only", "enabled", "brand"];

/// The fields of a configured part (`[[asset]]` number `i`), with units.
fn asset_fields(l: Locale, i: usize, a: &Json) -> Vec<Field> {
    let p = |k: &str| leak(format!("asset.{i}.{k}"));
    let name = a["name"].as_str().unwrap_or("").to_owned();
    let kind: Option<AssetKind> = serde_json::from_value(a["kind"].clone()).ok();
    let mut v = vec![
        // The name, and what it is when the name does not say so already.
        Field::heading(leak(match kind.map(|k| super::settings::kind_name(l, k)) {
            Some(k) if !k.to_lowercase().contains(&name.to_lowercase()) => format!("{name} · {k}"),
            _ => name.clone(),
        })),
        Field::new(p("name"), "f_name", Kind::Text),
        Field::new(p("area"), "f_room", Kind::Text).hint("f_room_hint"),
    ];
    let params = &a["params"];
    match params["type"].as_str().unwrap_or("") {
        "battery" => v.extend([
            Field::new(p("params.capacity"), "f_capacity", Kind::Number("kWh")).scale(1000.0),
            Field::new(p("params.max_charge"), "f_max_charge", Kind::Number("kW")).scale(1000.0),
            Field::new(p("params.max_discharge"), "f_max_discharge", Kind::Number("kW")).scale(1000.0),
            Field::new(p("params.min_soc"), "f_min_soc", Kind::Number("%"))
                .scale(0.01)
                .default(json!(0.05)),
            Field::new(p("params.max_soc"), "f_max_soc", Kind::Number("%"))
                .scale(0.01)
                .default(json!(1.0)),
            Field::new(p("params.grid_charging"), "f_grid_charging", Kind::Bool).default(json!(true)),
        ]),
        "pv" => {
            let arrays = params["arrays"].as_array().cloned().unwrap_or_default();
            for (j, arr) in arrays.iter().enumerate() {
                let an = arr["name"].as_str().unwrap_or("").to_owned();
                let lab = |k: &str| -> &'static str {
                    if arrays.len() > 1 && !an.is_empty() {
                        leak(format!("{an}: {}", l.t(k)))
                    } else {
                        leak(k.to_owned())
                    }
                };
                v.extend([
                    Field::new(
                        p(&format!("params.arrays.{j}.peak_power")),
                        lab("f_peak_power"),
                        Kind::Number("kWp"),
                    )
                    .scale(1000.0),
                    Field::new(
                        p(&format!("params.arrays.{j}.tilt")),
                        lab("f_tilt"),
                        Kind::Number("°"),
                    ),
                    Field::new(
                        p(&format!("params.arrays.{j}.azimuth")),
                        lab("f_azimuth"),
                        Kind::Number("°"),
                    )
                    .hint("f_azimuth_hint"),
                ]);
            }
            v.push(
                Field::new(p("params.inverter_limit"), "f_inverter_limit", Kind::Number("kW")).scale(1000.0),
            );
        }
        "charger" => v.extend([
            Field::new(p("params.min_current"), "f_min_current", Kind::Number("A")),
            Field::new(p("params.max_current"), "f_max_current", Kind::Number("A")),
            Field::new(
                p("params.phases"),
                "f_phases",
                Kind::Select(vec![("1", "one_phase"), ("3", "three_phase")]),
            ),
            Field::new(p("params.phase_switching"), "f_phase_switching", Kind::Bool),
        ]),
        "vehicle" => v.extend(vehicle_params(&p)),
        "heat_pump" => {
            v.push(Field::new(p("params.rated_power"), "f_rated_power", Kind::Number("kW")).scale(1000.0));
            if params["hot_water"].is_object() {
                v.extend([
                    Field::new(
                        p("params.hot_water.volume_litres"),
                        "f_tank_volume",
                        Kind::Number("L"),
                    ),
                    Field::new(p("params.hot_water.min"), "f_tank_min", Kind::Number("°C")),
                    Field::new(p("params.hot_water.max"), "f_tank_max", Kind::Number("°C")),
                ]);
            }
        }
        "heating_rod" => v.push(Field::new(
            p("params.max_temperature"),
            "f_max_temperature",
            Kind::Number("°C"),
        )),
        "load" => v.extend([
            Field::new(p("params.power"), "f_load_power", Kind::Number("W")),
            Field::new(p("params.min_on"), "f_min_on", Kind::Minutes),
            Field::new(p("params.min_off"), "f_min_off", Kind::Minutes),
        ]),
        _ => {}
    }
    if matches!(
        kind,
        Some(AssetKind::Wallbox | AssetKind::HeatPump | AssetKind::HeatingRod | AssetKind::Load)
    ) {
        v.push(
            Field::new(p("grid_controllable"), "f_grid_controllable", Kind::Bool)
                .hint("f_grid_controllable_hint"),
        );
    }
    v
}

fn vehicle_params(p: &dyn Fn(&str) -> &'static str) -> Vec<Field> {
    vec![
        Field::new(p("params.capacity"), "f_capacity", Kind::Number("kWh")).scale(1000.0),
        Field::new(
            p("params.phases"),
            "f_phases",
            Kind::Select(vec![("1", "one_phase"), ("2", "2"), ("3", "three_phase")]),
        )
        .default(json!(3)),
        Field::new(p("params.max_current"), "f_max_current", Kind::Number("A")),
        Field::new(p("params.min_soc"), "f_vehicle_min_soc", Kind::Number("%")).scale(0.01),
        Field::new(p("params.limit_soc"), "f_limit_soc", Kind::Number("%")).scale(0.01),
    ]
}

#[component]
fn DevicePage(id: String) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let expert = *ctx.expert.read();
    let mut fields = use_signal(|| None::<Vec<Field>>);
    let id2 = id.clone();
    let be2 = be.clone();
    use_future(move || {
        let be = be2.clone();
        let id = id2.clone();
        async move {
            let devs = be.get("device").await;
            let Some((i, d)) = devs.as_array().and_then(|devs| {
                devs.iter()
                    .enumerate()
                    .find(|(_, d)| d["id"].as_str() == Some(id.as_str()))
                    .map(|(i, d)| (i, d.clone()))
            }) else {
                fields.set(Some(Vec::new()));
                return;
            };
            let mut out = Vec::new();
            if d.get("sim").is_none() {
                out.push(Field::heading("dev_connection"));
                let scalar = |v: &Json| matches!(v, Json::String(_) | Json::Number(_) | Json::Bool(_));
                for (k, v) in d.as_object().into_iter().flatten() {
                    if INTERNAL.contains(&k.as_str()) || !scalar(v) || (k == "poll" && !expert) {
                        continue;
                    }
                    out.push(Field::new(
                        leak(format!("device.{i}.{k}")),
                        connection_label(l, k),
                        connection_kind(k, v),
                    ));
                }
                // Settings of the driver that are still empty (a code asked for later).
                let driver = d["driver"].as_str().unwrap_or("");
                let entry = match d["brand"].as_str() {
                    Some(b) if driver == "vehicle" => format!("vehicle-{b}"),
                    _ => driver.to_owned(),
                };
                if let Some(e) = openhems_drivers::catalog().iter().find(|e| e.id == entry) {
                    for f in e
                        .fields
                        .iter()
                        .filter(|f| f.kind != "fixed" && f.kind != "hidden")
                    {
                        if d.get(f.key).is_some() || INTERNAL.contains(&f.key) {
                            continue;
                        }
                        let k = match f.kind {
                            "number" => Kind::Number(""),
                            "password" => Kind::Secret,
                            "bool" => Kind::Bool,
                            _ => Kind::Text,
                        };
                        out.push(Field::new(
                            leak(format!("device.{i}.{}", f.key)),
                            connection_label(l, f.key),
                            k,
                        ));
                    }
                }
                out.push(Field::new(
                    leak(format!("device.{i}.read_only")),
                    "f_only_measure",
                    Kind::Bool,
                ));
            }
            if let Some(assets) = be.get("asset").await.as_array() {
                for (j, a) in assets.iter().enumerate() {
                    if a["device"].as_str() == Some(id.as_str()) {
                        out.extend(asset_fields(l, j, a));
                    }
                }
            }
            fields.set(Some(out));
        }
    });
    let live = ctx.live.read().clone();
    let now = ctx.now();
    let Some(dev) = live.devices.iter().find(|d| d.id == id).cloned() else {
        return rsx! {
            div { class: "s-page",
                Head { back: "nav_devices", back_to: "devices".to_string(), title: id.clone(), sub: String::new() }
                div { class: "card muted", "{l.t(\"set_device_gone\")}" }
            }
        };
    };
    let ok = fresh(&dev, now);
    let state = match (ok, dev.last_poll) {
        (true, Some(t)) => fill(l.t("dev_data"), &|_| crate::fmt::ago(l, t, now)),
        (false, Some(t)) => {
            let at = super::scene::when(l, t, &ctx.tz(), now);
            fill(l.t("dev_no_data"), &|_| at.clone())
        }
        _ => l.t("device_offline").to_owned(),
    };
    let sim = dev.driver == "sim";
    let made_by = if sim {
        l.t("dev_simulated").to_owned()
    } else {
        format!("{} {}", dev.description.vendor, dev.description.model)
            .trim()
            .to_owned()
    };
    let fields = fields.read().clone();
    rsx! {
        div { class: "s-page",
            Head { back: "nav_devices", back_to: "devices".to_string(), title: device_title(&dev), sub: made_by }
            div { class: "s-stack",
                div { class: "card s-status",
                    div { class: if ok { "s-state" } else { "s-state bad" },
                        span { class: if ok { "status-dot" } else { "status-dot off" } }
                        "{state}"
                    }
                    if let Some(e) = dev.last_error.clone().filter(|_| !ok) {
                        div { class: "d-err", "{e}" }
                    }
                    if sim {
                        div { class: "muted", "{l.t(\"dev_sim_note\")}" }
                    }
                }
                UnusedParts { dev: dev.clone() }
                if let Some(f) = fields {
                    if !f.is_empty() {
                        setup::Form { key: "{id}", title: "", sub: "", fields: f, span: "" }
                    }
                }
                RemoveDevice { id: id.clone() }
            }
        }
    }
}

/// Outputs of a device that no part of the house uses yet, each with a button to use it.
#[component]
fn UnusedParts(dev: DeviceStatus) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let assigned = use_assigned();
    let live = ctx.live.read().clone();
    let site_ids: Vec<String> = live
        .site
        .as_ref()
        .map(|s| s.assets.iter().map(|a| a.id.to_string()).collect())
        .unwrap_or_default();
    let open: Vec<_> = dev
        .description
        .assets
        .iter()
        .filter(|a| !assigned.read().iter().any(|(d, k)| d == &dev.id && k == &a.key))
        .cloned()
        .collect();
    let vehicle_charger = dev.description.assets.iter().any(|a| {
        a.kind == AssetKind::Vehicle
            && a.capabilities.contains(&openhems_model::Capability::Accepts(
                openhems_model::Control::CurrentLimit,
            ))
    });
    if open.is_empty() && !vehicle_charger {
        return rsx! {};
    }
    rsx! {
        div { class: "card",
            if !open.is_empty() {
                h2 { "{l.t(\"set_unused\")}" }
                div { class: "muted", style: "margin-bottom:12px; max-width:60ch", "{l.t(\"set_unused_sub\")}" }
                div { class: "row wrap", style: "gap:8px",
                    for a in open {
                        {
                            let be = be.clone();
                            let dev_id = dev.id.clone();
                            let base = slug(&format!("{}-{}", dev_id, a.key));
                            let mut aid = base.clone();
                            let mut n = 2;
                            while site_ids.contains(&aid) {
                                aid = format!("{base}-{n}");
                                n += 1;
                            }
                            let name = super::settings::kind_name(l, a.kind);
                            rsx! {
                                button { class: "btn small soft",
                                    onclick: move |_| {
                                        let be = be.clone();
                                        let params = (a.kind == AssetKind::Vehicle)
                                            .then(|| json!({ "type": "vehicle", "capacity": 60000.0 }));
                                        let na = NewAsset {
                                            id: AssetId::new(aid.clone()),
                                            name: name.clone(),
                                            kind: a.kind,
                                            device: Some(dev_id.clone()),
                                            key: Some(a.key.clone()),
                                            parent: None,
                                            params,
                                        };
                                        spawn(async move {
                                            match be.add_asset(na).await {
                                                Ok(()) => ctx.say(l.t("added")),
                                                Err(e) => ctx.say(e),
                                            }
                                        });
                                    },
                                    Icon { name: "plus" }
                                    "{l.t(\"use_as\")} {super::settings::kind_name(l, a.kind)} ({a.key})"
                                }
                            }
                        }
                    }
                }
            }
            if vehicle_charger {
                {
                    let be = be.clone();
                    let id = dev.id.clone();
                    rsx! {
                        div { class: "row wrap", style: "margin-top:12px; gap:8px",
                            span { class: "muted", style: "max-width:52ch", "{l.t(\"vehicle_as_charger_sub\")}" }
                            button { class: "btn small soft",
                                onclick: move |_| {
                                    let be = be.clone();
                                    let id = id.clone();
                                    spawn(async move {
                                        let devs = be.get("device").await;
                                        let Some(mut old) = devs
                                            .as_array()
                                            .and_then(|d| d.iter().find(|x| x["id"].as_str() == Some(id.as_str())).cloned())
                                        else {
                                            return;
                                        };
                                        if let Some(o) = old.as_object_mut() {
                                            o.remove("id");
                                            o.remove("read_only");
                                        }
                                        let cfg = json!({ "driver": "vehicle_charger", "vehicle": old, "home_only": true });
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
                                Icon { name: "plus" }
                                "{l.t(\"vehicle_as_charger\")}"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn RemoveDevice(id: String) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut confirm = use_signal(|| false);
    rsx! {
        div { class: "card s-danger",
            div { class: "s-txt",
                span { class: "s-title", "{l.t(\"set_remove_device\")}" }
                span { class: "s-sum", "{l.t(\"set_remove_device_sub\")}" }
            }
            button {
                class: if confirm() { "btn danger" } else { "btn soft" },
                onclick: move |_| {
                    if !confirm() {
                        confirm.set(true);
                        return;
                    }
                    let be = be.clone();
                    let id = id.clone();
                    spawn(async move {
                        match be.remove_device(&id).await {
                            Ok(()) => {
                                ctx.say(l.t("removed"));
                                go_to(ctx, Page::Settings, "devices");
                            }
                            Err(e) => ctx.say(e),
                        }
                    });
                },
                if confirm() { "{l.t(\"remove_confirm\")}" } else { "{l.t(\"remove\")}" }
            }
        }
    }
}

#[component]
fn VehicleList() -> Element {
    let ctx = use_context::<Ctx>();

    let live = ctx.live.read().clone();
    let vehicles: Vec<_> = live
        .site
        .as_ref()
        .map(|s| {
            s.assets
                .iter()
                .filter(|a| a.kind == AssetKind::Vehicle)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    rsx! {
        if !vehicles.is_empty() {
            div { class: "card s-list",
                for a in vehicles {
                    {
                        let id = a.id.to_string();
                        let cap = match &a.params {
                            openhems_model::AssetParams::Vehicle(p) => Some(format!("{} kWh", (p.capacity.as_kwh() * 10.0).round() / 10.0)),
                            _ => None,
                        };
                        let on = a.parent.as_ref().map(|p| ctx.asset_name(p));
                        let sum = joined([cap, on]);
                        rsx! {
                            button { class: "s-row", key: "{id}",
                                onclick: move |_| go_to(ctx, Page::Settings, &format!("vehicles/{id}")),
                                span { class: "s-ico", Icon { name: "car" } }
                                span { class: "s-txt",
                                    span { class: "s-title", "{a.name}" }
                                    span { class: "s-sum", "{sum}" }
                                }
                                span { class: "s-chev", Icon { name: "right" } }
                            }
                        }
                    }
                }
            }
        }
        super::settings::AddVehicle {}
    }
}

#[component]
fn VehiclePage(id: String) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut fields = use_signal(|| None::<Vec<Field>>);
    let mut confirm = use_signal(|| false);
    let id2 = id.clone();
    let be2 = be.clone();
    use_future(move || {
        let be = be2.clone();
        let id = id2.clone();
        async move {
            let list = be.get("asset").await.as_array().cloned().unwrap_or_default();
            let chargers: Vec<(&'static str, &'static str)> = std::iter::once(("", "–"))
                .chain(
                    list.iter()
                        .filter(|a| a["kind"].as_str() == Some("wallbox"))
                        .map(|a| {
                            (
                                leak(a["id"].as_str().unwrap_or("").to_owned()),
                                leak(a["name"].as_str().unwrap_or("").to_owned()),
                            )
                        }),
                )
                .collect();
            let Some(i) = list.iter().position(|a| a["id"].as_str() == Some(id.as_str())) else {
                fields.set(Some(Vec::new()));
                return;
            };
            let p = |k: &str| leak(format!("asset.{i}.{k}"));
            let mut v = vec![
                Field::new(p("name"), "f_name", Kind::Text),
                Field::new(p("parent"), "f_charger", Kind::Select(chargers)),
            ];
            v.extend(vehicle_params(&p));
            v.extend([
                Field::new(p("params.identifiers"), "f_identifiers", Kind::Ids),
                Field::new(p("params.welcome_charge"), "f_welcome_charge", Kind::Bool),
                Field::new(p("params.coarse_current"), "f_coarse_current", Kind::Bool),
                Field::new(p("params.bidirectional"), "f_bidirectional", Kind::Bool),
            ]);
            fields.set(Some(v));
        }
    });
    let name = ctx.asset_name(&AssetId::new(id.clone()));
    let fields = fields.read().clone();
    rsx! {
        div { class: "s-page",
            Head { back: "vehicles", back_to: "vehicles".to_string(), title: name, sub: String::new() }
            div { class: "s-stack",
                match fields {
                    Some(f) if f.is_empty() => rsx! { div { class: "card muted", "{l.t(\"set_device_gone\")}" } },
                    Some(f) => rsx! { setup::Form { key: "{id}", title: "", sub: "", fields: f, span: "" } },
                    None => rsx! {},
                }
                div { class: "card s-danger",
                    div { class: "s-txt",
                        span { class: "s-title", "{l.t(\"set_remove_vehicle\")}" }
                        span { class: "s-sum", "{l.t(\"set_remove_vehicle_sub\")}" }
                    }
                    button {
                        class: if confirm() { "btn danger" } else { "btn soft" },
                        onclick: move |_| {
                            if !confirm() {
                                confirm.set(true);
                                return;
                            }
                            let be = be.clone();
                            let id = id.clone();
                            spawn(async move {
                                match be.remove_asset(&id).await {
                                    Ok(()) => {
                                        ctx.say(l.t("removed"));
                                        go_to(ctx, Page::Settings, "vehicles");
                                    }
                                    Err(e) => ctx.say(e),
                                }
                            });
                        },
                        if confirm() { "{l.t(\"remove_confirm\")}" } else { "{l.t(\"remove\")}" }
                    }
                }
            }
        }
    }
}
