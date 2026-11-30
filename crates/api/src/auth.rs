//! Users, sessions and API tokens.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Read everything.
    Viewer,
    /// Overrides, goals, modes.
    Operator,
    /// Configuration and users.
    Admin,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    /// Argon2 PHC string.
    pub password_hash: String,
    pub role: Role,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Token {
    pub name: String,
    /// Argon2 hash of the token secret.
    pub hash: String,
    pub role: Role,
}

pub fn hash(secret: &str) -> String {
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let salt = SaltString::encode_b64(&salt).expect("salt");
    Argon2::default()
        .hash_password(secret.as_bytes(), &salt)
        .expect("hash")
        .to_string()
}

pub fn verify(secret: &str, phc: &str) -> bool {
    PasswordHash::new(phc).is_ok_and(|h| Argon2::default().verify_password(secret.as_bytes(), &h).is_ok())
}

/// A new random token secret.
pub fn new_secret() -> String {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Principal {
    pub name: String,
    pub role: Role,
}

pub struct Auth {
    pub users: Vec<User>,
    pub tokens: Vec<Token>,
    sessions: Mutex<HashMap<String, (Principal, Instant)>>,
    pub session_ttl: Duration,
    /// Failed logins per name, to slow down guessing.
    failures: Mutex<HashMap<String, (u32, Instant)>>,
}

impl Auth {
    pub fn new(users: Vec<User>, tokens: Vec<Token>) -> Self {
        Self {
            users,
            tokens,
            sessions: Mutex::new(HashMap::new()),
            session_ttl: Duration::from_secs(30 * 86_400),
            failures: Mutex::new(HashMap::new()),
        }
    }

    /// Without users, everyone on the network is admin (first start, local use).
    pub fn is_open(&self) -> bool {
        self.users.is_empty() && self.tokens.is_empty()
    }

    pub fn login(&self, name: &str, password: &str) -> Option<String> {
        {
            let f = self.failures.lock().unwrap();
            if let Some((n, since)) = f.get(name)
                && *n >= 5
                && since.elapsed() < Duration::from_secs(60)
            {
                return None;
            }
        }
        let user = self.users.iter().find(|u| u.name == name);
        let ok = user.is_some_and(|u| verify(password, &u.password_hash));
        if !ok {
            let mut f = self.failures.lock().unwrap();
            let e = f.entry(name.to_owned()).or_insert((0, Instant::now()));
            if e.1.elapsed() > Duration::from_secs(60) {
                *e = (0, Instant::now());
            }
            e.0 += 1;
            return None;
        }
        self.failures.lock().unwrap().remove(name);
        let u = user.expect("checked");
        let sid = new_secret();
        self.sessions.lock().unwrap().insert(
            sid.clone(),
            (
                Principal {
                    name: u.name.clone(),
                    role: u.role,
                },
                Instant::now(),
            ),
        );
        Some(sid)
    }

    pub fn logout(&self, sid: &str) {
        self.sessions.lock().unwrap().remove(sid);
    }

    pub fn session(&self, sid: &str) -> Option<Principal> {
        let mut s = self.sessions.lock().unwrap();
        match s.get(sid) {
            Some((p, t)) if t.elapsed() < self.session_ttl => Some(p.clone()),
            Some(_) => {
                s.remove(sid);
                None
            }
            None => None,
        }
    }

    pub fn token(&self, secret: &str) -> Option<Principal> {
        self.tokens
            .iter()
            .find(|t| verify(secret, &t.hash))
            .map(|t| Principal {
                name: t.name.clone(),
                role: t.role,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_and_tokens() {
        let secret = new_secret();
        let a = Auth::new(
            vec![User {
                name: "frane".into(),
                password_hash: hash("pw"),
                role: Role::Admin,
            }],
            vec![Token {
                name: "ha".into(),
                hash: hash(&secret),
                role: Role::Viewer,
            }],
        );
        assert!(!a.is_open());
        assert!(a.login("frane", "wrong").is_none());
        let sid = a.login("frane", "pw").unwrap();
        assert_eq!(a.session(&sid).unwrap().role, Role::Admin);
        a.logout(&sid);
        assert!(a.session(&sid).is_none());
        assert_eq!(a.token(&secret).unwrap().role, Role::Viewer);
        assert!(a.token("nope").is_none());
        for _ in 0..5 {
            a.login("frane", "x");
        }
        assert!(a.login("frane", "pw").is_none(), "locked out for a minute");
    }
}
