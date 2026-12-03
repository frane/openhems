//! HTTP for cloud APIs and data sources.
//!
//! Everything that talks HTTP goes through the [`Http`] trait, so tests run against
//! [`ScriptedHttp`] and never touch the network.

pub mod redact;

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use serde::de::DeserializeOwned;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
    /// Return redirects as they are instead of following them (sign-in flows that read
    /// the `Location` of each step).
    pub manual_redirects: bool,
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(30),
            manual_redirects: false,
        }
    }

    pub fn patch(url: impl Into<String>) -> Self {
        Self {
            method: Method::Patch,
            ..Self::get(url)
        }
    }

    pub fn delete(url: impl Into<String>) -> Self {
        Self {
            method: Method::Delete,
            ..Self::get(url)
        }
    }

    /// Do not follow redirects.
    pub fn no_redirect(mut self) -> Self {
        self.manual_redirects = true;
        self
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self {
            method: Method::Post,
            ..Self::get(url)
        }
    }

    pub fn put(url: impl Into<String>) -> Self {
        Self {
            method: Method::Put,
            ..Self::get(url)
        }
    }

    pub fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    pub fn bearer(self, token: &str) -> Self {
        self.header("Authorization", format!("Bearer {token}"))
    }

    pub fn basic(self, user: &str, password: &str) -> Self {
        let b = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        self.header("Authorization", format!("Basic {b}"))
    }

    pub fn json(mut self, v: &impl serde::Serialize) -> Self {
        self.body = Some(serde_json::to_vec(v).expect("serialisable"));
        self.header("Content-Type", "application/json")
    }

    pub fn form(mut self, pairs: &[(&str, &str)]) -> Self {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        self.body = Some(body.into_bytes());
        self.header("Content-Type", "application/x-www-form-urlencoded")
    }

    pub fn query(mut self, pairs: &[(&str, &str)]) -> Self {
        let mut u = url::Url::parse(&self.url).expect("valid url");
        u.query_pairs_mut().extend_pairs(pairs);
        self.url = u.into();
        self
    }

    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn status(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Fails on non-2xx and parses JSON.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, Error> {
        self.check()?;
        serde_json::from_slice(&self.body).map_err(|e| Error::Decode(e.to_string()))
    }

    pub fn check(&self) -> Result<&Self, Error> {
        match self.status {
            200..=299 => Ok(self),
            401 | 403 => Err(Error::Auth(self.status, truncate(&self.text()))),
            429 => Err(Error::RateLimited(
                self.header("retry-after").and_then(|s| s.parse().ok()),
            )),
            s => Err(Error::Status(s, truncate(&self.text()))),
        }
    }
}

fn truncate(s: &str) -> String {
    s.chars().take(300).collect()
}

#[derive(Debug, thiserror::Error, Clone, PartialEq)]
pub enum Error {
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("timed out")]
    Timeout,
    #[error("authentication refused (HTTP {0}): {1}")]
    Auth(u16, String),
    #[error("rate limited (retry after {0:?} s)")]
    RateLimited(Option<u64>),
    #[error("HTTP {0}: {1}")]
    Status(u16, String),
    #[error("could not decode response: {0}")]
    Decode(String),
}

impl Error {
    /// Whether retrying later can help.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Connect(_) | Error::Timeout | Error::RateLimited(_) => true,
            Error::Status(s, _) => *s >= 500,
            _ => false,
        }
    }
}

#[async_trait]
pub trait Http: Send + Sync {
    async fn send(&self, req: Request) -> Result<Response, Error>;
}

/// The real client.
#[derive(Clone)]
pub struct Client {
    inner: reqwest::Client,
    /// The same without following redirects.
    manual: reqwest::Client,
}

impl Client {
    pub fn new() -> Self {
        let b = || {
            reqwest::Client::builder()
                .user_agent(concat!("OpenHEMS/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(10))
                .http1_only()
        };
        let inner = b().build().expect("http client");
        let manual = b()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("http client");
        Self { inner, manual }
    }

    /// A client that accepts self-signed certificates (local devices only).
    pub fn insecure_local() -> Self {
        let b = || {
            reqwest::Client::builder()
                .user_agent(concat!("OpenHEMS/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(5))
                .danger_accept_invalid_certs(true)
                .http1_only()
        };
        let inner = b().build().expect("http client");
        let manual = b()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("http client");
        Self { inner, manual }
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Http for Client {
    async fn send(&self, req: Request) -> Result<Response, Error> {
        let method = match req.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Patch => reqwest::Method::PATCH,
            Method::Delete => reqwest::Method::DELETE,
        };
        let shown = redact::url(&req.url);
        let started = std::time::Instant::now();
        if tracing::enabled!(target: "openhems::http", tracing::Level::TRACE) {
            let headers: Vec<String> = req
                .headers
                .iter()
                .map(|(k, v)| format!("{k}: {}", redact::header(k, v)))
                .collect();
            tracing::trace!(
                target: "openhems::http",
                method = ?req.method,
                url = %shown,
                headers = %headers.join("; "),
                body = %req.body.as_deref().map(|b| redact::body(b, 2000)).unwrap_or_default(),
                "request"
            );
        }
        let client = if req.manual_redirects {
            &self.manual
        } else {
            &self.inner
        };
        let mut b = client.request(method, &req.url).timeout(req.timeout);
        for (k, v) in &req.headers {
            b = b.header(k, v);
        }
        if let Some(body) = req.body {
            b = b.body(body);
        }
        let resp = b.send().await.map_err(|e| {
            tracing::debug!(target: "openhems::http", url = %shown, error = %e, "request failed");
            if e.is_timeout() {
                Error::Timeout
            } else {
                Error::Connect(e.to_string())
            }
        })?;
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or_default().to_owned()))
            .collect();
        let body = resp
            .bytes()
            .await
            .map_err(|e| Error::Connect(e.to_string()))?
            .to_vec();
        tracing::debug!(
            target: "openhems::http",
            url = %shown,
            status,
            ms = started.elapsed().as_millis() as u64,
            bytes = body.len(),
            "response"
        );
        tracing::trace!(target: "openhems::http", url = %shown, body = %redact::body(&body, 4000), "response body");
        Ok(Response {
            status,
            headers,
            body,
        })
    }
}

type Scripted = (Option<String>, Result<Response, Error>);

/// A test double that answers with scripted responses in order and records requests.
#[derive(Default)]
pub struct ScriptedHttp {
    responses: Mutex<VecDeque<Scripted>>,
    pub requests: Mutex<Vec<Request>>,
}

impl ScriptedHttp {
    pub fn new() -> Self {
        Self::default()
    }

    /// Answers the next request (whatever its URL).
    pub fn push(&self, resp: Response) -> &Self {
        self.responses.lock().unwrap().push_back((None, Ok(resp)));
        self
    }

    /// Answers the next request whose URL contains `fragment`.
    pub fn on(&self, fragment: &str, resp: Response) -> &Self {
        self.responses
            .lock()
            .unwrap()
            .push_back((Some(fragment.to_owned()), Ok(resp)));
        self
    }

    pub fn fail(&self, err: Error) -> &Self {
        self.responses.lock().unwrap().push_back((None, Err(err)));
        self
    }

    pub fn sent(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Http for ScriptedHttp {
    async fn send(&self, req: Request) -> Result<Response, Error> {
        self.requests.lock().unwrap().push(req.clone());
        let mut q = self.responses.lock().unwrap();
        let pos = q
            .iter()
            .position(|(f, _)| f.as_ref().is_none_or(|f| req.url.contains(f.as_str())));
        match pos.and_then(|p| q.remove(p)) {
            Some((_, r)) => r,
            None => Err(Error::Connect(format!("no scripted response for {}", req.url))),
        }
    }
}

/// Caches an OAuth access token (client credentials or refresh token flow).
pub struct TokenCache {
    token: tokio::sync::Mutex<Option<(String, Instant)>>,
}

impl Default for TokenCache {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(serde::Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

impl TokenCache {
    pub fn new() -> Self {
        Self {
            token: tokio::sync::Mutex::new(None),
        }
    }

    /// Returns a valid token, fetching one with `req` when needed. `req` must return a JSON
    /// body with `access_token` and optionally `expires_in`.
    pub async fn get(&self, http: &dyn Http, req: impl FnOnce() -> Request) -> Result<String, Error> {
        let mut t = self.token.lock().await;
        if let Some((tok, until)) = t.as_ref()
            && Instant::now() < *until
        {
            return Ok(tok.clone());
        }
        let resp: TokenResponse = http.send(req()).await?.json()?;
        let life = resp.expires_in.unwrap_or(3600).saturating_sub(60).max(30);
        *t = Some((
            resp.access_token.clone(),
            Instant::now() + Duration::from_secs(life),
        ));
        Ok(resp.access_token)
    }

    pub async fn invalidate(&self) {
        *self.token.lock().await = None;
    }

    /// Client-credentials request with HTTP basic auth.
    pub fn client_credentials(url: &str, id: &str, secret: &str) -> Request {
        Request::post(url)
            .basic(id, secret)
            .form(&[("grant_type", "client_credentials")])
    }
}

/// Sends with retries for transient errors (exponential backoff starting at `base`).
pub async fn send_with_retry(
    http: &dyn Http,
    req: Request,
    attempts: u32,
    base: Duration,
) -> Result<Response, Error> {
    let mut delay = base;
    let mut last = Error::Timeout;
    for i in 0..attempts.max(1) {
        match http.send(req.clone()).await {
            Ok(r) if r.status >= 500 || r.status == 429 => last = r.check().err().unwrap_or(Error::Timeout),
            Ok(r) => return Ok(r),
            Err(e) if e.is_transient() => last = e,
            Err(e) => return Err(e),
        }
        if i + 1 < attempts {
            if let Error::RateLimited(Some(s)) = last {
                delay = Duration::from_secs(s.min(300));
            }
            tokio::time::sleep(delay).await;
            delay *= 2;
        }
    }
    Err(last)
}

/// A unary gRPC call over HTTP/2: `POST <base>/<service>/<method>` with the message in a
/// gRPC frame (0, 32-bit big-endian length, message). Answers the message of the first
/// frame; a `grpc-status` other than 0 in the headers is an error with `grpc-message`.
pub async fn grpc(url: &str, headers: &[(&str, &str)], message: &[u8]) -> Result<Vec<u8>, Error> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let c = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(concat!("OpenHEMS/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .http2_prior_knowledge()
            .build()
            .expect("grpc client")
    });
    let mut body = vec![0u8];
    body.extend_from_slice(&(message.len() as u32).to_be_bytes());
    body.extend_from_slice(message);
    let mut r = c
        .post(url)
        .header("content-type", "application/grpc")
        .header("te", "trailers");
    for (k, v) in headers {
        r = r.header(*k, *v);
    }
    let resp = r
        .body(body)
        .send()
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    let status = resp.status().as_u16();
    let grpc_status = resp
        .headers()
        .get("grpc-status")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i32>().ok());
    let grpc_message = resp
        .headers()
        .get("grpc-message")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let bytes = resp.bytes().await.map_err(|e| Error::Connect(e.to_string()))?;
    if let Some(s) = grpc_status.filter(|s| *s != 0) {
        return Err(Error::Status(
            status.max(400),
            format!("gRPC status {s}: {grpc_message}"),
        ));
    }
    if !(200..300).contains(&status) {
        return Err(Error::Status(
            status,
            String::from_utf8_lossy(&bytes).into_owned(),
        ));
    }
    let n = bytes
        .get(1..5)
        .map(|b| u32::from_be_bytes(b.try_into().expect("4")) as usize)
        .ok_or_else(|| Error::Decode("gRPC answer without a message".into()))?;
    bytes
        .get(5..5 + n)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| Error::Decode("gRPC answer cut short".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scripted_and_token_cache() {
        let http = ScriptedHttp::new();
        http.on(
            "/token",
            Response::ok(r#"{"access_token":"abc","expires_in":3600}"#),
        );
        let cache = TokenCache::new();
        let t = cache
            .get(&http, || {
                TokenCache::client_credentials("https://x/token", "id", "s")
            })
            .await
            .unwrap();
        assert_eq!(t, "abc");
        // cached: no second request
        let t = cache.get(&http, || panic!("must not fetch")).await.unwrap();
        assert_eq!(t, "abc");
        let sent = http.sent();
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0]
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Basic aWQ6cw==")
        );
        assert_eq!(
            sent[0].body.as_deref(),
            Some(&b"grant_type=client_credentials"[..])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retries_transient() {
        let http = ScriptedHttp::new();
        http.push(Response::status(503, "busy"))
            .push(Response::ok("fine"));
        let r = send_with_retry(&http, Request::get("https://x/y"), 3, Duration::from_millis(10))
            .await
            .unwrap();
        assert_eq!(r.text(), "fine");
        let http = ScriptedHttp::new();
        http.push(Response::status(401, "no"));
        let r = send_with_retry(&http, Request::get("https://x/y"), 3, Duration::from_millis(10))
            .await
            .unwrap();
        assert!(matches!(r.check(), Err(Error::Auth(401, _))));
    }

    #[test]
    fn query_building() {
        let r = Request::get("https://api.example/x?a=1").query(&[("start", "2026-01-01"), ("b", "a b")]);
        assert_eq!(r.url, "https://api.example/x?a=1&start=2026-01-01&b=a+b");
    }
}
