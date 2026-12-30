//! Password lock, session cookies, logout and brute-force lockout (separate process = separate home),
//! and a second copy started on the same folder.

mod common;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use common::*;
use cutloop::auth;
use serde_json::json;
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const RIGHT: &str = "correct horse battery";

fn try_from(ip: &str, password: &str) -> Request<Body> {
    let mut r = json_req("POST", "/api/auth/login", &json!({"password": password}));
    r.extensions_mut().insert(ConnectInfo(SocketAddr::new(ip.parse().unwrap(), 5555)));
    r
}

/// How many of these answers were an answer to the password, right or wrong.
async fn looked_at(app: &Router, tries: Vec<Request<Body>>) -> usize {
    let all = futures_util::future::join_all(tries.into_iter().map(|r| {
        let app = app.clone();
        tokio::spawn(async move { send(&app, r).await.status() })
    }))
    .await;
    all.into_iter().map(|s| s.unwrap()).inspect(|s| assert!(matches!(*s, StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS), "{s}")).filter(|s| *s == StatusCode::UNAUTHORIZED).count()
}

/// What a wall of guesses gets, and that the owner gets in all the same.
async fn guessing(app: &Router) {
    let max = auth::MAX_FAILED_LOGINS as usize;
    // One after another.
    let mut seen = 0;
    for _ in 0..12 {
        seen += (send(app, try_from("198.51.100.1", "wrong password!")).await.status() == StatusCode::UNAUTHORIZED) as usize;
    }
    assert_eq!(seen, max);
    // All at once, which gets no more of them in.
    assert_eq!(looked_at(app, (0..40).map(|_| try_from("198.51.100.2", "wrong password!")).collect()).await, max);
    // From one address after another in the same home.
    assert_eq!(looked_at(app, (1..40).map(|i| try_from(&format!("2001:db8:7:7::{i:x}"), "wrong password!")).collect()).await, max);
    assert_eq!(send(app, try_from("2001:db8:7:7:aaaa::1", RIGHT)).await.status(), StatusCode::TOO_MANY_REQUESTS);
    // The owner, from somewhere else and from the computer itself.
    for own in ["198.51.100.3", "2001:db8:7:8::1", "127.0.0.1"] {
        assert_eq!(send(app, try_from(own, RIGHT)).await.status(), StatusCode::OK, "{own}");
    }
}

/// A clip that's still being changed is a conflict (409), and a package that posting couldn't read isn't saved.
async fn refusing(app: &Router) {
    use cutloop::db::{self, ClipRecord, JobRecord};
    db::upsert_clip(&ClipRecord { id: "ONE".into(), channel_slug: "ch".into(), status: "pending".into(), ..Default::default() }).unwrap();
    let job = |id: &str, status: &str| JobRecord { id: id.into(), kind: "manual_edit".into(), clip_id: "ONE".into(), status: status.into(), ..Default::default() };
    db::insert_job(&job("BEFORE", "failed")).unwrap();
    db::insert_job(&job("NOW", "queued")).unwrap();
    for (uri, body) in [
        ("/api/clips/ONE/critique", json!({"verdict": "RE_EDIT", "critique": "too loud"})),
        ("/api/clips/ONE/manual-edit", json!({"plan": {}})),
        ("/api/jobs/BEFORE/retry", json!({})),
    ] {
        let r = send(app, json_req("POST", uri, &body)).await;
        assert_eq!(r.status(), StatusCode::CONFLICT, "{uri}");
        assert_eq!(body_json(r).await["error"], db::CLIP_BUSY, "{uri}");
    }
    assert_eq!(send(app, json_req("POST", "/api/jobs/NOBODY/retry", &json!({}))).await.status(), StatusCode::BAD_REQUEST, "any other reason isn't a conflict");

    let save = |package: serde_json::Value| json_req("PUT", "/api/publish/ONE", &json!({"package": package}));
    for wrong in [json!("text"), json!([1]), json!(null), json!({}), json!({"platforms": "tiktok"}), json!({"platforms": ["tiktok"]}), json!({"platforms": {"tiktok": "hi"}})] {
        assert_eq!(send(app, save(wrong.clone())).await.status(), StatusCode::BAD_REQUEST, "{wrong}");
        assert!(db::get_package("ONE").is_none(), "{wrong}");
    }
    assert_eq!(send(app, save(json!({"platforms": {"tiktok": {"description": "hi"}}}))).await.status(), StatusCode::OK);
    assert_eq!(db::get_package("ONE").unwrap()["platforms"]["tiktok"]["description"], "hi");
}

/// A cookie that runs out in `left` seconds.
fn cookie_with(left: u64) -> String {
    let secret = cutloop::config::load_settings().session_secret;
    format!("{}={}", auth::COOKIE_NAME, auth::sign_session_with_epoch(&secret, auth::now_sec() + left, cutloop::db::get_session_epoch()))
}

async fn renewing(app: &Router) {
    let asks = |method: &str, uri: &str, cookie: &str| {
        let mut r = json_req(method, uri, &json!({"dry_run": true}));
        r.headers_mut().insert(header::COOKIE, cookie.parse().unwrap());
        r
    };
    let (old, young) = (cookie_with(3600), cookie_with(auth::SESSION_TTL_SEC - 60));
    for (method, uri) in [("GET", "/"), ("GET", "/studio"), ("POST", "/api/system/cleanup")] {
        let r = send(app, asks(method, uri, &old)).await;
        assert_eq!(r.status(), StatusCode::OK);
        let set = r.headers()[header::SET_COOKIE].to_str().unwrap().to_string();
        assert!(set.contains("HttpOnly") && set.contains("SameSite=Lax") && set.contains(&format!("Max-Age={}", auth::SESSION_TTL_SEC)), "{set}");
        let new = set.split(';').next().unwrap();
        assert_ne!(new, old);
        assert_eq!(send(app, get_with("/api/system", &[("cookie", new)])).await.status(), StatusCode::OK, "the new one works");
        assert!(send(app, asks(method, uri, &young)).await.headers().get(header::SET_COOKIE).is_none(), "{uri}: long enough to go");
    }
    // What a page fetches by itself doesn't count as somebody being there.
    for uri in ["/static/wall.js", "/api/events", "/api/auth/status", "/api/system", "/health"] {
        let r = send(app, get_with(uri, &[("cookie", &old)])).await;
        assert_eq!((r.status(), r.headers().get(header::SET_COOKIE)), (StatusCode::OK, None), "{uri}");
    }
    // Leaving stays leaving, and a session that ran out isn't brought back.
    let out = send(app, asks("POST", "/api/auth/logout", &old)).await;
    assert_eq!(out.headers().get_all(header::SET_COOKIE).iter().count(), 1);
    assert!(out.headers()[header::SET_COOKIE].to_str().unwrap().contains("Max-Age=0"));
    let secret = cutloop::config::load_settings().session_secret;
    let gone = format!("{}={}", auth::COOKIE_NAME, auth::sign_session_with_epoch(&secret, auth::now_sec() - 1, cutloop::db::get_session_epoch()));
    let r = send(app, asks("POST", "/api/system/cleanup", &gone)).await;
    assert_eq!((r.status(), r.headers().get(header::SET_COOKIE)), (StatusCode::UNAUTHORIZED, None));
}

#[tokio::test]
async fn password_session_and_lockout_flow() {
    setup("auth", "");
    let app = app();

    // Open mode first
    let s = body_json(send(&app, get("/api/auth/status")).await).await;
    assert_eq!(s["password_enabled"], false);
    assert_eq!(send(&app, get("/api/system")).await.status(), StatusCode::OK);

    refusing(&app).await;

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

    guessing(&app).await;
    renewing(&app).await;

    // Changing the password rotates the session secret → old cookies die
    cutloop::auth::set_password("another strong pass").unwrap();
    assert_eq!(send(&app, get_with("/api/system", &[("cookie", &cookie)])).await.status(), StatusCode::UNAUTHORIZED);
}

struct Copy(Child);

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn cutloop_in(home: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cutloop"));
    c.args(args).env("CUTLOOP_HOME", home).env("CUTLOOP_NO_BROWSER", "1").env_remove("CUTLOOP_DB_PATH").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

/// Run it to its end, or stop it if it's still there after a while.
fn ends(mut c: Command) -> Output {
    let mut child = c.spawn().unwrap();
    let since = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if since.elapsed() > Duration::from_secs(40) {
            let _ = child.kill();
            panic!("it kept running: {:?}", child.wait_with_output());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    child.wait_with_output().unwrap()
}

fn unused_port() -> String {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port().to_string()
}

#[test]
fn a_second_copy_leaves_running_jobs_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    // Asking for the version or the help leaves nothing behind.
    for word in ["version", "help"] {
        let out = ends(cutloop_in(&home, &[word]));
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("CutLoop"), "{out:?}");
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0, "{word} made something");
    }

    // No AI, no updates, nothing to reach.
    std::fs::write(home.join(".env"), "EDITOR_BASE_URL=http://127.0.0.1:9/v1\nVISION_BASE_URL=http://127.0.0.1:9/v1\nSTT_PROVIDER=none\nUPDATE_CHECK_ENABLED=false\n").unwrap();
    let (port, other) = (unused_port(), unused_port());
    let mut quiet = cutloop_in(&home, &["--server", "--port", &port]);
    let mut first = Copy(quiet.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let since = Instant::now();
    while cutloop::remote::already_open(port.parse().unwrap()).is_none() {
        assert!(since.elapsed() < Duration::from_secs(60) && first.0.try_wait().unwrap().is_none(), "the first copy didn't start");
        std::thread::sleep(Duration::from_millis(100));
    }

    // It's in the middle of something, and something else waits its turn.
    let db = rusqlite::Connection::open(home.join("data/cutloop.db")).unwrap();
    db.busy_timeout(Duration::from_secs(10)).unwrap();
    for status in ["running", "queued"] {
        let job = cutloop::db::JobRecord { id: status.into(), kind: "vod_harvest".into(), status: status.into(), ..Default::default() };
        cutloop::db::insert_job_on(&db, &job).unwrap();
    }
    let still = |id: &str| db.query_row("SELECT status FROM agent_jobs WHERE id=?1", [id], |r| r.get::<_, String>(0)).unwrap();

    // The same port, and the one a second copy would move to when the usual one is taken.
    for p in [&port, &other] {
        let out = ends(cutloop_in(&home, &["--server", "--port", p]));
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(!out.status.success() && said.contains(&format!("CutLoop is already open: http://127.0.0.1:{port}")), "{p}: {out:?}");
        assert_eq!((still("running").as_str(), still("queued").as_str()), ("running", "queued"), "{p}");
    }

    // A port that something else has: it can't start there, and touches no jobs either.
    drop(first);
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let p = taken.local_addr().unwrap().port().to_string();
    let out = ends(cutloop_in(&home, &["--server", "--port", &p]));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && said.contains(&format!("CutLoop couldn't start. It can't use 127.0.0.1:{p} ")), "{out:?}");
    assert_eq!((still("running").as_str(), still("queued").as_str()), ("running", "queued"));
}
