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
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const COOKIE_NAME: &str = "cutloop_session";
pub const SESSION_TTL_SEC: u64 = 7 * 24 * 3600;

type HmacSha256 = Hmac<Sha256>;

static LOGIN_ATTEMPTS: LazyLock<Mutex<HashMap<String, (u32, u64)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Serialize, Deserialize)]
struct SessionPayload {
    u: String,
    exp: u64,
    n: String,
}

fn now_sec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn is_password_enabled() -> bool {
    let s = load_settings();
    !s.password_salt.is_empty() && !s.password_hash.is_empty()
}

pub fn set_password(plain: &str) -> Result<(), String> {
    if plain.len() < 8 {
        return Err("Password must be at least 8 characters.".into());
    }
    let mut salt_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt_bytes);
    let mut derived = [0u8; 32];
    pbkdf2_hmac::<Sha256>(plain.as_bytes(), &salt_bytes, 200_000, &mut derived);

    let s = load_settings();
    let secret = if s.session_secret.is_empty() {
        let mut sec = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut sec);
        hex::encode(sec)
    } else {
        s.session_secret
    };

    let mut updates = HashMap::new();
    updates.insert("CUTLOOP_PASSWORD_SALT".into(), hex::encode(salt_bytes));
    updates.insert("CUTLOOP_PASSWORD_HASH".into(), hex::encode(derived));
    updates.insert("CUTLOOP_SESSION_SECRET".into(), secret);
    save_env_updates(&updates)
}

pub fn verify_password(plain: &str) -> bool {
    let s = load_settings();
    if s.password_salt.is_empty() || s.password_hash.is_empty() {
        return true;
    }
    let Ok(salt_bytes) = hex::decode(&s.password_salt) else {
        return false;
    };
    let Ok(expected) = hex::decode(&s.password_hash) else {
        return false;
    };
    let mut derived = [0u8; 32];
    pbkdf2_hmac::<Sha256>(plain.as_bytes(), &salt_bytes, 200_000, &mut derived);
    constant_time_eq(&derived, &expected)
}

pub fn check_rate_limit(ip: &str) -> Result<(), u64> {
    let map = LOGIN_ATTEMPTS.lock().unwrap();
    if let Some((_, locked_until)) = map.get(ip) {
        let now = now_sec();
        if *locked_until > now {
            return Err((*locked_until - now) / 60 + 1);
        }
    }
    Ok(())
}

pub fn record_failed_login(ip: &str) {
    let mut map = LOGIN_ATTEMPTS.lock().unwrap();
    let (count, _) = map.get(ip).copied().unwrap_or((0, 0));
    let next = count + 1;
    let until = if next >= 5 { now_sec() + 900 } else { 0 };
    map.insert(ip.to_string(), (next, until));
}

pub fn clear_failed_login(ip: &str) {
    LOGIN_ATTEMPTS.lock().unwrap().remove(ip);
}

pub fn create_session_token() -> String {
    let s = load_settings();
    let secret = if s.session_secret.is_empty() {
        "local-dev-secret".to_string()
    } else {
        s.session_secret
    };
    let mut nonce = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut nonce);
    let payload = SessionPayload {
        u: "owner".into(),
        exp: now_sec() + SESSION_TTL_SEC,
        n: hex::encode(nonce),
    };
    let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap_or_default());
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC key");
    mac.update(encoded.as_bytes());
    let sig = hex::encode(mac.finalize().into_bytes());
    format!("{encoded}.{sig}")
}

pub fn client_ip_from_headers(headers: &HeaderMap) -> String {
    if let Some(v) = headers.get("cf-connecting-ip").and_then(|h| h.to_str().ok()) {
        return v.trim().to_string();
    }
    if let Some(v) = headers.get("x-forwarded-for").and_then(|h| h.to_str().ok()) {
        if let Some(first) = v.split(',').next() {
            return first.trim().to_string();
        }
    }
    "local".into()
}

pub fn verify_headers_session(headers: &HeaderMap) -> bool {
    if !is_password_enabled() {
        return true;
    }
    let Some(cookie_hdr) = headers.get("cookie").and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let prefix = format!("{COOKIE_NAME}=");
    let Some(raw_token) = cookie_hdr
        .split(';')
        .map(|p| p.trim())
        .find_map(|p| p.strip_prefix(&prefix))
    else {
        return false;
    };
    let Some((encoded, sig)) = raw_token.split_once('.') else {
        return false;
    };
    let s = load_settings();
    let Ok(mut mac) = HmacSha256::new_from_slice(s.session_secret.as_bytes()) else {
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
    let Ok(payload) = serde_json::from_slice::<SessionPayload>(&bytes) else {
        return false;
    };
    payload.exp > now_sec()
}
