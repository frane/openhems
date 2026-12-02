//! Screens of the app.

use std::sync::Arc;
use std::time::Duration;

use dioxus::prelude::*;
use jiff::Timestamp;
use openhems_api::Live;
use openhems_api::views::Overview;
use openhems_control::{BatteryMode, ChargeMode, HeatMode, LoadMode, Mode};
use openhems_model::{AssetId, AssetKind};

use crate::backend::Backend;
use crate::icons::Icon;
use crate::text::Locale;

pub mod activity;
pub mod devices;
pub mod home;
pub mod house;
pub mod plan;
pub mod scene;
pub mod settings;
pub mod setup;
pub mod stats;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Devices,
    Stats,
    Plan,
    Activity,
    Settings,
}

impl Page {
    const ALL: [Page; 6] = [
        Page::Home,
        Page::Devices,
        Page::Stats,
        Page::Plan,
        Page::Activity,
        Page::Settings,
    ];

    fn slug(self) -> &'static str {
        match self {
            Page::Home => "",
            Page::Devices => "devices",
            Page::Stats => "stats",
            Page::Plan => "plan",
            Page::Activity => "activity",
            Page::Settings => "settings",
        }
    }

    fn from_hash(h: &str) -> Page {
        let h = h.trim_start_matches('#').trim_start_matches('/');
        Page::ALL
            .into_iter()
            .find(|p| p.slug() == h)
            .unwrap_or(Page::Home)
    }

    fn icon(self) -> &'static str {
        match self {
            Page::Home => "home",
            Page::Devices => "plug",
            Page::Stats => "chart",
            Page::Plan => "plan",
            Page::Activity => "activity",
            Page::Settings => "settings",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Page::Home => "nav_home",
            Page::Devices => "nav_devices",
            Page::Stats => "nav_stats",
            Page::Plan => "nav_plan",
            Page::Activity => "nav_activity",
            Page::Settings => "nav_settings",
        }
    }
}

/// Shared state of one app session.
#[derive(Clone, Copy)]
pub struct Ctx {
    pub l: Locale,
    pub page: Signal<Page>,
    pub expert: Signal<bool>,
    pub toast: Signal<Option<String>>,
    pub live: Signal<Arc<Live>>,
    pub ov: Signal<Overview>,
}

impl Ctx {
    pub fn now(&self) -> Timestamp {
        self.live.read().at.unwrap_or_else(Timestamp::now)
    }

    pub fn tz(&self) -> jiff::tz::TimeZone {
        crate::fmt::tz(
            self.live
                .read()
                .site
                .as_ref()
                .map_or("UTC", |s| s.timezone.as_str()),
        )
    }

    pub fn currency(&self) -> String {
        self.live
            .read()
            .site
            .as_ref()
            .map_or_else(|| "EUR".into(), |s| s.currency.clone())
    }

    pub fn say(mut self, msg: impl Into<String>) {
        self.toast.set(Some(msg.into()));
        spawn(async move {
            tokio::time::sleep(Duration::from_millis(2600)).await;
            self.toast.set(None);
        });
    }

    pub fn asset_name(&self, id: &AssetId) -> String {
        self.live
            .read()
            .site
            .as_ref()
            .and_then(|s| s.asset(id))
            .map_or_else(|| id.to_string(), |a| a.name.clone())
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct AppProps {
    pub backend: Backend,
    pub lang: Locale,
}

#[allow(non_snake_case)]
pub fn App(props: AppProps) -> Element {
    let be = use_context_provider(|| props.backend.clone());
    let expert0 = be.setting("expert").as_deref() == Some("true");
    let live0 = be.live().borrow().clone();
    let ctx = use_context_provider(|| Ctx {
        l: props.lang,
        page: Signal::new(Page::Home),
        expert: Signal::new(expert0),
        toast: Signal::new(None),
        live: Signal::new(live0),
        ov: Signal::new(Overview::default()),
    });
    // Live data: the overview follows every cycle (at most once a second).
    let be2 = be.clone();
    use_future(move || {
        let be = be2.clone();
        let mut live = ctx.live;
        let mut ov = ctx.ov;
        async move {
            let mut rx = be.live();
            loop {
                let l = rx.borrow_and_update().clone();
                let o = be.overview(l.clone()).await;
                live.set(l);
                ov.set(o);
                tokio::time::sleep(Duration::from_millis(1000)).await;
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }
    });
    // The page in the address (#/stats), for reloads and bookmarks.
    use_future(move || {
        let mut page = ctx.page;
        async move {
            if let Ok(v) = document::eval("return window.location.hash || '';").await
                && let Some(h) = v.as_str()
            {
                page.set(Page::from_hash(h));
            }
        }
    });
    // First start: the setup wizard until it is finished (admins only).
    let mut setup = use_signal(|| false);
    let be3 = be.clone();
    use_future(move || {
        let be = be3.clone();
        async move {
            if be.is_admin() && be.get("setup.done").await == serde_json::json!(false) {
                setup.set(true);
            }
        }
    });
    let cur = *ctx.page.read();
    let l = ctx.l;
    rsx! {
        div { class: "shell",
            Rail {}
            setup::RestartNotice {}
            main { class: "content",
                if openhems_api::demo_mode() {
                    DemoBar {}
                }
                if *setup.read() {
                    setup::Wizard { on_done: move |_| setup.set(false) }
                } else {
                match cur {
                    Page::Home => rsx! { home::Home {} },
                    Page::Devices => rsx! { devices::Devices {} },
                    Page::Stats => rsx! { stats::StatsPage {} },
                    Page::Plan => rsx! { plan::PlanPage {} },
                    Page::Activity => rsx! { activity::ActivityPage {} },
                    Page::Settings => rsx! { settings::SettingsPage {} },
                }
                }
            }
            nav { class: "tabbar",
                for p in [Page::Home, Page::Devices, Page::Stats, Page::Activity, Page::Settings] {
                    button {
                        class: if cur == p { "on" } else { "" },
                        onclick: move |_| go(ctx, p),
                        Icon { name: p.icon() }
                        span { "{l.t(p.label())}" }
                    }
                }
            }
            if let Some(t) = ctx.toast.read().clone() {
                div { class: "toast", "{t}" }
            }
        }
    }
}

pub fn go(ctx: Ctx, p: Page) {
    let mut page = ctx.page;
    page.set(p);
    let js = format!(
        "history.replaceState(null, '', '#/{}'); window.scrollTo({{top: 0, behavior: 'smooth'}});",
        p.slug()
    );
    let _ = document::eval(&js);
}

#[component]
fn Rail() -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let cur = *ctx.page.read();
    let l = ctx.l;
    let expert = *ctx.expert.read();
    let name = ctx.ov.read().site_name.clone();
    rsx! {
        aside { class: "rail",
            div { class: "brand",
                div { class: "wordmark", dangerous_inner_html: crate::WORDMARK }
                div { class: "faint", style: "font-size:12px;font-weight:500", "{name}" }
            }
            for p in Page::ALL {
                button {
                    class: if cur == p { "nav-item on" } else { "nav-item" },
                    onclick: move |_| go(ctx, p),
                    Icon { name: p.icon() }
                    "{l.t(p.label())}"
                }
            }
            div { class: "rail-foot",
                div {
                    class: "pill-toggle",
                    onclick: move |_| {
                        let mut e = ctx.expert;
                        let v = !*e.read();
                        e.set(v);
                        let _ = be.set_setting("expert", if v { "true" } else { "false" });
                    },
                    div { class: if expert { "switch on" } else { "switch" } }
                    span { "{l.t(\"expert_mode\")}" }
                }
                a { href: "/classic", class: "faint", style: "text-decoration:none", "{l.t(\"classic_view\")}" }
                span { "v{be.version()}" }
            }
        }
    }
}

/// Mode choices for an asset: (label key, mode), simple ones first; experts see all.
pub fn mode_choices(kind: AssetKind, expert: bool) -> Vec<(&'static str, Mode)> {
    let mut v: Vec<(&'static str, Mode)> = match kind {
        AssetKind::Wallbox | AssetKind::Vehicle => vec![
            ("m_plan", Mode::Charge(ChargeMode::Plan)),
            ("m_solar", Mode::Charge(ChargeMode::Solar)),
            ("m_now", Mode::Charge(ChargeMode::Now)),
        ],
        AssetKind::Battery => vec![
            ("m_auto", Mode::Battery(BatteryMode::Auto)),
            ("m_hold", Mode::Battery(BatteryMode::Hold)),
        ],
        AssetKind::HeatPump | AssetKind::HeatingRod => vec![
            ("m_auto", Mode::Heat(HeatMode::Auto)),
            ("m_surplus", Mode::Heat(HeatMode::SurplusOnly)),
            ("m_hotwater", Mode::Heat(HeatMode::BoostHotWater)),
        ],
        AssetKind::Load | AssetKind::Appliance => vec![
            ("m_auto", Mode::Load(LoadMode::Auto)),
            ("m_on", Mode::Load(LoadMode::On)),
            ("m_off", Mode::Load(LoadMode::Off)),
        ],
        _ => vec![],
    };
    if expert {
        match kind {
            AssetKind::Wallbox | AssetKind::Vehicle => {
                v.push(("m_minsolar", Mode::Charge(ChargeMode::MinSolar)));
                v.push(("m_boost", Mode::Charge(ChargeMode::Boost)));
                v.push(("m_off", Mode::Charge(ChargeMode::Off)));
            }
            AssetKind::Battery => v.push(("m_self", Mode::Battery(BatteryMode::SelfConsumption))),
            AssetKind::HeatPump | AssetKind::HeatingRod => {
                v.push(("m_device", Mode::Heat(HeatMode::Device)));
                v.push(("m_off", Mode::Heat(HeatMode::Off)));
            }
            AssetKind::Load | AssetKind::Appliance => v.push(("m_surplus", Mode::Load(LoadMode::Surplus))),
            _ => {}
        }
        if !v.is_empty() {
            v.push(("m_manual", Mode::Manual));
        }
    }
    v
}

/// The mode in force, or the kind's default.
pub fn current_mode(live: &Live, id: &AssetId, kind: AssetKind, now: Timestamp) -> Mode {
    if let Some((m, _)) = live.modes.of(id, now) {
        return m;
    }
    match kind {
        AssetKind::Wallbox | AssetKind::Vehicle => Mode::Charge(live.modes.charge(id, now)),
        AssetKind::Battery => Mode::Battery(live.modes.battery(id, now)),
        AssetKind::HeatPump | AssetKind::HeatingRod => Mode::Heat(live.modes.heat(id, now)),
        _ => Mode::Load(live.modes.load(id, now)),
    }
}

/// Segmented mode switch for one asset.
#[component]
pub fn ModeSwitch(id: AssetId, kind: AssetKind) -> Element {
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let expert = *ctx.expert.read();
    let choices = mode_choices(kind, expert);
    if choices.is_empty() {
        return rsx! {};
    }
    let live_mode = current_mode(&ctx.live.read(), &id, kind, ctx.now());
    // Show the choice right away; the live state confirms it a moment later.
    // A pending choice counts for a few seconds at most, so a later change elsewhere wins.
    let mut pending = use_signal(|| None::<(Mode, std::time::Instant)>);
    let cur = match *pending.read() {
        Some((p, at)) if at.elapsed() < Duration::from_secs(5) => p,
        _ => live_mode,
    };
    let can = be.can_operate();
    rsx! {
        div { class: "seg", role: "tablist",
            for (key, mode) in choices {
                button {
                    class: if same_mode(&cur, &mode) { "on" } else { "" },
                    disabled: !can,
                    onclick: {
                        let be = be.clone();
                        let id = id.clone();
                        move |_| {
                            let be = be.clone();
                            let id = id.clone();
                            pending.set(Some((mode, std::time::Instant::now())));
                            spawn(async move {
                                match be.set_mode(id, mode).await {
                                    Ok(()) => ctx.say(l.t("mode_set")),
                                    Err(e) => {
                                        pending.set(None);
                                        ctx.say(e)
                                    }
                                }
                            });
                        }
                    },
                    "{l.t(key)}"
                }
            }
        }
    }
}

fn same_mode(a: &Mode, b: &Mode) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
        && match (a, b) {
            (Mode::Battery(x), Mode::Battery(y)) => std::mem::discriminant(x) == std::mem::discriminant(y),
            (Mode::Heat(x), Mode::Heat(y)) => std::mem::discriminant(x) == std::mem::discriminant(y),
            _ => a == b,
        }
}

/// A progress ring (0–1) with a centred label.
#[component]
pub fn Ring(value: f64, color: String, label: String) -> Element {
    let r = 42.0_f64;
    let c = 2.0 * std::f64::consts::PI * r;
    let off = c * (1.0 - value.clamp(0.0, 1.0));
    rsx! {
        svg { class: "ring-svg", view_box: "0 0 104 104",
            circle { class: "bg", cx: "52", cy: "52", r: "{r}" }
            circle { class: "fg", cx: "52", cy: "52", r: "{r}", stroke: "{color}",
                "stroke-dasharray": "{c}", "stroke-dashoffset": "{off}" }
            text { x: "52", y: "59", "text-anchor": "middle", "{label}" }
        }
    }
}

/// The public demo: what it is, what a visitor can make happen, and a fresh start.
#[component]
fn DemoBar() -> Element {
    use openhems_api::Scenario;
    let ctx = use_context::<Ctx>();
    let be = use_context::<Backend>();
    let l = ctx.l;
    let choices = [
        ("demo_clouds", "demo_clouds_done", Scenario::Clouds),
        ("demo_sun", "demo_sun_done", Scenario::Sun),
        ("demo_spike", "demo_spike_done", Scenario::PriceSpike),
        ("demo_hp_down", "demo_hp_down_done", Scenario::HeatPumpDown),
    ];
    rsx! {
        div { class: "demo-bar",
            span { "{l.t(\"demo_banner\")}" }
            div { class: "demo-try",
                span { "{l.t(\"demo_try\")}" }
                for (label, done, sc) in choices {
                    button {
                        onclick: {
                            let be = be.clone();
                            move |_| {
                                let be = be.clone();
                                spawn(async move {
                                    match be.demo(sc).await {
                                        Ok(()) => ctx.say(l.t(done)),
                                        Err(e) => ctx.say(e),
                                    }
                                });
                            }
                        },
                        "{l.t(label)}"
                    }
                }
            }
            a { href: "/_demo/reset", "{l.t(\"demo_reset\")}" }
        }
    }
}
