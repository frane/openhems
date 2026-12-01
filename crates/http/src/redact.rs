//! Removes secrets from what is logged: passwords, tokens and keys in URLs, headers and
//! bodies, so that logs can be shared in a bug report.

/// Names whose values are secrets (compared without case, as a part of the name).
const SECRET: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "pass",
    "secret",
    "token",
    "apikey",
    "api_key",
    "api-key",
    "key",
    "auth",
    "authorization",
    "cookie",
    "session",
    "pin",
    "code_verifier",
    "code",
    "signature",
    "sig",
    "localkey",
    "local_key",
    "credential",
];

/// Whether a field or parameter name holds a secret.
pub fn is_secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    // Names that merely contain these words but carry no secret.
    if [
        "keepalive",
        "monkey",
        "keyboard",
        "author",
        "pincode_required",
        "passive",
        "postcode",
        "countrycode",
    ]
    .iter()
    .any(|w| n == *w)
    {
        return false;
    }
    SECRET.iter().any(|s| n.contains(s))
}

/// A URL with the values of secret query parameters and any user info replaced.
pub fn url(u: &str) -> String {
    let (base, query) = match u.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (u, None),
    };
    // user:password@host
    let base = match base.split_once("://") {
        Some((scheme, rest)) => {
            let (auth, host) = match rest.split_once('/') {
                Some((a, h)) => (a, format!("/{h}")),
                None => (rest, String::new()),
            };
            match auth.rsplit_once('@') {
                Some((_, h)) => format!("{scheme}://***@{h}{host}"),
                None => base.to_owned(),
            }
        }
        None => base.to_owned(),
    };
    match query {
        None => base,
        Some(q) => {
            let q: Vec<String> = q
                .split('&')
                .map(|kv| match kv.split_once('=') {
                    Some((k, _)) if is_secret(k) => format!("{k}=***"),
                    _ => kv.to_owned(),
                })
                .collect();
            format!("{base}?{}", q.join("&"))
        }
    }
}

/// A body with the values of secret fields replaced: JSON objects (also nested), form
/// encoding and `name=value` text. Long bodies are cut to `max` characters.
pub fn body(b: &[u8], max: usize) -> String {
    let text = String::from_utf8_lossy(b);
    let out = if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) {
        json(&mut v);
        v.to_string()
    } else if !text.contains('\n') && text.contains('=') && !text.contains('<') {
        text.split('&')
            .map(|kv| match kv.split_once('=') {
                Some((k, _)) if is_secret(k) => format!("{k}=***"),
                _ => kv.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("&")
    } else {
        text.into_owned()
    };
    if out.len() > max {
        let mut end = max;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}… ({} bytes)", &out[..end], out.len())
    } else {
        out
    }
}

/// Replaces secret values in a JSON document in place.
pub fn json(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                if is_secret(k) && (x.is_string() || x.is_number()) {
                    *x = serde_json::Value::String("***".into());
                } else {
                    json(x);
                }
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(json),
        _ => {}
    }
}

/// Header value as logged: secrets hidden.
pub fn header(name: &str, value: &str) -> String {
    if is_secret(name) || name.eq_ignore_ascii_case("x-authorization") {
        "***".into()
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_secrets() {
        assert_eq!(
            url("https://a.b/x?sn=12&tokenId=abc&api_key=k"),
            "https://a.b/x?sn=12&tokenId=***&api_key=***"
        );
        assert_eq!(
            url("http://user:pw@10.0.0.2/status"),
            "http://***@10.0.0.2/status"
        );
        assert_eq!(
            body(
                br#"{"user":"me","password":"x","data":{"auth_key":"y","v":1}}"#,
                1000
            ),
            r#"{"data":{"auth_key":"***","v":1},"password":"***","user":"me"}"#
        );
        assert_eq!(body(b"login=123&password=secret", 100), "login=123&password=***");
        assert!(body(&[b'a'; 50], 10).starts_with("aaaaaaaaaa…"));
        assert!(!is_secret("keepalive"));
        assert_eq!(header("Authorization", "Bearer x"), "***");
    }
}
