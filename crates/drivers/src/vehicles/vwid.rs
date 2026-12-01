//! Sign-in at the Volkswagen group identity service (VW, Audi, Škoda, SEAT, Cupra),
//! as the makers' apps do it: open the authorize address, fill in e-mail and password,
//! and read the code from the app address the service redirects to at the end.

use openhems_driver::{Error, Result};
use openhems_http::Request;
use url::Url;

use super::web::{self, Session};

pub const BASE: &str = "https://identity.vwgroup.io";
pub const AUTHORIZE: &str = "https://identity.vwgroup.io/oidc/v1/authorize";

/// The parameters of the app address the sign-in ended on (code, tokens), and the PKCE
/// verifier when a code was asked for.
pub struct Outcome {
    pub params: Vec<(String, String)>,
    pub verifier: Option<String>,
    /// The web page the sign-in ended on, for services whose redirect address is a web
    /// portal rather than an app address.
    pub landed: Option<Url>,
}

impl Outcome {
    pub fn get(&self, k: &str) -> Option<&str> {
        self.params.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
}

/// Turns the JavaScript object literal of `window._IDK` into JSON.
pub fn idk(html: &str) -> Option<serde_json::Value> {
    let i = html.find("window._IDK")?;
    let rest = &html[i..];
    let start = rest.find('{')?;
    // The object ends before the first `;` or `<` after a closing brace at depth 0.
    let mut depth = 0i32;
    let mut end = None;
    let mut in_str: Option<char> = None;
    for (j, c) in rest[start..].char_indices() {
        if let Some(q) = in_str {
            if c == q {
                in_str = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => in_str = Some(c),
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(start + j + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let obj = &rest[start..end?];
    let quoted = obj.replace('\'', "\"");
    let keys = regex::Regex::new(r#"([\{,\s])([A-Za-z_][A-Za-z0-9_]*)\s*:"#).ok()?;
    let j = keys.replace_all(&quoted, r#"$1"$2":"#);
    let trailing = regex::Regex::new(r",\s*([\}\]])").ok()?;
    let j = trailing.replace_all(&j, "$1");
    serde_json::from_str(&j).ok()
}

fn not_https(u: &Url) -> bool {
    u.scheme() != "https"
}

/// Signs in and returns the parameters of the final app redirect.
pub async fn login(
    s: &mut Session,
    auth: &str,
    params: &[(&str, &str)],
    user: &str,
    password: &str,
) -> Result<Outcome> {
    let mut u = Url::parse(auth).map_err(|e| Error::Config(e.to_string()))?;
    let wants_code = params
        .iter()
        .any(|(k, v)| *k == "response_type" && v.contains("code"));
    let (verifier, challenge) = web::pkce();
    {
        let mut q = u.query_pairs_mut();
        for (k, v) in params {
            q.append_pair(k, v);
        }
        q.append_pair("nonce", &web::random_string(43));
        q.append_pair("state", &web::random_string(32));
        if wants_code {
            q.append_pair("code_challenge_method", "S256");
            q.append_pair("code_challenge", &challenge);
        }
    }
    let page = s.follow(Request::get(u.to_string()), not_https).await?;
    if page.stopped {
        return finish(page.url, wants_code.then_some(verifier));
    }
    let html = page.response.text();
    let landing = if let Some(f) = web::form(&html, "emailPasswordForm") {
        // Two steps: e-mail, then the password with the values of the second page.
        let mut f1 = f.clone();
        f1.set("email", user);
        f1.fields
            .retain(|(k, _)| ["_csrf", "relayState", "hmac", "email"].contains(&k.as_str()));
        let base = Url::parse(BASE).expect("url");
        let r1 = s.follow(f1.request(&base)?, not_https).await?;
        let html2 = r1.response.text();
        let idk = idk(&html2).ok_or_else(|| Error::Protocol("sign-in page without data".into()))?;
        let tm = &idk["templateModel"];
        if let Some(e) = tm["error"].as_str().filter(|e| !e.is_empty()) {
            return Err(Error::Device(format!("sign-in: {e}")));
        }
        let post = base
            .join(&f.action)
            .map_err(|e| Error::Protocol(e.to_string()))?
            .to_string();
        let post = match (tm["identifierUrl"].as_str(), tm["postAction"].as_str()) {
            (Some(a), Some(b)) => post.replace(a, b),
            _ => post,
        };
        let csrf = idk["csrf_token"].as_str().unwrap_or("").to_owned();
        let req = Request::post(post).form(&[
            ("_csrf", &csrf),
            ("relayState", tm["relayState"].as_str().unwrap_or("")),
            ("hmac", tm["hmac"].as_str().unwrap_or("")),
            ("email", user),
            ("password", password),
        ]);
        s.follow(req, not_https).await?
    } else {
        let f = web::form(&html, "").ok_or_else(|| Error::Protocol("sign-in form not found".into()))?;
        let state = f
            .get("state")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| Error::Protocol("sign-in state not found".into()))?
            .to_owned();
        let req = Request::post(format!("{BASE}/u/login?state={state}")).form(&[
            ("username", user),
            ("password", password),
            ("state", &state),
        ]);
        s.follow(req, not_https).await?
    };
    let landing = skip_consent(s, landing).await?;
    if landing.stopped {
        return finish(landing.url, wants_code.then_some(verifier));
    }
    let path = landing.url.path().to_owned();
    let on_identity = landing.url.host_str() == Url::parse(BASE).ok().as_ref().and_then(|b| b.host_str());
    if !on_identity && landing.response.status < 400 && !path.contains("/consent") {
        return Ok(Outcome {
            params: Vec::new(),
            verifier: None,
            landed: Some(landing.url),
        });
    }
    if path.contains("/consent") || path.contains("/terms") {
        return Err(Error::Device(format!(
            "new terms to accept: sign in once in the maker's app or at {}",
            landing.url
        )));
    }
    Err(Error::Device(format!(
        "sign-in did not complete (HTTP {} at {}); check e-mail and password",
        landing.response.status,
        landing.url.path()
    )))
}

async fn skip_consent(s: &mut Session, l: web::Landing) -> Result<web::Landing> {
    if l.stopped {
        return Ok(l);
    }
    // Marketing consent with a callback that continues the sign-in.
    if l.url.path().contains("/consent/marketing/")
        && let Some(cb) = web::param(&l.url, "callback")
    {
        return s.follow(Request::get(cb), not_https).await;
    }
    if l.url.path() == "/v2/login/ui/marketing-consent" {
        let html = l.response.text();
        let d = idk(&html).map(|v| v["Data"].clone()).unwrap_or_default();
        let mut form: Vec<(String, String)> = Vec::new();
        for ch in d["channels"].as_array().into_iter().flatten() {
            if let Some(id) = ch["channelId"].as_str().filter(|s| !s.is_empty()) {
                let v = if ch["channelType"].as_str() == Some("BOUND_TO_BASIC_AGREEMENT") {
                    "true"
                } else {
                    "not_used"
                };
                form.push((format!("channel{id}"), v.into()));
            }
        }
        for (k, src) in [
            ("state", "state"),
            ("relayState", "relayStateToken"),
            ("mdKey", "mdKey"),
            ("mdLanguage", "mdLanguage"),
        ] {
            if let Some(v) = d[src].as_str().filter(|s| !s.is_empty()) {
                form.push((k.into(), v.into()));
            }
        }
        let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let skip = l
            .url
            .join("marketing-consent/skip")
            .map_err(|e| Error::Protocol(e.to_string()))?;
        return s
            .follow(Request::post(skip.to_string()).form(&pairs), not_https)
            .await;
    }
    Ok(l)
}

fn finish(u: Url, verifier: Option<String>) -> Result<Outcome> {
    let params: Vec<(String, String)> = u
        .query_pairs()
        .chain(url::form_urlencoded::parse(u.fragment().unwrap_or("").as_bytes()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if let Some((_, e)) = params.iter().find(|(k, _)| k == "error") {
        return Err(Error::Device(format!("sign-in: {e}")));
    }
    Ok(Outcome {
        params,
        verifier,
        landed: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idk_object_literal() {
        let html = "<script>window._IDK = {\n templateModel: {hmac: 'h2', relayState: 'r2', postAction: 'login/authenticate', identifierUrl: 'login/identifier', error: null,},\n csrf_token: 'c2',\n currentLocale: 'de'\n};</script>";
        let v = idk(html).unwrap();
        assert_eq!(v["templateModel"]["postAction"], "login/authenticate");
        assert_eq!(v["csrf_token"], "c2");
    }
}
