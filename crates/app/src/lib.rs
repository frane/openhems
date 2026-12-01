//! The OpenHEMS app.
//!
//! The interface is written as Dioxus components in Rust. In the browser it runs as a live
//! view: the components run in this process and the page receives DOM updates over a
//! WebSocket, so there is no client bundle to build and every view is always current.
//! The same components compile for Dioxus desktop and mobile, where [`backend`] talks to
//! the HTTP API instead of the in-process state.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Query, State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use openhems_api::AppState;
use openhems_ui::i18n::Lang;

pub mod backend;
pub mod fmt;
pub mod icons;
pub mod text;
pub mod views;

const CSS: &str = include_str!("../assets/app.css");
/// Mona Sans (SIL Open Font License 1.1, see `assets/fonts/OFL.txt`), variable in width and
/// weight.
const FONT_LATIN: &[u8] = include_bytes!("../assets/fonts/mona-latin.woff2");
const FONT_LATIN_EXT: &[u8] = include_bytes!("../assets/fonts/mona-latin-ext.woff2");
/// The openHEMS mark (CI 1.0): eight bars on ultramarine, as app icons.
const ICON_180: &[u8] = include_bytes!("../assets/brand/openHEMS-icon-180.png");
const ICON_192: &[u8] = include_bytes!("../assets/brand/openHEMS-icon-192.png");
const ICON_512: &[u8] = include_bytes!("../assets/brand/openHEMS-icon-512.png");
/// The wordmark, shown in the side rail.
pub const WORDMARK: &str = include_str!("../assets/brand/openHEMS-primary.svg");

fn png(bytes: &'static [u8]) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        bytes,
    )
}

fn font(bytes: &'static [u8]) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "font/woff2"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        bytes,
    )
}

#[derive(Clone)]
struct Server {
    state: AppState,
    pool: Arc<dioxus_liveview::LiveViewPool>,
}

/// Routes of the app: the page at `/`, its live connection and assets under `/app/`.
pub fn router(state: AppState) -> Router {
    let s = Server {
        state,
        pool: Arc::new(dioxus_liveview::LiveViewPool::new()),
    };
    Router::new()
        .route("/", get(page))
        .route("/app/live", get(live))
        .route(
            "/app/app.css",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "text/css"),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    CSS,
                )
            }),
        )
        .route("/app/fonts/mona-latin.woff2", get(|| async { font(FONT_LATIN) }))
        .route(
            "/app/fonts/mona-latin-ext.woff2",
            get(|| async { font(FONT_LATIN_EXT) }),
        )
        .route("/apple-touch-icon.png", get(|| async { png(ICON_180) }))
        .route("/app/icon-192.png", get(|| async { png(ICON_192) }))
        .route("/app/icon-512.png", get(|| async { png(ICON_512) }))
        .with_state(s)
}

fn lang(h: &HeaderMap) -> Lang {
    Lang::from_request(
        h.get(header::COOKIE).and_then(|v| v.to_str().ok()),
        h.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()),
    )
}

async fn page(State(s): State<Server>, h: HeaderMap) -> Response {
    if openhems_api::principal(&s.state, &h).is_none() {
        return Redirect::to("/login").into_response();
    }
    let l = lang(&h);
    let glue = dioxus_liveview::interpreter_glue(&format!("/app/live?lang={}", l.code()));
    Html(format!(
        r##"<!doctype html>
<html lang="{lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="theme-color" content="#faf7ef">
<link rel="preload" href="/app/fonts/mona-latin.woff2" as="font" type="font/woff2" crossorigin>
<title>openHEMS</title>
<link rel="icon" href="/icon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="/apple-touch-icon.png">
<link rel="manifest" href="/manifest.webmanifest">
<link rel="stylesheet" href="/app/app.css">
</head>
<body>
<div id="main"></div>
{glue}
</body>
</html>"##,
        lang = l.code(),
    ))
    .into_response()
}

#[derive(serde::Deserialize)]
struct LiveQuery {
    #[serde(default)]
    lang: Option<String>,
}

async fn live(
    State(s): State<Server>,
    h: HeaderMap,
    Query(q): Query<LiveQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(who) = openhems_api::principal(&s.state, &h) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let lang = match q.lang.as_deref() {
        Some(c) => Lang::from_code(c).unwrap_or(Lang::En),
        None => lang(&h),
    };
    let props = views::AppProps {
        backend: backend::Backend::local(s.state.clone(), who.role),
        lang: text::Locale(lang),
    };
    let pool = s.pool.clone();
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = pool
            .launch_with_props(dioxus_liveview::axum_socket(socket), views::App, props)
            .await
        {
            tracing::debug!("app connection ended: {e:?}");
        }
    })
}
