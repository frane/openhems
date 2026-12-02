//! Amazon Cognito user pools: sign-in with the SRP password verifier (`USER_SRP_AUTH`,
//! then `PASSWORD_VERIFIER`) and token refresh (`REFRESH_TOKEN_AUTH`). Calls are JSON
//! POSTs to `https://cognito-idp.<region>.amazonaws.com/` with the operation in the
//! `X-Amz-Target` header.
//!
//! SRP-6a over the 3072-bit group of RFC 5054 (g = 2) with SHA-256: `k = H(00 N 02)`,
//! `u = H(pad(A) pad(B))`, `x = H(pad(salt) H(pool user ":" password))`,
//! `S = (B - k g^x)^(a + u x) mod N`, key = HKDF-SHA256(ikm pad(S), salt pad(u),
//! info "Caldera Derived Key") cut to 16 bytes. The claim signs
//! `pool user secret_block timestamp` with HMAC-SHA256; the timestamp reads like
//! `Tue Dec 2 10:11:12 UTC 2026`. `pad` writes a number in hex with an even number of
//! digits and a leading `00` when the first digit is 8 or above.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use hmac::{Hmac, Mac};
use num_bigint::BigUint;
use openhems_driver::{Error, Result};
use openhems_http::{Http, Request};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};

const N_HEX: &str = concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DD",
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F",
    "83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B",
    "E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF6955817183995497CEA956AE515D2261898FA0510",
    "15728E5A8AAAC42DAD33170D04507A33A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7",
    "ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864D87602733EC86A64521F2B18177B200C",
    "BBE117577A615D6C770988C0BAD946E208E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF",
);

#[derive(Clone, Debug, Default)]
pub struct Tokens {
    pub access: String,
    pub id: String,
    pub refresh: String,
    pub expires_in: i64,
}

fn n() -> BigUint {
    BigUint::parse_bytes(N_HEX.as_bytes(), 16).expect("group prime")
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .filter_map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A hex string padded the way the protocol hashes it.
pub fn pad_hex_str(s: &str) -> String {
    if s.len() % 2 == 1 {
        format!("0{s}")
    } else if s.starts_with([
        '8', '9', 'a', 'b', 'c', 'd', 'e', 'f', 'A', 'B', 'C', 'D', 'E', 'F',
    ]) {
        format!("00{s}")
    } else {
        s.to_string()
    }
}

pub fn pad_hex(v: &BigUint) -> String {
    pad_hex_str(&v.to_str_radix(16))
}

/// SHA-256 of the bytes a hex string stands for, as a number.
fn hex_hash(h: &str) -> BigUint {
    BigUint::from_bytes_be(&Sha256::digest(unhex(h)))
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().to_vec()
}

/// The client half of one SRP exchange.
pub struct Srp {
    a: BigUint,
    pub big_a: BigUint,
}

impl Srp {
    pub fn new() -> Self {
        let bytes: Vec<u8> = (0..128).map(|_| rand::random::<u8>()).collect();
        Self::with_secret(BigUint::from_bytes_be(&bytes) % n())
    }

    pub fn with_secret(a: BigUint) -> Self {
        let big_a = BigUint::from(2u8).modpow(&a, &n());
        Self { a, big_a }
    }

    /// The 16-byte key both sides derive.
    pub fn key(&self, pool: &str, user: &str, password: &str, salt: &str, srp_b: &str) -> Result<Vec<u8>> {
        let n = n();
        let b = BigUint::parse_bytes(srp_b.as_bytes(), 16).ok_or_else(|| Error::Protocol("SRP_B".into()))?;
        if (&b % &n) == BigUint::default() {
            return Err(Error::Protocol("SRP_B is zero".into()));
        }
        let k = hex_hash(&format!("00{N_HEX}02"));
        let u = hex_hash(&format!("{}{}", pad_hex(&self.big_a), pad_hex(&b)));
        let inner = hex(&Sha256::digest(format!("{pool}{user}:{password}").as_bytes()));
        let x = hex_hash(&format!("{}{inner}", pad_hex_str(salt)));
        let kgx = (k * BigUint::from(2u8).modpow(&x, &n)) % &n;
        let base = ((&b % &n) + &n - kgx) % &n;
        let s = base.modpow(&(&self.a + &u * &x), &n);
        let prk = hmac(&unhex(&pad_hex(&u)), &[&unhex(&pad_hex(&s))]);
        Ok(hmac(&prk, &[b"Caldera Derived Key", &[1]])[..16].to_vec())
    }
}

impl Default for Srp {
    fn default() -> Self {
        Self::new()
    }
}

/// The password claim signature.
pub fn signature(key: &[u8], pool: &str, user: &str, secret_block: &str, timestamp: &str) -> Result<String> {
    let block = B64
        .decode(secret_block)
        .map_err(|e| Error::Protocol(e.to_string()))?;
    Ok(B64.encode(hmac(
        key,
        &[pool.as_bytes(), user.as_bytes(), &block, timestamp.as_bytes()],
    )))
}

/// The timestamp in the form Cognito checks.
pub fn timestamp(t: jiff::Timestamp) -> String {
    t.strftime("%a %b %-d %H:%M:%S UTC %Y").to_string()
}

fn secret_hash(secret: &str, user: &str, client_id: &str) -> String {
    B64.encode(hmac(secret.as_bytes(), &[user.as_bytes(), client_id.as_bytes()]))
}

async fn call(http: &dyn Http, region: &str, op: &str, body: Json) -> Result<Json> {
    let r = http
        .send(
            Request::post(format!("https://cognito-idp.{region}.amazonaws.com/"))
                .header("Content-Type", "application/x-amz-json-1.1")
                .header("X-Amz-Target", format!("AWSCognitoIdentityProviderService.{op}"))
                .json(&body),
        )
        .await?;
    let v: Json = serde_json::from_slice(&r.body).unwrap_or(Json::Null);
    if r.status >= 400 {
        let msg = v.get("message").and_then(Json::as_str).unwrap_or("refused");
        return Err(Error::Config(format!("sign-in: {msg}")));
    }
    Ok(v)
}

fn tokens(v: &Json, refresh: &str) -> Result<Tokens> {
    let r = v
        .get("AuthenticationResult")
        .ok_or_else(|| Error::Protocol("sign-in: no tokens (extra verification step?)".into()))?;
    let s = |k: &str| r.get(k).and_then(Json::as_str).unwrap_or_default().to_string();
    Ok(Tokens {
        access: s("AccessToken"),
        id: s("IdToken"),
        refresh: Some(s("RefreshToken"))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| refresh.to_string()),
        expires_in: r.get("ExpiresIn").and_then(Json::as_i64).unwrap_or(3600),
    })
}

/// Signs in with user name and password.
pub async fn sign_in(
    http: &dyn Http,
    pool_id: &str,
    client_id: &str,
    client_secret: Option<&str>,
    user: &str,
    password: &str,
    now: jiff::Timestamp,
) -> Result<Tokens> {
    let (region, pool) = pool_id
        .split_once('_')
        .ok_or_else(|| Error::Config("user pool ID".into()))?;
    let srp = Srp::new();
    let mut params = json!({"USERNAME": user, "SRP_A": srp.big_a.to_str_radix(16)});
    if let Some(s) = client_secret {
        params["SECRET_HASH"] = secret_hash(s, user, client_id).into();
    }
    let v = call(
        http,
        region,
        "InitiateAuth",
        json!({"AuthFlow": "USER_SRP_AUTH", "ClientId": client_id, "AuthParameters": params}),
    )
    .await?;
    if v.get("ChallengeName").and_then(Json::as_str) != Some("PASSWORD_VERIFIER") {
        return Err(Error::Protocol("sign-in: unexpected challenge".into()));
    }
    let c = &v["ChallengeParameters"];
    let get = |k: &str| c.get(k).and_then(Json::as_str).unwrap_or_default();
    let uid = get("USER_ID_FOR_SRP");
    let key = srp.key(pool, uid, password, get("SALT"), get("SRP_B"))?;
    let ts = timestamp(now);
    let mut resp = json!({
        "USERNAME": uid,
        "TIMESTAMP": ts,
        "PASSWORD_CLAIM_SECRET_BLOCK": get("SECRET_BLOCK"),
        "PASSWORD_CLAIM_SIGNATURE": signature(&key, pool, uid, get("SECRET_BLOCK"), &ts)?,
    });
    if let Some(s) = client_secret {
        resp["SECRET_HASH"] = secret_hash(s, uid, client_id).into();
    }
    let v = call(
        http,
        region,
        "RespondToAuthChallenge",
        json!({"ChallengeName": "PASSWORD_VERIFIER", "ClientId": client_id, "ChallengeResponses": resp}),
    )
    .await?;
    tokens(&v, "")
}

/// New access and ID tokens from a refresh token.
pub async fn refresh(http: &dyn Http, pool_id: &str, client_id: &str, refresh_token: &str) -> Result<Tokens> {
    let region = pool_id.split('_').next().unwrap_or_default();
    let v = call(
        http,
        region,
        "InitiateAuth",
        json!({"AuthFlow": "REFRESH_TOKEN_AUTH", "ClientId": client_id, "AuthParameters": {"REFRESH_TOKEN": refresh_token}}),
    )
    .await?;
    tokens(&v, refresh_token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding() {
        assert_eq!(pad_hex_str("abc"), "0abc");
        assert_eq!(pad_hex_str("8a"), "008a");
        assert_eq!(pad_hex_str("7a"), "7a");
        assert_eq!(pad_hex(&BigUint::from(255u32)), "00ff");
    }

    #[test]
    fn timestamp_without_day_padding() {
        let t: jiff::Timestamp = "2026-12-02T10:11:12Z".parse().unwrap();
        assert_eq!(timestamp(t), "Wed Dec 2 10:11:12 UTC 2026");
    }

    #[test]
    fn derives_the_reference_key() {
        // Values computed independently from the protocol description.
        let srp = Srp::with_secret(BigUint::from(123_456_789u64));
        let key = srp
            .key(
                "abcDEF",
                "user-1",
                "pw",
                "1a2b3c",
                &BigUint::from(987_654_321u64).to_str_radix(16),
            )
            .unwrap();
        assert_eq!(hex(&key), REFERENCE_KEY);
    }

    const REFERENCE_KEY: &str = "9ca6d91b1d171295cc1536b3ac6a4741";
}
