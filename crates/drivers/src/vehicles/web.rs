//! Browser-like sign-in for vehicle clouds: cookies, redirects followed one at a time,
//! HTML login forms and PKCE.

use std::sync::Arc;

use base64::Engine;
use openhems_driver::{Error, Result};
use openhems_http::{Http, Method, Request, Response};
use sha2::Digest;
use url::Url;

#[derive(Clone, Debug)]
struct Cookie {
    domain: String,
    path: String,
    name: String,
    value: String,
}

/// An HTTP session that keeps cookies and follows redirects step by step.
pub struct Session {
    http: Arc<dyn Http>,
    jar: Vec<Cookie>,
    /// User agent sent with every request (some sign-in pages expect a browser).
    pub user_agent: String,
}

/// Where a redirect chain ended.
pub struct Landing {
    /// The last response (the page shown, or the redirect that matched `stop`).
    pub response: Response,
    /// URL of the last request, or the redirect target that matched `stop`.
    pub url: Url,
    /// Whether the chain stopped at a redirect that matched `stop`.
    pub stopped: bool,
}

impl Session {
    pub fn new(http: Arc<dyn Http>) -> Self {
        Self {
            http,
            jar: Vec::new(),
            user_agent: "Mozilla/5.0 (Linux; Android 13) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Mobile Safari/537.36"
                .into(),
        }
    }

    pub fn clear_cookies(&mut self) {
        self.jar.clear();
    }

    /// Value of a cookie for any domain.
    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.jar.iter().find(|c| c.name == name).map(|c| c.value.as_str())
    }

    fn cookie_header(&self, url: &Url) -> Option<String> {
        let host = url.host_str()?.to_ascii_lowercase();
        let path = url.path();
        let v: Vec<String> = self
            .jar
            .iter()
            .filter(|c| host == c.domain || host.ends_with(&format!(".{}", c.domain)))
            .filter(|c| path.starts_with(&c.path))
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        (!v.is_empty()).then(|| v.join("; "))
    }

    fn store(&mut self, url: &Url, resp: &Response) {
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        for (k, v) in &resp.headers {
            if !k.eq_ignore_ascii_case("set-cookie") {
                continue;
            }
            let mut parts = v.split(';');
            let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else {
                continue;
            };
            let mut c = Cookie {
                domain: host.clone(),
                path: "/".into(),
                name: name.trim().to_owned(),
                value: value.trim().to_owned(),
            };
            let mut expired = false;
            for a in parts {
                let (ak, av) = a.split_once('=').unwrap_or((a, ""));
                match ak.trim().to_ascii_lowercase().as_str() {
                    "domain" => c.domain = av.trim().trim_start_matches('.').to_ascii_lowercase(),
                    "path" => c.path = av.trim().to_owned(),
                    "max-age" => expired = av.trim().parse::<i64>().is_ok_and(|n| n <= 0),
                    _ => {}
                }
            }
            self.jar
                .retain(|x| !(x.name == c.name && x.domain == c.domain && x.path == c.path));
            if !expired {
                self.jar.push(c);
            }
        }
    }

    /// Sends one request with the session's cookies, without following redirects.
    pub async fn send(&mut self, mut req: Request) -> Result<Response> {
        let url = Url::parse(&req.url).map_err(|e| Error::Config(format!("{}: {e}", req.url)))?;
        if let Some(c) = self.cookie_header(&url) {
            // Cookies the request brings itself come first.
            match req
                .headers
                .iter_mut()
                .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            {
                Some((_, v)) => *v = format!("{v}; {c}"),
                None => req = req.header("Cookie", c),
            }
        }
        if !req
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
        {
            req = req.header("User-Agent", self.user_agent.clone());
        }
        let resp = self
            .http
            .send(req.no_redirect())
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        self.store(&url, &resp);
        Ok(resp)
    }

    /// Sends a request and follows redirects until a page answers or a redirect target
    /// matches `stop` (an app's redirect URI that is not meant to be loaded).
    pub async fn follow(&mut self, req: Request, stop: impl Fn(&Url) -> bool) -> Result<Landing> {
        let mut req = req;
        for _ in 0..20 {
            let url = Url::parse(&req.url).map_err(|e| Error::Config(format!("{}: {e}", req.url)))?;
            let resp = self.send(req.clone()).await?;
            if !(300..400).contains(&resp.status) {
                return Ok(Landing {
                    response: resp,
                    url,
                    stopped: false,
                });
            }
            let Some(loc) = resp.header("location") else {
                return Ok(Landing {
                    response: resp,
                    url,
                    stopped: false,
                });
            };
            let next = url
                .join(loc)
                .map_err(|e| Error::Protocol(format!("redirect {loc}: {e}")))?;
            if stop(&next) {
                return Ok(Landing {
                    response: resp,
                    url: next,
                    stopped: true,
                });
            }
            // 307 and 308 keep method and body.
            req = if matches!(resp.status, 307 | 308) {
                Request {
                    url: next.to_string(),
                    ..req
                }
            } else {
                Request::get(next.to_string())
            };
            if req.method == Method::Get {
                req.body = None;
                req.headers
                    .retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
            }
        }
        Err(Error::Protocol("too many redirects".into()))
    }
}

/// An HTML form: where it posts and its prefilled fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Form {
    pub action: String,
    pub fields: Vec<(String, String)>,
}

impl Form {
    pub fn set(&mut self, name: &str, value: &str) {
        match self.fields.iter_mut().find(|(k, _)| k == name) {
            Some(f) => f.1 = value.to_owned(),
            None => self.fields.push((name.to_owned(), value.to_owned())),
        }
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// The form as a POST to its action, resolved against the page URL.
    pub fn request(&self, page: &Url) -> Result<Request> {
        let action = if self.action.is_empty() {
            page.clone()
        } else {
            page.join(&html_unescape(&self.action))
                .map_err(|e| Error::Protocol(format!("form action: {e}")))?
        };
        let pairs: Vec<(&str, &str)> = self
            .fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        Ok(Request::post(action.to_string()).form(&pairs))
    }
}

/// A pattern matching `word` in any letter case (without Unicode case tables).
fn any_case(word: &str) -> String {
    word.chars()
        .map(|c| {
            if c.is_ascii_alphabetic() {
                format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase())
            } else {
                regex::escape(&c.to_string())
            }
        })
        .collect()
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(
        r#"\b{}\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#,
        any_case(name)
    ))
    .ok()?;
    let c = re.captures(tag)?;
    c.get(1)
        .or_else(|| c.get(2))
        .or_else(|| c.get(3))
        .map(|m| html_unescape(m.as_str()))
}

/// The first form of a page whose opening tag contains `marker` (an id or action part),
/// or the first form when `marker` is empty.
pub fn form(html: &str, marker: &str) -> Option<Form> {
    let lower = html.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("<form") {
        let start = from + i;
        let tag_end = start + lower[start..].find('>')?;
        let tag = &html[start..=tag_end];
        let end = lower[tag_end..]
            .find("</form")
            .map_or(html.len(), |e| tag_end + e);
        if marker.is_empty() || tag.contains(marker) {
            let body = &html[tag_end..end];
            let mut fields = Vec::new();
            let re = regex::Regex::new(&format!(r"(?s)<{}\b[^>]*>", any_case("input"))).expect("regex");
            for m in re.find_iter(body) {
                let t = m.as_str();
                if let Some(n) = attr(t, "name") {
                    fields.push((n, attr(t, "value").unwrap_or_default()));
                }
            }
            return Some(Form {
                action: attr(tag, "action").unwrap_or_default(),
                fields,
            });
        }
        from = end;
    }
    None
}

pub fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x2F;", "/")
        .replace("&#x3D;", "=")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// A query or fragment parameter of a URL.
pub fn param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .chain(url::form_urlencoded::parse(
            url.fragment().unwrap_or("").as_bytes(),
        ))
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

/// Letters and digits.
pub fn random_string(n: usize) -> String {
    use rand::Rng;
    const C: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut r = rand::thread_rng();
    (0..n).map(|_| C[r.gen_range(0..C.len())] as char).collect()
}

/// PKCE verifier and S256 challenge.
pub fn pkce() -> (String, String) {
    let verifier = random_string(64);
    let challenge =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// The payload of a JWT (no signature check), for expiry and account ids.
pub fn jwt_claims(token: &str) -> Option<serde_json::Value> {
    let p = token.split('.').nth(1)?;
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(p.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&b).ok()
}

/// A JSON value embedded in a page as `name = {...}` or `"name":{...}` (sign-in pages that
/// carry their state in a script).
pub fn embedded_json(html: &str, name: &str) -> Option<serde_json::Value> {
    let i = html.find(name)?;
    let rest = &html[i + name.len()..];
    let start = rest.find(['{', '['])?;
    let bytes = &rest.as_bytes()[start..];
    let (mut depth, mut in_str, mut esc) = (0i32, false, false);
    for (j, &b) in bytes.iter().enumerate() {
        if in_str {
            match (esc, b) {
                (true, _) => esc = false,
                (false, b'\\') => esc = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return serde_json::from_slice(&bytes[..=j]).ok();
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_and_embedded_state() {
        let html = r#"<html><form id="other" action="/x"><input name="a" value="1"></form>
            <form method="POST" id="emailPasswordForm" action="/signin-service/v1/login?x=1&amp;y=2">
            <input type="hidden" name="_csrf" value="abc"/><input type='hidden' name='relayState' value='r1'>
            <input name="email"></form>
            <script>window._IDK = {"templateModel":{"hmac":"h1","postAction":"login/authenticate"},"csrf_token":"c"};</script>"#;
        let f = form(html, "emailPasswordForm").unwrap();
        assert_eq!(f.action, "/signin-service/v1/login?x=1&y=2");
        assert_eq!(f.get("_csrf"), Some("abc"));
        assert_eq!(f.get("relayState"), Some("r1"));
        assert_eq!(f.get("email"), Some(""));
        let j = embedded_json(html, "window._IDK").unwrap();
        assert_eq!(j["templateModel"]["hmac"], "h1");
        let u = Url::parse("myapp://cb?code=c1#state=s&access_token=t").unwrap();
        assert_eq!(param(&u, "code").as_deref(), Some("c1"));
        assert_eq!(param(&u, "access_token").as_deref(), Some("t"));
    }
}
