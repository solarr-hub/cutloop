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
use cutloop::{db, posting, publisher, vault};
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

/// Is the test keeping uploads to Buffer from finishing?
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
    while uri == "/uploads" && held(&w) {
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
    match (method.as_str(), path.as_str()) {
        // Buffer
        ("POST", "/") if v["query"].is_string() => {
            let q = v["query"].as_str().unwrap();
            j(json!({"data": if q.contains("organizations") {
                json!({"account": {"organizations": [{"id": "org1"}]}})
            } else if q.contains("channels(") {
                json!({"channels": [
                    {"id": "bufyt", "name": "x", "displayName": "My <b>Shorts</b>", "service": "youtube", "type": "channel"},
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
                json!({"deletePost": {"__typename": "DeletePostSuccess"}})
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
        ("POST", "/token") => {
            let n = w.log.iter().filter(|l| l.0 == "POST /token").count();
            j(json!({"access_token": format!("vid-access-{n}"), "refresh_token": format!("vid-refresh-{n}"), "expires_in": 3600}))
        }
        ("GET", "/youtube/v3/channels") => j(json!({"items": [{"id": "UCme", "snippet": {"title": "Me"}}]})),
        ("POST", "/upload/youtube/v3/videos") => ([("location", format!("{base}/ytput"))], StatusCode::OK).into_response(),
        ("PUT", "/ytput") => j(json!({"id": "yt123"})),
        ("GET", "/youtube/v3/videos") => j(json!({"items": [{"status": {"privacyStatus": "private", "uploadStatus": "processed"}}]})),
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

#[tokio::test]
async fn every_service_and_the_free_one() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let home = setup("posting", &format!("POSTING_BASE_URL={base}"));
    let w: W = Arc::new(Mutex::new(World { base: base.clone(), ..Default::default() }));
    let srv = axum::Router::new().fallback(fake).with_state(w.clone());
    tokio::spawn(async move { axum::serve(l, srv).await.unwrap() });
    let set = |k: &'static str, v: &str| w.lock().unwrap().set.insert(k, v.into());
    let calls = |what: &str| w.lock().unwrap().log.iter().filter(|c| c.0.contains(what) || c.2.contains(what)).cloned().collect::<Vec<_>>();

    vault::ensure_channel_vault(CH, CH, "General", "vod_clip", &[], "full_action");
    let file = home.join("v.mp4");
    std::fs::write(&file, vec![7u8; 5000]).unwrap();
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
    for _ in 0..200 {
        posting::run_queue(db::now_f64()).await;
        if db::get_scheduled_post(&p1).unwrap().last_error.contains("full") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let uploads = calls("POST /uploads").len();
    let p = db::get_scheduled_post(&p1).unwrap();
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
    while db::get_scheduled_post(&h).unwrap().status != "posting" {
        tokio::spawn(posting::run_queue(db::now_f64()));
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    line_up(&clip("H2", &file), &me, json!("now")).await.unwrap();
    until(&newest("H2").id, "ready", 0.0).await;
    assert_eq!(db::get_scheduled_post(&h).unwrap().status, "posting", "still uploading");
    set("hold", "no");
    until(&h, "handed", 0.0).await;
    // It was waiting for a spot when the PC went off for a week: ask, don't post it days late.
    set("buffer", "full");
    line_up(&clip("L1", &file), &buf, json!(now + 20_000.0)).await.unwrap();
    let late = newest("L1").id;
    while !db::get_scheduled_post(&late).unwrap().last_error.contains("full") {
        posting::run_queue(db::now_f64()).await;
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    set("buffer", "ok");
    assert!(until(&late, "failed", 8.0 * 86_400.0).await.last_error.contains("closed when this was due"));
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
    assert!(call("/api/wall/posting", json!({"clip_id": c, "accounts": [z], "when": "now", "title": "t"})).await.unwrap_err().contains("choose who can watch"));
    set("zernio", "crash");
    line_up(&c, &z, json!(now + 5000.0)).await.unwrap();
    let id = newest(&c).id;
    while db::get_scheduled_post(&id).unwrap().next_try == 0.0 {
        posting::run_queue(db::now_f64()).await;
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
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
