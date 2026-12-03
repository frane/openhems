//! Generic HTTP/JSON driver driven by a declarative profile: reads are JSON pointers into
//! responses of GET requests; controls are URL (and body) templates.

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_http::{Method, Request};
use openhems_model::{ApplyOutcome, Capability, Channel, Control, Value};
use serde::{Deserialize, Serialize};

use crate::profile::{ProfileAsset, channel_value};
use crate::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome};

fn one() -> f64 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonRead {
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(flatten)]
    pub channel: Channel,
    /// Path relative to the base URL.
    pub path: String,
    /// JSON pointer (RFC 6901) into the response; a negative array index counts from the
    /// end (`/data/-1/value` is the last element).
    pub pointer: String,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub offset: f64,
    #[serde(default)]
    pub negate: bool,
    #[serde(default)]
    pub true_when: Vec<f64>,
    /// For flags given as text: texts that mean "true".
    #[serde(default)]
    pub true_when_text: Vec<String>,
    /// For status values: raw value (number or text) → text.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// Read only every n-th poll.
    #[serde(default)]
    pub every: Option<u32>,
    /// Add to the previous value of the same asset and channel.
    #[serde(default)]
    pub add: bool,
    /// Multiply by the number at this pointer in the same document (power from voltage and
    /// current).
    #[serde(default)]
    pub times: Option<String>,
    /// Values are text with a unit (`1.2 kW`, `350 W`, `12.5 kWh`, `3 MWh`): converted to
    /// W and Wh by the unit's prefix.
    #[serde(default)]
    pub units: bool,
    /// Read the number after the last occurrence of this text (`"ON|1234.5 W"` with `|`).
    #[serde(default)]
    pub after: Option<String>,
    /// For HTML or text pages: the number in the first group of this regular expression
    /// (or the whole match), searched in the text at `pointer`.
    #[serde(default)]
    pub regex: Option<String>,
    /// For HTML or text pages: multiply by the number this regular expression finds in the
    /// same text (power from voltage and current).
    #[serde(default)]
    pub times_regex: Option<String>,
    /// Flip the sign while the number at this pointer is not zero (direction flags).
    #[serde(default)]
    pub negate_if: Option<String>,
    /// Count the value as 0 while it is above the number at this pointer (devices that
    /// report implausible values now and then).
    #[serde(default)]
    pub at_most: Option<String>,
    /// Value when the pointer finds nothing (devices that leave out idle values).
    #[serde(default)]
    pub missing: Option<f64>,
    /// Devices that answer reads to POST requests (query in the body).
    #[serde(default = "get")]
    pub method: String,
    #[serde(default)]
    pub body: Option<String>,
}

/// A login request run before the first read and again when a request is refused (401);
/// its token is available as `{token}` and sent as a bearer token, its cookies are sent
/// back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Login {
    #[serde(flatten)]
    pub call: Call,
    /// Pointer to the token in the JSON response.
    #[serde(default)]
    pub token: Option<String>,
    /// Send the token as `Authorization: Bearer` (otherwise only as `{token}`).
    #[serde(default)]
    pub bearer: bool,
    /// A request before the login (path and pointer); its value is available to the login
    /// and all later requests as `{login_value}` (devices that sign in with their own
    /// serial number, accounts whose meter has an internal ID).
    #[serde(default)]
    pub before: Option<(String, String)>,
    /// Pointer that every answer has while signed in; an answer without it means the
    /// session ended (devices that do not answer 401).
    #[serde(default)]
    pub valid: Option<String>,
    /// Text in an answer that means the session ended.
    #[serde(default)]
    pub invalid_text: Option<String>,
    /// Regular expression whose first group in the login answer (an HTML page) is the
    /// token.
    #[serde(default)]
    pub token_regex: Option<String>,
}

/// OAuth 2 endpoints of a cloud API.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OAuth {
    /// Authorization endpoint (opened in the browser).
    pub authorize: String,
    /// Token endpoint.
    pub token: String,
    /// Client id, fixed or a `{placeholder}`.
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    /// Where the provider sends the browser back; the page there may not load, its address
    /// carries the code.
    pub redirect_uri: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default = "yes")]
    pub pkce: bool,
    /// Further parameters of the authorization request.
    #[serde(default)]
    pub extra: BTreeMap<String, String>,
}

fn yes() -> bool {
    true
}

fn fill_params(t: &str, params: &BTreeMap<String, String>) -> String {
    let mut t = t.to_owned();
    for (k, v) in params {
        t = t.replace(&format!("{{{k}}}"), v);
    }
    t
}

fn form_encode(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

/// A PKCE verifier and its S256 challenge.
pub fn pkce() -> (String, String) {
    use base64::Engine;
    use sha2::Digest;
    let raw: [u8; 32] = rand::random();
    let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    let challenge =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

impl OAuth {
    /// The address to open for signing in.
    pub fn authorize_url(&self, params: &BTreeMap<String, String>, state: &str, challenge: &str) -> String {
        let client_id = fill_params(&self.client_id, params);
        let redirect = fill_params(&self.redirect_uri, params);
        let scope = fill_params(&self.scope, params);
        let mut q: Vec<(&str, String)> = vec![
            ("response_type", "code".into()),
            ("client_id", client_id),
            ("redirect_uri", redirect),
            ("state", state.into()),
        ];
        if !scope.is_empty() {
            q.push(("scope", scope));
        }
        if self.pkce {
            q.push(("code_challenge", challenge.into()));
            q.push(("code_challenge_method", "S256".into()));
        }
        for (k, v) in &self.extra {
            q.push((k.as_str(), fill_params(v, params)));
        }
        let pairs: Vec<(&str, &str)> = q.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let base = fill_params(&self.authorize, params);
        let sep = if base.contains('?') { '&' } else { '?' };
        format!("{base}{sep}{}", form_encode(&pairs))
    }

    fn token_request(&self, params: &BTreeMap<String, String>, mut pairs: Vec<(&str, String)>) -> Request {
        let client_id = fill_params(&self.client_id, params);
        pairs.push(("client_id", client_id));
        if let Some(s) = &self.client_secret {
            pairs.push(("client_secret", fill_params(s, params)));
        }
        let p: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let mut r = Request::post(fill_params(&self.token, params))
            .header("Content-Type", "application/x-www-form-urlencoded");
        r.body = Some(form_encode(&p).into_bytes());
        r
    }

    /// Exchanges the code from the address the browser was sent back to (or the bare code)
    /// for tokens; returns the refresh token.
    pub async fn exchange(
        &self,
        http: &dyn openhems_http::Http,
        params: &BTreeMap<String, String>,
        returned: &str,
        verifier: &str,
    ) -> Result<String> {
        let code = code_from(returned).ok_or_else(|| Error::Config("no code in the address".into()))?;
        let mut pairs = vec![
            ("grant_type", "authorization_code".to_owned()),
            ("code", code),
            ("redirect_uri", fill_params(&self.redirect_uri, params)),
        ];
        if self.pkce {
            pairs.push(("code_verifier", verifier.to_owned()));
        }
        let v: serde_json::Value = http.send(self.token_request(params, pairs)).await?.json()?;
        v.get("refresh_token")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| Error::Protocol("the provider sent no refresh token".into()))
    }
}

/// The `code` parameter of a URL (or the text itself when it is a bare code).
pub fn code_from(s: &str) -> Option<String> {
    let s = s.trim();
    if !s.contains('=') && !s.contains('/') && !s.is_empty() {
        return Some(s.to_owned());
    }
    let q = s.split_once('?').map_or(s, |(_, q)| q);
    let q = q.split('#').next().unwrap_or(q);
    url::form_urlencoded::parse(q.as_bytes())
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
}

/// One HTTP request of a control.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Call {
    #[serde(default = "get")]
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub body: Option<String>,
    /// Content type of this request's body, when it differs from the profile's (a form
    /// login in front of a JSON API).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonControl {
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(flatten)]
    pub control: Control,
    #[serde(default = "get")]
    pub method: String,
    /// Path template: `{value}` (scaled number, or the mapped text of `values`), `{int}`,
    /// `{bool}` (true/false), `{onoff}`, `{ONOFF}`.
    pub path: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    /// Values between 0 and this become 0.
    #[serde(default)]
    pub zero_below: Option<f64>,
    /// Enumerated values (text, `true`/`false`, whole numbers) → text for `{value}`.
    #[serde(default)]
    pub values: BTreeMap<String, String>,
    /// Request used instead when the value is zero (e.g. pause or a separate stop call).
    #[serde(default)]
    pub when_zero: Option<Call>,
    /// Calls made before the value whenever it is positive (e.g. resume after a pause).
    #[serde(default)]
    pub when_positive: Vec<Call>,
    /// Modes set by a series of calls each (keys as in `values`).
    #[serde(default)]
    pub sequences: BTreeMap<String, Vec<Call>>,
    /// Request used instead for negative values; filled with the magnitude.
    #[serde(default)]
    pub when_negative: Option<Call>,
    /// Requests needed once before the control works (e.g. switch to manual mode).
    #[serde(default)]
    pub before: Vec<Call>,
    /// Requests made before every value (a mode other controls change too).
    #[serde(default)]
    pub before_each: Vec<Call>,
    /// Read-back location after writing.
    #[serde(default)]
    pub read_back: Option<(String, String)>,
    #[serde(default)]
    pub tolerance: f64,
    #[serde(default)]
    pub release: Option<f64>,
    /// Request that hands control back on release (instead of writing `release`).
    #[serde(default)]
    pub release_call: Option<Call>,
    /// Sequence run on release (a battery back to self-consumption).
    #[serde(default)]
    pub release_to: Option<String>,
}

fn get() -> String {
    "GET".into()
}

fn json() -> String {
    "application/json".into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HttpProfile {
    pub id: String,
    pub vendor: String,
    pub model: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "five", with = "openhems_model::asset::humantime_secs")]
    pub poll: core::time::Duration,
    pub assets: Vec<ProfileAsset>,
    #[serde(default)]
    pub read: Vec<JsonRead>,
    #[serde(default)]
    pub control: Vec<JsonControl>,
    /// Extra headers (e.g. API keys) with `{secret}` replaced from configuration.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Content type of request bodies.
    #[serde(default = "json")]
    pub content_type: String,
    /// Documented deviations of this device from its API.
    #[serde(default)]
    pub quirks: Vec<String>,
    /// Further products this profile covers ("Brand Model"), for search and discovery.
    #[serde(default)]
    pub products: Vec<String>,
    /// Accept self-signed certificates (local devices that only offer HTTPS).
    #[serde(default)]
    pub insecure: bool,
    /// Default base URL, `{host}` replaced by the configured host (e.g. `http://{host}:8050`
    /// for a device on another port, or a fixed cloud address).
    #[serde(default)]
    pub url: Option<String>,
    /// Send the last control requests again this often (setpoints with a watchdog).
    #[serde(default, with = "opt_secs")]
    pub refresh: Option<core::time::Duration>,
    /// Session login (devices without basic authentication).
    #[serde(default)]
    pub login: Option<Login>,
    /// Sign-in through OAuth 2 (authorization code with PKCE, then refresh tokens): the
    /// secret holds the refresh token obtained once in the settings.
    #[serde(default)]
    pub oauth: Option<OAuth>,
    /// Placeholders the household may leave empty; reads and controls that use them are
    /// then left out.
    #[serde(default)]
    pub optional: Vec<String>,
    /// Sent on every refresh, whether or not a control was set (devices that need a sign of
    /// life from their energy manager).
    #[serde(default)]
    pub heartbeat: Option<Call>,
    /// The device asks for HTTP basic authentication: the form offers user name and
    /// password.
    #[serde(default)]
    pub basic_auth: bool,
}

mod opt_secs {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &Option<core::time::Duration>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => s.serialize_str(&format!("{}s", d.as_secs())),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<core::time::Duration>, D::Error> {
        let s: Option<String> = Option::deserialize(d)?;
        s.map(|s| {
            let t = s.trim();
            let (n, unit) = t.split_at(t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len()));
            let n: u64 = n.parse().map_err(serde::de::Error::custom)?;
            Ok(core::time::Duration::from_secs(match unit {
                "" | "s" => n,
                "m" | "min" => n * 60,
                _ => return Err(serde::de::Error::custom(format!("duration `{s}`"))),
            }))
        })
        .transpose()
    }
}

fn five() -> core::time::Duration {
    core::time::Duration::from_secs(5)
}

impl HttpProfile {
    pub fn parse(s: &str) -> Result<Self> {
        toml::from_str(s).map_err(|e| Error::Config(e.to_string()))
    }
}

pub struct HttpDriver {
    pub profile: HttpProfile,
    base: String,
    auth: Option<(String, String)>,
    secret: Option<String>,
    polls: u64,
    prepared: std::collections::BTreeSet<(String, Control)>,
    /// Own client for devices with self-signed certificates.
    client: Option<std::sync::Arc<dyn openhems_http::Http>>,
    /// Last request per control, for `refresh`.
    last: BTreeMap<(String, Control), (Call, f64, Option<String>)>,
    last_refresh: Option<jiff::Timestamp>,
    params: BTreeMap<String, String>,
    session: Option<(Option<String>, Vec<String>)>,
    /// The value fetched before the login (`{login_value}`).
    login_value: String,
    /// Where a rotated OAuth refresh token is kept.
    token_file: Option<std::path::PathBuf>,
}

impl HttpDriver {
    pub fn new(
        profile: HttpProfile,
        base: &str,
        auth: Option<(String, String)>,
        secret: Option<String>,
    ) -> Self {
        let client = profile.insecure.then(|| {
            std::sync::Arc::new(openhems_http::Client::insecure_local())
                as std::sync::Arc<dyn openhems_http::Http>
        });
        Self {
            profile,
            base: base.trim_end_matches('/').to_owned(),
            auth,
            secret,
            polls: 0,
            prepared: Default::default(),
            client,
            last: BTreeMap::new(),
            last_refresh: None,
            params: BTreeMap::new(),
            session: None,
            login_value: String::new(),
            token_file: None,
        }
    }

    /// File for the OAuth refresh token the provider hands out on each refresh.
    pub fn with_token_file(mut self, f: Option<std::path::PathBuf>) -> Self {
        self.token_file = f;
        self
    }

    fn refresh_token(&self) -> Option<String> {
        self.token_file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .or_else(|| self.secret.clone())
    }

    fn keep_refresh_token(&self, t: &str) {
        if let Some(f) = &self.token_file {
            if let Some(d) = f.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if std::fs::write(f, t).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o600));
                }
            }
        }
    }

    async fn oauth_refresh(&mut self, cx: &DriverCx, o: &OAuth) -> Result<()> {
        let rt = self
            .refresh_token()
            .ok_or_else(|| Error::Config("sign in to the account first (settings)".into()))?;
        let req = o.token_request(
            &self.params,
            vec![("grant_type", "refresh_token".into()), ("refresh_token", rt)],
        );
        let resp = self.send_once(cx, req).await?;
        if resp.status == 400 || resp.status == 401 {
            return Err(Error::Config(
                "the account sign-in expired: sign in again in the settings".into(),
            ));
        }
        let v: serde_json::Value = resp.json().map_err(Error::from)?;
        let at = v
            .get("access_token")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| Error::Protocol("no access token".into()))?;
        if let Some(new) = v.get("refresh_token").and_then(serde_json::Value::as_str) {
            self.keep_refresh_token(new);
        }
        self.session = Some((Some(at.to_owned()), Vec::new()));
        Ok(())
    }

    /// Replaces the driver's own client (for devices with self-signed certificates); `None`
    /// uses the shared one.
    pub fn with_client(mut self, client: Option<std::sync::Arc<dyn openhems_http::Http>>) -> Self {
        self.client = client;
        self
    }

    /// Values for `{name}` placeholders in paths and bodies.
    pub fn with_params(mut self, params: BTreeMap<String, String>) -> Self {
        self.params = params;
        self
    }

    fn subst(&self, t: &str) -> String {
        let mut t = t.to_owned();
        for (k, v) in &self.params {
            t = t.replace(&format!("{{{k}}}"), v);
            // `{name-1}`: a 1-based number the household enters, as a 0-based index.
            if let Ok(n) = v.trim().parse::<i64>() {
                t = t.replace(&format!("{{{k}-1}}"), &(n - 1).to_string());
            }
        }
        t
    }

    /// A read whose path names a parameter that is not configured is left out.
    fn unresolved(&self, path: &str) -> bool {
        let p = self.subst(path);
        p.split('{').skip(1).any(|rest| {
            rest.split_once('}').is_some_and(|(name, _)| {
                ![
                    "secret",
                    "value",
                    "int",
                    "bool",
                    "onoff",
                    "ONOFF",
                    "login_value",
                    "token",
                    "password",
                    "username",
                ]
                .contains(&name)
                    && !name.is_empty()
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
        })
    }

    fn asset_of(&self, k: &Option<String>) -> String {
        k.clone().unwrap_or_else(|| self.profile.assets[0].key.clone())
    }

    fn fill_auth(&self, t: &str) -> String {
        let token = self.session.as_ref().and_then(|s| s.0.as_deref()).unwrap_or("");
        let pw = self.auth.as_ref().map_or("", |a| a.1.as_str());
        let user = self.auth.as_ref().map_or("", |a| a.0.as_str());
        self.subst(t)
            .replace("{secret}", self.secret.as_deref().unwrap_or(""))
            .replace("{token}", token)
            .replace("{password}", pw)
            .replace("{username}", user)
            .replace("{login_value}", &self.login_value)
    }

    fn request(&self, method: &str, path: &str) -> Request {
        let path = self.fill_auth(path);
        let url = format!("{}{}", self.base, path);
        let mut r = match method.to_ascii_uppercase().as_str() {
            "POST" => Request::post(url),
            "PUT" => Request::put(url),
            m => {
                let mut r = Request::get(url);
                r.method = self::method(m);
                r
            }
        };
        if self.profile.oauth.is_some() {
            if let Some((Some(t), _)) = &self.session {
                r = r.bearer(t);
            }
            for (k, v) in &self.profile.headers {
                r = r.header(
                    k,
                    self.subst(v)
                        .replace("{secret}", self.secret.as_deref().unwrap_or("")),
                );
            }
            return r;
        }
        match (&self.profile.login, &self.auth) {
            (None, Some((u, p))) => r = r.basic(u, p),
            (Some(l), _) => {
                if let Some((tok, cookies)) = &self.session {
                    if l.bearer
                        && let Some(t) = tok
                    {
                        r = r.bearer(t);
                    }
                    if !cookies.is_empty() {
                        r = r.header("Cookie", cookies.join("; "));
                    }
                }
            }
            _ => {}
        }
        for (k, v) in &self.profile.headers {
            r = r.header(
                k,
                self.subst(v)
                    .replace("{secret}", self.secret.as_deref().unwrap_or("")),
            );
        }
        r
    }

    async fn send(&self, cx: &DriverCx, req: Request) -> Result<openhems_http::Response> {
        let retry = req.clone();
        let resp = self.send_once(cx, req).await?;
        // Devices with digest authentication answer the basic attempt with a challenge.
        if resp.status == 401
            && let Some((u, p)) = &self.auth
            && let Some(c) = resp.header("www-authenticate").and_then(crate::digest::parse)
        {
            let path = url_path(&retry.url);
            let method = format!("{:?}", retry.method).to_ascii_uppercase();
            let cnonce = format!("{:016x}", jiff::Timestamp::now().as_nanosecond() as u64);
            let mut r = retry;
            r.headers
                .retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
            let r = r.header(
                "Authorization",
                crate::digest::authorization(&c, &method, &path, u, p, &cnonce),
            );
            return self.send_once(cx, r).await;
        }
        Ok(resp)
    }

    async fn send_once(&self, cx: &DriverCx, req: Request) -> Result<openhems_http::Response> {
        Ok(match &self.client {
            Some(c) => c.send(req).await?,
            None => cx.http.send(req).await?,
        })
    }

    async fn fetch(&self, cx: &DriverCx, path: &str) -> Result<serde_json::Value> {
        let resp = self.send(cx, self.request("GET", path)).await?;
        resp.json().map_err(Error::from)
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        if let Some(o) = self.profile.oauth.clone() {
            return self.oauth_refresh(cx, &o).await;
        }
        let Some(l) = self.profile.login.clone() else {
            return Ok(());
        };
        self.session = None;
        let mut before = String::new();
        if let Some((path, ptr)) = &l.before {
            let resp = self.send(cx, self.request("get", path)).await?;
            resp.check()?;
            let v: serde_json::Value = resp.json().map_err(Error::from)?;
            before =
                pointer_text(&v, ptr).ok_or_else(|| Error::Protocol(format!("login: nothing at {ptr}")))?;
            // Cookies of the first request belong to the session too.
            let cookies = resp
                .headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
                .filter_map(|(_, v)| v.split(';').next().map(str::to_owned))
                .collect();
            self.session = Some((None, cookies));
        }
        let mut req = self.request(&l.call.method, &l.call.path);
        if let Some(b) = &l.call.body {
            req.body = Some(self.fill_auth(b).replace("{login_value}", &before).into_bytes());
            req = req.header(
                "Content-Type",
                l.call
                    .content_type
                    .as_deref()
                    .unwrap_or(&self.profile.content_type),
            );
        }
        let resp = self.send(cx, req).await?;
        if resp.status == 401 || resp.status == 403 {
            return Err(Error::Config("login refused: check the password".into()));
        }
        resp.check()?;
        let token = match (&l.token, &l.token_regex) {
            (_, Some(re)) => {
                let re = regex::Regex::new(re).map_err(|e| Error::Config(e.to_string()))?;
                let t = resp.text();
                Some(
                    re.captures(&t)
                        .and_then(|c| c.get(1))
                        .map(|m| m.as_str().to_owned())
                        .ok_or_else(|| Error::Protocol("login: no token in the page".into()))?,
                )
            }
            (Some(ptr), None) => {
                let v: serde_json::Value = resp.json().map_err(Error::from)?;
                Some(pointer_text(&v, ptr).ok_or_else(|| Error::Protocol("login: no token".into()))?)
            }
            (None, None) => None,
        };
        let mut cookies: Vec<String> = self.session.take().map(|s| s.1).unwrap_or_default();
        cookies.extend(
            resp.headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
                .filter_map(|(_, v)| v.split(';').next().map(str::to_owned)),
        );
        self.session = Some((token, cookies));
        Ok(())
    }

    /// A read request (GET, or a POST with a query body); logs in again once on 401.
    async fn read_doc(&mut self, cx: &DriverCx, r: &JsonRead) -> Result<serde_json::Value> {
        for attempt in 0..2 {
            let signs_in = self.profile.login.is_some() || self.profile.oauth.is_some();
            if signs_in && self.session.is_none() {
                self.login(cx).await?;
            }
            let mut req = self.request(&r.method, &r.path);
            if let Some(b) = &r.body {
                req.body = Some(self.fill_auth(b).into_bytes());
                req = req.header("Content-Type", &self.profile.content_type);
            }
            let resp = self.send(cx, req).await?;
            // Some devices answer an expired session with 405.
            if matches!(resp.status, 401 | 403 | 405) && signs_in && attempt == 0 {
                self.session = None;
                continue;
            }
            resp.check()?;
            // Plain-text answers (a bare state or number) become a JSON string or number,
            // read with the empty pointer.
            if let Some(bad) = self
                .profile
                .login
                .as_ref()
                .and_then(|l| l.invalid_text.as_deref())
                && resp.text().contains(bad)
            {
                self.session = None;
                if attempt == 0 {
                    continue;
                }
                return Err(Error::Protocol("not signed in".into()));
            }
            // Pages read with a regular expression stay text.
            if r.regex.is_some() {
                return Ok(serde_json::Value::String(resp.text()));
            }
            let doc = serde_json::from_slice(&resp.body).unwrap_or_else(|_| {
                let t = resp.text();
                let t = t.trim();
                if t.starts_with('<') {
                    xml_to_json(t).unwrap_or_else(|| serde_json::Value::String(t.to_owned()))
                } else {
                    serde_json::Value::String(t.to_owned())
                }
            });
            let ended = self
                .profile
                .login
                .as_ref()
                .and_then(|l| l.valid.as_deref())
                .is_some_and(|v| pointer_text(&doc, v).is_none_or(|t| t.is_empty()));
            if ended {
                self.session = None;
                if attempt == 0 {
                    continue;
                }
                return Err(Error::Protocol("not signed in".into()));
            }
            return Ok(doc);
        }
        Err(Error::Protocol("not authorised".into()))
    }

    async fn call(&self, cx: &DriverCx, c: &Call, raw: f64, text: Option<&str>) -> Result<()> {
        let mut req = self.request(&c.method, &fill_text(&c.path, raw, text));
        if let Some(b) = &c.body {
            req.body = Some(self.fill_auth(&fill_text(b, raw, text)).into_bytes());
            req = req.header(
                "Content-Type",
                c.content_type.as_deref().unwrap_or(&self.profile.content_type),
            );
        }
        self.send(cx, req).await?.check()?;
        Ok(())
    }
}

/// An XML document as JSON: each element becomes an object of its children keyed by
/// name (attributes as `@name`, text beside them as `#text`), an element with only text
/// becomes that text, and
/// repeated names become arrays. Read with the same JSON pointers.
pub fn xml_to_json(xml: &str) -> Option<serde_json::Value> {
    use quick_xml::events::Event;
    use serde_json::{Map, Value};
    fn insert(m: &mut Map<String, Value>, k: String, v: Value) {
        match m.get_mut(&k) {
            Some(Value::Array(a)) => a.push(v),
            Some(old) => {
                let prev = old.take();
                *old = Value::Array(vec![prev, v]);
            }
            None => {
                m.insert(k, v);
            }
        }
    }
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(true);
    // Stack of (name, children, text).
    let mut stack: Vec<(String, Map<String, Value>, String)> =
        vec![(String::new(), Map::new(), String::new())];
    loop {
        match r.read_event().ok()? {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let mut m = Map::new();
                for a in e.attributes().flatten() {
                    let k = format!("@{}", String::from_utf8_lossy(a.key.as_ref()));
                    m.insert(k, Value::String(String::from_utf8_lossy(&a.value).into_owned()));
                }
                stack.push((name, m, String::new()));
            }
            Event::Empty(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let mut m = Map::new();
                for a in e.attributes().flatten() {
                    let k = format!("@{}", String::from_utf8_lossy(a.key.as_ref()));
                    m.insert(k, Value::String(String::from_utf8_lossy(&a.value).into_owned()));
                }
                let v = if m.is_empty() {
                    Value::String(String::new())
                } else {
                    Value::Object(m)
                };
                insert(&mut stack.last_mut()?.1, name, v);
            }
            Event::Text(t) => {
                let s = t.unescape().ok()?.into_owned();
                stack.last_mut()?.2.push_str(&s);
            }
            Event::CData(t) => stack.last_mut()?.2.push_str(&String::from_utf8_lossy(&t)),
            Event::End(_) => {
                let (name, mut m, text) = stack.pop()?;
                let v = if m.is_empty() {
                    Value::String(text)
                } else {
                    // Text beside attributes is kept as `#text`.
                    if !text.is_empty() {
                        m.insert("#text".into(), Value::String(text));
                    }
                    Value::Object(m)
                };
                insert(&mut stack.last_mut()?.1, name, v);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    let (_, root, _) = stack.pop()?;
    Some(Value::Object(root))
}

/// Path and query of a URL, as digest authentication signs it.
fn url_path(url: &str) -> String {
    let after = url.split_once("://").map_or(url, |(_, r)| r);
    after
        .find('/')
        .map_or_else(|| "/".to_owned(), |i| after[i..].to_owned())
}

/// The values at a dotted key path; `*` stands for every element of an array.
fn fields<'a>(v: &'a serde_json::Value, path: &[&str]) -> Vec<&'a serde_json::Value> {
    let Some((first, rest)) = path.split_first() else {
        return vec![v];
    };
    match v {
        serde_json::Value::Array(x) if *first == "*" => x.iter().flat_map(|e| fields(e, rest)).collect(),
        serde_json::Value::Array(x) => first
            .parse::<usize>()
            .ok()
            .and_then(|i| x.get(i))
            .map(|e| fields(e, rest))
            .unwrap_or_default(),
        _ => v.get(*first).map(|e| fields(e, rest)).unwrap_or_default(),
    }
}

/// Whether `text` matches `pattern`, where `*` stands for any text.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !text.starts_with(first)
        || !text[first.len()..].ends_with(last)
        || text.len() < first.len() + last.len()
    {
        return false;
    }
    let mut rest = &text[first.len()..text.len() - last.len()];
    for p in &parts[1..parts.len() - 1] {
        match rest.find(p) {
            Some(i) => rest = &rest[i + p.len()..],
            None => return false,
        }
    }
    true
}

/// Resolves a JSON pointer; negative array indices count from the end.
pub fn lookup<'a>(v: &'a serde_json::Value, pointer: &str) -> Option<&'a serde_json::Value> {
    if pointer.is_empty() {
        return Some(v);
    }
    let mut cur = v;
    for seg in pointer.strip_prefix('/')?.split('/') {
        let seg = seg.replace("~1", "/").replace("~0", "~");
        cur = match cur {
            // `[key=value]` selects the first element of an array whose field matches; the
            // key may be a dotted path into the element (`[model.0.class=Location]`).
            // A selector on a single object (XML with one repeated element) tests the object.
            // ... and otherwise the object's values (outputs keyed by name).
            serde_json::Value::Object(m) if seg.starts_with('[') && seg.ends_with(']') => {
                if lookup(&serde_json::Value::Array(vec![cur.clone()]), &format!("/{seg}")).is_some() {
                    cur
                } else {
                    let probe = format!("/{seg}");
                    m.values().find(|v| {
                        v.is_object()
                            && lookup(&serde_json::Value::Array(vec![(*v).clone()]), &probe).is_some()
                    })?
                }
            }
            // Several conditions are joined with `&` (`[id=0&type=activePower]`); `*` in the
            // key path tries every element of an array (`[deviceModel.*.deviceClass=…]`);
            // `~=` compares with a pattern where `*` stands for any text.
            serde_json::Value::Array(a) if seg.starts_with('[') && seg.ends_with(']') => {
                let conds: Vec<(&str, bool, &str)> = seg[1..seg.len() - 1]
                    .split('&')
                    .map(|c| {
                        c.split_once("~=")
                            .map(|(k, v)| (k, true, v))
                            .or_else(|| c.split_once('=').map(|(k, v)| (k, false, v)))
                    })
                    .collect::<Option<_>>()?;
                a.iter().find(|e| {
                    conds.iter().all(|(k, glob, want)| {
                        let path: Vec<&str> = k.split('.').collect();
                        fields(e, &path).iter().any(|f| match f {
                            serde_json::Value::String(t) if *glob => glob_match(want, t),
                            serde_json::Value::String(t) => t == want,
                            serde_json::Value::Number(n) => {
                                n.as_f64().is_some_and(|x| want.parse::<f64>() == Ok(x))
                            }
                            serde_json::Value::Bool(b) => *want == if *b { "true" } else { "false" },
                            _ => false,
                        })
                    })
                })?
            }
            // Exact key first, then the same key in another letter case (APIs that
            // differ between firmware versions in capitalisation).
            serde_json::Value::Object(m) => m.get(&seg).or_else(|| {
                m.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&seg))
                    .map(|(_, v)| v)
            })?,
            serde_json::Value::Array(a) => {
                let i: i64 = seg.parse().ok()?;
                let i = if i < 0 { a.len() as i64 + i } else { i };
                a.get(usize::try_from(i).ok()?)?
            }
            _ => return None,
        };
    }
    Some(cur)
}

pub fn pointer_number(v: &serde_json::Value, pointer: &str) -> Option<f64> {
    let x = lookup(v, pointer)?;
    x.as_f64()
        .or_else(|| x.as_bool().map(|b| f64::from(u8::from(b))))
        .or_else(|| {
            // A lone dash stands for "nothing" (no power while idle).
            x.as_str().and_then(|s| {
                if s.trim() == "-" {
                    Some(0.0)
                } else {
                    typed_hex(s).or_else(|| leading_number(s))
                }
            })
        })
}

/// Values given as a type prefix and hex digits ("fl_43C80000" = 400.0, "u8_2A" = 42,
/// "i3_FFFFFFFF" = -1), as some storage systems report them.
fn typed_hex(s: &str) -> Option<f64> {
    let (ty, hex) = s.split_once('_')?;
    let bits = u64::from_str_radix(hex, 16).ok()?;
    Some(match ty {
        "fl" => f64::from(f32::from_bits(bits as u32)),
        "u1" | "u3" | "u6" | "u8" => bits as f64,
        "i1" => f64::from(bits as u16 as i16),
        "i3" => f64::from(bits as u32 as i32),
        "i6" => bits as i64 as f64,
        "i8" => f64::from(bits as u8 as i8),
        _ => return None,
    })
}

/// The number at the start of a text ("1234.5 W" → 1234.5).
/// A number with a unit as W or Wh (`1.2 kW` = 1200, `5 kWh` = 5000, `7 mW` = 0.007).
/// Thousands separators and decimal commas are understood (`2,223.20 kWh`, `2.223,20 kWh`,
/// `17,46 W`).
pub fn with_unit(s: &str) -> Option<f64> {
    let t = s.trim().replace('\u{a0}', " ");
    let split = t
        .char_indices()
        .find(|(i, c)| {
            !(c.is_ascii_digit()
                || matches!(c, '.' | ',' | 'e' | 'E')
                || ((*c == '-' || *c == '+') && *i == 0))
        })
        .map_or(t.len(), |(i, _)| i);
    let (num, rest) = t.split_at(split);
    let num = match (num.rfind(','), num.rfind('.')) {
        (Some(c), Some(d)) if c > d => num.replace('.', "").replace(',', "."),
        (Some(_), Some(_)) => num.replace(',', ""),
        (Some(_), None) => num.replace(',', "."),
        _ => num.to_owned(),
    };
    let n: f64 = match num.parse() {
        Ok(n) => n,
        Err(_) => leading_number(&t)?,
    };
    let unit = rest.trim();
    let f = match unit.chars().next() {
        Some('k') => 1e3,
        Some('M') => 1e6,
        Some('G') => 1e9,
        Some('m') => 1e-3,
        _ => 1.0,
    };
    Some(n * f)
}

fn leading_number(s: &str) -> Option<f64> {
    let t = s.trim();
    let end = t
        .char_indices()
        .find(|(i, c)| {
            !(c.is_ascii_digit()
                || *c == '.'
                || ((*c == '-' || *c == '+') && *i == 0)
                || *c == 'e'
                || *c == 'E')
        })
        .map_or(t.len(), |(i, _)| i);
    t[..end].parse().ok()
}

/// The value at a pointer as text (strings as they are, other values as JSON).
pub fn pointer_text(v: &serde_json::Value, pointer: &str) -> Option<String> {
    let x = lookup(v, pointer)?;
    Some(match x {
        serde_json::Value::String(s) => s.trim().to_owned(),
        serde_json::Value::Null => return None,
        other => other.to_string(),
    })
}

pub fn fill(template: &str, x: f64) -> String {
    fill_text(template, x, None)
}

fn fill_text(template: &str, x: f64, text: Option<&str>) -> String {
    let value = text.map_or_else(|| format!("{x}"), str::to_owned);
    template
        .replace("{value}", &value)
        .replace("{int}", &format!("{}", x.round() as i64))
        .replace("{bool}", if x != 0.0 { "true" } else { "false" })
        .replace("{onoff}", if x != 0.0 { "on" } else { "off" })
        .replace("{ONOFF}", if x != 0.0 { "ON" } else { "OFF" })
}

fn text_channel(ch: Channel) -> bool {
    matches!(ch, Channel::Status | Channel::Identifier)
}

#[async_trait]
impl Driver for HttpDriver {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: self.profile.vendor.clone(),
            model: self.profile.model.clone(),
            serial: None,
            firmware: None,
            assets: self
                .profile
                .assets
                .iter()
                .map(|a| AssetDescription {
                    key: a.key.clone(),
                    kind: a.kind,
                    capabilities: self
                        .profile
                        .read
                        .iter()
                        .filter(|r| self.asset_of(&r.asset) == a.key && !self.unresolved(&r.path))
                        .map(|r| Capability::Reads(r.channel))
                        .chain(
                            self.profile
                                .control
                                .iter()
                                .filter(|c| {
                                    self.asset_of(&c.asset) == a.key
                                        && !self.unresolved(&c.path)
                                        && !c.body.as_deref().is_some_and(|b| self.unresolved(b))
                                })
                                .map(|c| Capability::Accepts(c.control)),
                        )
                        .collect(),
                })
                .collect(),
        }
    }

    fn poll_interval(&self) -> core::time::Duration {
        self.profile.poll
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        // Reachability check with the first read path.
        if let Some(r) = self
            .profile
            .read
            .iter()
            .find(|r| !self.unresolved(&r.path))
            .cloned()
        {
            self.read_doc(cx, &r).await?;
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.polls += 1;
        let now = cx.now();
        let mut cache: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        let mut out: Vec<ChannelUpdate> = Vec::new();
        for r in self.profile.read.clone() {
            if r.every
                .is_some_and(|n| n > 1 && !(self.polls - 1).is_multiple_of(u64::from(n)))
                || self.unresolved(&r.path)
            {
                continue;
            }
            let key = format!(
                "{} {} {} {}",
                r.method,
                r.path,
                r.body.as_deref().unwrap_or(""),
                r.regex.is_some()
            );
            if !cache.contains_key(&key) {
                let v = self.read_doc(cx, &r).await?;
                cache.insert(key.clone(), v);
            }
            let doc = &cache[&key];
            let asset = self.asset_of(&r.asset);
            // Text: status and identifiers, flags given as words, labelled words.
            let pointer = self.subst(&r.pointer);
            let num = match (&r.after, r.units) {
                _ if r.regex.is_some() => pointer_text(doc, &pointer).and_then(|t| {
                    let re = regex::Regex::new(r.regex.as_deref().unwrap_or_default()).ok()?;
                    let c = re.captures(&t)?;
                    let m = c.get(1).or_else(|| c.get(0))?.as_str();
                    if r.units {
                        with_unit(m)
                    } else {
                        leading_number(m.trim())
                    }
                }),
                (Some(sep), units) => pointer_text(doc, &pointer).and_then(|t| {
                    let part = t.rsplit_once(sep.as_str()).map_or(t.as_str(), |(_, b)| b);
                    if units {
                        with_unit(part)
                    } else {
                        leading_number(part)
                    }
                }),
                (None, true) => pointer_text(doc, &pointer).and_then(|t| with_unit(&t)),
                (None, false) => pointer_number(doc, &pointer),
            };
            if text_channel(r.channel) || (num.is_none() && !r.true_when_text.is_empty()) {
                let Some(t) = pointer_text(doc, &pointer) else {
                    continue;
                };
                // No identifier: empty or a placeholder such as `--`.
                if r.channel == Channel::Identifier && t.chars().all(|c| c == '-') {
                    continue;
                }
                let v = if r.true_when_text.is_empty() {
                    Value::Text(r.labels.get(&t).cloned().unwrap_or(t))
                } else {
                    Value::Bool(r.true_when_text.contains(&t))
                };
                out.push(ChannelUpdate::new(asset, r.channel, v, now));
                continue;
            }
            let Some(mut x) = num.or(r.missing) else {
                continue;
            };
            if let Some(m) = &r.at_most
                && pointer_number(doc, &self.subst(m)).is_some_and(|m| x > m)
            {
                x = 0.0;
            }
            if let Some(t) = &r.times {
                let Some(y) = pointer_number(doc, &self.subst(t)) else {
                    continue;
                };
                x *= y;
            }
            if let Some(t) = &r.times_regex {
                let y = pointer_text(doc, &pointer).and_then(|txt| {
                    let re = regex::Regex::new(t).ok()?;
                    let c = re.captures(&txt)?;
                    leading_number(c.get(1).or_else(|| c.get(0))?.as_str().trim())
                });
                let Some(y) = y else {
                    continue;
                };
                x *= y;
            }
            x = x * r.scale + r.offset;
            if let Some(f) = &r.negate_if
                && pointer_number(doc, &self.subst(f)).is_some_and(|v| v != 0.0)
            {
                x = -x;
            }
            if r.negate {
                x = -x;
            }
            let fake = crate::profile::Read {
                asset: None,
                channel: r.channel,
                reg: crate::profile::Register {
                    table: crate::modbus::Table::Holding,
                    address: 0,
                    ty: crate::codec::RegType::U16,
                    word_order: None,
                    write: None,
                    stride: None,
                    unit: None,
                },
                scale: 1.0,
                offset: 0.0,
                negate: false,
                true_when: r.true_when.clone(),
                labels: r.labels.clone(),
                true_when_text: Vec::new(),
                max_raw: None,
                min_raw: None,
                shift: 0,
                mask: None,
                times: None,
                exponent: None,
                every: None,
                firmware_min: None,
                firmware_max: None,
                add: false,
                sign_from: None,
                percent_of_nominal: false,
            };
            if r.add
                && let Some(prev) = out
                    .iter_mut()
                    .rev()
                    .find(|u| u.asset == asset && u.channel == r.channel)
                && let Some(p) = prev.value.as_f64()
            {
                prev.value = channel_value(r.channel, p + x, Some(&fake));
                continue;
            }
            out.push(ChannelUpdate::new(
                asset,
                r.channel,
                channel_value(r.channel, x, Some(&fake)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let def = self
            .profile
            .control
            .iter()
            .find(|c| c.control == control && self.asset_of(&c.asset) == asset)
            .cloned()
            .ok_or_else(|| Error::Unsupported(format!("{asset}: {control}")))?;
        if self.unresolved(&def.path) {
            return Err(Error::Unsupported(format!("{asset}: {control} (not configured)")));
        }
        if !def.before.is_empty() && self.prepared.insert((asset.to_owned(), control)) {
            for c in &def.before {
                self.call(cx, c, 0.0, None).await?;
            }
        }
        for c in &def.before_each {
            self.call(cx, c, 0.0, None).await?;
        }
        // Enumerated values.
        let key = match value {
            Value::Text(t) => Some(t.clone()),
            Value::Bool(b) => Some(b.to_string()),
            Value::SgReady(s) => Some(s.number().to_string()),
            Value::Number(n) if n.fract() == 0.0 => Some(format!("{}", *n as i64)),
            _ => None,
        };
        if !def.sequences.is_empty() {
            let seq = key
                .as_ref()
                .and_then(|k| def.sequences.get(k))
                .ok_or_else(|| Error::Unsupported(format!("{asset}: {control} {value}")))?
                .clone();
            for c in &seq {
                self.call(cx, c, 0.0, None).await?;
            }
            // A single request is repeated on refresh like any other control.
            if let [c] = seq.as_slice() {
                self.last
                    .insert((asset.to_owned(), control), (c.clone(), 0.0, None));
            }
            return Ok(ApplyOutcome::Applied { read_back: None });
        }
        let text = key.as_ref().and_then(|k| def.values.get(k)).cloned();
        let num = match value {
            Value::Soc(s) => Some(s.as_percent()),
            v => v.as_f64(),
        };
        let mut x = match (&text, num) {
            (_, Some(x)) => x,
            (Some(_), None) => 0.0,
            (None, None) => return Err(Error::Unsupported(format!("value {value}"))),
        };
        if let Some(m) = def.min {
            x = x.max(m);
        }
        if let Some(m) = def.max {
            x = x.min(m);
        }
        if let Some(z) = def.zero_below
            && x.abs() < z
        {
            x = 0.0;
        }
        let raw = x.abs() / def.scale;
        let call = match (&def.when_zero, &def.when_negative) {
            (Some(z), _) if x == 0.0 && text.is_none() => z.clone(),
            (_, Some(n)) if x < 0.0 => n.clone(),
            _ => Call {
                method: def.method.clone(),
                path: def.path.clone(),
                body: def.body.clone(),
                content_type: None,
            },
        };
        let raw = if x < 0.0 && def.when_negative.is_none() {
            -raw
        } else {
            raw
        };
        if x > 0.0 {
            for c in &def.when_positive {
                self.call(cx, c, raw, None).await?;
            }
        }
        self.call(cx, &call, raw, text.as_deref()).await?;
        self.last
            .insert((asset.to_owned(), control), (call, raw, text.clone()));
        let rb = match &def.read_back {
            Some((path, ptr)) => {
                let v = self.fetch(cx, path).await?;
                pointer_number(&v, ptr).map(|r| match value {
                    Value::Bool(_) => Value::Bool(r != 0.0),
                    _ => Value::Number(r * def.scale),
                })
            }
            None => None,
        };
        let want = match value {
            Value::Bool(_) => value.clone(),
            _ => Value::Number(x),
        };
        Ok(outcome(&want, rb, def.tolerance.max(def.scale.abs() / 2.0)))
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        for def in self.profile.control.clone() {
            if let Some(seq) = def.release_to.as_ref().and_then(|k| def.sequences.get(k)) {
                for c in seq {
                    self.call(cx, c, 0.0, None).await?;
                }
            } else if let Some(c) = &def.release_call {
                self.call(cx, c, 0.0, None).await?;
            } else if let Some(v) = def.release {
                let c = Call {
                    method: def.method.clone(),
                    path: def.path.clone(),
                    body: def.body.clone(),
                    content_type: None,
                };
                self.call(cx, &c, v / def.scale, None).await?;
            }
        }
        self.prepared.clear();
        self.last.clear();
        Ok(())
    }

    fn keepalive_interval(&self) -> Option<core::time::Duration> {
        self.profile.refresh
    }

    async fn keepalive(&mut self, cx: &DriverCx) -> Result<()> {
        let Some(every) = self.profile.refresh else {
            return Ok(());
        };
        let now = cx.now();
        if self
            .last_refresh
            .is_some_and(|t| now.as_second() - t.as_second() < every.as_secs() as i64)
        {
            return Ok(());
        }
        self.last_refresh = Some(now);
        if let Some(h) = self.profile.heartbeat.clone() {
            self.call(cx, &h, 0.0, None).await?;
        }
        for (c, raw, text) in self.last.values().cloned().collect::<Vec<_>>() {
            self.call(cx, &c, raw, text.as_deref()).await?;
        }
        Ok(())
    }
}

/// HTTP method helper for drivers that need one.
pub fn method(m: &str) -> Method {
    match m.to_ascii_uppercase().as_str() {
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "PATCH" => Method::Patch,
        "DELETE" => Method::Delete,
        _ => Method::Get,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn xml_text_units_and_selectors() {
        let d = super::xml_to_json(r#"<values><value id="detailsPowerValue">1.25 kW</value><value id="energyValue">12 kWh</value></values>"#).unwrap();
        let t = super::pointer_text(&d, "/values/value/[@id=detailsPowerValue]/#text").unwrap();
        assert_eq!(super::with_unit(&t), Some(1250.0));
        assert_eq!(super::with_unit("350 W"), Some(350.0));
        assert_eq!(super::with_unit("3 MWh"), Some(3e6));
        assert!(super::glob_match(
            "kiwigrid_location_*_power_in",
            "kiwigrid_location_standard_ab12_harmonized_power_in"
        ));
        assert!(!super::glob_match("a*_in", "a_out"));
        let k = serde_json::json!([{"deviceModel": [{"deviceClass": "x"}, {"deviceClass": "Loc"}], "v": 7}]);
        assert_eq!(
            super::pointer_number(&k, "/[deviceModel.*.deviceClass=Loc]/v"),
            Some(7.0)
        );
        let j = serde_json::json!({"s": [{"id": 0, "type": "current", "value": 1}, {"id": 0, "type": "activePower", "value": 42}]});
        assert_eq!(
            super::pointer_number(&j, "/s/[id=0&type=activePower]/value"),
            Some(42.0)
        );
    }

    #[test]
    fn oauth_addresses_and_codes() {
        let o = super::OAuth {
            authorize: "https://id.example/authorize".into(),
            token: "https://id.example/token".into(),
            client_id: "{client_id}".into(),
            client_secret: None,
            redirect_uri: "http://localhost:4200/".into(),
            scope: "IoT User offline_access".into(),
            pkce: true,
            extra: Default::default(),
        };
        let params: BTreeMap<String, String> = [("client_id".to_owned(), "abc".to_owned())].into();
        let (v, c) = super::pkce();
        assert!(v.len() >= 43 && c.len() == 43);
        let u = o.authorize_url(&params, "st", &c);
        assert!(u.starts_with("https://id.example/authorize?response_type=code&client_id=abc&redirect_uri=http%3A%2F%2Flocalhost%3A4200%2F"));
        assert!(u.contains("scope=IoT+User+offline_access") && u.contains("code_challenge_method=S256"));
        assert_eq!(
            super::code_from("http://localhost:4200/?code=xyz&state=st").as_deref(),
            Some("xyz")
        );
        assert_eq!(super::code_from("  xyz ").as_deref(), Some("xyz"));
    }

    #[test]
    fn xml_rpc_members_by_name() {
        let x = "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><methodResponse><params><param><value><struct><member><name>POWER</name><value><double>123.4</double></value></member><member><name>ENERGY_COUNTER</name><value><double>5000.0</double></value></member></struct></value></param></params></methodResponse>";
        let v = super::xml_to_json(x).unwrap();
        assert_eq!(
            super::pointer_number(
                &v,
                "/methodResponse/params/param/value/struct/member/[name=POWER]/value/double"
            ),
            Some(123.4)
        );
        let one = "<methodResponse><params><param><value><struct><member><name>STATE</name><value><boolean>1</boolean></value></member></struct></value></param></params></methodResponse>";
        let v = super::xml_to_json(one).unwrap();
        assert_eq!(
            super::pointer_number(
                &v,
                "/methodResponse/params/param/value/struct/member/[name=STATE]/value/boolean"
            ),
            Some(1.0)
        );
        assert_eq!(
            super::pointer_number(
                &v,
                "/methodResponse/params/param/value/struct/member/[name=OTHER]/value/boolean"
            ),
            None
        );
    }

    #[test]
    fn xml_reads_like_json() {
        let x = r#"<?xml version="1.0" encoding="UTF8"?><SMARTPLUG id="edimax"><CMD id="get"><Device.System.Power.State>ON</Device.System.Power.State><NOW_POWER><Device.System.Power.NowPower>12.5</Device.System.Power.NowPower></NOW_POWER></CMD></SMARTPLUG>"#;
        let v = super::xml_to_json(x).unwrap();
        assert_eq!(
            super::pointer_number(&v, "/SMARTPLUG/CMD/NOW_POWER/Device.System.Power.NowPower"),
            Some(12.5)
        );
        assert_eq!(
            super::pointer_text(&v, "/SMARTPLUG/CMD/Device.System.Power.State").as_deref(),
            Some("ON")
        );
        assert_eq!(
            super::pointer_text(&v, "/SMARTPLUG/@id").as_deref(),
            Some("edimax")
        );
        let v = super::xml_to_json("<a><b>1</b><b>2</b></a>").unwrap();
        assert_eq!(super::pointer_number(&v, "/a/b/1"), Some(2.0));
    }

    use super::*;
    use openhems_http::{Response, ScriptedHttp};
    use std::sync::Arc;

    const P: &str = r#"
id = "test-relay"
vendor = "Test"
model = "Relay"
[[assets]]
key = "relay"
kind = "load"
[[read]]
channel = "power"
path = "/rpc/Switch.GetStatus?id=0"
pointer = "/apower"
[[read]]
channel = "switch_state"
path = "/rpc/Switch.GetStatus?id=0"
pointer = "/output"
[[control]]
control = "switch"
path = "/rpc/Switch.Set?id=0&on={bool}"
read_back = ["/rpc/Switch.GetStatus?id=0", "/output"]
release = 0
"#;

    #[tokio::test]
    async fn reads_and_switches() {
        let http = Arc::new(ScriptedHttp::new());
        http.on(
            "GetStatus",
            Response::ok(r#"{"id":0,"output":false,"apower":0.0}"#),
        );
        http.on("Switch.Set", Response::ok(r#"{"was_on":false}"#));
        http.on(
            "GetStatus",
            Response::ok(r#"{"id":0,"output":true,"apower":812.5}"#),
        );
        struct C;
        impl crate::Clock for C {
            fn now(&self) -> jiff::Timestamp {
                "2026-11-30T10:00:00Z".parse().unwrap()
            }
        }
        let cx = DriverCx::new(Arc::new(C), http.clone());
        let mut d = HttpDriver::new(HttpProfile::parse(P).unwrap(), "http://192.0.2.5/", None, None);
        let u = d.poll(&cx).await.unwrap();
        assert_eq!(u.len(), 2);
        assert_eq!(u[1].value, Value::Bool(false));
        let o = d
            .apply(&cx, "relay", Control::Switch, &Value::Bool(true))
            .await
            .unwrap();
        assert!(o.is_applied(), "{o:?}");
        let sent = http.sent();
        assert_eq!(sent.len(), 3, "one GET for both reads");
        assert_eq!(sent[1].url, "http://192.0.2.5/rpc/Switch.Set?id=0&on=true");
    }

    #[tokio::test]
    async fn sonnen_glitch_filter_slave_mode_and_release() {
        let http = Arc::new(ScriptedHttp::new());
        // Charging 1200 W; the discharge value is a glitch above the inverter maximum.
        http.on(
            "/rest/devices/battery",
            Response::ok(r#"{"M03":0,"M30":50,"M31":10,"M34":65535,"M35":1200,"M37":1,"M38":0,"M39":0,"M41":1,"S65":4600}"#),
        );
        struct C;
        impl crate::Clock for C {
            fn now(&self) -> jiff::Timestamp {
                "2026-12-01T10:00:00Z".parse().unwrap()
            }
        }
        let cx = DriverCx::new(Arc::new(C), http.clone());
        let p = HttpProfile::parse(include_str!("../../../profiles/http/sonnenbatterie-eco56.toml")).unwrap();
        let mut d = HttpDriver::new(p, "http://192.0.2.7:7979", None, None);
        let u = d.poll(&cx).await.unwrap();
        assert!(u.iter().any(|x| x.asset == "battery"
            && x.channel == Channel::Power
            && x.value == Value::Power(openhems_units::Power::watts(1200.0))));
        http.on("C06", Response::ok(""));
        http.on("C24", Response::ok(""));
        d.apply(
            &cx,
            "battery",
            Control::PowerSetpoint,
            &Value::Power(openhems_units::Power::watts(2500.0)),
        )
        .await
        .unwrap();
        http.on("C06", Response::ok(""));
        d.release(&cx).await.unwrap();
        let sent = http.sent();
        let puts: Vec<(&str, String)> = sent[1..]
            .iter()
            .map(|r| {
                let body = r.body.as_deref().map(String::from_utf8_lossy).unwrap_or_default();
                (r.url.rsplit('/').next().unwrap(), body.into_owned())
            })
            .collect();
        assert_eq!(
            puts,
            vec![("C06", "55".into()), ("C24", "2500".into()), ("C06", "10".into())]
        );
    }

    #[tokio::test]
    async fn html_power_from_two_numbers() {
        let p = r#"
id = "t"
vendor = "T"
model = "T"
[[assets]]
key = "battery"
kind = "battery"
[[read]]
channel = "power"
path = "/getbmsdata"
pointer = ""
regex = '<td>Current</td>\s*<td>\s*(-?[0-9.]+)'
times_regex = '<td>SumSerialCellVoltage</td>\s*<td>\s*(-?[0-9.]+)'
"#;
        let http = Arc::new(ScriptedHttp::new());
        http.on(
            "getbmsdata",
            Response::ok("<tr><td>SumSerialCellVoltage</td><td>256.0V</td></tr><tr><td>Current</td><td>-5.000A</td></tr>"),
        );
        struct C;
        impl crate::Clock for C {
            fn now(&self) -> jiff::Timestamp {
                "2026-11-30T10:00:00Z".parse().unwrap()
            }
        }
        let cx = DriverCx::new(Arc::new(C), http.clone());
        let mut d = HttpDriver::new(HttpProfile::parse(p).unwrap(), "http://192.0.2.5", None, None);
        let u = d.poll(&cx).await.unwrap();
        assert_eq!(u[0].value, Value::Power(openhems_units::Power::watts(-1280.0)));
    }

    #[test]
    fn units_with_separators() {
        assert_eq!(with_unit("2,223.20 kWh"), Some(2_223_200.0));
        assert_eq!(with_unit("2.223,20 kWh"), Some(2_223_200.0));
        assert_eq!(with_unit("17,46 W"), Some(17.46));
        assert_eq!(with_unit("1.2 kW"), Some(1200.0));
        assert_eq!(with_unit("350"), Some(350.0));
    }

    #[test]
    fn pointers_select_count_from_the_end_and_strip_units() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"values":[{"obis":"1.8.0","value":12.5},{"obis":"1.7.0","value":"812 W"}],"t":[[1,2],[3,4]]}"#,
        )
        .unwrap();
        assert_eq!(pointer_number(&v, "/values/[obis=1.7.0]/value"), Some(812.0));
        assert_eq!(pointer_number(&v, "/values/[obis=1.8.0]/value"), Some(12.5));
        assert_eq!(pointer_number(&v, "/t/-1/1"), Some(4.0));
        assert_eq!(pointer_number(&v, "/values/[obis=2.8.0]/value"), None);
    }
}
