//! The posting queue against one stand-in server that plays every service. Nothing here can reach
//! a real one. Checks the right calls, and above all: never posted twice, never called posted
//! before the service says so.

mod common;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use common::{app, body_json, get, json_req, send, setup};
use cutloop::{captions, db, posting, publisher, vault};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct World {
    log: Vec<(String, String, String)>,
    /// Switches that change how the pretend services behave.
    set: HashMap<&'static str, String>,
    base: String,
}
type W = Arc<Mutex<World>>;

/// Is the test keeping uploads to Buffer and the webhook from finishing?
fn held(w: &W) -> bool {
    w.lock().unwrap().set.get("hold").is_some_and(|v| v == "yes")
}

/// Plays Buffer, Zernio, Upload-Post, Postiz, vidIQ and Google. Remembers `(call, auth, body)`.
async fn fake(State(w): State<W>, req: Request) -> Response {
    let (method, uri) = (req.method().to_string(), req.uri().to_string());
    let (auth, idem, meta) = {
        let h = |k: &str| req.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        (h("authorization"), h("idempotency-key"), h("upload-metadata"))
    };
    let body = String::from_utf8_lossy(&axum::body::to_bytes(req.into_body(), 64 << 20).await.unwrap()).to_string();
    while matches!(uri.as_str(), "/uploads" | "/hook") && held(&w) {
        w.lock().unwrap().set.insert("waiting", "yes".into());
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let mut w = w.lock().unwrap();
    let path = uri.split('?').next().unwrap().to_string();
    w.log.push((format!("{method} {uri}"), format!("{auth}|{idem}|{meta}"), body.clone()));
    let set = |k: &str| w.set.get(k).cloned().unwrap_or_default();
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let j = |v: Value| axum::Json(v).into_response();
    let base = w.base.clone();
    if auth.contains("badkey") {
        return (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": "nope"}))).into_response();
    }
    // Took the call, and the answer never came back.
    let lost = set("lost") == "yes";
    match (method.as_str(), path.as_str()) {
        ("POST", "/upload") if lost && auth.starts_with("Apikey") => StatusCode::BAD_GATEWAY.into_response(),
        ("POST", "/posts") | ("PUT", "/ytput") if lost => StatusCode::BAD_GATEWAY.into_response(),
        ("POST", "/") if lost && body.contains("vidiq_social_post_publish") => StatusCode::BAD_GATEWAY.into_response(),
        ("POST", "/hook") => j(json!({"ok": true})),
        // Buffer
        ("POST", "/") if v["query"].is_string() => {
            let q = v["query"].as_str().unwrap();
            j(json!({"data": if q.contains("organizations") {
                json!({"account": {"organizations": [{"id": "org1"}]}})
            } else if q.contains("channels(") {
                let on = set("buffer_channels") != "no_youtube";
                json!({"channels": [
                    {"id": "bufyt", "name": "x", "displayName": "My <b>Shorts</b>", "service": "youtube", "type": "channel", "isDisconnected": !on},
                    {"id": "bufig", "name": "insta", "service": "instagram", "type": "profile"},
                    {"id": "buffb", "name": "face", "service": "facebook", "type": "page"},
                    {"id": "bufoff", "name": "old", "service": "tiktok", "isDisconnected": true}]})
            } else if q.contains("createPost") {
                match set("buffer").as_str() {
                    "full" => json!({"createPost": {"__typename": "LimitReachedError", "message": "10 posts max"}}),
                    "crash" => return StatusCode::BAD_GATEWAY.into_response(),
                    "strange" => return "<html>All good</html>".into_response(),
                    "internal" => return j(json!({"errors": [{"message": "Oops", "extensions": {"code": "INTERNAL_SERVER_ERROR"}}]})),
                    "unexpected" => json!({"createPost": {"__typename": "UnexpectedError", "message": "Oops"}}),
                    "refuse" => json!({"createPost": {"__typename": "InvalidInputError", "message": "Too short"}}),
                    _ => json!({"createPost": {"__typename": "PostActionSuccess", "post": {"id": "bp1"}}}),
                }
            } else if q.contains("deletePost") {
                match set("buffer_delete").as_str() {
                    "refuse" => json!({"deletePost": {"__typename": "MutationError", "message": "Too late"}}),
                    _ => json!({"deletePost": {"__typename": "DeletePostSuccess"}}),
                }
            } else {
                match set("buffer_post").as_str() {
                    "sent" => json!({"post": {"status": "sent", "externalLink": "https://youtube.com/shorts/ok"}}),
                    "error" => json!({"post": {"status": "error", "error": {"message": "Channel is locked"}}}),
                    _ => json!({"post": {"status": "scheduled"}}),
                }
            }}))
        }
        ("POST", "/uploads") => match set("buffer_upload").as_str() {
            "scope" => (StatusCode::FORBIDDEN, axum::Json(json!({"code": "insufficient_scope"}))).into_response(),
            _ => (StatusCode::CREATED, axum::Json(json!({"id": "asset1", "status": "ready"}))).into_response(),
        },
        // Zernio
        ("GET", "/accounts") => j(json!({"data": [{"id": "zt", "platform": "tiktok", "username": "clips"}, {"id": "zr", "platform": "reddit", "username": "r"}]})),
        ("POST", "/media/uploads") => j(json!({"id": "up1", "uploadUrl": format!("{base}/put")})),
        ("PUT", "/put") => StatusCode::OK.into_response(),
        ("POST", "/media/uploads/up1/complete") => j(json!({"url": "https://media.example/v.mp4"})),
        ("POST", "/posts") if auth.starts_with("Bearer") => {
            if set("zernio") == "crash" {
                w.set.remove("zernio");
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            j(json!({"id": "zp1", "status": "scheduled"}))
        }
        ("GET", "/posts/zp1") if set("zernio_post") == "trouble" => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"message": "Post not found"}))).into_response(),
        ("GET", "/posts/zp1") if set("zernio_post") == "gone" => (StatusCode::NOT_FOUND, axum::Json(json!({"message": "Post not found"}))).into_response(),
        ("GET", "/posts/zp1") => j(json!({"status": "failed", "platforms": [{"error": {"message": "Video too short"}}]})),
        // Upload-Post
        ("GET", "/uploadposts/users") => j(json!({"profiles": [{"username": "me", "social_accounts": {"tiktok": {"display_name": "Clips"}, "instagram": "", "x": {"display_name": "X"}}}]})),
        ("POST", "/upload") if auth.starts_with("Apikey") => (StatusCode::ACCEPTED, axum::Json(json!({"success": true, "job_id": "job1"}))).into_response(),
        ("GET", "/uploadposts/status") => j(json!({"status": "completed", "results": [{"success": true, "post_url": "https://www.tiktok.com/@me/1"}]})),
        // Postiz
        ("GET", "/integrations") => j(json!([{"id": "pz1", "name": "Insta", "identifier": "instagram-standalone"}])),
        ("POST", "/upload") => j(json!({"id": "m1", "path": "https://postiz.example/m1.mp4"})),
        ("POST", "/posts") => j(json!([{"postId": "pzp1", "integration": "pz1"}])),
        ("GET", "/posts") => j(json!({"posts": [{"id": "other", "state": "ERROR"}, {"id": "pzp1", "state": "PUBLISHED", "releaseURL": "https://instagram.com/reel/1"}]})),
        // vidIQ
        ("POST", "/register") => j(json!({"client_id": "vid-client"})),
        ("POST", "/") if v["jsonrpc"] == "2.0" => {
            let a = &v["params"]["arguments"];
            let out = match v["params"]["name"].as_str().unwrap_or("") {
                "vidiq_social_account_list" => json!({"accounts": [{"platform": "YOUTUBE", "platformAccountId": "UCx", "displayName": "Chan", "canPublish": true}, {"platform": "TIKTOK", "platformAccountId": "t", "displayName": "No", "canPublish": false}]}),
                "vidiq_video_upload" if a["uploadId"].is_string() => json!({"uploadId": "vu", "status": "ready"}),
                "vidiq_video_upload" => json!({"uploadId": "vu", "status": "waiting", "command": format!("run-me '{}'", STANDARD.encode(json!({"filePath": "x.mp4", "startUrl": format!("{base}/gcs"), "uploadId": "vu"}).to_string()))}),
                "vidiq_social_post_draft_create" => json!({"postId": "vp", "revision": "r7", "ready": true}),
                "vidiq_social_post_publish" => json!({"ok": true}),
                "vidiq_social_post_status" => json!({"destinations": [{"status": "completed", "url": "https://youtube.com/shorts/v"}]}),
                _ => return ([("mcp-session-id", "sess")], axum::Json(json!({"jsonrpc": "2.0", "id": 1, "result": {}}))).into_response(),
            };
            // Answers the way their server may: as an event stream.
            format!("event: message\ndata: {}\n\n", json!({"jsonrpc": "2.0", "id": 2, "result": {"content": [{"type": "text", "text": out.to_string()}]}})).into_response()
        }
        ("POST", "/gcs") => ([("location", format!("{base}/put"))], StatusCode::CREATED).into_response(),
        // Sign-ins
        ("POST", "/token") if set("token") == "expired" => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "invalid_grant"}))).into_response(),
        ("POST", "/token") => {
            let n = w.log.iter().filter(|l| l.0 == "POST /token").count();
            j(json!({"access_token": format!("vid-access-{n}"), "refresh_token": format!("vid-refresh-{n}"), "expires_in": 3600}))
        }
        ("GET", "/youtube/v3/channels") => j(json!({"items": [{"id": "UCme", "snippet": {"title": "Me"}}]})),
        ("POST", "/upload/youtube/v3/videos") if !set("yt_no").is_empty() => {
            let code = if set("yt_no") == "uploadLimitExceeded" { StatusCode::BAD_REQUEST } else { StatusCode::FORBIDDEN };
            (code, axum::Json(json!({"error": {"code": code.as_u16(), "message": "You have exceeded your <a href=\"/youtube/v3/getting-started#quota\">quota</a>.", "errors": [{"reason": set("yt_no")}]}}))).into_response()
        }
        ("POST", "/upload/youtube/v3/videos") => ([("location", format!("{base}/ytput"))], StatusCode::OK).into_response(),
        ("PUT", "/ytput") => j(json!({"id": "yt123"})),
        ("GET", "/youtube/v3/videos") if set("youtube_video") == "deleted" => j(json!({"items": []})),
        ("GET", "/youtube/v3/videos") if set("youtube_video") == "trouble" => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": {"message": "Backend error, video not found"}}))).into_response(),
        ("GET", "/youtube/v3/videos") => j(json!({"items": [{"status": {"privacyStatus": "private", "uploadStatus": "processed"}}]})),
        ("DELETE", _) if set("delete") == "gone" => (StatusCode::NOT_FOUND, axum::Json(json!({"message": "Not found"}))).into_response(),
        ("DELETE", _) if set("delete") == "no page" => (StatusCode::NOT_FOUND, "<html>404</html>").into_response(),
        ("DELETE", _) if set("delete") == "no route" => (StatusCode::NOT_FOUND, axum::Json(json!({"message": "Cannot DELETE /public/v1/posts/pzp1", "error": "Not Found"}))).into_response(),
        ("DELETE", _) => j(json!({"success": true})),
        _ => (StatusCode::NOT_FOUND, axum::Json(json!({"error": {"message": format!("no {method} {path}")}}))).into_response(),
    }
}

const CH: &str = "poster";

fn clip(id: &str, file: &std::path::Path) -> String {
    db::upsert_clip(&db::ClipRecord { id: id.into(), channel_slug: CH.into(), pipeline: "vod_clip".into(), title: format!("Title {id}"), status: "review".into(), version: 1, source_path: String::new(), export_path: file.to_string_lossy().into(), plan: json!({}), probes: json!({}), vl_report: json!({}), reject_count: 0, created_at: 0.0, updated_at: 0.0 }).unwrap();
    id.into()
}

/// Run the queue as if it were `ahead` seconds from now until the post is in `want`.
async fn until(id: &str, want: &str, ahead: f64) -> db::ScheduledPost {
    for _ in 0..200 {
        posting::run_queue(db::now_f64() + ahead).await;
        let p = db::get_scheduled_post(id).unwrap();
        if p.status == want {
            return p;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("wanted {want}, got {:?}", db::get_scheduled_post(id));
}

/// Keep the queue going until the post looks right, and say how it does look when it never gets there.
async fn wait_for(id: &str, what: &str, right: impl Fn(&db::ScheduledPost) -> bool) -> db::ScheduledPost {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let p = db::get_scheduled_post(id).unwrap_or_else(|| panic!("waiting for {what}: the post is gone"));
        if right(&p) {
            return p;
        }
        assert!(std::time::Instant::now() < end, "waited for {what}, got status {}, next try {}, note: {}", p.status, p.next_try, p.last_error);
        // In the background, because a pass can sit in a long upload.
        tokio::spawn(posting::run_queue(db::now_f64()));
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// The tests here share one queue and one stand-in server, so they take turns, each with an empty queue.
async fn turn() -> (tokio::sync::MutexGuard<'static, ()>, W, std::path::PathBuf) {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    static ONE: std::sync::OnceLock<(W, std::path::PathBuf)> = std::sync::OnceLock::new();
    let mine = TURN.lock().await;
    let (w, home) = ONE.get_or_init(|| {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let home = setup("posting", &format!("POSTING_BASE_URL={base}"));
        let w: W = Arc::new(Mutex::new(World { base, ..Default::default() }));
        let srv = axum::Router::new().fallback(fake).with_state(w.clone());
        // On its own thread, because each test's runtime ends with the test.
        std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async { axum::serve(tokio::net::TcpListener::from_std(l).unwrap(), srv).await.unwrap() })
        });
        std::fs::write(home.join("v.mp4"), vec![7u8; 5000]).unwrap();
        (w, home)
    });
    for p in db::list_scheduled_posts(None, 9999) {
        db::delete_scheduled_post(&p.id);
    }
    let base = w.lock().unwrap().base.clone();
    settings(&[("POSTING_BASE_URL", &base), ("STT_PROVIDER", "none")]);
    {
        let mut w = w.lock().unwrap();
        w.log.clear();
        w.set.clear();
    }
    (mine, w.clone(), home.clone())
}

fn settings(pairs: &[(&str, &str)]) {
    cutloop::config::save_env_updates(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()).unwrap();
}

/// Where nothing answers.
const NOWHERE: &str = "http://127.0.0.1:9";
const MIN: f64 = 60.0;
const DAY: f64 = 86_400.0;

fn calls(w: &W, what: &str) -> Vec<(String, String, String)> {
    w.lock().unwrap().log.iter().filter(|c| c.0.contains(what) || c.2.contains(what)).cloned().collect()
}

fn account(ch: &str, id: &str, platform: &str, external: &str, creds: Value, refresh: &str) -> db::SocialAccount {
    let enc = |s: &str| cutloop::auth::encrypt_secret(s);
    db::upsert_social_account(&db::SocialAccount { id: id.into(), channel_slug: ch.into(), platform: platform.into(), account_name: format!("My {id}"), external_id: external.into(), credentials_enc: enc(&creds.to_string()), refresh_token_enc: enc(refresh), rate_limit_per_day: 50, enabled: true, ..Default::default() }).unwrap()
}

fn clip_in(ch: &str, id: &str, home: &std::path::Path) -> db::ClipRecord {
    db::upsert_clip(&db::ClipRecord { id: id.into(), channel_slug: ch.into(), pipeline: "vod_clip".into(), title: "Ranked with Sam #1".into(), status: "review".into(), version: 1, export_path: home.join("v.mp4").to_string_lossy().into(), ..Default::default() }).unwrap()
}

fn throw_away(id: &str) {
    db::upsert_clip(&db::ClipRecord { status: "trashed".into(), ..db::get_clip(id).unwrap() }).unwrap();
}

fn line_up(clip: &str, acc: &db::SocialAccount, at: f64, options: Value) -> String {
    db::create_scheduled_post_with(clip, &acc.channel_slug, &acc.id, &acc.platform, at, &options).unwrap().id
}

#[tokio::test]
async fn a_dry_run_only_looks_and_a_real_run_counts_what_it_queued() {
    let (_t, w, home) = turn().await;
    const DRY: &str = "dry";
    vault::ensure_channel_vault(DRY, DRY, "General", "vod_clip", &[], "full_action");
    let hook = format!("{}/hook", w.lock().unwrap().base);
    account(DRY, "d-yt", "youtube_shorts", "", json!({"client_id": "i", "client_secret": "s", "privacy": "public"}), "refresh");
    account(DRY, "d-hook", "webhook", "", json!({"webhook_url": hook}), "");
    account(DRY, "d-buf", "buffer", "bufyt", json!({"service": "youtube", "access_token": "k", "organization_id": "org1"}), "");
    account(DRY, "d-tt", "zernio", "zt", json!({"service": "tiktok", "access_token": "k"}), "");
    let (one, two) = (clip_in(DRY, "DRY1", &home), clip_in(DRY, "DRY2", &home));
    let mine = json!({"platforms": {"youtube_shorts": {"title": "I typed this", "caption": "Mine"}}});
    db::save_package(&one.id, &mine).unwrap();

    let run = async |id: &str, dry: bool| cutloop::workflows::run_workflow_for_clip("default-shorts-pipeline", id, dry).await.unwrap();
    // Two YouTube accounts on one channel: nobody said which one clips go to, so neither gets them.
    let r = run(&one.id, false).await;
    let why = |r: &Value, name: &str| r["skipped"].as_array().unwrap().iter().find(|s| s["account"] == name).unwrap_or_else(|| panic!("{name} wasn't skipped: {r}"))["why"].as_str().unwrap().to_string();
    assert!(why(&r, "My d-yt").contains("more than one YouTube account") && why(&r, "My d-buf").contains("more than one YouTube account"), "{r}");
    assert_eq!(r["queued"], 1, "the webhook is one of a kind");
    for p in db::list_scheduled_posts(Some(DRY), 99) {
        db::delete_scheduled_post(&p.id);
    }
    for id in ["d-yt", "d-buf"] {
        db::set_auto_post(id, true).unwrap();
    }
    let r = run(&one.id, true).await;
    run(&two.id, true).await;
    posting::run_queue(db::now_f64() + 90_000.0).await;
    assert!(w.lock().unwrap().log.is_empty(), "a dry run calls nobody: {:?}", w.lock().unwrap().log);
    assert!(db::list_scheduled_posts(Some(DRY), 99).is_empty());
    assert_eq!((db::get_package(&one.id), db::get_package(&two.id)), (Some(mine.clone()), None), "words stay as they were");
    assert_eq!((&r["queued"], r["skipped"].as_array().unwrap().len()), (&json!(0), 1));
    let outs = r["context"]["publish_outcomes"].as_array().unwrap();
    let yt = &outs.iter().find(|o| o["account"] == "My d-yt").unwrap();
    assert_eq!(yt["result"], json!({"dry_run": true, "driver": "youtube_shorts", "service": "Studio", "privacy": "public", "title": "I typed this", "caption": "Mine"}));
    assert!(yt["scheduled_for"].is_string());

    let r = run(&one.id, false).await;
    assert_eq!(r["queued"], 3);
    assert_eq!(r["skipped"], json!([{"account": "My d-tt", "why": "TikTok wants a person to choose who can watch. Use Post it on the clip."}]));
    assert_eq!(db::list_scheduled_posts(Some(DRY), 99).len(), 3);
    assert_eq!(db::get_package(&one.id), Some(mine), "a real run keeps the person's words too");
    let r = run(&one.id, false).await;
    assert_eq!((&r["queued"], r["skipped"].as_array().unwrap().len()), (&json!(0), 4), "never lined up twice");
    // The same video as another clip is still the same video.
    let twin = run(&two.id, false).await;
    assert_eq!(twin["queued"], 0);
    assert!(why(&twin, "My d-hook").contains("from another clip"), "{twin}");
    // Cancelled since, so it isn't there and can be lined up again. The rest still is.
    let hooked = db::list_scheduled_posts(Some(DRY), 99).into_iter().find(|p| p.account_id == "d-hook").unwrap();
    posting::cancel(&hooked.id).await.unwrap();
    let r = run(&one.id, false).await;
    assert_eq!((&r["queued"], r["skipped"].as_array().unwrap().len()), (&json!(1), 3), "{r}");
    assert!(why(&r, "My d-yt").contains("already"));
    // Cancelled again, and this time its twin goes instead. Then the first one is the copy.
    let hooked = db::list_scheduled_posts(Some(DRY), 99).into_iter().find(|p| p.account_id == "d-hook").unwrap();
    posting::cancel(&hooked.id).await.unwrap();
    assert_eq!(run(&two.id, false).await["queued"], 1);
    assert!(why(&run(&one.id, false).await, "My d-hook").contains("from another clip"));
    for p in db::list_scheduled_posts(Some(DRY), 99).into_iter().filter(|p| p.clip_id == two.id) {
        db::delete_scheduled_post(&p.id);
    }
    // The same video under another id is already out there too, so use a different one.
    std::fs::write(home.join("dry2.mp4"), vec![8u8; 6000]).unwrap();
    db::upsert_clip(&db::ClipRecord { export_path: home.join("dry2.mp4").to_string_lossy().into(), ..two.clone() }).unwrap();
    assert_eq!(run(&two.id, false).await["queued"], 3);
    let words = db::get_package(&two.id).unwrap().to_string();
    assert!(words.contains("Ranked with Sam #1") && !words.contains("Wait until") && !words.to_lowercase().contains("till the end"), "{words}");
}

#[tokio::test]
async fn a_thrown_away_clip_is_never_posted() {
    let (_t, w, home) = turn().await;
    let set = |k: &'static str, v: &str| w.lock().unwrap().set.insert(k, v.into());
    const TR: &str = "trash";
    let buf = account(TR, "t-buf", "buffer", "bufyt", json!({"service": "youtube", "access_token": "k", "organization_id": "org1"}), "");
    let me = account(TR, "t-me", "reminder", "tiktok", json!({"service": "tiktok"}), "");
    let now = db::now_f64();
    clip_in(TR, "T1", &home);
    let (a, b) = (line_up("T1", &buf, now + 500.0, json!({})), line_up("T1", &me, now - 5.0, json!({})));
    throw_away("T1");
    posting::run_queue(now).await;
    for id in [&a, &b] {
        let p = db::get_scheduled_post(id).unwrap();
        assert_eq!((p.status.as_str(), p.last_error.as_str()), ("failed", "You threw this clip away, so it wasn't posted."));
    }
    assert!(w.lock().unwrap().log.is_empty());

    // Thrown away while the video is on its way up: it's taken back as soon as Buffer has it.
    for (id, answer) in [("T2", "ok"), ("T3", "refuse")] {
        set("buffer_delete", answer);
        set("hold", "yes");
        clip_in(TR, id, &home);
        let p = line_up(id, &buf, now + 5000.0, json!({}));
        wait_for(&p, "the upload to start", |p| p.status == "posting").await;
        throw_away(id);
        let before = calls(&w, "deletePost").len();
        set("hold", "no");
        for _ in 0..400 {
            if calls(&w, "deletePost").len() > before && db::get_scheduled_post(&p).is_none_or(|p| !p.last_error.is_empty()) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(calls(&w, "deletePost").len(), before + 1, "{id}");
        let left = db::get_scheduled_post(&p);
        match answer {
            "ok" => assert!(left.is_none(), "{left:?}"),
            _ => {
                let left = left.unwrap();
                assert_eq!((left.status.as_str(), left.remote_post_id.as_str()), ("handed", "bp1"));
                assert!(left.last_error.contains("threw this clip away") && left.last_error.contains("Too late"), "{}", left.last_error);
            }
        }
    }

    // A place that posts the moment it's called can't give it back, so it says so.
    let hook = format!("{}/hook", w.lock().unwrap().base);
    let hook = account(TR, "t-hook", "webhook", "", json!({"webhook_url": hook}), "");
    set("hold", "yes");
    clip_in(TR, "T4", &home);
    let p = line_up("T4", &hook, now, json!({}));
    wait_for(&p, "the webhook to be called", |p| p.status == "posting").await;
    throw_away("T4");
    set("hold", "no");
    let p = wait_for(&p, "the webhook to answer", |p| p.status == "posted").await;
    assert!(p.last_error.contains("went out anyway"), "{}", p.last_error);
}

#[tokio::test]
async fn studio_accounts_keep_only_me_private_and_its_buttons_dont_post_twice() {
    let (_t, w, home) = turn().await;
    const ST: &str = "studio";
    let yt = account(ST, "s-yt", "youtube_shorts", "", json!({"client_id": "i", "client_secret": "s", "privacy": "public"}), "refresh");
    clip_in(ST, "ST1", &home);
    let id = line_up("ST1", &yt, db::now_f64(), json!({"title": "Is 1 > 2?", "caption": "ty for watching <3 <b> #valorant", "youtube_privacy": "private"}));
    let p = until(&id, "posted", 0.0).await;
    assert!(p.last_error.contains("only you can watch"), "{}", p.last_error);
    let sent: Value = serde_json::from_str(&calls(&w, "/upload/youtube/v3/videos")[0].2).unwrap();
    assert_eq!(sent["status"]["privacyStatus"], "private");
    assert_eq!((sent["snippet"]["title"].as_str(), sent["snippet"]["description"].as_str()), (Some("Is 1  2?"), Some("ty for watching \u{2665} b #valorant")));
    // Nothing picked: the account's own choice still counts.
    clip_in(ST, "ST2", &home);
    until(&line_up("ST2", &yt, db::now_f64(), json!({})), "posted", 0.0).await;
    let sent: Value = serde_json::from_str(&calls(&w, "/upload/youtube/v3/videos")[1].2).unwrap();
    assert_eq!(sent["status"]["privacyStatus"], "public");

    // The Studio's own buttons go around the queue, so they look there first.
    let n = w.lock().unwrap().log.len();
    let (posted, fresh) = (db::get_clip("ST1").unwrap(), clip_in(ST, "ST3", &home));
    let pkg = json!({"platforms": {}});
    assert!(publisher::push_youtube(&posted, &pkg).await.unwrap_err().contains("already lined up or posted on My s-yt"));
    assert!(publisher::push_youtube(&fresh, &pkg).await.unwrap_err().contains("YOUTUBE_CLIENT_ID"), "a new clip gets past the check");
    let hearts = json!({"platforms": {"youtube_shorts": {"title": "2 > 1", "caption": "ty <3"}, "tiktok": {"title": "", "caption": "ty <3"}}});
    let input = async |to: &str| publisher::push_buffer_channel("k", "c", to, &fresh, &hearts, None, true).await.unwrap()["payload"].to_string();
    let (to_youtube, to_tiktok) = (input("youtube_shorts").await, input("tiktok").await);
    assert!(to_youtube.contains("ty \u{2665}") && to_youtube.contains("2  1") && !to_youtube.contains(['<', '>']), "{to_youtube}");
    assert!(to_tiktok.contains("ty <3"), "{to_tiktok}");
    let hook = account(ST, "s-hook", "webhook", "", json!({}), "");
    line_up("ST3", &hook, db::now_f64() + 9000.0, json!({}));
    assert!(publisher::push_webhook(&fresh, &pkg).await.unwrap_err().contains("already lined up"));
    assert_eq!(w.lock().unwrap().log.len(), n);
    // And what a button did send isn't sent again by Auto-schedule.
    let auto = |id: &str| publisher::auto_schedule_clip(&db::get_clip(id).unwrap(), 2, 1).iter().any(|p| p.account_id == yt.id);
    db::log_publication("ST3", "youtube_shorts", "youtube", "ok", &json!({}));
    assert!(!auto("ST3"));
    // A long history doesn't hide the newest posts: the next one still goes after them.
    for i in 0..210 {
        db::update_scheduled_post(&line_up("ST2", &yt, db::now_f64() - 9e6 + i as f64, json!({})), "posted", 1, "", "", "", None);
    }
    let last = db::now_f64() + 700_000.0;
    line_up("ST1", &yt, last, json!({}));
    clip_in(ST, "ST5", &home);
    let next = publisher::auto_schedule_clip(&db::get_clip("ST5").unwrap(), 2, 1).into_iter().find(|p| p.account_id == yt.id).unwrap();
    assert!(next.scheduled_for > last, "{} is before {last}", next.scheduled_for);
    clip_in(ST, "ST4", &home);
    db::log_publication("ST4", "youtube_shorts", "youtube", "failed", &json!({}));
    assert!(auto("ST4"));
}

#[tokio::test]
async fn a_used_up_youtube_day_waits_and_an_edited_clip_is_noticed() {
    let (_t, w, home) = turn().await;
    let set = |k: &'static str, v: &str| w.lock().unwrap().set.insert(k, v.into());
    const YT: &str = "limits";
    let yt = account(YT, "l-yt", "youtube", "UCl", json!({"service": "youtube", "client_id": "i", "client_secret": "s"}), "refresh");
    let now = db::now_f64();
    for why in ["quotaExceeded", "uploadLimitExceeded"] {
        w.lock().unwrap().log.clear();
        set("yt_no", why);
        let ids: Vec<String> = (0..3).map(|i| line_up(&clip_in(YT, &format!("{why}{i}"), &home).id, &yt, now + 9000.0 + i as f64, json!({"title": "t", "caption": "bye <3", "youtube_privacy": "public"}))).collect();
        posting::run_queue(now).await;
        assert_eq!(calls(&w, "/upload/youtube/v3/videos").len(), 1, "one no is enough for the whole line");
        for id in &ids {
            let p = db::get_scheduled_post(id).unwrap();
            assert_eq!((p.status.as_str(), p.attempts), ("scheduled", 0), "{}", p.last_error);
            assert!(p.next_try > now && p.last_error.contains("limit is used up") && !p.last_error.contains('<'), "{}", p.last_error);
        }
        set("yt_no", "");
        for id in &ids {
            until(id, "handed", 8000.0).await;
        }
        assert!(calls(&w, "/upload/youtube/v3/videos").iter().all(|c| !c.2.contains('<')));
        for id in ids {
            db::delete_scheduled_post(&id);
        }
    }

    let buf = account(YT, "l-buf", "buffer", "bufyt", json!({"service": "youtube", "access_token": "k", "organization_id": "org1"}), "");
    let older = |id: &str| posting::state(YT)["posts"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap()["older_version"].clone();
    let edit = |id: &str| db::upsert_clip(&db::ClipRecord { version: db::get_clip(id).unwrap().version + 1, ..db::get_clip(id).unwrap() }).unwrap();
    clip_in(YT, "E1", &home);
    let id = line_up("E1", &buf, now + 9000.0, json!({"title": "t"}));
    assert_eq!(older(&id), false);
    let p = until(&id, "handed", 0.0).await;
    assert_eq!((&p.options["clip_version"], older(&id)), (&json!(1), json!(false)));
    edit("E1");
    assert_eq!(older(&id), true);
    assert_eq!(calls(&w, "createPost").len(), 1, "it says so, and sends nothing by itself");
    // Edited while it waits for a spot: the new video goes, not the one sent up before.
    set("buffer", "full");
    clip_in(YT, "E2", &home);
    let id = line_up("E2", &buf, now + 9100.0, json!({"title": "t"}));
    posting::run_queue(now).await;
    let uploads = calls(&w, "POST /uploads").len();
    edit("E2");
    assert_eq!(older(&id), false, "still here, so the new one goes out");
    set("buffer", "ok");
    until(&id, "handed", 9500.0).await;
    assert_eq!((calls(&w, "POST /uploads").len(), older(&id)), (uploads + 1, json!(false)));
}

#[tokio::test]
async fn a_lost_answer_is_never_sent_again_whoever_it_was() {
    let (_t, w, home) = turn().await;
    let set = |k: &'static str, v: &str| w.lock().unwrap().set.insert(k, v.into());
    const LO: &str = "lost";
    db::set_post_service("vidiq", Some(&json!({"client_id": "c", "access": "a", "refresh": "r", "until": db::now_f64() + 9000.0}))).unwrap();
    let key = |p: &str| json!({"service": p, "access_token": "k", "profile": "me", "organization_id": "org1"});
    let all = [
        (account(LO, "x-up", "uploadpost", "me|instagram", key("instagram"), ""), "POST /upload"),
        (account(LO, "x-pz", "postiz", "pz1", key("instagram"), ""), "POST /posts"),
        (account(LO, "x-vid", "vidiq", "UCx", key("youtube"), ""), "vidiq_social_post_publish"),
        (account(LO, "x-yt", "youtube", "UCy", json!({"service": "youtube", "client_id": "i", "client_secret": "s"}), "refresh"), "PUT /ytput"),
    ];
    for (acc, create) in &all {
        w.lock().unwrap().log.clear();
        set("lost", "yes");
        let c = clip_in(LO, &format!("L-{}", acc.id), &home).id;
        let id = line_up(&c, acc, db::now_f64() + 500.0, json!({"title": "t"}));
        for t in [0.0, 60.0, 4000.0, 90_000.0] {
            posting::run_queue(db::now_f64() + t).await;
        }
        let p = db::get_scheduled_post(&id).unwrap();
        assert_eq!(p.status, "failed", "{}: {}", acc.platform, p.last_error);
        assert!(p.last_error.contains("may have gone out") && db::has_live_post(&c, &acc.id), "{}: {}", acc.platform, p.last_error);
        assert_eq!(p.options["clip_version"], 1, "{} remembers which version went", acc.platform);
        // Postiz takes the video itself at /upload too, so count its posts only.
        assert_eq!(calls(&w, create).len(), 1, "{}", acc.platform);
    }
    db::set_post_service("vidiq", None).unwrap();

    // A service that has it and never says what came of it.
    set("lost", "no");
    let buf = account(LO, "x-buf", "buffer", "bufyt", key("youtube"), "");
    let id = line_up(&clip_in(LO, "L-quiet", &home).id, &buf, db::now_f64() + 500.0, json!({"title": "t"}));
    until(&id, "handed", 0.0).await;
    posting::run_queue(db::now_f64() + 80_000.0).await;
    assert_eq!(db::get_scheduled_post(&id).unwrap().status, "handed", "not a day yet");
    let p = until(&id, "unknown", 90_000.0).await;
    assert!(p.last_error.contains("never said whether this went out"));

    // One that never went out stays on the list for weeks, until the clip gets there after all.
    let shown = |id: &str| posting::state(LO)["posts"].as_array().unwrap().iter().any(|p| p["id"] == id);
    let c = clip_in(LO, "L-old", &home).id;
    let failed = |days: f64| {
        let id = line_up(&c, &buf, db::now_f64() - days * 86_400.0, json!({}));
        db::update_scheduled_post(&id, "failed", 1, "No", "", "", None);
        id
    };
    let (weeks, months) = (failed(20.0), failed(31.0));
    assert!(shown(&weeks) && !shown(&months));
    throw_away(&c);
    assert!(!shown(&weeks), "nothing left to do about a clip that was thrown away");
    clip_in(LO, "L-old", &home);
    let id = line_up(&c, &buf, db::now_f64(), json!({}));
    db::update_scheduled_post(&id, "posted", 1, "", "", "", None);
    assert!(!shown(&weeks));
}

#[tokio::test]
async fn every_service_and_the_free_one() {
    let (_t, w, home) = turn().await;
    let set = |k: &'static str, v: &str| w.lock().unwrap().set.insert(k, v.into());
    let calls = |what: &str| w.lock().unwrap().log.iter().filter(|c| c.0.contains(what) || c.2.contains(what)).cloned().collect::<Vec<_>>();

    vault::ensure_channel_vault(CH, CH, "General", "vod_clip", &[], "full_action");
    let file = home.join("v.mp4");
    let app = app();
    let state = async || body_json(send(&app, get("/api/wall/posting?channel=poster")).await).await;
    let call = async |path: &str, v: Value| {
        let r = send(&app, json_req("POST", path, &v)).await;
        let ok = r.status() == StatusCode::OK;
        let b = body_json(r).await;
        if ok { Ok(b) } else { Err(b["error"].as_str().unwrap().to_string()) }
    };
    let connect = async |s: &str| call("/api/wall/posting/connect", json!({"service": s, "channel": CH, "key": format!("{s}-key")})).await;
    let account = |st: &Value, s: &str, p: &str| st["accounts"].as_array().unwrap().iter().find(|a| a["service"] == s && a["platform"] == p).unwrap_or_else(|| panic!("no {s} {p}"))["id"].as_str().unwrap().to_string();
    let newest = |clip: &str| db::list_scheduled_posts(Some(CH), 999).into_iter().filter(|p| p.clip_id == clip).max_by(|a, b| a.created_at.total_cmp(&b.created_at)).unwrap();
    let line_up = async |clip: &str, acc: &str, when: Value| call("/api/wall/posting", json!({"clip_id": clip, "accounts": [acc], "when": when, "title": "My title", "caption": "Wow #gaming", "youtube_privacy": "public", "tiktok_privacy": "PUBLIC_TO_EVERYONE", "tiktok_music": true})).await;
    let now = db::now_f64();

    // --- The free way: always there, no account, nobody called, nothing marked posted by itself.
    let st = state().await;
    assert_eq!(st["accounts"].as_array().unwrap().len(), 3);
    let me = account(&st, "reminder", "tiktok");
    let c = clip("C1", &file);
    line_up(&c, &me, json!(now + 3600.0)).await.unwrap();
    assert!(line_up(&c, &me, json!("next")).await.unwrap_err().contains("already lined up"));
    let p = newest(&c);
    posting::run_queue(now).await;
    assert_eq!(db::get_scheduled_post(&p.id).unwrap().status, "scheduled", "not due yet");
    until(&p.id, "ready", 3700.0).await;
    posting::run_queue(now + 90_000.0).await;
    assert_eq!(db::get_scheduled_post(&p.id).unwrap().status, "ready", "waits for the person");
    call(&format!("/api/wall/posting/{}/done", p.id), json!({})).await.unwrap();
    assert_eq!(db::get_scheduled_post(&p.id).unwrap().status, "posted");
    assert!(w.lock().unwrap().log.is_empty());
    // "Next free time" never picks the same time twice.
    let mut times = Vec::new();
    for i in 0..5 {
        times.push(line_up(&clip(&format!("N{i}"), &file), &me, json!("next")).await.unwrap()["at"].as_f64().unwrap());
    }
    assert!(times.windows(2).all(|t| t[1] - t[0] >= 2400.0), "{times:?}");

    // --- Buffer: a bad key isn't kept, a good one never comes back out.
    assert!(call("/api/wall/posting/connect", json!({"service": "buffer", "channel": CH, "key": "badkey"})).await.unwrap_err().contains("didn't accept"));
    assert!(state().await["services"].as_array().unwrap().iter().any(|s| s["id"] == "buffer" && s["connected"] == false));
    let st = connect("buffer").await.unwrap();
    assert!(!st.to_string().contains("buffer-key"));
    assert_eq!(st["accounts"].as_array().unwrap().iter().filter(|a| a["service"] == "buffer").count(), 2, "only places clips can go");
    let buf = account(&st, "buffer", "youtube");
    let b = clip("B1", &file);
    line_up(&b, &buf, json!(now + 7200.0)).await.unwrap();
    let p = until(&newest(&b).id, "handed", 0.0).await;
    assert_eq!(p.remote_post_id, "bp1");
    let up = &calls("POST /uploads")[0];
    assert!(up.1.contains(&STANDARD.encode("org1")) && up.2.len() == 5000);
    let made: Value = serde_json::from_str(&calls("createPost")[0].2).unwrap();
    let i = &made["variables"]["input"];
    assert_eq!((i["channelId"].as_str(), i["text"].as_str(), i["mode"].as_str(), i["schedulingType"].as_str()), (Some("bufyt"), Some("Wow #gaming"), Some("customScheduled"), Some("automatic")));
    assert_eq!((i["metadata"]["youtube"]["title"].as_str(), i["assets"][0]["video"]["id"].as_str()), (Some("My title"), Some("asset1")));
    // Its time passes. Posted only once Buffer says so.
    posting::run_queue(now + 7200.0 + 400.0).await;
    assert_eq!(db::get_scheduled_post(&p.id).unwrap().status, "handed");
    set("buffer_post", "sent");
    assert_eq!(until(&p.id, "posted", 9000.0).await.remote_url, "https://youtube.com/shorts/ok");
    assert_eq!(calls("createPost").len(), 1);

    // Full: it waits here, the video isn't sent again, the rest of the line isn't tried, then it goes.
    set("buffer", "full");
    let (f1, f2) = (clip("F1", &file), clip("F2", &file));
    line_up(&f1, &buf, json!(now + 20_000.0)).await.unwrap();
    let p1 = newest(&f1).id;
    let p = wait_for(&p1, "Buffer to be full", |p| p.last_error.contains("full")).await;
    let uploads = calls("POST /uploads").len();
    assert_eq!((p.status.as_str(), p.attempts), ("scheduled", 0), "{}", p.last_error);
    posting::run_queue(db::now_f64() + 60.0).await;
    assert_eq!(calls("createPost").len(), 2, "doesn't nag a full service");
    set("buffer", "ok");
    until(&p1, "handed", 4000.0).await;
    assert_eq!(calls("POST /uploads").len(), uploads, "same upload used again");
    // Cancelling takes it back from Buffer too.
    call(&format!("/api/wall/posting/{p1}/cancel"), json!({})).await.unwrap();
    assert_eq!((calls("deletePost").len(), db::get_scheduled_post(&p1).is_none()), (1, true));

    // The answer gets lost: nobody knows, so it stops and asks instead of posting twice.
    set("buffer", "crash");
    line_up(&f2, &buf, json!("now")).await.unwrap();
    let p2 = until(&newest(&f2).id, "failed", 0.0).await;
    assert!(p2.last_error.contains("may have gone out"));
    let n = calls("createPost").len();
    for t in [60.0, 4000.0, 90_000.0] {
        posting::run_queue(db::now_f64() + t).await;
    }
    assert_eq!(calls("createPost").len(), n, "never sent again by itself");
    set("buffer", "refuse");
    call(&format!("/api/wall/posting/{}/again", p2.id), json!({})).await.unwrap();
    assert!(until(&newest(&f2).id, "failed", 0.0).await.last_error.contains("Too short"));
    // An answer that isn't a clear no might be a yes, so it says to look first.
    assert!(!db::has_live_post(&f2, &buf), "a clear no can be lined up again");
    for (id, how) in [("U1", "strange"), ("U2", "internal"), ("U3", "unexpected")] {
        set("buffer", how);
        line_up(&clip(id, &file), &buf, json!("now")).await.unwrap();
        let p = until(&newest(id).id, "failed", 0.0).await;
        assert!(p.last_error.contains("before you try again"), "{how}: {}", p.last_error);
        assert!(db::has_live_post(id, &buf), "Auto-schedule leaves it alone");
    }
    // When "being sent" can't be saved, as on a full disk, nothing is sent at all.
    set("buffer", "ok");
    let sql = |q: &str| rusqlite::Connection::open(db::db_path()).unwrap().execute_batch(q).unwrap();
    sql("CREATE TRIGGER no_room BEFORE UPDATE ON publish_schedule WHEN NEW.status='posting' BEGIN SELECT RAISE(ABORT, 'disk full'); END;");
    let n = (calls("createPost").len(), calls("POST /uploads").len());
    line_up(&clip("D1", &file), &buf, json!("now")).await.unwrap();
    let d = newest("D1").id;
    for _ in 0..5 {
        posting::run_queue(db::now_f64()).await;
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!((calls("createPost").len(), calls("POST /uploads").len()), n);
    assert_eq!(db::get_scheduled_post(&d).unwrap().status, "scheduled");
    sql("DROP TRIGGER no_room;");
    // Only one can take a post, and once it's taken it can't be cancelled under its feet.
    assert!(db::claim_post(&d, "posting", 1) && !db::claim_post(&d, "posting", 1));
    assert!(!db::delete_post_if(&d, "scheduled"));
    assert!(posting::cancel(&d).await.unwrap_err().contains("being sent"));
    db::delete_scheduled_post(&d);
    // A long upload doesn't hold up a reminder.
    set("hold", "yes");
    line_up(&clip("H1", &file), &buf, json!(now + 5000.0)).await.unwrap();
    let h = newest("H1").id;
    wait_for(&h, "the upload to start", |p| p.status == "posting").await;
    line_up(&clip("H2", &file), &me, json!("now")).await.unwrap();
    until(&newest("H2").id, "ready", 0.0).await;
    assert_eq!(db::get_scheduled_post(&h).unwrap().status, "posting", "still uploading");
    set("hold", "no");
    until(&h, "handed", 0.0).await;
    // It was waiting for a spot when the PC went off for a week: ask, don't post it days late.
    set("buffer", "full");
    line_up(&clip("L1", &file), &buf, json!(now + 20_000.0)).await.unwrap();
    let late = newest("L1").id;
    wait_for(&late, "Buffer to be full", |p| p.last_error.contains("full")).await;
    set("buffer", "ok");
    assert!(until(&late, "failed", 8.0 * 86_400.0).await.last_error.contains("when this was due"));
    // A webhook's address is its password, so it never shows up in what went wrong.
    let creds = cutloop::auth::encrypt_secret(&json!({"webhook_url": "http://127.0.0.1:9/hush-hush"}).to_string());
    db::upsert_social_account(&db::SocialAccount { id: "hook".into(), channel_slug: CH.into(), platform: "webhook".into(), account_name: "Hook".into(), credentials_enc: creds, rate_limit_per_day: 50, enabled: true, ..Default::default() }).unwrap();
    let p = db::create_scheduled_post("C1", CH, "hook", "webhook", db::now_f64()).unwrap();
    let p = until(&p.id, "failed", 0.0).await;
    assert!(p.last_error.contains("Check Hook") && !p.last_error.contains("hush-hush"), "{}", p.last_error);
    db::delete_social_account("hook");
    // An older key without upload rights gets a plain explanation.
    set("buffer_upload", "scope");
    line_up(&clip("S1", &file), &buf, json!("now")).await.unwrap();
    assert!(until(&newest("S1").id, "failed", 0.0).await.last_error.contains("Make a new key"));

    // --- Zernio: TikTok's choices are the person's, and a retry uses the same key and body.
    let st = connect("zernio").await.unwrap();
    let z = account(&st, "zernio", "tiktok");
    let c = clip("Z1", &file);
    let e = call("/api/wall/posting", json!({"clip_id": c, "accounts": [z], "when": "now", "title": "t"})).await.unwrap_err();
    assert!(e.contains("choose who can watch"), "{e}");
    set("zernio", "crash");
    line_up(&c, &z, json!(now + 5000.0)).await.unwrap();
    let id = newest(&c).id;
    wait_for(&id, "a second try to be planned", |p| p.next_try > 0.0).await;
    until(&id, "handed", 600.0).await;
    let tries: Vec<_> = calls("POST /posts").into_iter().filter(|c| c.1.starts_with("Bearer")).collect();
    assert_eq!(tries.len(), 2);
    assert_eq!((&tries[0].1, &tries[0].2), (&tries[1].1, &tries[1].2), "same key, same body: can't post twice");
    assert!(tries[0].1.contains("cutloop-") && tries[0].2.contains("PUBLIC_TO_EVERYONE"));
    assert_eq!(calls("PUT /put").len(), 1);
    assert!(until(&id, "failed", 9000.0).await.last_error.contains("Video too short"));

    // --- Upload-Post and Postiz.
    let st = connect("uploadpost").await.unwrap();
    line_up(&c, &account(&st, "uploadpost", "tiktok"), json!(now + 5000.0)).await.unwrap();
    let id = newest(&c).id;
    until(&id, "handed", 0.0).await;
    let up = calls("name=\"user\"").pop().unwrap();
    assert!(up.1.starts_with("Apikey uploadpost-key|cutloop-") && up.2.contains("PUBLIC_TO_EVERYONE") && up.2.contains("Wow #gaming"));
    assert_eq!(until(&id, "posted", 6000.0).await.remote_url, "https://www.tiktok.com/@me/1");
    let st = call("/api/wall/posting/connect", json!({"service": "postiz", "channel": CH, "key": "pzkey", "url": "http://localhost:5000/api/public/v1/"})).await.unwrap();
    line_up(&c, &account(&st, "postiz", "instagram"), json!(now + 5000.0)).await.unwrap();
    let id = newest(&c).id;
    until(&id, "handed", 0.0).await;
    let made: Value = serde_json::from_str(&calls("instagram-standalone").pop().unwrap().2).unwrap();
    assert_eq!((made["posts"][0]["integration"]["id"].as_str(), made["posts"][0]["value"][0]["image"][0]["id"].as_str()), (Some("pz1"), Some("m1")));
    until(&id, "posted", 6000.0).await;

    // --- vidIQ: sign in on their page, come back once, post.
    let from = |host: &str, v: Value| {
        let mut r = json_req("POST", "/api/wall/posting/connect", &v);
        r.headers_mut().insert("host", host.parse().unwrap());
        r
    };
    let vid = json!({"service": "vidiq", "channel": CH});
    assert_eq!(send(&app, from("192.168.1.9:8420", vid.clone())).await.status(), StatusCode::BAD_REQUEST);
    let open = body_json(send(&app, from("localhost:8420", vid)).await).await["open"].as_str().unwrap().to_string();
    let q: HashMap<String, String> = reqwest::Url::parse(&open).unwrap().query_pairs().into_owned().collect();
    assert_eq!((q["redirect_uri"].as_str(), q["client_id"].as_str(), q["code_challenge_method"].as_str()), ("http://127.0.0.1:8420/public/signed-in", "vid-client", "S256"));
    assert_eq!(send(&app, get("/public/signed-in?code=x&state=guess")).await.status(), StatusCode::BAD_REQUEST);
    assert!(calls("POST /token").is_empty(), "a made-up state gets nowhere");
    let back = format!("/public/signed-in?code=thecode&state={}", q["state"]);
    assert_eq!(send(&app, get(&back)).await.status(), StatusCode::OK);
    assert_eq!(send(&app, get(&back)).await.status(), StatusCode::BAD_REQUEST, "works once");
    let tok = calls("POST /token").pop().unwrap().2;
    let verifier = tok.split("code_verifier=").nth(1).unwrap().split('&').next().unwrap();
    assert_eq!(URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)), q["code_challenge"]);
    let st = state().await;
    // Ids are random hex, so a short made-up token like "acc1" would turn up in one now and then.
    let kept = db::post_service("vidiq").unwrap();
    assert_eq!((kept["access"].as_str(), kept["refresh"].as_str()), (Some("vid-access-1"), Some("vid-refresh-1")));
    assert!(!st.to_string().contains("vid-access") && !st.to_string().contains("vid-refresh"));
    let v = account(&st, "vidiq", "youtube");
    assert_eq!(st["accounts"].as_array().unwrap().iter().filter(|a| a["service"] == "vidiq").count(), 1);
    line_up(&c, &v, json!(now + 5000.0)).await.unwrap();
    let id = newest(&c).id;
    until(&id, "handed", 0.0).await;
    let draft: Value = serde_json::from_str(&calls("draft_create").pop().unwrap().2).unwrap();
    let d = &draft["params"]["arguments"]["destinations"][0];
    assert_eq!((d["platform"].as_str(), d["title"].as_str(), d["privacyStatus"].as_str()), (Some("YOUTUBE"), Some("My title"), Some("public")));
    assert!(calls("social_post_publish").pop().unwrap().2.contains("r7"));
    // The sign-in runs out: it renews by itself.
    let mut s = db::post_service("vidiq").unwrap();
    s["until"] = json!(0);
    db::set_post_service("vidiq", Some(&s)).unwrap();
    until(&id, "posted", 6000.0).await;
    assert!(calls("grant_type=refresh_token").len() == 1 && db::post_service("vidiq").unwrap()["refresh"] != s["refresh"]);

    // --- YouTube with the person's own project: YouTube holds it, and "still private" is never "posted".
    let r = send(&app, from("127.0.0.1:8420", json!({"service": "youtube", "channel": CH, "client_id": "abc.apps.googleusercontent.com", "client_secret": "gsecret"}))).await;
    let open = body_json(r).await["open"].as_str().unwrap().to_string();
    let q: HashMap<String, String> = reqwest::Url::parse(&open).unwrap().query_pairs().into_owned().collect();
    assert_eq!(send(&app, get(&format!("/public/signed-in?code=g&state={}", q["state"]))).await.status(), StatusCode::OK);
    let st = state().await;
    assert!(!st.to_string().contains("gsecret"));
    line_up(&c, &account(&st, "youtube", "youtube"), json!(now + 5000.0)).await.unwrap();
    let id = newest(&c).id;
    until(&id, "handed", 0.0).await;
    let meta: Value = serde_json::from_str(&calls("/upload/youtube/v3/videos").pop().unwrap().2).unwrap();
    assert_eq!(meta["status"]["privacyStatus"], "private");
    assert!(meta["status"]["publishAt"].is_string() && meta["snippet"]["tags"][0] == "gaming");
    let p = until(&id, "failed", 9000.0).await;
    // The page asks before sending again when it reads "before you try again".
    assert!(p.last_error.contains("still private") && p.last_error.contains("before you try again"), "{}", p.last_error);
    let yt = account(&st, "youtube", "youtube");
    let sent = || serde_json::from_str::<Value>(&calls("/upload/youtube/v3/videos").pop().unwrap().2).unwrap()["status"].clone();
    // Even a few minutes away, YouTube holds it until its time.
    let soon = clip("Y1", &file);
    line_up(&soon, &yt, json!(db::now_f64() + 480.0)).await.unwrap();
    until(&newest(&soon).id, "handed", 0.0).await;
    assert_eq!(sent()["privacyStatus"], "private");
    assert!(sent()["publishAt"].is_string());
    // Studio's Auto-schedule skips an account that already has the clip.
    let auto = |id: &str| publisher::auto_schedule_clip(&db::get_clip(id).unwrap(), 2, 1).into_iter().find(|p| p.account_id == yt);
    call("/api/wall/posting/auto", json!({"account": yt, "on": true})).await.unwrap();
    assert!(auto(&soon).is_none());
    // Nobody picked who can watch there, so the setting counts, and that starts out as private.
    let id = auto(&clip("Y2", &file)).unwrap().id;
    until(&id, "handed", 0.0).await;
    assert_eq!(sent()["privacyStatus"], "private");
    assert!(sent()["publishAt"].is_null());
    until(&id, "posted", 50_000.0).await;

    // Changing the password or signing every device out must not lose the connected accounts.
    let before = state().await["accounts"].clone();
    cutloop::auth::revoke_all_sessions().unwrap();
    assert_eq!(state().await["accounts"], before);
    assert_eq!(db::post_service("buffer").unwrap()["key"], "buffer-key");
}

#[tokio::test]
async fn two_accounts_for_one_place_get_nothing_by_themselves_until_chosen() {
    let (_t, w, home) = turn().await;
    let set = |k: &'static str, v: &str| w.lock().unwrap().set.insert(k, v.into());
    const PI: &str = "picks";
    let app = app();
    let call = async |path: &str, v: Value| {
        let r = send(&app, json_req("POST", &format!("/api/wall/posting/{path}"), &v)).await;
        (r.status(), body_json(r).await)
    };
    let look = async || call("refresh", json!({"service": "buffer", "channel": PI})).await.1;
    let auto = |st: &Value, external: &str| {
        let id = db::list_social_accounts(Some(PI)).into_iter().find(|a| a.external_id == external).unwrap().id;
        st["accounts"].as_array().unwrap().iter().find(|a| a["id"] == id.as_str()).unwrap()["auto_post"].clone()
    };
    let got = |clip: &str| {
        let mut l: Vec<String> = publisher::auto_schedule_clip(&clip_in(PI, clip, &home), 2, 1).iter().map(|p| db::get_social_account(&p.account_id).unwrap().external_id).collect();
        l.sort();
        l
    };

    db::set_post_service("buffer", Some(&json!({"key": "good", "url": ""}))).unwrap();
    let st = look().await;
    assert_eq!((auto(&st, "bufyt"), auto(&st, "bufig")), (json!(true), json!(true)), "one of each needs no question");
    assert_eq!(st["accounts"].as_array().unwrap().iter().find(|a| a["service"] == "reminder").unwrap()["auto_post"], false);

    // The same place through another service: now somebody has to say which.
    let own = account(PI, "p-own", "youtube", "UCp", json!({"service": "youtube", "client_id": "i", "client_secret": "s"}), "refresh");
    let st = posting::state(PI);
    assert_eq!((auto(&st, "bufyt"), auto(&st, "UCp"), auto(&st, "bufig")), (json!(false), json!(false), json!(true)));
    assert_eq!(got("P1"), ["bufig"]);

    // One of them going away doesn't choose the other.
    set("buffer_channels", "no_youtube");
    assert_eq!(auto(&look().await, "UCp"), false);
    set("buffer_channels", "");
    look().await;

    // Chosen, and looking for accounts again keeps it both ways.
    let buf = db::list_social_accounts(Some(PI)).into_iter().find(|a| a.external_id == "bufyt").unwrap();
    let (code, st) = call("auto", json!({"account": buf.id, "on": true})).await;
    assert_eq!((code, &st["ok"], auto(&st, "bufyt")), (StatusCode::OK, &json!(true), json!(true)));
    let ig = db::list_social_accounts(Some(PI)).into_iter().find(|a| a.external_id == "bufig").unwrap();
    call("auto", json!({"account": ig.id, "on": false})).await;
    let st = look().await;
    assert_eq!((auto(&st, "bufyt"), auto(&st, "UCp"), auto(&st, "bufig")), (json!(true), json!(false), json!(false)));
    assert_eq!(got("P2"), ["bufyt"]);

    // By hand, any of them still works.
    let r = send(&app, json_req("POST", "/api/wall/posting", &json!({"clip_id": "P2", "accounts": [own.id], "when": db::now_f64() + 9000.0, "title": "t"}))).await;
    assert_eq!(r.status(), StatusCode::OK);

    // Reminders and accounts that aren't there can't be switched.
    let me = db::list_social_accounts(Some(PI)).into_iter().find(|a| a.platform == "reminder").unwrap();
    for id in [me.id.as_str(), "nobody"] {
        assert_eq!(call("auto", json!({"account": id, "on": true})).await.0, StatusCode::BAD_REQUEST);
    }

    // TikTok through these services needs a person every time, so there's no switch to offer, and
    // nobody is sent to look for one.
    let tik = |id: &str| account(PI, id, "zernio", id, json!({"service": "tiktok", "access_token": "k"}), "");
    let (t1, _t2) = (tik("p-t1"), tik("p-t2"));
    let st = posting::state(PI);
    assert_eq!(auto(&st, "p-t1"), Value::Null);
    let (code, no) = call("auto", json!({"account": t1.id, "on": true})).await;
    assert!(code == StatusCode::BAD_REQUEST && no.to_string().contains("wants a person"), "{no}");
    clip_in(PI, "P3", &home);
    let ran = cutloop::workflows::run_workflow_for_clip("default-shorts-pipeline", "P3", true).await.unwrap();
    let why = ran["skipped"].as_array().unwrap().iter().find(|s| s["account"] == "My p-t1").unwrap()["why"].clone();
    assert!(why.as_str().unwrap().contains("wants a person"), "{why}");
    db::set_post_service("buffer", None).unwrap();
}

#[tokio::test]
async fn one_real_account_on_two_channels_shares_its_times() {
    let (_t, _w, home) = turn().await;
    let app = app();
    let key = json!({"service": "youtube", "access_token": "k", "organization_id": "org1"});
    let (a, b) = (account("one", "o-1", "buffer", "bufsame", key.clone(), ""), account("two", "o-2", "buffer", "bufsame", key.clone(), ""));
    let other = account("two", "o-3", "buffer", "bufother", key, "");
    let next = async |clip: &str, acc: &str| {
        let r = send(&app, json_req("POST", "/api/wall/posting", &json!({"clip_id": clip, "accounts": [acc], "when": "next", "title": "t"}))).await;
        let v = body_json(r).await;
        v["at"].as_f64().unwrap_or_else(|| panic!("{v}"))
    };
    clip_in("one", "SAME1", &home);
    clip_in("two", "SAME2", &home);
    let first = next("SAME1", &a.id).await;
    assert!(next("SAME2", &b.id).await > first, "the second channel gets the time after it");
    assert_eq!(next("SAME2", &other.id).await, first, "a different account is free then");
    // Everybody's reminders are called the same, and have nothing to do with each other.
    let (m1, m2) = (account("one", "o-4", "reminder", "tiktok", json!({"service": "tiktok"}), ""), account("two", "o-5", "reminder", "tiktok", json!({"service": "tiktok"}), ""));
    assert_eq!(next("SAME1", &m1.id).await, next("SAME2", &m2.id).await);

    // The Studio's Auto-schedule and its pipeline keep the same distance.
    db::delete_social_account(&other.id);
    let auto = |ch: &str, id: &str| publisher::auto_schedule_clip(&clip_in(ch, id, &home), 2, 1)[0].scheduled_for;
    let (x, y) = (auto("one", "SAME3"), auto("two", "SAME4"));
    assert!(y - x >= 43_000.0, "{x} and {y}");
    let mut at = Vec::new();
    for (ch, id) in [("one", "SAME5"), ("two", "SAME6")] {
        std::fs::write(home.join(format!("{id}.mp4")), id).unwrap();
        db::upsert_clip(&db::ClipRecord { export_path: home.join(format!("{id}.mp4")).to_string_lossy().into(), ..clip_in(ch, id, &home) }).unwrap();
        assert_eq!(cutloop::workflows::run_workflow_for_clip("default-shorts-pipeline", id, false).await.unwrap()["queued"], 1);
        at.push(db::list_scheduled_posts(Some(ch), 99).into_iter().find(|p| p.clip_id == id).unwrap().scheduled_for);
    }
    assert!(at[1] - at[0] >= 700.0, "{at:?}");
}

#[tokio::test]
async fn an_hour_offline_loses_nothing_and_sends_nothing_twice() {
    let (_t, w, home) = turn().await;
    const OF: &str = "offline";
    let buf = account(OF, "f-buf", "buffer", "bufyt", json!({"service": "youtube", "access_token": "k", "organization_id": "org1"}), "");
    let zer = account(OF, "f-zer", "zernio", "zt", json!({"service": "youtube", "access_token": "k"}), "");
    let now = db::now_f64();
    let line = |id: &str, acc: &db::SocialAccount, at: f64| line_up(&clip_in(OF, id, &home).id, acc, now + at, json!({"title": "t"}));
    let get = |id: &str| db::get_scheduled_post(id).unwrap();
    let (soon, friday, later, due) = (line("O1", &buf, 10.0 * MIN), line("O2", &buf, 4.0 * DAY), line("O3", &buf, 40.0 * DAY), line("O4", &buf, -1.0));
    settings(&[("POSTING_BASE_URL", NOWHERE)]);
    for t in [0.0, 5.0, 15.0, 25.0, 40.0, 55.0, 70.0, 80.0] {
        posting::run_queue(now + t * MIN).await;
    }
    for id in [&soon, &friday, &later, &due] {
        let p = get(id);
        assert_eq!((p.status.as_str(), p.attempts), ("scheduled", 0), "{}", p.last_error);
        assert!(!p.last_error.contains("before you try again"), "{}", p.last_error);
    }
    assert!(get(&due).last_error.contains("CutLoop keeps trying"), "{}", get(&due).last_error);
    // Too late now for the one that was due. The one for Friday isn't, however long this has gone on.
    posting::run_queue(now + 7.0 * 60.0 * MIN).await;
    assert!(get(&due).status == "failed" && get(&due).last_error.contains("when this was due"));
    assert_eq!((get(&friday).status, db::has_live_post("O4", &buf.id)), ("scheduled".into(), false), "a clear miss can be lined up again");
    db::delete_scheduled_post(&soon);
    let soon = line("O5", &buf, 7.0 * 60.0 * MIN);

    let base = w.lock().unwrap().base.clone();
    settings(&[("POSTING_BASE_URL", &base)]);
    for t in [430.0, 431.0, 500.0] {
        posting::run_queue(now + t * MIN).await;
    }
    assert_eq!((get(&soon).status.as_str(), get(&friday).status.as_str(), get(&later).status.as_str()), ("handed", "handed", "scheduled"));
    assert_eq!(calls(&w, "createPost").len(), 2, "each one once");

    // Here an answer got lost first, so the post may exist: a few tries, then a person looks.
    w.lock().unwrap().set.insert("zernio", "crash".into());
    let lost = line("O6", &zer, 4.0 * DAY);
    posting::run_queue(now).await;
    assert_eq!((get(&lost).status.as_str(), get(&lost).attempts, calls(&w, "POST /posts").len()), ("scheduled", 1, 1));
    settings(&[("POSTING_BASE_URL", NOWHERE)]);
    for t in 1..8 {
        posting::run_queue(now + f64::from(t) * 3600.0).await;
    }
    let p = get(&lost);
    assert_eq!((p.status.as_str(), p.attempts), ("failed", 5), "{}", p.last_error);
    assert!(p.last_error.contains("before you try again") && db::has_live_post("O6", &zer.id), "{}", p.last_error);
}

#[tokio::test]
async fn an_expired_sign_in_holds_one_line_until_its_connected_again() {
    let (_t, w, home) = turn().await;
    let set = |k: &'static str, v: &str| w.lock().unwrap().set.insert(k, v.into());
    const SI: &str = "signin";
    let app = app();
    db::set_post_service("buffer", Some(&json!({"key": "badkey", "url": ""}))).unwrap();
    let buf = account(SI, "i-buf", "buffer", "bufyt", json!({"service": "youtube", "organization_id": "org1"}), "");
    // The same service on another channel, which the one new key has to bring back too.
    let far = account("signin2", "i-far", "buffer", "bufig", json!({"service": "instagram", "organization_id": "org1"}), "");
    let zer = account(SI, "i-zer", "zernio", "zt", json!({"service": "youtube", "access_token": "k"}), "");
    let yt = account(SI, "i-yt", "youtube", "UCme", json!({"service": "youtube", "client_id": "i", "client_secret": "s"}), "refresh");
    let now = db::now_f64();
    let mut ids: Vec<String> = (0..3).map(|i| line_up(&clip_in(SI, &format!("I{i}"), &home).id, &buf, now + 9000.0 + f64::from(i), json!({"title": "t"}))).collect();
    ids.push(line_up(&clip_in("signin2", "I3", &home).id, &far, now + 9000.0, json!({"title": "t"})));
    let other = line_up("I0", &zer, now + 9000.0, json!({"title": "t"}));
    let tube = line_up("I0", &yt, now + 9000.0, json!({"title": "t"}));
    set("token", "expired");
    for t in [0.0, 60.0, 4000.0] {
        posting::run_queue(now + t).await;
    }
    assert_eq!(calls(&w, "").iter().filter(|c| c.1.contains("badkey")).count(), 2, "one no per account is enough");
    assert_eq!(calls(&w, "POST /token").len(), 1);
    for id in ids.iter().chain([&tube]) {
        let p = db::get_scheduled_post(id).unwrap();
        assert_eq!((p.status.as_str(), p.attempts), ("scheduled", 0), "{}", p.last_error);
    }
    assert_eq!(db::get_scheduled_post(&other).unwrap().status, "handed", "another service isn't held up");
    let st = posting::state(SI);
    let find = |list: &str, id: &str| st[list].as_array().unwrap().iter().find(|a| a["id"] == id).unwrap().clone();
    assert_eq!((&find("accounts", &buf.id)["needs_signin"], &find("accounts", &yt.id)["needs_signin"], &find("accounts", &zer.id)["needs_signin"]), (&json!(true), &json!(true), &json!(false)));
    for id in &ids[..3] {
        assert!(find("posts", id)["note"].as_str().unwrap().contains("signed out of Buffer"));
    }

    // Another bad key changes nothing. A good one lets every line go on, each post once.
    let connect = async |key: &str| send(&app, json_req("POST", "/api/wall/posting/connect", &json!({"service": "buffer", "channel": SI, "key": key}))).await.status();
    assert_eq!(connect("badkey").await, StatusCode::BAD_REQUEST);
    assert!(db::account_flags()[&buf.id].needs_signin);
    assert_eq!(connect("newkey").await, StatusCode::OK);
    for id in &ids {
        until(id, "handed", 0.0).await;
    }
    posting::run_queue(now + 60.0).await;
    assert_eq!(calls(&w, "createPost").len(), 4);
    assert!(!db::account_flags()[&buf.id].needs_signin && !db::account_flags()[&far.id].needs_signin && db::account_flags()[&yt.id].needs_signin);

    // Signing in to YouTube again carries on with YouTube.
    set("token", "");
    let mut r = json_req("POST", "/api/wall/posting/connect", &json!({"service": "youtube", "channel": SI, "client_id": "abc.apps.googleusercontent.com", "client_secret": "s"}));
    r.headers_mut().insert("host", "127.0.0.1:8420".parse().unwrap());
    let open = body_json(send(&app, r).await).await["open"].as_str().unwrap().to_string();
    let q: HashMap<String, String> = reqwest::Url::parse(&open).unwrap().query_pairs().into_owned().collect();
    // CutLoop makes this id itself, so save the held one the way it does.
    let own = format!("p_{}", &hex::encode(Sha256::digest(format!("youtube|{SI}|UCme")))[..16]);
    account(SI, &own, "youtube", "UCme", json!({"service": "youtube", "client_id": "i", "client_secret": "s"}), "old");
    db::set_needs_signin(&own);
    let mine = line_up("I1", &db::get_social_account(&own).unwrap(), now + 9000.0, json!({"title": "t"}));
    posting::run_queue(now).await;
    assert_eq!(db::get_scheduled_post(&mine).unwrap().status, "scheduled");
    assert_eq!(send(&app, get(&format!("/public/signed-in?code=g&state={}", q["state"]))).await.status(), StatusCode::OK);
    until(&mine, "handed", 0.0).await;

    // Signed out while a post is being checked on: it says so, and isn't called lost for a day.
    set("token", "expired");
    posting::run_queue(now + 9500.0).await;
    assert_eq!(db::get_scheduled_post(&mine).unwrap().status, "handed");
    assert!(db::account_flags()[&own].needs_signin);
    let note = |id: &str| posting::state(SI)["posts"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap()["note"].as_str().unwrap().to_string();
    assert_eq!(note(&mine), "", "it isn't due yet, and YouTube has it");
    db::update_scheduled_post(&mine, "handed", 1, "", "yt123", "", Some(now - 60.0));
    assert!(note(&mine).contains("can't check whether it went out until you connect YouTube from this PC again"), "{}", note(&mine));
    // One that waited here all that time says why it was missed.
    let missed = line_up("I2", &db::get_social_account(&own).unwrap(), now + 60.0, json!({"title": "t"}));
    assert!(until(&missed, "failed", 7.0 * 60.0 * MIN).await.last_error.contains("signed out of YouTube"));
    let p = until(&mine, "unknown", 2.0 * DAY).await;
    assert!(p.last_error.contains("signed CutLoop out") && !p.last_error.contains("never said"), "{}", p.last_error);

    // Disconnected with a post due later: it waits, and only fails when its time comes.
    let gone = line_up("I2", &zer, now + 9000.0, json!({"title": "t"}));
    db::delete_social_account(&zer.id);
    posting::run_queue(now).await;
    assert_eq!(db::get_scheduled_post(&gone).unwrap().status, "scheduled");
    let st = posting::state(SI);
    assert!(st["posts"].as_array().unwrap().iter().find(|p| p["id"] == gone.as_str()).unwrap()["note"].as_str().unwrap().contains("isn't connected any more"));
    assert!(until(&gone, "failed", 9001.0).await.last_error.contains("isn't connected any more"));
    db::set_post_service("buffer", None).unwrap();
    db::set_post_service("youtube", None).unwrap();
}

#[tokio::test]
async fn signing_in_again_doesnt_make_a_waiting_post_late() {
    let (_t, w, home) = turn().await;
    const WA: &str = "waiting";
    db::set_post_service("buffer", Some(&json!({"key": "good", "url": ""}))).unwrap();
    let buf = account(WA, "w-buf", "buffer", "bufyt", json!({"service": "youtube", "organization_id": "org1"}), "");
    // Its time came and went while it waited for a spot at Buffer. That doesn't make it late.
    let id = line_up(&clip_in(WA, "W1", &home).id, &buf, db::now_f64() - 7.0 * 60.0 * MIN, json!({"title": "t"}));
    db::set_post_next_try(&id, db::now_f64() + 600.0);
    db::set_needs_signin(&buf.id);
    db::signed_in("buffer");
    posting::run_queue(db::now_f64()).await;
    let p = db::get_scheduled_post(&id).unwrap();
    assert_eq!(p.status, "handed", "{}", p.last_error);
    assert_eq!(calls(&w, "createPost").len(), 1);
    db::set_post_service("buffer", None).unwrap();
}

#[tokio::test]
async fn a_no_to_the_old_key_doesnt_hold_the_new_one() {
    let (_t, w, home) = turn().await;
    let set = |k: &'static str, v: &str| w.lock().unwrap().set.insert(k, v.into());
    const NK: &str = "newkey";
    db::set_post_service("buffer", Some(&json!({"key": "badkey", "url": ""}))).unwrap();
    let buf = account(NK, "k-buf", "buffer", "bufyt", json!({"service": "youtube", "organization_id": "org1"}), "");
    set("hold", "yes");
    let id = line_up(&clip_in(NK, "K1", &home).id, &buf, db::now_f64() + 9000.0, json!({"title": "t"}));
    wait_for(&id, "the upload to reach Buffer", |_| w.lock().unwrap().set.contains_key("waiting")).await;
    // Connected again while that upload is still going, and only then does the old key get its no.
    db::set_post_service("buffer", Some(&json!({"key": "good", "url": ""}))).unwrap();
    db::signed_in("buffer");
    set("hold", "no");
    wait_for(&id, "the new key to be used", |p| p.status == "handed").await;
    assert!(!db::account_flags()[&buf.id].needs_signin);
    db::set_post_service("buffer", None).unwrap();
}

#[tokio::test]
async fn disconnecting_one_of_two_accounts_doesnt_choose_the_other() {
    let (_t, _w, home) = turn().await;
    const LE: &str = "left";
    account(LE, "e-buf", "buffer", "bufyt", json!({"service": "youtube", "access_token": "k"}), "");
    let own = account(LE, "e-own", "youtube", "UCe", json!({"service": "youtube", "client_id": "i", "client_secret": "s"}), "refresh");
    let r = send(&app(), json_req("POST", "/api/wall/posting/disconnect", &json!({"service": "buffer", "channel": LE}))).await;
    let st = body_json(r).await;
    let left: Vec<_> = st["accounts"].as_array().unwrap().iter().filter(|a| a["service"] != "reminder").collect();
    assert_eq!((left.len(), &left[0]["id"], &left[0]["auto_post"]), (1, &json!(own.id), &json!(false)));
    assert!(publisher::auto_schedule_clip(&clip_in(LE, "LE1", &home), 2, 1).is_empty());
}

#[tokio::test]
async fn a_post_deleted_over_there_can_be_cancelled_here() {
    let (_t, w, home) = turn().await;
    let set = |k: &'static str, v: &str| w.lock().unwrap().set.insert(k, v.into());
    const DE: &str = "deleted";
    let key = |p: &str| json!({"service": p, "access_token": "k", "profile": "me"});
    let yt = account(DE, "g-yt", "youtube", "UCg", json!({"service": "youtube", "client_id": "i", "client_secret": "s"}), "refresh");
    let now = db::now_f64();
    let handed = async |clip: &str, acc: &db::SocialAccount| {
        let id = line_up(&clip_in(DE, clip, &home).id, acc, now + 14.0 * DAY, json!({"title": "t", "youtube_privacy": "public"}));
        until(&id, "handed", 0.0).await;
        id
    };
    let old = |id: &str| rusqlite::Connection::open(db::db_path()).unwrap().execute("UPDATE publish_schedule SET updated_at=updated_at-600 WHERE id=?1", [id]).unwrap();
    let there = |id: &str| db::get_scheduled_post(id).is_some_and(|p| p.status == "handed");

    let id = handed("G1", &yt).await;
    assert!(posting::cancel(&id).await.unwrap_err().contains("YouTube Studio"), "still up");
    set("youtube_video", "deleted");
    assert!(posting::cancel(&id).await.is_err() && there(&id), "a video from a moment ago may just not be listed yet");
    old(&id);
    set("youtube_video", "trouble");
    assert!(posting::cancel(&id).await.is_err() && there(&id), "trouble over there isn't the same as gone");
    // Signed out, so it can't see that the video is gone. Being told to delete it again would lead nowhere.
    set("token", "expired");
    let m = posting::cancel(&id).await.unwrap_err();
    assert!(m.contains("Connect YouTube again") && there(&id), "{m}");
    set("token", "");
    set("youtube_video", "deleted");
    posting::cancel(&id).await.unwrap();
    assert!(db::get_scheduled_post(&id).is_none() && !db::has_live_post("G1", &yt.id));
    handed("G1", &yt).await;

    let zer = account(DE, "g-zer", "zernio", "zt", key("youtube"), "");
    let id = handed("G2", &zer).await;
    set("delete", "gone");
    let m = posting::cancel(&id).await.unwrap_err();
    assert!(m.contains("Try again in a few minutes") && there(&id), "{m}");
    old(&id);
    for how in ["no page", "no route"] {
        set("delete", how);
        assert!(posting::cancel(&id).await.is_err() && there(&id), "{how} isn't about this post");
    }
    set("delete", "gone");
    posting::cancel(&id).await.unwrap();
    // Once its time has passed, "not found" may also mean it went out and was tidied away.
    let id = handed("G5", &zer).await;
    old(&id);
    db::update_scheduled_post(&id, "handed", 1, "", "zp1", "", Some(now - 60.0));
    old(&id);
    assert!(posting::cancel(&id).await.unwrap_err().contains("before you try again"));
    assert!(db::get_scheduled_post(&id).unwrap().status == "unknown" && db::has_live_post("G5", &zer.id), "nothing sends it again by itself");
    // Upload-Post says "not found" about what it already posted, and this one is up.
    let up = account(DE, "g-up", "uploadpost", "me|instagram", key("instagram"), "");
    let id = handed("G3", &up).await;
    old(&id);
    assert!(posting::cancel(&id).await.is_err() && there(&id));

    // Its time comes and it isn't there: nobody can tell whether it went out first.
    let id = handed("G4", &zer).await;
    set("zernio_post", "trouble");
    posting::run_queue(now + 14.0 * DAY + 3000.0).await;
    assert!(there(&id), "a server error isn't an answer");
    set("zernio_post", "gone");
    let p = until(&id, "unknown", 14.0 * DAY + 4000.0).await;
    assert!(p.last_error.contains("doesn't have this any more"), "{}", p.last_error);
}

#[tokio::test]
async fn a_clip_that_may_still_swear_waits_for_a_person() {
    let (_t, _w, home) = turn().await;
    const HO: &str = "hold";
    let hook = account(HO, "h-hook", "webhook", "", json!({}), "");
    let made = |id: &str, captions: Value| db::upsert_clip(&db::ClipRecord { vl_report: json!({"render": {"captions": captions}}), ..clip_in(HO, id, &home) }).unwrap();
    for (id, captions, held) in [
        ("H-err", json!({"bleep_wanted": true, "error": "The listener didn't work"}), true),
        ("H-skip", json!({"bleep_wanted": true, "skipped": "There was no listener"}), true),
        ("H-off", json!({"bleep_wanted": false, "error": "The listener didn't work"}), false),
        ("H-ok", json!({"bleep_wanted": true, "words": 9}), false),
    ] {
        let c = made(id, captions);
        std::fs::write(home.join(format!("{id}.mp4")), id).unwrap();
        let c = db::upsert_clip(&db::ClipRecord { export_path: home.join(format!("{id}.mp4")).to_string_lossy().into(), ..c }).unwrap();
        assert_eq!(posting::hold_reason(&c).is_some(), held, "{id}");
        let r = cutloop::workflows::run_workflow_for_clip("default-shorts-pipeline", id, false).await.unwrap();
        assert_eq!(r["queued"], if held { 0 } else { 1 }, "{r}");
        if held {
            assert!(r["skipped"][0]["why"].as_str().unwrap().contains("Swearing may still be heard"), "{r}");
            assert!(publisher::auto_schedule_clip(&c, 2, 1).is_empty(), "{id}");
            assert!(line_up(id, &hook, db::now_f64() + 9e5, json!({})).len() > 3, "a person can");
        }
    }
}

#[tokio::test]
async fn a_package_saved_in_any_shape_still_posts() {
    let (_t, w, home) = turn().await;
    const SH: &str = "shapes";
    let hook = format!("{}/hook", w.lock().unwrap().base);
    let hook = account(SH, "z-hook", "webhook", "", json!({"service": "youtube", "webhook_url": hook}), "");
    for (i, pkg) in [json!({"platforms": "none"}), json!({"platforms": [1]}), json!({"platforms": {"youtube_shorts": "x", "tiktok": 4}}), json!("words"), json!([])].into_iter().enumerate() {
        let id = clip_in(SH, &format!("SH{i}"), &home).id;
        db::save_package(&id, &pkg).unwrap();
        until(&line_up(&id, &hook, db::now_f64(), json!({"title": "Typed", "caption": "By hand"})), "posted", 0.0).await;
        let sent: Value = serde_json::from_str(&calls(&w, "/hook")[i].2).unwrap();
        assert_eq!(sent["package"]["platforms"]["youtube_shorts"]["title"], "Typed", "{pkg}");
        assert_eq!(sent["package"]["platforms"]["youtube_shorts"]["privacy"], "private", "{pkg}");
    }
}

#[tokio::test]
async fn subtitles_and_words_follow_the_captions() {
    let (_t, _w, home) = turn().await;
    const SU: &str = "subs";
    // A listener that's there and is never needed: the words were heard when the clip was made.
    let (program, model) = (home.join("whisper-cli.exe"), home.join("ggml-base.bin"));
    for f in [&program, &model] {
        std::fs::write(f, "x").unwrap();
    }
    settings(&[("STT_PROVIDER", "whisper_cpp"), ("WHISPER_CPP_BIN", program.to_str().unwrap()), ("WHISPER_CPP_MODEL", model.to_str().unwrap())]);
    let said = |file: &std::path::Path, language: &str, from: f64, words: &[&str]| {
        let words = words.iter().enumerate().map(|(i, t)| captions::Word { start: from + i as f64 * 0.5, end: from + i as f64 * 0.5 + 0.4, text: t.to_string() }).collect();
        std::fs::write(captions::transcript_cache_path(file), serde_json::to_string(&captions::Transcript { language: language.into(), words, ..Default::default() }).unwrap()).unwrap();
    };
    let clip = |id: &str, stream: &std::path::Path| db::ClipRecord {
        source_path: stream.to_string_lossy().into(),
        plan: json!({"captions": {"censor": true}, "words": {"spell": {"jinks": "Jynx"}, "fix": [{"at": 101.5, "text": "Zed"}]}}),
        vl_report: json!({"render": {"kept": [{"src_start": 100.0, "src_end": 110.0, "speed": 1.0}], "captions": {"language": "es"}}}),
        ..clip_in(SU, id, &home)
    };
    let srt = async |c: &db::ClipRecord| {
        let zip = publisher::build_bundle(c, &json!({})).await.unwrap();
        std::fs::read_to_string(zip.with_extension("").join("captions.srt")).unwrap()
    };
    let words = ["mira", "jinks", "mierda", "set", "gana"];
    let stream = home.join("stream.mp4");
    std::fs::write(&stream, "a stream").unwrap();
    said(&stream, "es", 100.0, &words);
    let c = clip("SU1", &stream);
    let got = srt(&c).await;
    assert!(got.contains("Jynx") && got.contains("Zed") && got.contains("gana") && !got.contains("mierda") && !got.contains("set"), "{got}");

    // The stream was deleted, so the finished clip is listened to. Its words start at nought.
    let file = home.join("su2.mp4");
    std::fs::write(&file, "a clip").unwrap();
    said(&file, "es", 0.0, &words);
    let c = db::ClipRecord { export_path: file.to_string_lossy().into(), source_path: "gone.mp4".into(), ..clip("SU2", &stream) };
    let got = srt(&c).await;
    assert!(got.contains("Jynx") && got.contains("Zed") && !got.contains("mierda") && !got.contains("set"), "{got}");
}
