use crate::config::{load_settings, save_env_updates};
use axum::http::HeaderMap;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const COOKIE_NAME: &str = "cutloop_session";
pub const SESSION_TTL_SEC: u64 = 7 * 24 * 3600;
pub const PBKDF2_ROUNDS: u32 = 200_000;
pub const MAX_FAILED_LOGINS: u32 = 5;
pub const LOCKOUT_SEC: u64 = 900;
const LIMITER_MAX_ENTRIES: usize = 10_000;

type HmacSha256 = Hmac<Sha256>;

/// Per-IP brute-force limiter (5 failures → 15 min lockout).
#[derive(Debug, Default)]
pub struct LoginLimiter {
    entries: HashMap<String, (u32, u64)>,
}

impl LoginLimiter {
    pub fn check(&self, ip: &str, now: u64) -> Result<(), u64> {
        if let Some((_, locked_until)) = self.entries.get(ip)
            && *locked_until > now {
                return Err((*locked_until - now) / 60 + 1);
            }
        Ok(())
    }

    pub fn record_failure(&mut self, ip: &str, now: u64) {
        if self.entries.len() >= LIMITER_MAX_ENTRIES {
            // Drop expired / stale entries so spoofed or rotating IPs cannot exhaust memory.
            self.entries.retain(|_, (count, until)| *until > now || *count >= MAX_FAILED_LOGINS);
            if self.entries.len() >= LIMITER_MAX_ENTRIES {
                self.entries.clear();
            }
        }
        let (count, until) = self.entries.get(ip).copied().unwrap_or((0, 0));
        // A lockout that has expired starts a fresh window.
        let count = if until != 0 && until <= now { 0 } else { count };
        let next = count + 1;
        let until = if next >= MAX_FAILED_LOGINS { now + LOCKOUT_SEC } else { 0 };
        self.entries.insert(ip.to_string(), (next, until));
    }

    pub fn clear(&mut self, ip: &str) {
        self.entries.remove(ip);
    }
}

static LIMITER: LazyLock<Mutex<LoginLimiter>> = LazyLock::new(|| Mutex::new(LoginLimiter::default()));

/// Random per-process fallback so tokens are never signed with a guessable key.
static EPHEMERAL_SECRET: LazyLock<String> = LazyLock::new(|| {
    let mut sec = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut sec);
    hex::encode(sec)
});

#[derive(Serialize, Deserialize)]
struct SessionPayload {
    u: String,
    exp: u64,
    n: String,
}

pub fn now_sec() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn hash_password(plain: &str, salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut derived = [0u8; 32];
    pbkdf2_hmac::<Sha256>(plain.as_bytes(), salt, rounds, &mut derived);
    derived
}

pub fn verify_password_hash(plain: &str, salt_hex: &str, hash_hex: &str, rounds: u32) -> bool {
    let (Ok(salt), Ok(expected)) = (hex::decode(salt_hex), hex::decode(hash_hex)) else {
        return false;
    };
    constant_time_eq(&hash_password(plain, &salt, rounds), &expected)
}

pub fn is_password_enabled() -> bool {
    let s = load_settings();
    !s.password_salt.is_empty() && !s.password_hash.is_empty()
}

fn effective_secret() -> String {
    let s = load_settings();
    if s.session_secret.is_empty() { EPHEMERAL_SECRET.clone() } else { s.session_secret }
}

pub fn set_password(plain: &str) -> Result<(), String> {
    if plain.chars().count() < 8 {
        return Err("Password must be at least 8 characters.".into());
    }
    let mut salt_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt_bytes);
    let derived = hash_password(plain, &salt_bytes, PBKDF2_ROUNDS);

    // Always rotate the session secret so every previously issued cookie is revoked.
    let mut sec = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut sec);

    let mut updates = HashMap::new();
    updates.insert("CUTLOOP_PASSWORD_SALT".into(), hex::encode(salt_bytes));
    updates.insert("CUTLOOP_PASSWORD_HASH".into(), hex::encode(derived));
    updates.insert("CUTLOOP_SESSION_SECRET".into(), hex::encode(sec));
    save_env_updates(&updates)
}

pub fn verify_password(plain: &str) -> bool {
    let s = load_settings();
    if s.password_salt.is_empty() || s.password_hash.is_empty() {
        return true;
    }
    verify_password_hash(plain, &s.password_salt, &s.password_hash, PBKDF2_ROUNDS)
}

pub fn check_rate_limit(ip: &str) -> Result<(), u64> {
    LIMITER.lock().map(|l| l.check(ip, now_sec())).unwrap_or(Ok(()))
}

pub fn record_failed_login(ip: &str) {
    if let Ok(mut l) = LIMITER.lock() {
        l.record_failure(ip, now_sec());
    }
}

pub fn clear_failed_login(ip: &str) {
    if let Ok(mut l) = LIMITER.lock() {
        l.clear(ip);
    }
}

pub fn sign_session(secret: &str, exp: u64) -> String {
    let mut nonce = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut nonce);
    let payload = SessionPayload { u: "owner".into(), exp, n: hex::encode(nonce) };
    let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap_or_default());
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(encoded.as_bytes());
    format!("{encoded}.{}", hex::encode(mac.finalize().into_bytes()))
}

pub fn verify_session(secret: &str, token: &str, now: u64) -> bool {
    let Some((encoded, sig)) = token.split_once('.') else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(encoded.as_bytes());
    let expected = hex::encode(mac.finalize().into_bytes());
    if !constant_time_eq(sig.as_bytes(), expected.as_bytes()) {
        return false;
    }
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(encoded) else {
        return false;
    };
    serde_json::from_slice::<SessionPayload>(&bytes).map(|p| p.exp > now).unwrap_or(false)
}

pub fn create_session_token() -> String {
    sign_session(&effective_secret(), now_sec() + SESSION_TTL_SEC)
}

/// Resolve the client IP. Forwarded headers are only honoured when `CUTLOOP_TRUST_PROXY=true`,
/// otherwise anyone could rotate `X-Forwarded-For` to dodge the login lockout.
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>, trust_proxy: bool) -> String {
    if trust_proxy {
        if let Some(v) = headers.get("cf-connecting-ip").and_then(|h| h.to_str().ok()) {
            let v = v.trim();
            if !v.is_empty() {
                return v.to_string();
            }
        }
        if let Some(first) = headers
            .get("x-forwarded-for")
            .and_then(|h| h.to_str().ok())
            .and_then(|v| v.split(',').next())
        {
            let first = first.trim();
            if !first.is_empty() {
                return first.to_string();
            }
        }
    }
    peer.map(|p| p.ip().to_string()).unwrap_or_else(|| "local".into())
}

pub fn session_cookie_value(headers: &HeaderMap) -> Option<String> {
    let prefix = format!("{COOKIE_NAME}=");
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .map(|p| p.trim())
        .find_map(|p| p.strip_prefix(&prefix).map(String::from))
}

pub fn verify_headers_session(headers: &HeaderMap) -> bool {
    if !is_password_enabled() {
        return true;
    }
    let Some(raw_token) = session_cookie_value(headers) else {
        return false;
    };
    verify_session(&effective_secret(), &raw_token, now_sec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn password_hash_roundtrip_and_reject() {
        let salt = [7u8; 16];
        let h = hex::encode(hash_password("correct horse", &salt, 1000));
        assert!(verify_password_hash("correct horse", &hex::encode(salt), &h, 1000));
        assert!(!verify_password_hash("wrong horse", &hex::encode(salt), &h, 1000));
        assert!(!verify_password_hash("x", "not-hex", &h, 1000));
    }

    #[test]
    fn session_token_sign_verify_tamper_expiry() {
        let tok = sign_session("secret-a", 2_000);
        assert!(verify_session("secret-a", &tok, 1_000));
        assert!(!verify_session("secret-b", &tok, 1_000), "wrong key rejected");
        assert!(!verify_session("secret-a", &tok, 3_000), "expired rejected");
        let (enc, sig) = tok.split_once('.').unwrap();
        let forged = format!("{}x.{sig}", enc);
        assert!(!verify_session("secret-a", &forged, 1_000), "tampered payload rejected");
        assert!(!verify_session("secret-a", "garbage", 1_000));
    }

    #[test]
    fn limiter_locks_after_five_and_expires() {
        let mut l = LoginLimiter::default();
        for _ in 0..4 {
            l.record_failure("1.2.3.4", 100);
            assert!(l.check("1.2.3.4", 100).is_ok());
        }
        l.record_failure("1.2.3.4", 100);
        let mins = l.check("1.2.3.4", 100).unwrap_err();
        assert_eq!(mins, 16);
        assert!(l.check("5.6.7.8", 100).is_ok(), "other IPs unaffected");
        assert!(l.check("1.2.3.4", 100 + LOCKOUT_SEC + 1).is_ok(), "lock expires");
        // After expiry a single new failure must not instantly re-lock.
        l.record_failure("1.2.3.4", 100 + LOCKOUT_SEC + 2);
        assert!(l.check("1.2.3.4", 100 + LOCKOUT_SEC + 2).is_ok());
        l.clear("1.2.3.4");
        assert!(l.check("1.2.3.4", 0).is_ok());
    }

    #[test]
    fn client_ip_ignores_forwarded_headers_unless_trusted() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_static("9.9.9.9, 10.0.0.1"));
        let peer: SocketAddr = "127.0.0.1:5555".parse().unwrap();
        assert_eq!(client_ip(&h, Some(peer), false), "127.0.0.1");
        assert_eq!(client_ip(&h, Some(peer), true), "9.9.9.9");
        h.insert("cf-connecting-ip", HeaderValue::from_static("8.8.8.8"));
        assert_eq!(client_ip(&h, Some(peer), true), "8.8.8.8");
        assert_eq!(client_ip(&HeaderMap::new(), None, false), "local");
    }

    #[test]
    fn extracts_cookie_among_others() {
        let mut h = HeaderMap::new();
        h.insert("cookie", HeaderValue::from_static("a=1; cutloop_session=abc.def; b=2"));
        assert_eq!(session_cookie_value(&h).as_deref(), Some("abc.def"));
    }
}
