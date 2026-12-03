//! HTTP digest authentication (RFC 7616): MD5 and SHA-256, `qop=auth`.

use md5::Md5;
use sha2::{Digest, Sha256};

/// Parameters of a `WWW-Authenticate: Digest …` challenge (or `X-Digest …`, the same
/// scheme under another name, which the answer then repeats).
#[derive(Debug, Default, PartialEq)]
pub struct Challenge {
    pub scheme: String,
    pub realm: String,
    pub nonce: String,
    pub opaque: Option<String>,
    pub algorithm: String,
    pub qop: Option<String>,
}

pub fn parse(header: &str) -> Option<Challenge> {
    let h = header.trim();
    let scheme = ["X-Digest", "Digest"]
        .into_iter()
        .find(|s| h.len() >= s.len() && h[..s.len()].eq_ignore_ascii_case(s))?;
    let rest = h[scheme.len()..].trim();
    let mut c = Challenge {
        scheme: scheme.into(),
        algorithm: "MD5".into(),
        ..Default::default()
    };
    let mut s = rest;
    while !s.is_empty() {
        let (k, after) = s.split_once('=')?;
        let k = k.trim().trim_start_matches(',').trim().to_ascii_lowercase();
        let after = after.trim_start();
        let (v, next) = if let Some(q) = after.strip_prefix('"') {
            let end = q.find('"')?;
            (&q[..end], &q[end + 1..])
        } else {
            let end = after.find(',').unwrap_or(after.len());
            (after[..end].trim(), &after[end..])
        };
        match k.as_str() {
            "realm" => c.realm = v.into(),
            "nonce" => c.nonce = v.into(),
            "opaque" => c.opaque = Some(v.into()),
            "algorithm" => c.algorithm = v.into(),
            "qop" => c.qop = Some(v.into()),
            _ => {}
        }
        s = next.trim_start().trim_start_matches(',').trim_start();
    }
    (!c.nonce.is_empty()).then_some(c)
}

fn hash(algorithm: &str, data: &str) -> String {
    let bytes: Vec<u8> = if algorithm.to_ascii_uppercase().starts_with("SHA-256") {
        Sha256::digest(data.as_bytes()).to_vec()
    } else {
        Md5::digest(data.as_bytes()).to_vec()
    };
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The `Authorization` header answering a challenge.
pub fn authorization(
    c: &Challenge,
    method: &str,
    uri: &str,
    user: &str,
    password: &str,
    cnonce: &str,
) -> String {
    let alg = &c.algorithm;
    let ha1 = hash(alg, &format!("{user}:{}:{password}", c.realm));
    let ha2 = hash(alg, &format!("{method}:{uri}"));
    let nc = "00000001";
    let auth = c
        .qop
        .as_deref()
        .is_some_and(|q| q.split(',').any(|x| x.trim() == "auth"));
    let response = if auth {
        hash(alg, &format!("{ha1}:{}:{nc}:{cnonce}:auth:{ha2}", c.nonce))
    } else {
        hash(alg, &format!("{ha1}:{}:{ha2}", c.nonce))
    };
    let mut h = format!(
        "{} username=\"{user}\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", algorithm={alg}, response=\"{response}\"",
        if c.scheme.is_empty() { "Digest" } else { &c.scheme },
        c.realm,
        c.nonce
    );
    if auth {
        h.push_str(&format!(", qop=auth, nc={nc}, cnonce=\"{cnonce}\""));
    }
    if let Some(o) = &c.opaque {
        h.push_str(&format!(", opaque=\"{o}\""));
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc2617_example() {
        // RFC 2617 section 3.5.
        let c = parse(
            r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#,
        )
        .unwrap();
        let h = authorization(
            &c,
            "GET",
            "/dir/index.html",
            "Mufasa",
            "Circle Of Life",
            "0a4f113b",
        );
        assert!(h.contains("response=\"6629fae49393a05397450978507c4ef1\""), "{h}");
        assert!(h.starts_with("Digest "));
        let x = parse(r#"X-Digest realm="device", nonce="abc", qop="auth""#).unwrap();
        assert_eq!(x.scheme, "X-Digest");
        assert!(authorization(&x, "GET", "/v1/livedata", "user", "secret", "01").starts_with("X-Digest "));
        assert!(h.contains("opaque=\"5ccc069c403ebaf9f0171e9517f40e41\""));
    }

    #[test]
    fn sha256_challenge_parses() {
        let c = parse(r#"Digest qop="auth", realm="shellypro1-abc", nonce="60dc59c6", algorithm=SHA-256"#)
            .unwrap();
        assert_eq!(c.algorithm, "SHA-256");
        assert_eq!(c.realm, "shellypro1-abc");
        let h = authorization(&c, "POST", "/rpc", "admin", "pw", "x");
        assert!(h.contains("algorithm=SHA-256"));
    }
}
