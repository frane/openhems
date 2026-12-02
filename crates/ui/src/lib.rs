//! The sign-in page, the app icon and the web manifest, plus the texts of every language
//! (`i18n`). The app itself is `openhems-app`.

use std::fmt::Write;

use axum::Router;
use axum::extract::{Form, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use openhems_api::AppState;
use serde::Deserialize;

pub mod i18n;

use i18n::{Lang, t};

const CSS: &str = include_str!("app.css");
const ICON: &str = include_str!("icon.svg");
const MANIFEST: &str = r##"{"name":"openHEMS","short_name":"openHEMS","start_url":"/","display":"standalone","background_color":"#FAF7EF","theme_color":"#FAF7EF","icons":[{"src":"/icon.svg","sizes":"any","type":"image/svg+xml"},{"src":"/app/icon-192.png","sizes":"192x192","type":"image/png"},{"src":"/app/icon-512.png","sizes":"512x512","type":"image/png"}]}"##;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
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
    open: bool,
}

impl Ctx {
    fn t(&self, k: &str) -> &'static str {
        t(self.lang, k)
    }
}

fn ctx(s: &AppState, h: &HeaderMap) -> Ctx {
    Ctx {
        lang: Lang::from_request(
            h.get(header::COOKIE).and_then(|v| v.to_str().ok()),
            h.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()),
        ),
        open: s.auth.is_open(),
    }
}

fn page(c: &Ctx, title: &str, refresh: Option<u32>, body: &str) -> Response {
    let mut h = String::with_capacity(body.len() + 2000);
    let _ = write!(
        h,
        r##"<!doctype html><html lang="{}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{} · openHEMS</title><link rel="stylesheet" href="/app.css"><link rel="manifest" href="/manifest.webmanifest">
<link rel="icon" href="/icon.svg"><meta name="theme-color" content="#0f1720">{}</head><body><header><a class="brand" href="/">openHEMS</a>"##,
        c.lang.code(),
        esc(title),
        refresh.map_or(String::new(), |r| format!(
            r#"<meta http-equiv="refresh" content="{r}">"#
        ))
    );
    h.push_str("</header><main>");
    if c.open {
        let _ = write!(h, r#"<p class="notice">{}</p>"#, c.t("open_mode"));
    }
    h.push_str(body);
    h.push_str("</main></body></html>");
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], h).into_response()
}

async fn login_page(State(s): State<AppState>, h: HeaderMap) -> Response {
    let c = ctx(&s, &h);
    let body = format!(
        r#"<section class="login"><form method=post action="/login"><label>{}<input name=name autocomplete=username required></label><label>{}<input type=password name=password autocomplete=current-password required></label><button>{}</button></form></section>"#,
        c.t("name"),
        c.t("password"),
        c.t("login")
    );
    page(&c, c.t("login"), None, &body)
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
