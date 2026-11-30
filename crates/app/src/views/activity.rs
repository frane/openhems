//! What happened: decisions, events and charging sessions; logs for experts.

use dioxus::prelude::*;
use openhems_api::views::Activity;
use openhems_model::{Reason, Severity};
use openhems_store::{LogLevel, LogRecord};

use super::Ctx;
use crate::backend::Backend;
use crate::fmt;
use crate::icons::Icon;
use crate::text::Locale;

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Decisions,
    Events,
    Sessions,
    Logs,
}

fn param<'a>(a: &'a Activity, k: &str) -> Option<&'a str> {
    a.params.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str())
}

/// Title and detail of an activity.
fn describe(ctx: &Ctx, l: Locale, a: &Activity) -> (String, String, &'static str, &'static str) {
    let tz = ctx.tz();
    let time = move |s: &str| {
        s.parse::<jiff::Timestamp>()
            .map(|t| fmt::hm(t, &tz))
            .unwrap_or_else(|_| s.to_owned())
    };
    match a.kind.as_str() {
        "decision" => {
            let who = a.asset.as_ref().map(|id| ctx.asset_name(id)).unwrap_or_default();
            let control = param(a, "control").unwrap_or("").replace('_', " ");
            let value = param(a, "value").unwrap_or("");
            let reason = Reason {
                code: a.code.clone(),
                params: a
                    .params
                    .iter()
                    .filter(|(k, _)| !matches!(k.as_str(), "value" | "control" | "outcome"))
                    .cloned()
                    .collect(),
            };
            let mut why = l.reason(&reason, &time);
            if why.is_empty() || why == a.code || why.starts_with(&a.code) {
                why = crate::text::code(l, &a.code);
            }
            let control = crate::text::code(l, &control);
            let value = match value
                .strip_suffix(" W")
                .and_then(|n| n.trim().parse::<f64>().ok())
            {
                Some(w) => fmt::power_str(l, w),
                None => crate::text::code(l, value),
            };
            let failed = param(a, "outcome")
                .is_some_and(|o| o.contains("Ignored") || o.contains("Failed") || o.contains("Rejected"));
            (
                format!("{who}: {control} {} {value}", l.t("set_to")),
                why,
                if failed { "alert" } else { "bolt" },
                if failed { "ib-heat" } else { "ib-sun" },
            )
        }
        "session" => {
            let who = a.asset.as_ref().map(|id| ctx.asset_name(id)).unwrap_or_default();
            let detail = format!(
                "{} kWh · {} % {} · {}",
                param(a, "kwh").unwrap_or("0"),
                param(a, "own_pct").unwrap_or("0"),
                if l.de() { "eigen" } else { "own" },
                param(a, "cost").unwrap_or("0")
            );
            (
                format!(
                    "{who}: {}",
                    l.t(if a.code == "session_ended" {
                        "session_ended"
                    } else {
                        "session_started"
                    })
                ),
                detail,
                "car",
                "ib-sky",
            )
        }
        _ => {
            let title = crate::text::code(l, &a.code);
            // The subject (device, asset, data source) and a message, when there is one.
            let detail = a
                .params
                .iter()
                .filter(|(k, _)| {
                    matches!(
                        k.as_str(),
                        "device"
                            | "asset"
                            | "source"
                            | "message"
                            | "error"
                            | "reason"
                            | "goal"
                            | "watts"
                            | "limit_w"
                    )
                })
                .map(|(k, v)| match k.as_str() {
                    "asset" | "goal" => ctx.asset_name(&openhems_model::AssetId::new(v.clone())),
                    _ => v.clone(),
                })
                .collect::<Vec<_>>()
                .join(" · ");
            let (icon, bubble) = match a.severity {
                Severity::Warning | Severity::Error => ("alert", "ib-heat"),
                _ => ("info", "ib-grid"),
            };
            (title, detail, icon, bubble)
        }
    }
}

#[component]
pub fn ActivityPage() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let expert = *ctx.expert.read();
    let mut filter = use_signal(|| Filter::All);
    let mut items = use_signal(Vec::<Activity>::new);
    let be2 = be.clone();
    let _load = use_resource(move || {
        let be = be2.clone();
        // Reload when new events arrive (live updates).
        let _ = ctx.live.read().at;
        async move {
            let v = be.activities(14, 400).await;
            items.set(v);
        }
    });
    let f = *filter.read();
    let tz = ctx.tz();
    let now = ctx.now();
    let list: Vec<Activity> = items
        .read()
        .iter()
        // Routine notices only interest experts.
        .filter(|a| {
            expert
                || !(a.kind == "event"
                    && matches!(
                        a.code.as_str(),
                        "plan_updated"
                            | "device_online"
                            | "started"
                            | "stopping"
                            | "command_applied"
                            | "control_state_changed"
                            | "config_reloaded"
                    ))
        })
        .filter(|a| match f {
            Filter::All | Filter::Logs => true,
            Filter::Decisions => a.kind == "decision",
            Filter::Events => a.kind == "event",
            Filter::Sessions => a.kind == "session",
        })
        .cloned()
        .collect();
    let mut tabs = vec![
        (Filter::All, "all"),
        (Filter::Decisions, "decisions"),
        (Filter::Events, "events"),
        (Filter::Sessions, "sessions"),
    ];
    if expert {
        tabs.push((Filter::Logs, "logs"));
    }
    rsx! {
        div { class: "page-head",
            div {
                h1 { "{l.t(\"nav_activity\")}" }
                div { class: "sub", "{l.t(\"activity_sub\")}" }
            }
            div { class: "seg",
                for (ff, key) in tabs {
                    button { class: if f == ff { "on" } else { "" }, onclick: move |_| filter.set(ff), "{l.t(key)}" }
                }
            }
        }
        if f == Filter::Logs {
            Logs {}
        } else {
            div { class: "card",
                if list.is_empty() {
                    div { class: "empty", "{l.t(\"nothing_yet\")}" }
                }
                {
                    let mut last_day = String::new();
                    rsx! {
                        for a in list.iter() {
                            {
                                let day = fmt::day_label(l, a.at, &tz, now);
                                let sep = (day != last_day).then(|| day.clone());
                                last_day = day;
                                let (title, detail, icon, bubble) = describe(&ctx, l, a);
                                rsx! {
                                    if let Some(d) = sep { div { class: "day-sep", "{d}" } }
                                    div { class: "li",
                                        div { class: "when", "{fmt::hm(a.at, &tz)}" }
                                        div { class: "icon-bubble {bubble}", style: "width:32px;height:32px;border-radius:10px", Icon { name: icon } }
                                        div { class: "what",
                                            div { class: "t", "{title}" }
                                            if !detail.is_empty() { div { class: "d", "{detail}" } }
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

#[component]
fn Logs() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let mut level = use_signal(|| LogLevel::Info);
    let mut target = use_signal(String::new);
    let mut q = use_signal(String::new);
    let mut hours = use_signal(|| 24_i64);
    let mut rows = use_signal(Vec::<LogRecord>::new);
    let _load = use_resource(move || {
        let be = be.clone();
        let (lv, tg, qq, hh) = (
            *level.read(),
            target.read().clone(),
            q.read().clone(),
            *hours.read(),
        );
        let _ = ctx.live.read().at;
        async move {
            rows.set(be.logs(hh, lv, tg, qq).await);
        }
    });
    let tz = ctx.tz();
    rsx! {
        div { class: "card",
            div { class: "grid-form", style: "margin-bottom:14px",
                div { class: "field",
                    label { "{l.t(\"level\")}" }
                    select { class: "input",
                        onchange: move |e| level.set(match e.value().as_str() { "error" => LogLevel::Error, "warn" => LogLevel::Warn, "debug" => LogLevel::Debug, "trace" => LogLevel::Trace, _ => LogLevel::Info }),
                        for (v, t) in [("error", "Error"), ("warn", "Warn"), ("info", "Info"), ("debug", "Debug"), ("trace", "Trace")] {
                            option { value: v, selected: format!("{:?}", *level.read()).to_lowercase() == v, "{t}" }
                        }
                    }
                }
                div { class: "field",
                    label { "{l.t(\"source\")}" }
                    input { class: "input", placeholder: "openhems_drivers", value: "{target}", oninput: move |e| target.set(e.value()) }
                }
                div { class: "field",
                    label { "{l.t(\"search\")}" }
                    input { class: "input", value: "{q}", oninput: move |e| q.set(e.value()) }
                }
                div { class: "field",
                    label { "{l.t(\"last_hours\")}" }
                    select { class: "input", onchange: move |e| hours.set(e.value().parse().unwrap_or(24)),
                        for (v, t) in [(1, "1 h"), (24, "24 h"), (168, "7 d"), (720, "30 d")] {
                            option { value: "{v}", selected: *hours.read() == v, "{t}" }
                        }
                    }
                }
            }
            div { class: "logs",
                if rows.read().is_empty() { div { class: "empty", "{l.t(\"nothing_yet\")}" } }
                for r in rows.read().iter() {
                    {
                        let lv = format!("{:?}", r.level).to_lowercase();
                        let at = r.at.to_zoned_datetime(tz.clone()).strftime("%d.%m. %H:%M:%S").to_string();
                        let fields = r.fields.as_ref().map(|f| f.to_string()).unwrap_or_default();
                        rsx! {
                            div { class: "log-row",
                                span { class: "faint", "{at}" }
                                span { class: "lv lv-{lv}", "{lv}" }
                                span { class: "tg", title: "{r.target}", "{r.target}" }
                                span { class: "ms", "{r.message} " span { class: "fl", "{fields}" } }
                            }
                        }
                    }
                }
            }
        }
    }
}
