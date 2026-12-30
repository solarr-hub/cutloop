use crate::config::{load_settings, save_env_updates, try_load_settings};
use axum::http::HeaderMap;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const COOKIE_NAME: &str = "cutloop_session";
pub const SESSION_TTL_SEC: u64 = 7 * 24 * 3600;
pub const PBKDF2_ROUNDS: u32 = 200_000;
pub const MAX_FAILED_LOGINS: u32 = 5;
pub const LOCKOUT_SEC: u64 = 900;
const LIMITER_MAX_ENTRIES: usize = 10_000;

type HmacSha256 = Hmac<Sha256>;

/// Who a try is counted against. A home gets a whole /64 of IPv6 addresses and can send each try from
/// another one, so they count together.
fn counted_as(ip: &str) -> String {
    match ip.parse::<IpAddr>().map(|a| a.to_canonical()) {
        Ok(IpAddr::V6(a)) => format!("{}/64", Ipv6Addr::from_bits(a.to_bits() >> 64 << 64)),
        Ok(a) => a.to_string(),
        Err(_) => ip.to_string(),
    }
}

/// Per-IP brute-force limiter (5 failures → 15 min lockout).
#[derive(Debug, Default)]
pub struct LoginLimiter {
    entries: HashMap<String, (u32, u64)>,
}

impl LoginLimiter {
    pub fn check(&self, ip: &str, now: u64) -> Result<(), u64> {
        if let Some((_, locked_until)) = self.entries.get(&counted_as(ip))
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
        let ip = counted_as(ip);
        let (count, until) = self.entries.get(&ip).copied().unwrap_or((0, 0));
        // A lockout that has expired starts a fresh window.
        let count = if until != 0 && until <= now { 0 } else { count };
        let next = count + 1;
        let until = if next >= MAX_FAILED_LOGINS { now + LOCKOUT_SEC } else { 0 };
        self.entries.insert(ip, (next, until));
    }

    /// Count a try before looking at the password, so many at once can't all slip in under the limit.
    /// [`clear`](Self::clear) it when the password was right.
    pub fn take_a_try(&mut self, ip: &str, now: u64) -> Result<(), u64> {
        self.check(ip, now)?;
        self.record_failure(ip, now);
        Ok(())
    }

    pub fn clear(&mut self, ip: &str) {
        self.entries.remove(&counted_as(ip));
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
    #[serde(default = "default_epoch")]
    epoch: u64,
}

fn default_epoch() -> u64 {
    1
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

/// Locked too when `.env` is there but can't be read, since there may be a password in it.
pub fn is_password_enabled() -> bool {
    try_load_settings().map_or(true, |s| !s.password_salt.is_empty() && !s.password_hash.is_empty())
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
    crate::db::bump_session_epoch();
    save_env_updates(&updates)
}

/// Rotate the HMAC session secret AND increment the SQLite `session_epoch` so every active
/// desktop/phone cookie is immediately invalidated server-side.
pub fn revoke_all_sessions() -> Result<(), String> {
    let mut sec = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut sec);
    let mut updates = HashMap::new();
    updates.insert("CUTLOOP_SESSION_SECRET".into(), hex::encode(sec));
    crate::db::bump_session_epoch();
    save_env_updates(&updates)
}

/// The key that locks saved sign-ins. It has its own file so they survive a restart and a password
/// change; the session secret does neither. `None` if the file can't be read or made.
fn store_key() -> Option<String> {
    let path = crate::config::data_dir().join("saved-sign-ins.key");
    let read = || std::fs::read_to_string(&path).ok().map(|k| k.trim().to_string()).filter(|k| k.len() == 64);
    if let Some(k) = read() {
        return Some(k);
    }
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    // `create_new` never replaces a key. If another thread just made it, use that one.
    match o.open(&path).and_then(|mut f| std::io::Write::write_all(&mut f, hex::encode(b).as_bytes())) {
        Ok(()) => read(),
        Err(_) => {
            std::thread::sleep(std::time::Duration::from_millis(50));
            read()
        }
    }
}

/// Authenticated symmetric encryption for stored OAuth tokens / secrets at rest in SQLite.
/// Format: `enc1:<nonce_hex>:<ciphertext_hex>:<hmac_hex>` using SHA-256 CTR + HMAC-SHA256.
pub fn encrypt_secret(plaintext: &str) -> String {
    if plaintext.is_empty() {
        return String::new();
    }
    let key = store_key().unwrap_or_else(effective_secret);
    let mut nonce = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut nonce);
    let ct = xor_keystream(key.as_bytes(), &nonce, plaintext.as_bytes());
    let mut mac = HmacSha256::new_from_slice(key.as_bytes()).expect("HMAC accepts any key");
    mac.update(b"enc1:");
    mac.update(&nonce);
    mac.update(&ct);
    let tag = mac.finalize().into_bytes();
    format!("enc1:{}:{}:{}", hex::encode(nonce), hex::encode(ct), hex::encode(tag))
}

/// Decrypt a secret encrypted with [`encrypt_secret`]. Plain legacy values pass through safely.
pub fn decrypt_secret(stored: &str) -> Result<String, String> {
    if stored.is_empty() {
        return Ok(String::new());
    }
    let Some(rest) = stored.strip_prefix("enc1:") else {
        return Ok(stored.to_string());
    };
    let parts: Vec<&str> = rest.split(':').collect();
    if parts.len() != 3 {
        return Err("Malformed encrypted secret".into());
    }
    let nonce = hex::decode(parts[0]).map_err(|_| "Invalid nonce".to_string())?;
    let ct = hex::decode(parts[1]).map_err(|_| "Invalid ciphertext".to_string())?;
    let tag = hex::decode(parts[2]).map_err(|_| "Invalid tag".to_string())?;
    // Older versions locked these with the session secret, so try that second.
    let opens = |key: &String| {
        let mut mac = HmacSha256::new_from_slice(key.as_bytes()).expect("HMAC accepts any key");
        mac.update(b"enc1:");
        mac.update(&nonce);
        mac.update(&ct);
        constant_time_eq(&tag, &mac.finalize().into_bytes())
    };
    let Some(key) = store_key().filter(opens).or_else(|| Some(effective_secret()).filter(opens)) else {
        return Err("This saved sign-in can't be read any more. Connect the account again.".into());
    };
    let plain = xor_keystream(key.as_bytes(), &nonce, &ct);
    String::from_utf8(plain).map_err(|_| "Invalid UTF-8 in secret".to_string())
}

fn xor_keystream(key: &[u8], nonce: &[u8], data: &[u8]) -> Vec<u8> {
    use sha2::Digest;
    let mut out = Vec::with_capacity(data.len());
    let mut block_idx: u32 = 0;
    let mut offset = 0;
    while offset < data.len() {
        let mut h = Sha256::new();
        h.update(key);
        h.update(nonce);
        h.update(block_idx.to_be_bytes());
        let ks = h.finalize();
        for b in ks {
            if offset >= data.len() {
                break;
            }
            out.push(data[offset] ^ b);
            offset += 1;
        }
        block_idx = block_idx.wrapping_add(1);
    }
    out
}

/// Verify a distributed worker bearer token (`Authorization: Bearer <token>` or `X-CutLoop-Worker-Token`).
pub fn verify_worker_token(headers: &HeaderMap, expected: &str) -> bool {
    if expected.trim().is_empty() {
        return !is_password_enabled();
    }
    let provided = headers
        .get("x-cutloop-worker-token")
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")))
        })
        .unwrap_or("")
        .trim();
    !provided.is_empty() && constant_time_eq(provided.as_bytes(), expected.trim().as_bytes())
}

pub fn verify_password(plain: &str) -> bool {
    let Ok(s) = try_load_settings() else { return false };
    if s.password_salt.is_empty() || s.password_hash.is_empty() {
        return true;
    }
    verify_password_hash(plain, &s.password_salt, &s.password_hash, PBKDF2_ROUNDS)
}

pub fn check_rate_limit(ip: &str) -> Result<(), u64> {
    LIMITER.lock().map(|l| l.check(ip, now_sec())).unwrap_or(Ok(()))
}

/// Count this try, or say for how many more minutes this address is locked out.
pub fn take_a_login_try(ip: &str) -> Result<(), u64> {
    LIMITER.lock().map(|mut l| l.take_a_try(ip, now_sec())).unwrap_or(Ok(()))
}

pub fn clear_failed_login(ip: &str) {
    if let Ok(mut l) = LIMITER.lock() {
        l.clear(ip);
    }
}

pub fn sign_session_with_epoch(secret: &str, exp: u64, epoch: u64) -> String {
    let mut nonce = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut nonce);
    let payload = SessionPayload { u: "owner".into(), exp, n: hex::encode(nonce), epoch };
    let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap_or_default());
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(encoded.as_bytes());
    format!("{encoded}.{}", hex::encode(mac.finalize().into_bytes()))
}

pub fn sign_session(secret: &str, exp: u64) -> String {
    sign_session_with_epoch(secret, exp, 1)
}

pub fn verify_session_with_epoch(secret: &str, token: &str, now: u64, expected_epoch: u64) -> bool {
    session_ends(secret, token, now, expected_epoch).is_some()
}

/// When this session runs out, or `None` if it isn't a good one.
fn session_ends(secret: &str, token: &str, now: u64, expected_epoch: u64) -> Option<u64> {
    let (encoded, sig) = token.split_once('.')?;
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(encoded.as_bytes());
    let expected = hex::encode(mac.finalize().into_bytes());
    if !constant_time_eq(sig.as_bytes(), expected.as_bytes()) {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
    let p = serde_json::from_slice::<SessionPayload>(&bytes).ok()?;
    (p.exp > now && p.epoch == expected_epoch).then_some(p.exp)
}

/// A fresh session for somebody whose good one is past half its life.
fn renew_session(secret: &str, token: &str, now: u64, epoch: u64) -> Option<String> {
    let ends = session_ends(secret, token, now, epoch)?;
    // Signed with what the old one was checked against. If the password changes a moment later, this one ends too.
    (ends - now < SESSION_TTL_SEC / 2).then(|| sign_session_with_epoch(secret, now + SESSION_TTL_SEC, epoch))
}

pub fn verify_session(secret: &str, token: &str, now: u64) -> bool {
    verify_session_with_epoch(secret, token, now, 1)
}

/// See [`renew_session`]. `None` without a password, or while the session still has long enough to go.
pub fn renewed_session_token(headers: &HeaderMap) -> Option<String> {
    if !is_password_enabled() {
        return None;
    }
    renew_session(&effective_secret(), &session_cookie_value(headers)?, now_sec(), crate::db::get_session_epoch())
}

pub fn create_session_token() -> String {
    sign_session_with_epoch(&effective_secret(), now_sec() + SESSION_TTL_SEC, crate::db::get_session_epoch())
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
    verify_session_with_epoch(&effective_secret(), &raw_token, now_sec(), crate::db::get_session_epoch())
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
    fn a_whole_home_counts_as_one_address() {
        let mut l = LoginLimiter::default();
        for i in 1..=5 {
            l.take_a_try(&format!("2001:db8:1:2:{i}::{i}"), 100).unwrap();
        }
        assert!(l.take_a_try("2001:db8:1:2:ffff::9", 100).is_err(), "the same /64");
        assert!(l.take_a_try("2001:db8:1:3::1", 100).is_ok(), "the neighbours");
        assert!(l.take_a_try("::1", 100).is_ok(), "this computer");
        // IPv4 addresses never count together, however they're written.
        for _ in 0..5 {
            l.take_a_try("::ffff:203.0.113.5", 100).unwrap();
        }
        assert!(l.check("203.0.113.5", 100).is_err());
        assert!(l.check("::ffff:203.0.113.6", 100).is_ok());
        l.clear("203.0.113.5");
        assert!(l.check("::ffff:203.0.113.5", 100).is_ok());
    }

    #[test]
    fn a_session_in_use_is_renewed_in_its_second_half() {
        let half = SESSION_TTL_SEC / 2;
        let tok = sign_session_with_epoch("k", 1_000 + SESSION_TTL_SEC, 3);
        assert_eq!(renew_session("k", &tok, 1_000 + half, 3), None, "still long enough to go");
        let now = 1_001 + half;
        let new = renew_session("k", &tok, now, 3).unwrap();
        assert_eq!(session_ends("k", &new, now, 3), Some(now + SESSION_TTL_SEC));
        assert_eq!(renew_session("k", &tok, 1_000 + SESSION_TTL_SEC, 3), None, "left alone for 7 days");
        assert_eq!(renew_session("k", &tok, now, 4), None, "the password was changed");
        assert_eq!(renew_session("other", &tok, now, 3), None);
        assert!(!verify_session_with_epoch("k", &new, now, 4), "changing the password ends the new one too");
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

    #[test]
    fn secret_encryption_roundtrip_and_tamper() {
        let enc = encrypt_secret("oauth-refresh-token-12345");
        assert!(enc.starts_with("enc1:"));
        assert_eq!(decrypt_secret(&enc).unwrap(), "oauth-refresh-token-12345");
        let tampered = format!("{enc}00");
        assert!(decrypt_secret(&tampered).is_err());
        assert_eq!(decrypt_secret("legacy-plain").unwrap(), "legacy-plain");
    }

    #[test]
    fn worker_token_verification() {
        let mut h = HeaderMap::new();
        h.insert("authorization", HeaderValue::from_static("Bearer top-secret-worker"));
        assert!(verify_worker_token(&h, "top-secret-worker"));
        assert!(!verify_worker_token(&h, "wrong-secret"));
    }
}
