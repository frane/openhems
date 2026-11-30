//! The web interface: HTML rendered on the server, inline SVG charts, plain forms. Works on
//! any browser and needs no JavaScript; pages that show live values refresh themselves.

use std::fmt::Write;

use axum::Router;
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use jiff::Timestamp;
use openhems_api::{Action, AppState, Live, dispatch};
use openhems_control::{BatteryMode, ChargeMode, HeatMode, LoadMode, Mode, Override};
use openhems_model::{AssetId, AssetKind, Channel, Goal, Strictness, Target};
use openhems_units::{Interval, Soc, interval};
use serde::Deserialize;

pub mod chart;
pub mod i18n;

use chart::{Chart, Kind, Series};
use i18n::{Lang, t};

const CSS: &str = include_str!("app.css");
const ICON: &str = include_str!("icon.svg");
const MANIFEST: &str = r##"{"name":"OpenHEMS","short_name":"OpenHEMS","start_url":"/","display":"standalone","background_color":"#0f1720","theme_color":"#0f1720","icons":[{"src":"/icon.svg","sizes":"any","type":"image/svg+xml"}]}"##;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/classic", get(overview))
        .route("/plan", get(plan))
        .route("/devices", get(devices))
        .route("/history", get(history))
        .route("/costs", get(costs))
        .route("/log", get(log))
        .route("/grid", get(grid))
        .route("/settings", get(settings))
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
        .route("/ui/mode", post(set_mode))
        .route("/ui/override", post(set_override))
        .route("/ui/clear", post(clear_override))
        .route("/ui/goal", post(add_goal))
        .route("/ui/goal/delete", post(delete_goal))
        .route("/ui/replan", post(replan))
        .route("/ui/config", post(save_config))
        .route("/ui/grid-test", post(grid_test))
        .route("/ui/eebus-approve", post(eebus_approve))
        .route(
            "/app.css",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "text/css"),
                        (header::CACHE_CONTROL, "max-age=3600"),
                    ],
                    CSS,
                )
            }),
        )
        .route(
            "/icon.svg",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "image/svg+xml"),
                        (header::CACHE_CONTROL, "max-age=86400"),
                    ],
                    ICON,
                )
            }),
        )
        .route(
            "/manifest.webmanifest",
            get(|| async { ([(header::CONTENT_TYPE, "application/manifest+json")], MANIFEST) }),
        )
        .with_state(state)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

struct Ctx {
    lang: Lang,
    live: std::sync::Arc<Live>,
    tz: jiff::tz::TimeZone,
    open: bool,
}

impl Ctx {
    fn t(&self, k: &str) -> &'static str {
        t(self.lang, k)
    }

    fn time(&self, ts: Timestamp) -> String {
        let z = ts.to_zoned_datetime(self.tz.clone());
        let now = Timestamp::now().to_zoned_datetime(self.tz.clone());
        if z.date() == now.date() {
            format!("{:02}:{:02}", z.hour(), z.minute())
        } else {
            format!(
                "{:02}.{:02}. {:02}:{:02}",
                z.day(),
                z.month(),
                z.hour(),
                z.minute()
            )
        }
    }

    fn time_str(&self, s: &str) -> String {
        s.parse::<Timestamp>()
            .map_or_else(|_| s.to_owned(), |t| self.time(t))
    }

    fn name(&self, id: &AssetId) -> String {
        self.live
            .site
            .as_ref()
            .and_then(|s| s.asset(id))
            .map_or_else(|| id.to_string(), |a| a.name.clone())
    }
}

fn ctx(s: &AppState, h: &HeaderMap) -> Ctx {
    let live = s.live.borrow().clone();
    let tz = live
        .site
        .as_ref()
        .and_then(|s| jiff::tz::TimeZone::get(&s.timezone).ok())
        .unwrap_or(jiff::tz::TimeZone::UTC);
    Ctx {
        lang: Lang::from_header(h.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok())),
        live,
        tz,
        open: s.auth.is_open(),
    }
}

fn authed(s: &AppState, h: &HeaderMap) -> Option<openhems_api::auth::Principal> {
    openhems_api::principal(s, h)
}

fn page(c: &Ctx, active: &str, title: &str, refresh: Option<u32>, body: &str) -> Response {
    let mut h = String::with_capacity(body.len() + 2000);
    let _ = write!(
        h,
        r##"<!doctype html><html lang="{}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{} · OpenHEMS</title><link rel="stylesheet" href="/app.css"><link rel="manifest" href="/manifest.webmanifest">
<link rel="icon" href="/icon.svg"><meta name="theme-color" content="#0f1720">{}</head><body><header><a class="brand" href="/">OpenHEMS</a><nav>"##,
        c.lang.code(),
        esc(title),
        refresh.map_or(String::new(), |r| format!(
            r#"<meta http-equiv="refresh" content="{r}">"#
        ))
    );
    for (href, key) in [
        ("/classic", "overview"),
        ("/plan", "plan"),
        ("/devices", "devices"),
        ("/history", "history"),
        ("/costs", "costs"),
        ("/grid", "grid_operator"),
        ("/log", "log"),
        ("/settings", "settings"),
    ] {
        let cls = if key == active { " class=\"on\"" } else { "" };
        let _ = write!(h, r#"<a href="{href}"{cls}>{}</a>"#, c.t(key));
    }
    let _ = write!(
        h,
        r#"</nav><form method="post" action="/logout"><button class="link">{}</button></form></header><main>"#,
        c.t("logout")
    );
    if c.open {
        let _ = write!(h, r#"<p class="notice">{}</p>"#, c.t("open_mode"));
    }
    h.push_str(body);
    h.push_str("</main></body></html>");
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], h).into_response()
}

fn w(p: f64) -> String {
    if p.abs() >= 1000.0 {
        format!("{:.2} kW", p / 1000.0)
    } else {
        format!("{p:.0} W")
    }
}

fn kwh(wh: f64) -> String {
    format!("{:.1} kWh", wh / 1000.0)
}

fn money(c: &Ctx, x: f64) -> String {
    let cur = c.live.site.as_ref().map_or("EUR", |s| s.currency.as_str());
    let sym = if cur == "EUR" { "€" } else { cur };
    match c.lang {
        Lang::De => format!("{x:.2} {sym}").replace('.', ","),
        Lang::En => format!("{sym}{x:.2}"),
    }
}

fn ct(c: &Ctx, per_kwh: f64) -> String {
    let s = format!("{:.1} ct/kWh", per_kwh * 100.0);
    if c.lang == Lang::De {
        s.replace('.', ",")
    } else {
        s
    }
}

macro_rules! guard {
    ($s:expr, $h:expr) => {
        if authed(&$s, &$h).is_none() {
            return Redirect::to("/login").into_response();
        }
    };
}

async fn overview(State(s): State<AppState>, h: HeaderMap) -> Response {
    guard!(s, h);
    let c = ctx(&s, &h);
    let l = &c.live;
    let b = l.balance;
    let now = Timestamp::now();
    let mut body = String::new();
    body.push_str(r#"<section class="flow">"#);
    let card = |body: &mut String, title: &str, value: String, sub: String, cls: &str| {
        let _ = write!(
            body,
            r#"<div class="card {cls}"><h3>{}</h3><div class="big">{}</div><div class="sub">{}</div></div>"#,
            esc(title),
            value,
            sub
        );
    };
    card(
        &mut body,
        c.t("grid"),
        w(b.grid.w().abs()),
        if b.grid.w() >= 0.0 {
            c.t("import").into()
        } else {
            c.t("export").into()
        },
        if b.grid.w() > 50.0 { "bad" } else { "good" },
    );
    card(&mut body, c.t("pv"), w(b.pv.w()), String::new(), "sun");
    let soc = l.site.as_ref().and_then(|site| {
        site.assets_of(AssetKind::Battery)
            .next()
            .and_then(|a| l.state.asset(&a.id))
            .and_then(|s| s.soc())
    });
    card(
        &mut body,
        c.t("battery"),
        w(b.battery.w().abs()),
        format!(
            "{}{}",
            if b.battery.w() > 30.0 {
                c.t("charging")
            } else if b.battery.w() < -30.0 {
                c.t("discharging")
            } else {
                c.t("idle")
            },
            soc.map_or(String::new(), |s| format!(" · {:.0} %", s.as_percent()))
        ),
        "bat",
    );
    card(
        &mut body,
        c.t("house"),
        w(b.consumption.w()),
        format!("{} {}", c.t("surplus"), w(b.surplus.w())),
        "",
    );
    body.push_str("</section>");

    // Flexible devices.
    if let Some(site) = &l.site {
        body.push_str(r#"<section class="grid2">"#);
        for a in site.assets.iter().filter(|a| {
            matches!(
                a.kind,
                AssetKind::Wallbox | AssetKind::HeatPump | AssetKind::HeatingRod | AssetKind::Load
            )
        }) {
            let st = l.state.asset(&a.id);
            let p = st.and_then(|s| s.power()).map_or(0.0, |p| p.w());
            let mode = l.modes.of(&a.id, now).map(|(m, o)| (mode_value(&m), o));
            let mut sub = mode.as_ref().map_or(String::new(), |(m, o)| {
                format!("{}: {}{}", c.t("mode"), esc(m), if *o { " ⏱" } else { "" })
            });
            if a.kind == AssetKind::Wallbox
                && st.and_then(|s| s.flag(Channel::VehicleConnected)) == Some(true)
            {
                let car_soc = site
                    .children_of(&a.id)
                    .find_map(|v| l.state.asset(&v.id).and_then(|s| s.soc()));
                let _ = write!(
                    sub,
                    " · 🚗{}",
                    car_soc.map_or(String::new(), |s| format!(" {:.0} %", s.as_percent()))
                );
            }
            if let Some(t) = st.and_then(|s| s.temperature(openhems_model::TempRole::HotWater)) {
                let _ = write!(sub, " · {:.1} °C", t.c());
            }
            if let Some(sg) = l.sg_ready.get(&a.id) {
                let _ = write!(sub, " · SG {sg}");
            }
            let health = st.map(|s| s.health);
            let cls = if health == Some(openhems_model::Health::Offline) {
                "card off"
            } else {
                "card"
            };
            let _ = write!(
                body,
                r#"<div class="{cls}"><h3>{}</h3><div class="big">{}</div><div class="sub">{}</div></div>"#,
                esc(&a.name),
                w(p),
                sub
            );
        }
        body.push_str("</section>");
    }

    // Prices and costs.
    body.push_str(r#"<section class="grid2">"#);
    if let Some(pp) = l.import_prices.at(now) {
        let day = Interval::new(now, interval::add(now, std::time::Duration::from_secs(24 * 3600)));
        let next = l.import_prices.window(day);
        let cheapest = next.cheapest_window(
            day,
            std::time::Duration::from_secs(3 * 3600),
            openhems_units::QUARTER_HOUR,
        );
        let _ = write!(
            body,
            r#"<div class="card"><h3>{}</h3><div class="big">{}</div><div class="sub">min {} · max {}{}</div></div>"#,
            c.t("price_now"),
            ct(&c, pp.price.as_per_kwh()),
            next.min().map_or("–".into(), |p| ct(&c, p.price.as_per_kwh())),
            next.max().map_or("–".into(), |p| ct(&c, p.price.as_per_kwh())),
            cheapest.map_or(String::new(), |(w, _)| format!(
                "<br>{}: {}–{}",
                c.t("cheapest"),
                c.time(w.start),
                c.time(w.end)
            ))
        );
    }
    if let Some(today) = &l.costs_today {
        let _ = write!(
            body,
            r#"<div class="card"><h3>{} · {}</h3><div class="big">{}</div><div class="sub">{} {} · {} {}</div></div>"#,
            c.t("today"),
            c.t("cost"),
            money(&c, today.total.amount()),
            c.t("import"),
            kwh(today.import.as_wh()),
            c.t("export"),
            kwh(today.export.as_wh())
        );
    }
    if let Some(m) = &l.month {
        let _ = write!(
            body,
            r#"<div class="card"><h3>{}</h3><div class="big">{}</div><div class="sub">{} {} · {} {}</div></div>"#,
            c.t("this_month"),
            money(&c, m.actual.total.amount()),
            c.t("projected"),
            money(&c, m.total.amount()),
            c.t("avg_price"),
            m.actual
                .all_in_price()
                .map_or("–".into(), |p| ct(&c, p.as_per_kwh()))
        );
    }
    body.push_str("</section>");

    // Goals and the plan in words.
    let _ = write!(body, r#"<section><h2>{}</h2>"#, c.t("goals"));
    if l.goals.is_empty() {
        let _ = write!(body, "<p class=muted>{}</p>", c.t("no_goals"));
    }
    for g in &l.goals {
        let _ = write!(
            body,
            "<p>{} → {} {} {}</p>",
            esc(&c.name(&g.asset)),
            target_text(&g.target),
            c.t("by"),
            c.time(g.by)
        );
    }
    if let Some(p) = &l.plan {
        let _ = write!(body, "<h2>{}</h2><ul class=reasons>", c.t("why"));
        for r in p.explanation.iter().take(6) {
            let _ = write!(
                body,
                "<li>{}</li>",
                esc(&i18n::reason(c.lang, r, &|x| c.time_str(x)))
            );
        }
        body.push_str("</ul>");
    }
    body.push_str("</section>");

    // Notices.
    let offline: Vec<&openhems_api::DeviceStatus> = l.devices.iter().filter(|d| !d.online).collect();
    let limits = &l.state.grid_limits;
    if !offline.is_empty() || !limits.is_empty() || !l.findings.is_empty() {
        let _ = write!(body, "<section><h2>{}</h2>", c.t("warnings"));
        for f in &l.findings {
            let (title, action) = i18n::finding(c.lang, &f.code);
            let _ = write!(
                body,
                "<p class=warn><b>{}: {}</b> — {}<br><span class=sub>{}</span></p>",
                esc(&c.name(&openhems_model::AssetId::new(f.asset.clone()))),
                esc(title),
                esc(&f.evidence),
                esc(if action.is_empty() { &f.action } else { action })
            );
        }
        for d in offline {
            let _ = write!(
                body,
                "<p class=bad>{}: {} {}</p>",
                esc(&d.id),
                c.t("offline"),
                esc(d.last_error.as_deref().unwrap_or(""))
            );
        }
        for lim in limits {
            let _ = write!(
                body,
                "<p class=warn>{}: {} ({:?})</p>",
                c.t("limit"),
                w(lim.power.w()),
                lim.source
            );
        }
        body.push_str("</section>");
    }
    page(&c, "overview", c.t("overview"), Some(5), &body)
}

fn target_text(t: &Target) -> String {
    match t {
        Target::Soc { soc } => format!("{:.0} %", soc.as_percent()),
        Target::Energy { energy } => kwh(energy.as_wh()),
        Target::Temperature { temperature } => format!("{:.0} °C", temperature.c()),
        Target::Completed => "✓".into(),
        Target::ComfortBand { min, max } => format!("{:.1}–{:.1} °C", min.c(), max.c()),
    }
}

async fn plan(State(s): State<AppState>, h: HeaderMap) -> Response {
    guard!(s, h);
    let c = ctx(&s, &h);
    let l = &c.live;
    let mut body = String::new();
    let Some(p) = &l.plan else {
        let _ = write!(body, "<p>{}</p>", c.t("no_plan"));
        return page(&c, "plan", c.t("plan"), Some(30), &body);
    };
    let span = p
        .span()
        .unwrap_or(Interval::new(Timestamp::now(), Timestamp::now()));
    let mut series = Vec::new();
    series.push(Series {
        name: format!("{} ({})", c.t("price"), "ct/kWh"),
        color: "#e0a030",
        kind: Kind::Step,
        points: p
            .steps
            .iter()
            .map(|s| (s.interval.start, s.import_price * 100.0))
            .collect(),
        right: true,
    });
    series.push(Series {
        name: c.t("pv").into(),
        color: "#f2c94c",
        kind: Kind::Area,
        points: p
            .steps
            .iter()
            .map(|s| (s.interval.start, s.pv_w - s.curtailed_w))
            .collect(),
        right: false,
    });
    series.push(Series {
        name: c.t("grid").into(),
        color: "#eb5757",
        kind: Kind::Line,
        points: p
            .steps
            .iter()
            .map(|s| (s.interval.start, s.import_w - s.export_w))
            .collect(),
        right: false,
    });
    let colors = ["#27ae60", "#2f80ed", "#9b51e0", "#56ccf2", "#f2994a", "#6fcf97"];
    let ids: Vec<AssetId> = p
        .steps
        .first()
        .map(|s| s.devices.keys().cloned().collect())
        .unwrap_or_default();
    for (i, id) in ids.iter().enumerate() {
        series.push(Series {
            name: format!(
                "{} ({})",
                c.name(&openhems_planner::asset_of(id)),
                id.as_str().split('#').nth(1).unwrap_or(c.t("planned"))
            ),
            color: colors[i % colors.len()],
            kind: Kind::Bars,
            points: p
                .steps
                .iter()
                .map(|s| (s.interval.start, s.devices.get(id).map_or(0.0, |d| d.power_w)))
                .collect(),
            right: false,
        });
    }
    let chart = Chart {
        width: 900.0,
        height: 320.0,
        from: span.start,
        to: span.end,
        series,
        left_unit: "W",
        right_unit: "ct",
        marker: Some(Timestamp::now()),
        tz: c.tz.clone(),
    };
    let _ = write!(body, r#"<section class="wide">{}</section>"#, chart.render());
    // Storage states.
    let mut st_series = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let pts: Vec<(Timestamp, f64)> = p
            .steps
            .iter()
            .filter_map(|s| {
                s.devices
                    .get(id)
                    .and_then(|d| d.state)
                    .map(|x| (s.interval.end, if x <= 1.0 { x * 100.0 } else { x }))
            })
            .collect();
        if !pts.is_empty() {
            st_series.push(Series {
                name: c.name(&openhems_planner::asset_of(id)),
                color: colors[i % colors.len()],
                kind: Kind::Line,
                points: pts,
                right: false,
            });
        }
    }
    if !st_series.is_empty() {
        let chart = Chart {
            width: 900.0,
            height: 200.0,
            from: span.start,
            to: span.end,
            series: st_series,
            left_unit: "% / °C",
            right_unit: "",
            marker: Some(Timestamp::now()),
            tz: c.tz.clone(),
        };
        let _ = write!(
            body,
            r#"<section class="wide"><h2>{} / °C</h2>{}</section>"#,
            c.t("soc"),
            chart.render()
        );
    }
    let _ = write!(body, "<section><h2>{}</h2><ul class=reasons>", c.t("why"));
    for r in &p.explanation {
        let _ = write!(
            body,
            "<li>{}</li>",
            esc(&i18n::reason(c.lang, r, &|x| c.time_str(x)))
        );
    }
    body.push_str("</ul>");
    for sf in &p.shortfalls {
        let _ = write!(
            body,
            "<p class=bad>{}: {} – {}</p>",
            c.t("shortfall"),
            esc(&c.name(&sf.asset)),
            esc(&i18n::reason(c.lang, &sf.reason, &|x| c.time_str(x)))
        );
    }
    let _ = write!(
        body,
        r#"<p class=muted>{:?} · {} ms · {} {}</p><form method=post action="/ui/replan"><button>{}</button></form></section>"#,
        p.method,
        p.solve_ms,
        c.t("cost"),
        money(&c, p.cost),
        c.t("replan")
    );
    page(&c, "plan", c.t("plan"), Some(60), &body)
}

/// Mode options per asset kind: (value, label).
fn mode_options(kind: AssetKind, lang: Lang) -> Vec<(&'static str, &'static str)> {
    let de = lang == Lang::De;
    match kind {
        AssetKind::Wallbox => vec![
            (
                "charge:plan",
                if de {
                    "Plan (günstigst zum Ziel)"
                } else {
                    "Plan (cheapest to the goal)"
                },
            ),
            ("charge:solar", if de { "Nur PV" } else { "Solar only" }),
            (
                "charge:min_solar",
                if de { "Minimum + PV" } else { "Minimum + solar" },
            ),
            (
                "charge:boost",
                if de {
                    "PV + Hausspeicher"
                } else {
                    "Solar + home battery"
                },
            ),
            (
                "charge:now",
                if de {
                    "Sofort, volle Leistung"
                } else {
                    "Now, full power"
                },
            ),
            ("charge:off", if de { "Aus" } else { "Off" }),
        ],
        AssetKind::Battery => vec![
            (
                "battery:auto",
                if de {
                    "Automatisch (Plan)"
                } else {
                    "Automatic (plan)"
                },
            ),
            (
                "battery:self_consumption",
                if de { "Eigenverbrauch" } else { "Self-consumption" },
            ),
            (
                "battery:hold",
                if de {
                    "Halten (nicht entladen)"
                } else {
                    "Hold (no discharge)"
                },
            ),
            ("battery:off", if de { "Aus" } else { "Off" }),
        ],
        AssetKind::HeatPump | AssetKind::HeatingRod => vec![
            (
                "heat:auto",
                if de {
                    "Automatisch (Plan)"
                } else {
                    "Automatic (plan)"
                },
            ),
            (
                "heat:surplus_only",
                if de { "Nur Überschuss" } else { "Surplus only" },
            ),
            (
                "heat:boost_hot_water",
                if de { "Warmwasser jetzt" } else { "Boost hot water" },
            ),
            ("heat:device", if de { "Gerät selbst" } else { "Device decides" }),
            ("heat:off", if de { "Aus" } else { "Off" }),
        ],
        AssetKind::Load => vec![
            ("load:auto", if de { "Automatisch" } else { "Automatic" }),
            ("load:surplus", if de { "Nur Überschuss" } else { "Surplus only" }),
            ("load:on", if de { "An" } else { "On" }),
            ("load:off", if de { "Aus" } else { "Off" }),
        ],
        _ => vec![],
    }
}

fn mode_value(m: &Mode) -> String {
    match m {
        Mode::Charge(x) => format!(
            "charge:{}",
            serde_json::to_value(x)
                .ok()
                .and_then(|v| v["mode"].as_str().map(str::to_owned))
                .unwrap_or_default()
        ),
        Mode::Battery(x) => format!(
            "battery:{}",
            serde_json::to_value(x)
                .ok()
                .and_then(|v| v["mode"].as_str().map(str::to_owned))
                .unwrap_or_default()
        ),
        Mode::Heat(x) => format!(
            "heat:{}",
            serde_json::to_value(x)
                .ok()
                .and_then(|v| v["mode"].as_str().map(str::to_owned))
                .unwrap_or_default()
        ),
        Mode::Load(x) => format!(
            "load:{}",
            serde_json::to_value(x)
                .ok()
                .and_then(|v| v["mode"].as_str().map(str::to_owned))
                .unwrap_or_default()
        ),
        Mode::Manual => "manual".into(),
    }
}

fn parse_mode(s: &str) -> Option<Mode> {
    let (k, v) = s.split_once(':').unwrap_or((s, ""));
    Some(match (k, v) {
        ("manual", _) => Mode::Manual,
        ("charge", "plan") => Mode::Charge(ChargeMode::Plan),
        ("charge", "solar") => Mode::Charge(ChargeMode::Solar),
        ("charge", "min_solar") => Mode::Charge(ChargeMode::MinSolar),
        ("charge", "boost") => Mode::Charge(ChargeMode::Boost),
        ("charge", "now") => Mode::Charge(ChargeMode::Now),
        ("charge", "off") => Mode::Charge(ChargeMode::Off),
        ("battery", "auto") => Mode::Battery(BatteryMode::Auto),
        ("battery", "self_consumption") => Mode::Battery(BatteryMode::SelfConsumption),
        ("battery", "hold") => Mode::Battery(BatteryMode::Hold),
        ("battery", "off") => Mode::Battery(BatteryMode::Off),
        ("heat", "auto") => Mode::Heat(HeatMode::Auto),
        ("heat", "surplus_only") => Mode::Heat(HeatMode::SurplusOnly),
        ("heat", "boost_hot_water") => Mode::Heat(HeatMode::BoostHotWater),
        ("heat", "device") => Mode::Heat(HeatMode::Device),
        ("heat", "off") => Mode::Heat(HeatMode::Off),
        ("load", "auto") => Mode::Load(LoadMode::Auto),
        ("load", "surplus") => Mode::Load(LoadMode::Surplus),
        ("load", "on") => Mode::Load(LoadMode::On),
        ("load", "off") => Mode::Load(LoadMode::Off),
        _ => return None,
    })
}

async fn devices(State(s): State<AppState>, h: HeaderMap) -> Response {
    guard!(s, h);
    let c = ctx(&s, &h);
    let l = &c.live;
    let now = Timestamp::now();
    let mut body = String::new();
    let Some(site) = &l.site else {
        return page(&c, "devices", c.t("devices"), Some(10), "");
    };
    for a in &site.assets {
        let st = l.state.asset(&a.id);
        let health = st.map_or("?", |s| match s.health {
            openhems_model::Health::Online => c.t("online"),
            openhems_model::Health::Offline => c.t("offline"),
            _ => "…",
        });
        let _ = write!(
            body,
            r#"<section class="device"><h2>{} <small>{:?} · {health}{}</small></h2>"#,
            esc(&a.name),
            a.kind,
            if a.read_only {
                format!(" · {}", c.t("read_only"))
            } else {
                String::new()
            }
        );
        if let Some(st) = st {
            body.push_str("<table class=values>");
            for (ch, r) in &st.readings {
                let _ = write!(
                    body,
                    "<tr><td>{}</td><td>{}</td><td class=muted>{}</td></tr>",
                    esc(&ch.to_string()),
                    esc(&r.value.to_string()),
                    c.time(r.at)
                );
            }
            body.push_str("</table>");
        }
        let opts = mode_options(a.kind, c.lang);
        if !opts.is_empty() && !a.read_only {
            let current = l.modes.of(&a.id, now).map(|(m, _)| mode_value(&m));
            let select = |name: &str| {
                let mut s = format!(r#"<select name="{name}">"#);
                for (v, label) in &opts {
                    let sel = if current.as_deref() == Some(*v) {
                        " selected"
                    } else {
                        ""
                    };
                    let _ = write!(s, r#"<option value="{v}"{sel}>{label}</option>"#);
                }
                s.push_str(r#"<option value="manual">Manual</option></select>"#);
                s
            };
            let _ = write!(
                body,
                r#"<form method=post action="/ui/mode" class=row><input type=hidden name=asset value="{id}">{} <button>{}</button></form>
<form method=post action="/ui/override" class=row><input type=hidden name=asset value="{id}">{} {} <input type=number name=hours value=2 min=0.25 max=48 step=0.25> {} <button>{}</button></form>"#,
                select("mode"),
                c.t("set"),
                c.t("override"),
                select("mode"),
                c.t("hours"),
                c.t("set"),
                id = esc(a.id.as_str())
            );
            if l.modes.is_override(&a.id, now) {
                let _ = write!(
                    body,
                    r#"<form method=post action="/ui/clear"><input type=hidden name=asset value="{}"><button class=secondary>{}</button></form>"#,
                    esc(a.id.as_str()),
                    c.t("clear")
                );
            }
        }
        if a.kind == AssetKind::Vehicle || a.kind == AssetKind::Wallbox {
            let _ = write!(
                body,
                r#"<form method=post action="/ui/goal" class=row><input type=hidden name=asset value="{}">{} <input type=number name=soc value=80 min=10 max=100>% {} <input type=datetime-local name=by required> <button>{}</button></form>"#,
                esc(a.id.as_str()),
                c.t("target"),
                c.t("by"),
                c.t("add_goal")
            );
        }
        body.push_str("</section>");
    }
    let _ = write!(
        body,
        "<section><h2>{}</h2><table><tr><th>ID</th><th>Driver</th><th>{}</th><th>Model</th></tr>",
        c.t("devices"),
        c.t("status")
    );
    for d in &l.devices {
        let _ = write!(
            body,
            "<tr><td>{}</td><td>{}</td><td class={}>{}</td><td>{} {} {}</td></tr>",
            esc(&d.id),
            esc(&d.driver),
            if d.online { "good" } else { "bad" },
            if d.online {
                c.t("online").to_owned()
            } else {
                format!(
                    "{} {}",
                    c.t("offline"),
                    esc(d.last_error.as_deref().unwrap_or(""))
                )
            },
            esc(&d.description.vendor),
            esc(&d.description.model),
            esc(d.description.serial.as_deref().unwrap_or(""))
        );
    }
    body.push_str("</table></section>");
    page(&c, "devices", c.t("devices"), Some(10), &body)
}

#[derive(Deserialize)]
struct HistoryQuery {
    #[serde(default)]
    days: Option<u32>,
}

async fn history(State(s): State<AppState>, h: HeaderMap, Query(q): Query<HistoryQuery>) -> Response {
    guard!(s, h);
    let c = ctx(&s, &h);
    let now = Timestamp::now();
    let days = q.days.unwrap_or(1).clamp(1, 365);
    let w = Interval::new(
        interval::sub(now, std::time::Duration::from_secs(u64::from(days) * 86_400)),
        now,
    );
    let mut body = String::new();
    let _ = write!(
        body,
        r#"<p><a href="/history?days=1">{}</a> · <a href="/history?days=7">{}</a> · <a href="/history?days=30">30 d</a></p>"#,
        c.t("last_24h"),
        c.t("last_7d")
    );
    let Some(site) = &c.live.site else {
        return page(&c, "history", c.t("history"), None, "");
    };
    let colors = [
        "#eb5757", "#f2c94c", "#27ae60", "#2f80ed", "#9b51e0", "#56ccf2", "#f2994a",
    ];
    let mut series = Vec::new();
    for (i, a) in site
        .assets
        .iter()
        .filter(|a| {
            matches!(
                a.kind,
                AssetKind::Grid
                    | AssetKind::Pv
                    | AssetKind::Battery
                    | AssetKind::Wallbox
                    | AssetKind::HeatPump
            )
        })
        .enumerate()
    {
        let pts = s.store.series(&a.id, Channel::Power, w, 400).unwrap_or_default();
        series.push(Series {
            name: a.name.clone(),
            color: colors[i % colors.len()],
            kind: if a.kind == AssetKind::Pv {
                Kind::Area
            } else {
                Kind::Line
            },
            points: pts
                .into_iter()
                .map(|p| {
                    (
                        p.at,
                        if a.kind == AssetKind::Pv {
                            -p.value
                        } else {
                            p.value
                        },
                    )
                })
                .collect(),
            right: false,
        });
    }
    let chart = Chart {
        width: 900.0,
        height: 320.0,
        from: w.start,
        to: w.end,
        series,
        left_unit: "W",
        right_unit: "",
        marker: None,
        tz: c.tz.clone(),
    };
    let _ = write!(
        body,
        r#"<section class="wide"><h2>{}</h2>{}</section>"#,
        c.t("power"),
        chart.render()
    );
    // Daily grid energy from the 15-minute averages.
    if let Some(g) = site.grid_meter() {
        let dw = Interval::new(
            interval::sub(now, std::time::Duration::from_secs(30 * 86_400)),
            now,
        );
        let rows = s
            .store
            .rollups(&g.id, Channel::Power, 900, dw)
            .unwrap_or_default();
        let mut per_day: std::collections::BTreeMap<jiff::civil::Date, (f64, f64)> = Default::default();
        for (t, avg, ..) in rows {
            let d = t.to_zoned_datetime(c.tz.clone()).date();
            let e = per_day.entry(d).or_default();
            if avg >= 0.0 {
                e.0 += avg * 0.25;
            } else {
                e.1 -= avg * 0.25;
            }
        }
        let to_ts = |d: &jiff::civil::Date| {
            d.to_zoned_datetime(c.tz.clone())
                .map(|z| z.timestamp())
                .unwrap_or(now)
        };
        let chart = Chart {
            width: 900.0,
            height: 220.0,
            from: dw.start,
            to: now,
            series: vec![
                Series {
                    name: c.t("import").into(),
                    color: "#eb5757",
                    kind: Kind::Bars,
                    points: per_day.iter().map(|(d, e)| (to_ts(d), e.0 / 1000.0)).collect(),
                    right: false,
                },
                Series {
                    name: c.t("export").into(),
                    color: "#27ae60",
                    kind: Kind::Bars,
                    points: per_day.iter().map(|(d, e)| (to_ts(d), -e.1 / 1000.0)).collect(),
                    right: false,
                },
            ],
            left_unit: "kWh",
            right_unit: "",
            marker: None,
            tz: c.tz.clone(),
        };
        let _ = write!(
            body,
            r#"<section class="wide"><h2>{}</h2>{}</section>"#,
            c.t("daily_energy"),
            chart.render()
        );
    }
    page(&c, "history", c.t("history"), None, &body)
}

async fn costs(State(s): State<AppState>, h: HeaderMap) -> Response {
    guard!(s, h);
    let c = ctx(&s, &h);
    let l = &c.live;
    let mut body = String::new();
    if let Some(t) = &l.costs_today {
        let _ = write!(
            body,
            "<section><h2>{}</h2><table><tr><td>{}</td><td>{}</td><td>{}</td></tr><tr><td>{}</td><td>{}</td><td>{}</td></tr><tr><td>Fees</td><td></td><td>{}</td></tr><tr><th>{}</th><th></th><th>{}</th></tr></table></section>",
            c.t("today"),
            c.t("import"),
            kwh(t.import.as_wh()),
            money(&c, t.import_cost.amount()),
            c.t("export"),
            kwh(t.export.as_wh()),
            money(&c, -t.export_revenue.amount()),
            money(&c, t.fees.amount()),
            c.t("total"),
            money(&c, t.total.amount())
        );
    }
    if let Some(m) = &l.month {
        let _ = write!(
            body,
            "<section><h2>{}</h2><table><tr><td>{}</td><td>{}</td><td>{}</td></tr><tr><td>{}</td><td>{}</td><td>{}</td></tr><tr><th>{}</th><th>{}</th><th>{}</th></tr></table></section>",
            c.t("this_month"),
            c.t("today"),
            kwh(m.actual.import.as_wh()),
            money(&c, m.actual.total.amount()),
            c.t("projected"),
            kwh(m.remainder.import.as_wh()),
            money(&c, m.remainder.total.amount()),
            c.t("total"),
            kwh(m.import.as_wh()),
            money(&c, m.total.amount())
        );
    }
    if !l.comparisons.is_empty() {
        let base = l.comparisons[0].cost.total.amount();
        let _ = write!(
            body,
            "<section><h2>{}</h2><table><tr><th></th><th>{}</th><th>{}</th><th>{}</th><th>{}</th></tr>",
            c.t("compare_30"),
            c.t("import"),
            c.t("export"),
            c.t("total"),
            c.t("difference")
        );
        for x in &l.comparisons {
            let d = x.cost.total.amount() - base;
            let _ = write!(
                body,
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}{}</td></tr>",
                esc(&i18n::comparison(c.lang, &x.label)),
                kwh(x.cost.import.as_wh()),
                kwh(x.cost.export.as_wh()),
                money(&c, x.cost.total.amount()),
                if d > 0.0 { "+" } else { "" },
                money(&c, d)
            );
        }
        body.push_str("</table></section>");
    }
    let since = Interval::new(
        openhems_units::interval::sub(Timestamp::now(), std::time::Duration::from_secs(90 * 86_400)),
        Timestamp::now(),
    );
    let sessions = s.store.sessions(since).unwrap_or_default();
    if !sessions.is_empty() {
        let _ = write!(
            body,
            "<section><h2>{}</h2><table><tr><th></th><th></th><th>kWh</th><th>{}</th><th>{}</th></tr>",
            c.t("sessions"),
            c.t("own_share"),
            c.t("cost")
        );
        for x in sessions.iter().rev().take(20) {
            let _ = write!(
                body,
                "<tr><td>{}</td><td>{}</td><td>{:.1}</td><td>{:.0} %</td><td>{}</td></tr>",
                x.start.map_or(String::new(), |t| c.time(t)),
                esc(&x
                    .vehicle
                    .as_ref()
                    .map_or_else(|| c.name(&x.charger), |v| c.name(v))),
                x.energy_wh / 1000.0,
                x.own_share() * 100.0,
                money(&c, x.cost)
            );
        }
        body.push_str("</table></section>");
    }
    let inv = s.store.invoices().unwrap_or_default();
    if !inv.is_empty() {
        let _ = write!(
            body,
            "<section><h2>{}</h2><table><tr><th>{}</th><th>{}</th><th>{}</th><th>{}</th></tr>",
            c.t("invoices"),
            c.t("period"),
            c.t("energy"),
            c.t("total"),
            c.t("status")
        );
        for i in inv.iter().rev() {
            let _ = write!(
                body,
                "<tr><td>{} – {}</td><td>{}</td><td>{}</td><td>{:?}</td></tr>",
                c.time(i.period.start),
                c.time(i.period.end),
                i.energy.map_or("–".into(), |e| kwh(e.as_wh())),
                money(&c, i.total.amount()),
                i.status
            );
        }
        body.push_str("</table></section>");
    }
    // Prices chart.
    let now = Timestamp::now();
    let w = Interval::new(
        interval::sub(now, std::time::Duration::from_secs(12 * 3600)),
        interval::add(now, std::time::Duration::from_secs(36 * 3600)),
    );
    let chart = Chart {
        width: 900.0,
        height: 220.0,
        from: w.start,
        to: w.end,
        series: vec![
            Series {
                name: c.t("import").into(),
                color: "#eb5757",
                kind: Kind::Step,
                points: l
                    .import_prices
                    .points()
                    .iter()
                    .map(|p| (p.interval.start, p.price.as_per_kwh() * 100.0))
                    .collect(),
                right: false,
            },
            Series {
                name: c.t("export").into(),
                color: "#27ae60",
                kind: Kind::Step,
                points: l
                    .export_prices
                    .points()
                    .iter()
                    .map(|p| (p.interval.start, p.price.as_per_kwh() * 100.0))
                    .collect(),
                right: false,
            },
        ],
        left_unit: "ct/kWh",
        right_unit: "",
        marker: Some(now),
        tz: c.tz.clone(),
    };
    let _ = write!(
        body,
        r#"<section class="wide"><h2>{}</h2>{}</section>"#,
        c.t("price"),
        chart.render()
    );
    page(&c, "costs", c.t("costs"), Some(60), &body)
}

async fn log(State(s): State<AppState>, h: HeaderMap) -> Response {
    guard!(s, h);
    let c = ctx(&s, &h);
    let now = Timestamp::now();
    let w = Interval::new(
        interval::sub(now, std::time::Duration::from_secs(2 * 86_400)),
        interval::add(now, std::time::Duration::from_secs(60)),
    );
    let mut body = format!(
        "<section><h2>{}</h2><table><tr><th>{}</th><th>{}</th><th>{}</th><th>{}</th><th>{}</th></tr>",
        c.t("decisions"),
        c.t("time"),
        c.t("asset"),
        c.t("value"),
        c.t("reason"),
        c.t("outcome")
    );
    for d in s.store.decisions(w, None, 200).unwrap_or_default() {
        let o = d.outcome.as_ref().map_or("…".to_owned(), |o| match o {
            openhems_model::ApplyOutcome::Applied { .. } => "✓".into(),
            openhems_model::ApplyOutcome::Ignored { detail, .. } => format!("ignored: {detail}"),
            openhems_model::ApplyOutcome::Skipped { detail } => detail.clone(),
            openhems_model::ApplyOutcome::Failed { detail } => format!("failed: {detail}"),
        });
        let _ = write!(
            body,
            "<tr><td>{}</td><td>{}</td><td>{} = {}</td><td>{} ({:?})</td><td>{}</td></tr>",
            c.time(d.at),
            esc(&c.name(&d.command.asset)),
            esc(&d.command.control.to_string()),
            esc(&d.command.value.to_string()),
            esc(&d.command.reason.to_string()),
            d.command.origin,
            esc(&o)
        );
    }
    body.push_str("</table></section>");
    let _ = write!(body, "<section><h2>{}</h2><table>", c.t("events"));
    for e in s.store.events(w, 200).unwrap_or_default() {
        let v = serde_json::to_value(&e.kind).unwrap_or_default();
        let kind = v.get("type").and_then(|x| x.as_str()).unwrap_or("").to_owned();
        let _ = write!(
            body,
            "<tr class={:?}><td>{}</td><td>{}</td><td>{}</td></tr>",
            e.severity,
            c.time(e.at),
            esc(&kind),
            esc(&v.to_string())
        );
    }
    body.push_str("</table></section>");
    page(&c, "log", c.t("log"), Some(30), &body)
}

async fn grid(State(s): State<AppState>, h: HeaderMap) -> Response {
    guard!(s, h);
    let c = ctx(&s, &h);
    let l = &c.live;
    let mut body = format!("<section><h2>{}</h2>", c.t("status"));
    let _ = write!(
        body,
        "<p>{:?} · {}</p>",
        l.state.control_state,
        l.grid_phase.as_deref().unwrap_or("–")
    );
    if l.state.grid_limits.is_empty() {
        let _ = write!(body, "<p class=good>{}</p>", c.t("no_limit"));
    }
    for lim in &l.state.grid_limits {
        let _ = write!(
            body,
            "<p class=warn>{:?}: {} · {:?} · {}{}</p>",
            lim.direction,
            w(lim.power.w()),
            lim.source,
            c.time(lim.since),
            lim.until.map_or(String::new(), |u| format!(" – {}", c.time(u)))
        );
    }
    let _ = write!(
        body,
        r#"<h3>{}</h3><form method=post action="/ui/grid-test" class=row><input type=number name=watts value=4200 step=100> W <input type=number name=minutes value=15 min=1 max=120> {} <button>{}</button></form>
<form method=post action="/ui/grid-test"><input type=hidden name=watts value=""><input type=hidden name=minutes value=1><button class=secondary>{}</button></form></section>"#,
        c.t("test_limit"),
        c.t("minutes"),
        c.t("set"),
        c.t("release")
    );
    if let Some(e) = &l.eebus {
        let _ = write!(
            body,
            "<section><h2>EEBUS</h2><p>SKI <code>{}</code> · port {} · LPC {}{}{}</p>",
            esc(&e.ski),
            e.port.map_or("–".into(), |p| p.to_string()),
            esc(e.lpc_state.as_deref().unwrap_or("–")),
            e.lpc_limit_w.map_or(String::new(), |w2| format!(" · {}", w(w2))),
            e.lpp_state.as_deref().map_or(String::new(), |s| format!(
                " · LPP {}{}",
                esc(s),
                e.lpp_limit_w.map_or(String::new(), |w2| format!(" · {}", w(w2)))
            ))
        );
        for (ski, connected, power) in &e.peers {
            let _ = write!(
                body,
                "<p>{} · {}{}</p>",
                esc(ski),
                if *connected { c.t("online") } else { c.t("offline") },
                power.map_or(String::new(), |p| format!(" · {}", w(p)))
            );
        }
        for ski in &e.pending {
            let _ = write!(
                body,
                r#"<form method=post action="/ui/eebus-approve" class=row><code>{}</code> <input type=hidden name=ski value="{}"><button>Trust</button></form>"#,
                esc(ski),
                esc(ski)
            );
        }
        body.push_str("</section>");
    }
    let now = Timestamp::now();
    let w365 = Interval::new(
        interval::sub(now, std::time::Duration::from_secs(365 * 86_400)),
        interval::add(now, std::time::Duration::from_secs(60)),
    );
    let records: Vec<openhems_grid::Record> = s.store.compliance(w365).unwrap_or_default();
    let _ = write!(
        body,
        r#"<section><h2>{}</h2><p><a href="/api/compliance.csv">{}</a></p><table>"#,
        c.t("compliance"),
        c.t("download_csv")
    );
    for r in records.iter().rev().take(200) {
        let ev = serde_json::to_value(&r.event)
            .ok()
            .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(str::to_owned))
            .unwrap_or_default();
        let _ = write!(
            body,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            c.time(r.at),
            esc(&ev),
            r.limit.map_or("–".into(), |p| w(p.w())),
            r.measured.map_or("–".into(), |p| w(p.w()))
        );
    }
    body.push_str("</table></section>");
    page(&c, "grid_operator", c.t("grid_operator"), Some(10), &body)
}

#[derive(Deserialize)]
struct Msg {
    #[serde(default)]
    ok: Option<String>,
    #[serde(default)]
    err: Option<String>,
}

async fn settings(State(s): State<AppState>, h: HeaderMap, Query(m): Query<Msg>) -> Response {
    guard!(s, h);
    let c = ctx(&s, &h);
    let cfg = s.config.read().await.clone();
    let mut body = String::new();
    if m.ok.is_some() {
        let _ = write!(body, "<p class=good>{}</p>", c.t("saved"));
    }
    if let Some(e) = m.err {
        let _ = write!(body, "<p class=bad>{}: {}</p>", c.t("error"), esc(&e));
    }
    let _ = write!(
        body,
        r#"<section class="wide"><p class=muted>{}</p><form method=post action="/ui/config"><textarea name=toml rows=40 spellcheck=false>{}</textarea><button>{}</button></form></section>"#,
        c.t("config_note"),
        esc(&cfg),
        c.t("save")
    );
    page(&c, "settings", c.t("settings"), None, &body)
}

async fn login_page(State(s): State<AppState>, h: HeaderMap) -> Response {
    let c = ctx(&s, &h);
    let body = format!(
        r#"<section class="login"><form method=post action="/login"><label>{}<input name=name autocomplete=username required></label><label>{}<input type=password name=password autocomplete=current-password required></label><button>{}</button></form></section>"#,
        c.t("name"),
        c.t("password"),
        c.t("login")
    );
    page(&c, "", c.t("login"), None, &body)
}

#[derive(Deserialize)]
struct LoginForm {
    name: String,
    password: String,
}

async fn login(State(s): State<AppState>, Form(f): Form<LoginForm>) -> Response {
    match s.auth.login(&f.name, &f.password) {
        Some(sid) => (
            [(
                header::SET_COOKIE,
                format!(
                    "{}={sid}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
                    openhems_api::COOKIE,
                    30 * 86_400
                ),
            )],
            Redirect::to("/"),
        )
            .into_response(),
        None => Redirect::to("/login").into_response(),
    }
}

async fn logout(State(s): State<AppState>, h: HeaderMap) -> Response {
    if let Some(sid) = h
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| {
            c.trim()
                .strip_prefix(&format!("{}=", openhems_api::COOKIE))
                .map(str::to_owned)
        })
    {
        s.auth.logout(&sid);
    }
    (
        [(
            header::SET_COOKIE,
            format!("{}=; Path=/; Max-Age=0", openhems_api::COOKIE),
        )],
        Redirect::to("/login"),
    )
        .into_response()
}

fn needs(s: &AppState, h: &HeaderMap, role: openhems_api::auth::Role) -> Result<(), Response> {
    match authed(s, h) {
        Some(p) if p.role >= role => Ok(()),
        Some(_) => Err((StatusCode::FORBIDDEN, "insufficient role").into_response()),
        None => Err(Redirect::to("/login").into_response()),
    }
}

fn back(h: &HeaderMap, fallback: &str) -> Response {
    let to = h
        .get(header::REFERER)
        .and_then(|v| v.to_str().ok())
        .and_then(|r| {
            r.find("://")
                .and_then(|i| r[i + 3..].find('/').map(|j| r[i + 3 + j..].to_owned()))
        })
        .unwrap_or_else(|| fallback.to_owned());
    Redirect::to(&to).into_response()
}

#[derive(Deserialize)]
struct ModeForm {
    asset: String,
    mode: String,
    #[serde(default)]
    hours: Option<f64>,
}

async fn set_mode(State(s): State<AppState>, h: HeaderMap, Form(f): Form<ModeForm>) -> Response {
    if let Err(r) = needs(&s, &h, openhems_api::auth::Role::Operator) {
        return r;
    }
    if let Some(mode) = parse_mode(&f.mode) {
        let _ = dispatch(
            &s,
            Action::SetMode {
                asset: AssetId::new(f.asset),
                mode,
            },
        )
        .await;
    }
    back(&h, "/devices")
}

async fn set_override(State(s): State<AppState>, h: HeaderMap, Form(f): Form<ModeForm>) -> Response {
    if let Err(r) = needs(&s, &h, openhems_api::auth::Role::Operator) {
        return r;
    }
    if let Some(mode) = parse_mode(&f.mode) {
        let secs = (f.hours.unwrap_or(2.0).clamp(0.25, 48.0) * 3600.0) as u64;
        let until = interval::add(Timestamp::now(), std::time::Duration::from_secs(secs));
        let _ = dispatch(
            &s,
            Action::SetOverride(Override {
                asset: AssetId::new(f.asset),
                mode,
                until: Some(until),
                temperature: None,
            }),
        )
        .await;
    }
    back(&h, "/devices")
}

#[derive(Deserialize)]
struct AssetForm {
    asset: String,
}

async fn clear_override(State(s): State<AppState>, h: HeaderMap, Form(f): Form<AssetForm>) -> Response {
    if let Err(r) = needs(&s, &h, openhems_api::auth::Role::Operator) {
        return r;
    }
    let _ = dispatch(
        &s,
        Action::ClearOverride {
            asset: AssetId::new(f.asset),
        },
    )
    .await;
    back(&h, "/devices")
}

#[derive(Deserialize)]
struct GoalForm {
    asset: String,
    soc: f64,
    /// `YYYY-MM-DDTHH:MM` in the site's time zone.
    by: String,
}

async fn add_goal(State(s): State<AppState>, h: HeaderMap, Form(f): Form<GoalForm>) -> Response {
    if let Err(r) = needs(&s, &h, openhems_api::auth::Role::Operator) {
        return r;
    }
    let c = ctx(&s, &h);
    let by = jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M", &f.by)
        .ok()
        .and_then(|d| d.to_zoned_datetime(c.tz.clone()).ok())
        .map(|z| z.timestamp());
    if let Some(by) = by {
        let g = Goal {
            id: format!("{}-{}", f.asset, by.as_second()),
            asset: AssetId::new(f.asset),
            target: Target::Soc {
                soc: Soc::percent(f.soc.clamp(1.0, 100.0)),
            },
            not_before: None,
            by,
            strictness: Strictness::Required,
            max_price: None,
        };
        let _ = dispatch(&s, Action::SetGoal(g)).await;
    }
    back(&h, "/devices")
}

#[derive(Deserialize)]
struct IdForm {
    id: String,
}

async fn delete_goal(State(s): State<AppState>, h: HeaderMap, Form(f): Form<IdForm>) -> Response {
    if let Err(r) = needs(&s, &h, openhems_api::auth::Role::Operator) {
        return r;
    }
    let _ = dispatch(&s, Action::DeleteGoal { id: f.id }).await;
    back(&h, "/")
}

async fn replan(State(s): State<AppState>, h: HeaderMap) -> Response {
    if let Err(r) = needs(&s, &h, openhems_api::auth::Role::Operator) {
        return r;
    }
    let _ = dispatch(&s, Action::Replan).await;
    back(&h, "/plan")
}

#[derive(Deserialize)]
struct ConfigForm {
    toml: String,
}

async fn save_config(State(s): State<AppState>, h: HeaderMap, Form(f): Form<ConfigForm>) -> Response {
    if let Err(r) = needs(&s, &h, openhems_api::auth::Role::Admin) {
        return r;
    }
    match dispatch(
        &s,
        Action::ApplyConfig {
            toml: f.toml.replace("\r\n", "\n"),
        },
    )
    .await
    {
        Ok(()) => Redirect::to("/settings?ok=1").into_response(),
        Err(e) => {
            let q: String = e.chars().take(500).collect();
            let enc: String = q
                .bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect();
            Redirect::to(&format!("/settings?err={enc}")).into_response()
        }
    }
}

#[derive(Deserialize)]
struct GridTestForm {
    #[serde(default)]
    watts: String,
    minutes: u32,
}

async fn grid_test(State(s): State<AppState>, h: HeaderMap, Form(f): Form<GridTestForm>) -> Response {
    if let Err(r) = needs(&s, &h, openhems_api::auth::Role::Operator) {
        return r;
    }
    let watts = f.watts.trim().parse::<f64>().ok();
    let _ = dispatch(
        &s,
        Action::TestGridLimit {
            watts,
            minutes: f.minutes.clamp(1, 120),
        },
    )
    .await;
    back(&h, "/grid")
}

#[derive(Deserialize)]
struct SkiForm {
    ski: String,
}

async fn eebus_approve(State(s): State<AppState>, h: HeaderMap, Form(f): Form<SkiForm>) -> Response {
    if let Err(r) = needs(&s, &h, openhems_api::auth::Role::Admin) {
        return r;
    }
    let _ = dispatch(&s, Action::EebusApprove { ski: f.ski }).await;
    back(&h, "/grid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_roundtrip() {
        for kind in [
            AssetKind::Wallbox,
            AssetKind::Battery,
            AssetKind::HeatPump,
            AssetKind::Load,
        ] {
            for (v, _) in mode_options(kind, Lang::En) {
                let m = parse_mode(v).unwrap_or_else(|| panic!("{v}"));
                assert_eq!(mode_value(&m), v);
            }
        }
    }
}
