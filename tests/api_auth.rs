//! Password lock, session cookies, logout and brute-force lockout (separate process = separate home).

mod common;

use axum::http::{StatusCode, header};
use common::*;
use serde_json::json;

#[tokio::test]
async fn password_session_and_lockout_flow() {
    setup("auth", "");
    let app = app();

    // Open mode first
    let s = body_json(send(&app, get("/api/auth/status")).await).await;
    assert_eq!(s["password_enabled"], false);
    assert_eq!(send(&app, get("/api/system")).await.status(), StatusCode::OK);

    // Lock the Studio
    let r = send(&app, json_req("POST", "/api/auth/set-password", &json!({"password": "short"}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST, "min 8 chars");
    let r = send(&app, json_req("POST", "/api/auth/set-password", &json!({"password": "correct horse battery"}))).await;
    assert_eq!(r.status(), StatusCode::OK);
    let env = std::fs::read_to_string(cutloop::config::env_path()).unwrap();
    assert!(env.contains("CUTLOOP_PASSWORD_HASH=") && !env.contains("correct horse"), "only the PBKDF2 hash is stored");

    // Protected routes now need a session; public ones don't
    assert_eq!(send(&app, get("/api/system")).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(send(&app, get("/api/events")).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(send(&app, get("/media/anything")).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(send(&app, get("/health")).await.status(), StatusCode::OK);
    assert_eq!(send(&app, get("/")).await.status(), StatusCode::OK);
    let s = body_json(send(&app, get("/api/auth/status")).await).await;
    assert_eq!((s["password_enabled"].as_bool(), s["authenticated"].as_bool()), (Some(true), Some(false)));

    // Correct login → HttpOnly cookie → access
    let r = send(&app, json_req("POST", "/api/auth/login", &json!({"password": "correct horse battery"}))).await;
    assert_eq!(r.status(), StatusCode::OK);
    let set_cookie = r.headers()[header::SET_COOKIE].to_str().unwrap().to_string();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Lax"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    assert_eq!(send(&app, get_with("/api/system", &[("cookie", &cookie)])).await.status(), StatusCode::OK);
    assert_eq!(send(&app, get_with("/api/system", &[("cookie", "cutloop_session=forged.token")])).await.status(), StatusCode::UNAUTHORIZED);

    // Logout clears the cookie
    let r = send(&app, json_req("POST", "/api/auth/logout", &json!({}))).await;
    assert!(r.headers()[header::SET_COOKIE].to_str().unwrap().contains("Max-Age=0"));

    // 5 wrong passwords → lockout (even the right password is refused while locked)
    for _ in 0..5 {
        let r = send(&app, json_req("POST", "/api/auth/login", &json!({"password": "wrong password!"}))).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let r = send(&app, json_req("POST", "/api/auth/login", &json!({"password": "correct horse battery"}))).await;
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);

    // Changing the password rotates the session secret → old cookies die
    cutloop::auth::set_password("another strong pass").unwrap();
    assert_eq!(send(&app, get_with("/api/system", &[("cookie", &cookie)])).await.status(), StatusCode::UNAUTHORIZED);
}
