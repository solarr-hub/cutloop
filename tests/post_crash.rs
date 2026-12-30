//! The PC loses power halfway through sending. When CutLoop comes back nobody knows whether that
//! post went out, so it must never go out again by itself, whichever service had it.
//!
//! On its own, because the queue settles leftovers once, on the first pass after a start.

mod common;

use axum::extract::{Request, State};
use cutloop::{auth, db, posting, publisher};
use serde_json::json;
use std::sync::{Arc, Mutex};

const CH: &str = "crashed";

#[tokio::test]
async fn a_post_cut_off_by_a_crash_is_never_sent_twice() {
    // Remembers every call and says yes to anything.
    let log: Arc<Mutex<Vec<String>>> = Default::default();
    let answer = |State(log): State<Arc<Mutex<Vec<String>>>>, r: Request| async move {
        log.lock().unwrap().push(format!("{} {}", r.method(), r.uri()));
        axum::Json(json!({"id": "x1", "access_token": "a"}))
    };
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let srv = axum::Router::new().fallback(answer).with_state(log.clone());
    tokio::spawn(async move { axum::serve(l, srv).await.unwrap() });
    let home = common::setup("post_crash", &format!("POSTING_BASE_URL={base}"));
    let file = home.join("v.mp4");
    std::fs::write(&file, vec![7u8; 500]).unwrap();
    let clip = db::upsert_clip(&db::ClipRecord { id: "C1".into(), channel_slug: CH.into(), title: "T".into(), status: "approved".into(), version: 1, export_path: file.to_string_lossy().into(), ..Default::default() }).unwrap();
    db::set_post_service("vidiq", Some(&json!({"client_id": "c", "access": "a", "refresh": "r", "until": db::now_f64() + 9e6}))).unwrap();

    let mut posts = Vec::new();
    for platform in ["buffer", "zernio", "uploadpost", "postiz", "vidiq", "youtube", "youtube_shorts", "webhook"] {
        let creds = json!({"service": "youtube", "access_token": "k", "client_id": "i", "client_secret": "s", "organization_id": "o", "profile": "me", "webhook_url": format!("{base}/hook")});
        let acc = db::upsert_social_account(&db::SocialAccount { id: format!("a-{platform}"), channel_slug: CH.into(), platform: platform.into(), account_name: platform.into(), external_id: "e1".into(), credentials_enc: auth::encrypt_secret(&creds.to_string()), refresh_token_enc: auth::encrypt_secret("r"), rate_limit_per_day: 50, enabled: true, ..Default::default() }).unwrap();
        let p = db::create_scheduled_post_with(&clip.id, CH, &acc.id, platform, db::now_f64() - 60.0, &json!({"title": "T", "tiktok_privacy": "SELF_ONLY"})).unwrap();
        assert!(db::claim_post(&p.id, "posting", 1));
        posts.push((platform, acc.id, p.id));
    }

    // CutLoop starts again, and keeps running for days.
    for later in [0.0, 60.0, 4000.0, 90_000.0, 900_000.0] {
        posting::run_queue(db::now_f64() + later).await;
    }
    assert!(log.lock().unwrap().is_empty(), "nothing may be sent again: {:?}", log.lock().unwrap());
    for (platform, acc, id) in &posts {
        let p = db::get_scheduled_post(id).unwrap();
        assert_eq!((p.status.as_str(), p.attempts), ("failed", 1), "{platform}");
        assert!(p.last_error.contains("may have gone out"), "{platform}: {}", p.last_error);
        assert!(db::has_live_post(&clip.id, acc), "{platform} counts as maybe out there");
    }
    // Two accounts for one place wait until somebody chooses. Here somebody did.
    for (_, acc, _) in &posts {
        db::set_auto_post(acc, true).unwrap();
    }
    assert!(publisher::auto_schedule_clip(&clip, 2, 1).is_empty(), "Auto-schedule leaves them all alone");

    // The same accounts do send a clip that wasn't cut off, so the silence above means something.
    db::upsert_clip(&db::ClipRecord { id: "C2".into(), ..clip }).unwrap();
    for (platform, acc, _) in &posts {
        log.lock().unwrap().clear();
        db::create_scheduled_post("C2", CH, acc, platform, db::now_f64()).unwrap();
        posting::run_queue(db::now_f64() + 1.0).await;
        assert!(!log.lock().unwrap().is_empty(), "{platform} was never called");
    }
}
