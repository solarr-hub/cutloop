//! The front page's own routes: redo, stop, language, adding a stream twice, Forget, streamers' names,
//! and what the page is told about each clip and job. No workers run here, so queued jobs stay queued.

mod common;

use axum::http::StatusCode;
use common::{app, body_json, get, json_req, send, setup};
use cutloop::extras::Extras;
use cutloop::{config, db, facecam, harvester, installer, taste, vault};
use serde_json::{Value, json};
use std::path::PathBuf;
use tokio::sync::{Mutex, MutexGuard};

/// Settings and the job list are shared, so the tests take turns.
static TURN: Mutex<()> = Mutex::const_new(());

struct Page {
    app: axum::Router,
    home: PathBuf,
    _turn: MutexGuard<'static, ()>,
}

impl Page {
    /// There's a listener that nobody will answer for, and a downloader that can't download.
    async fn open() -> Page {
        let turn = TURN.lock().await;
        let home = setup("wall_routes", "STT_BASE_URL=http://127.0.0.1:9/v1");
        set("STT_PROVIDER", "openai");
        std::fs::create_dir_all(installer::tools_bin()).unwrap();
        std::fs::write(installer::tools_bin().join(installer::exe_name("yt-dlp")), "").unwrap();
        for j in db::unfinished_jobs() {
            db::cancel_job(&j.id);
        }
        Page { app: app(), home, _turn: turn }
    }
    async fn call(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let r = send(&self.app, json_req(method, path, &body)).await;
        (r.status(), body_json(r).await)
    }
    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call("POST", path, body).await
    }
    async fn wall(&self, channel: &str) -> Value {
        body_json(send(&self.app, get(&format!("/api/wall?channel={channel}"))).await).await
    }
    fn file(&self, name: &str) -> String {
        let p = self.home.join(name);
        std::fs::write(&p, "a video").unwrap();
        p.to_string_lossy().into()
    }
    /// A finished clip whose stream is still here.
    fn clip(&self, ch: &str, id: &str, plan: Value, report: Value) -> db::ClipRecord {
        let src = self.file("stream.mp4");
        db::upsert_clip(&db::ClipRecord { id: id.into(), channel_slug: ch.into(), pipeline: "vod_clip".into(), title: id.into(), status: "pending".into(), version: 1, source_path: src.clone(), export_path: src, plan, vl_report: report, ..Default::default() }).unwrap()
    }
}

fn set(k: &str, v: &str) {
    config::save_env_updates(&[(k.to_string(), v.to_string())].into()).unwrap();
}

fn find<'a>(list: &'a Value, id: &str) -> &'a Value {
    list.as_array().unwrap().iter().find(|x| x["id"] == id).unwrap_or_else(|| panic!("no {id} in {list}"))
}

fn job(id: &str, kind: &str, ch: &str, status: &str, payload: Value) {
    db::insert_job(&db::JobRecord { id: id.into(), kind: kind.into(), channel_slug: ch.into(), clip_id: payload["clip_id"].as_str().unwrap_or("").into(), status: status.into(), payload, ..Default::default() }).unwrap();
}

fn scans_of(vod: &str) -> usize {
    db::unfinished_jobs().iter().filter(|j| j.payload["vod_id"] == vod).count()
}

#[tokio::test]
async fn a_clip_says_when_its_captions_or_bleeps_are_missing() {
    let p = Page::open().await;
    let made = |v: Value| json!({"render": {"captions": v}});
    let on = json!({"captions": {"enabled": true, "censor": true}});
    p.clip("caps", "FINE", on.clone(), made(json!({"enabled": true, "bleep_wanted": true, "words": 4})));
    p.clip("caps", "FAILED", on.clone(), made(json!({"enabled": true, "bleep_wanted": true, "error": "The listener didn't work."})));
    p.clip("caps", "NO-LISTENER", on.clone(), made(json!({"enabled": true, "bleep_wanted": false, "skipped": "There was no listener."})));
    p.clip("caps", "OLD", on.clone(), json!({}));
    p.clip("caps", "OLD-FAILED", on.clone(), made(json!({"error": "whisper.cpp failed"})));
    p.clip("caps", "NOT-WANTED", json!({"captions": {"enabled": false, "censor": false}}), made(json!({"enabled": false, "bleep_wanted": false, "skipped": "No voiceover audio"})));
    let mut gone = p.clip("caps", "STREAM-GONE", on, made(json!({"enabled": true, "bleep_wanted": true, "error": "no"})));
    gone.source_path = "nowhere.mp4".into();
    db::upsert_clip(&gone).unwrap();

    let say = |state: &str, bleep: bool, redo: bool| json!({"state": state, "bleep_missing": bleep, "can_redo": redo});
    let w = p.wall("caps").await;
    for (id, want) in [
        ("FINE", say("ok", false, false)),
        ("FAILED", say("failed", true, true)),
        ("NO-LISTENER", say("skipped", false, true)),
        ("OLD", say("ok", false, false)),
        ("OLD-FAILED", say("failed", true, true)),
        ("NOT-WANTED", say("ok", false, false)),
        ("STREAM-GONE", say("failed", true, false)),
    ] {
        assert_eq!(find(&w["clips"], id)["captions"], want, "{id}");
    }
    // Without anything to listen with, making it again would come out the same.
    set("STT_PROVIDER", "none");
    let w = p.wall("caps").await;
    let (st, e) = p.post("/api/wall/clips/FAILED/redo", json!({})).await;
    set("STT_PROVIDER", "openai");
    assert_eq!(find(&w["clips"], "FAILED")["captions"]["can_redo"], false);
    assert!(st == StatusCode::CONFLICT && e["error"].as_str().unwrap().contains("Install the listener"), "{e}");
    assert!(db::clip_job("FAILED").is_none());
}

#[tokio::test]
async fn a_clip_is_made_again_once() {
    let p = Page::open().await;
    p.clip("redo", "AGAIN", json!({}), json!({}));
    let (st, r) = p.post("/api/wall/clips/AGAIN/redo", json!({})).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{r}");
    let j = db::get_job(r["job_id"].as_str().unwrap()).unwrap();
    assert_eq!((j.kind.as_str(), j.clip_id.as_str(), &j.payload), ("manual_edit", "AGAIN", &json!({"clip_id": "AGAIN", "redo": true})));
    let (st, r) = p.post("/api/wall/clips/AGAIN/redo", json!({})).await;
    assert_eq!((st, r["error"].as_str()), (StatusCode::CONFLICT, Some(db::CLIP_BUSY)));

    assert_eq!(p.post("/api/wall/clips/NOPE/redo", json!({})).await.0, StatusCode::NOT_FOUND);
    let mut c = p.clip("redo", "NO-STREAM", json!({}), json!({}));
    c.source_path = "nowhere.mp4".into();
    db::upsert_clip(&c).unwrap();
    assert_eq!(p.post("/api/wall/clips/NO-STREAM/redo", json!({})).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_clip_whose_stream_was_deleted_says_so_before_anything_is_queued() {
    let p = Page::open().await;
    let mut c = p.clip("deleted", "LEFT", json!({}), json!({}));
    c.source_path = p.home.join("deleted.mp4").to_string_lossy().into();
    db::upsert_clip(&c).unwrap();
    for (path, body) in [
        ("/api/looks/use", json!({"clip": "LEFT", "look": "tape", "always": true})),
        ("/api/clips/LEFT/extras", json!({"zoom": true, "always": true})),
        ("/api/clips/LEFT/shape", json!({"shape": "fit"})),
        ("/api/wall/clips/LEFT/redo", json!({})),
    ] {
        let (st, r) = p.post(path, body).await;
        assert!(st == StatusCode::CONFLICT && r["error"].as_str().unwrap().contains("video was deleted"), "{path}: {st} {r}");
    }
    assert!(db::unfinished_jobs().is_empty());
    assert!(vault::load_channel_profile("deleted")["extras"].is_null(), "a refused change isn't kept for new clips either");
    // A name isn't part of the video.
    assert_eq!(p.post("/api/wall/words", json!({"clip_id": "LEFT", "title": "Renamed", "opener": ""})).await.0, StatusCode::OK);
}

#[tokio::test]
async fn changes_are_refused_while_one_is_going_or_after_throwing_a_clip_away() {
    let p = Page::open().await;
    p.clip("busy", "BUSY", json!({}), json!({}));
    let mut c = p.clip("busy", "BINNED", json!({}), json!({}));
    c.status = "trashed".into();
    db::upsert_clip(&c).unwrap();
    // The clip's job is much older than plenty of finished ones.
    job("CHANGING", "manual_edit", "busy", "queued", json!({"clip_id": "BUSY"}));
    for i in 0..250 {
        job(&format!("DONE-{i}"), "publish_package", "busy", "done", json!({}));
    }
    for (id, why) in [("BUSY", db::CLIP_BUSY), ("BINNED", "This clip was thrown away")] {
        for (path, body) in [
            ("/api/looks/use".to_string(), json!({"clip": id, "look": "tape", "always": true})),
            (format!("/api/clips/{id}/extras"), json!({"zoom": true, "always": true})),
            (format!("/api/clips/{id}/shape"), json!({"shape": "fit"})),
            (format!("/api/clips/{id}/words"), json!({"words": [], "crossed": []})),
            ("/api/wall/words".to_string(), json!({"clip_id": id, "title": "New name", "opener": ""})),
            ("/api/wall/voice".to_string(), json!({"clip_id": id, "provider": "system", "text": "hello"})),
            (format!("/api/wall/clips/{id}/redo"), json!({})),
        ] {
            let (st, r) = p.post(&path, body).await;
            assert_eq!(st, StatusCode::CONFLICT, "{path}: {r}");
            assert!(r["error"].as_str().unwrap().starts_with(why), "{path}: {r}");
        }
        assert_eq!(db::get_clip(id).unwrap().title, id);
    }
    db::record_version(&db::ClipRecord { version: 7, ..c.clone() }, "", "").unwrap();
    db::record_version(&db::ClipRecord { id: "BUSY".into(), version: 7, ..c }, "", "").unwrap();
    let (st, r) = p.post("/api/clips/BUSY/restore", json!({"version": 7})).await;
    assert_eq!((st, r["error"].as_str()), (StatusCode::CONFLICT, Some(db::CLIP_BUSY)));
    assert_eq!(db::unfinished_jobs().len(), 1);
    assert!(vault::load_channel_profile("busy")["extras"].is_null(), "a refused change isn't kept for new clips either");
    assert!(!config::exports_dir().join("busy").join("voices").exists(), "nothing was spoken");
}

#[tokio::test]
async fn jobs_can_be_stopped() {
    let p = Page::open().await;
    let vod = harvester::create_vod("stops", "https://example.com/long", "", "Ten hours").unwrap();
    job("WAITS", "vod_harvest", "stops", "queued", json!({"vod_id": vod.id}));
    job("RUNS", "import_render", "stops", "running", json!({}));
    job("ENDED", "import_render", "stops", "done", json!({}));
    for id in ["WAITS", "RUNS"] {
        assert_eq!(p.post(&format!("/api/wall/jobs/{id}/stop"), json!({})).await, (StatusCode::OK, json!({"ok": true})));
        assert_eq!(db::get_job(id).unwrap().status, "cancelled");
    }
    assert_eq!(db::get_vod(&vod.id).unwrap().status, "failed", "not left waiting for a scan that won't come");
    for id in ["WAITS", "ENDED"] {
        let (st, r) = p.post(&format!("/api/wall/jobs/{id}/stop"), json!({})).await;
        assert_eq!((st, r["error"].as_str()), (StatusCode::CONFLICT, Some("That's already finished.")));
    }
    assert_eq!(db::get_job("ENDED").unwrap().status, "done");
    assert_eq!(p.post("/api/wall/jobs/NOPE/stop", json!({})).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_stream_can_be_told_its_language() {
    let p = Page::open().await;
    let vod = harvester::create_vod("tongues", "", &p.file("spanish.mp4"), "En vivo").unwrap();
    let empty = harvester::create_vod("tongues", "https://example.com/later", "", "").unwrap();
    let path = |id: &str| format!("/api/wall/streams/{id}/language");
    assert_eq!(find(&p.wall("tongues").await["vods"], &vod.id)["language"], Value::Null);
    assert_eq!(p.post(&path(&vod.id), json!({"language": "Spanish"})).await, (StatusCode::OK, json!({"ok": true, "language": "es"})));
    assert_eq!(find(&p.wall("tongues").await["vods"], &vod.id)["language"], "es");
    assert_eq!(p.post(&path(&vod.id), json!({"language": "klingon"})).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(find(&p.wall("tongues").await["vods"], &vod.id)["language"], "es", "a mistake changes nothing");
    assert_eq!(p.post(&path(&vod.id), json!({"language": ""})).await, (StatusCode::OK, json!({"ok": true, "language": null})));
    assert_eq!(p.post(&path(&empty.id), json!({"language": "es"})).await.0, StatusCode::CONFLICT);
    assert_eq!(p.post(&path("NOPE"), json!({"language": "es"})).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_same_link_is_only_added_once() {
    let p = Page::open().await;
    if !installer::ffmpeg_ready() {
        eprintln!("SKIPPED: no FFmpeg that can draw captions");
        return;
    }
    let ch = "twice";
    let add = async |url: &str| p.post("/api/wall/add", json!({"channel": ch, "url": url})).await;
    let streams = || db::list_vods(Some(ch)).len();

    // Two taps at the same moment, in two spellings.
    let ((a, one), (b, two)) = tokio::join!(add("https://youtu.be/Ab_c-1?si=x"), add("https://www.youtube.com/watch?v=Ab_c-1&t=9s"));
    let id = one["vod_id"].as_str().unwrap().to_string();
    assert!(a.is_success() && b.is_success());
    assert_eq!((&one["vod_id"], &one["job_id"]), (&two["vod_id"], &two["job_id"]));
    assert_eq!((streams(), scans_of(&id)), (1, 1));
    assert!([&one, &two].iter().any(|r| r["existing"] == true && r["note"] == "I'm already working on that one."), "{one} {two}");

    // Finished: it's opened, not downloaded again. The same link in another channel is another stream.
    db::cancel_job(one["job_id"].as_str().unwrap());
    let mut v = db::get_vod(&id).unwrap();
    v.status = "ready".into();
    v.source_path = p.file("twice.mp4");
    db::upsert_vod(&v).unwrap();
    let (st, r) = add("https://youtube.com/live/Ab_c-1").await;
    assert_eq!((st, &r["vod_id"], &r["job_id"], r["note"].as_str()), (StatusCode::OK, &json!(id), &Value::Null, Some("That stream is already here.")));
    assert_eq!((streams(), scans_of(&id)), (1, 0));
    let (_, r) = p.post("/api/wall/add", json!({"channel": "twice-b", "url": "https://youtu.be/Ab_c-1"})).await;
    assert_ne!(r["vod_id"], json!(id));

    // Its video is gone, or it failed: the same stream is scanned again.
    std::fs::remove_file(&v.source_path).unwrap();
    let (st, r) = add("https://youtu.be/Ab_c-1").await;
    assert_eq!((st, &r["vod_id"], scans_of(&id)), (StatusCode::ACCEPTED, &json!(id), 1));
    db::cancel_job(r["job_id"].as_str().unwrap());
    v.status = "failed".into();
    db::upsert_vod(&v).unwrap();
    let (_, r) = add("https://youtu.be/Ab_c-1").await;
    assert_eq!((&r["vod_id"], scans_of(&id), streams()), (&json!(id), 1, 1));
    assert_eq!(db::get_vod(&id).unwrap().status, "queued", "it doesn't say it failed while it's in line");

    // The watchlist has it in line, with no stream yet.
    job("WATCHED", "vod_autopilot", ch, "queued", json!({"channel_slug": ch, "url": "https://www.twitch.tv/videos/77"}));
    let (_, r) = add("https://twitch.tv/videos/77?filter=archives").await;
    assert_eq!((&r["job_id"], streams()), (&json!("WATCHED"), 1));

    // A creator's page is their newest stream, so it can be added again.
    for n in 2..4 {
        assert_eq!(add("https://www.twitch.tv/somebody").await.0, StatusCode::ACCEPTED);
        assert_eq!(streams(), n);
    }
}

#[tokio::test]
async fn scanning_again_twice_waits_in_line_once() {
    let p = Page::open().await;
    if !installer::ffmpeg_ready() {
        eprintln!("SKIPPED: no FFmpeg that can draw captions");
        return;
    }
    let vod = harvester::create_vod("rescans", "", &p.file("rescan.mp4"), "Stream").unwrap();
    let path = format!("/api/wall/streams/{}/rescan", vod.id);
    let (_, a) = p.post(&path, json!({})).await;
    let (_, b) = p.post(&path, json!({})).await;
    assert_eq!((&a["job_id"], scans_of(&vod.id)), (&b["job_id"], 1));
    // One that's running may be past the part this was asked for. The Twitch name is on the stream by then.
    assert!(db::mark_job_started(a["job_id"].as_str().unwrap(), "me"));
    let (_, c) = p.post("/api/wall/twitch", json!({"channel": "rescans", "name": "Anna", "vod_id": vod.id})).await;
    assert_ne!(a["job_id"], c["job_id"]);
    assert_eq!(scans_of(&vod.id), 2);
    assert_eq!(db::get_vod(&vod.id).unwrap().signals["twitch"], "anna");

    // Forgetting the name takes it off the stream too. Somebody else's stays.
    let mut other = harvester::create_vod("rescans", "", "other.mp4", "Other").unwrap();
    other.signals["twitch"] = json!("ben");
    db::upsert_vod(&other).unwrap();
    let (st, _) = p.post("/api/wall/twitch", json!({"channel": "rescans", "name": "", "vod_id": ""})).await;
    let kept = |id: &str| db::get_vod(id).unwrap().signals["twitch"].clone();
    assert_eq!((st, kept(&vod.id), kept(&other.id)), (StatusCode::OK, Value::Null, json!("ben")));
    p.post("/api/wall/twitch", json!({"channel": "rescans", "name": "", "vod_id": other.id})).await;
    assert_eq!(kept(&other.id), Value::Null, "unless it's that stream's own name being taken off");

    std::fs::remove_file(&vod.source_path).unwrap();
    for j in db::unfinished_jobs() {
        db::cancel_job(&j.id);
    }
    let (st, r) = p.post(&path, json!({})).await;
    assert!(st == StatusCode::CONFLICT && r["error"].as_str().unwrap().contains("video file is gone"), "{r}");
}

/// Run by [`without_the_video_engine_it_says_so`], in a process that can't find FFmpeg.
#[tokio::test]
#[ignore]
async fn alone_without_the_video_engine() {
    let p = Page::open().await;
    if installer::find_tool("ffmpeg").is_some() {
        println!("STILL HERE");
        return;
    }
    let vod = harvester::create_vod("bare", "", &p.file("bare.mp4"), "").unwrap();
    let rescan = format!("/api/wall/streams/{}/rescan", vod.id);
    for (path, body) in [("/api/wall/add", json!({"channel": "bare", "url": "https://youtu.be/bare"})), (rescan.as_str(), json!({}))] {
        assert_eq!(p.post(path, body).await, (StatusCode::CONFLICT, json!({"ok": false, "error": "This needs the video engine. Install it above."})));
    }
    assert_eq!((db::list_vods(Some("bare")).len(), db::unfinished_jobs().len()), (1, 0));
    // On its way in: the scan waits for it, and the page can say so.
    job("GETTING", "install_deps", "", "running", json!({"components": ["ffmpeg"]}));
    let (st, r) = p.post(&rescan, json!({})).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let w = p.wall("bare").await;
    assert_eq!(find(&w["jobs"], r["job_id"].as_str().unwrap())["waiting_for"], "The parts it needs are still being installed");
    assert_eq!(find(&w["jobs"], "GETTING")["waiting_for"], Value::Null);
    println!("ALL SAID");
}

#[test]
fn without_the_video_engine_it_says_so() {
    let has = |d: &PathBuf| ["ffmpeg", "ffprobe", "yt-dlp"].iter().any(|t| d.join(installer::exe_name(t)).is_file());
    let path = std::env::join_paths(std::env::split_paths(&std::env::var_os("PATH").unwrap()).filter(|d| !has(d))).unwrap();
    let nowhere = std::env::temp_dir().join("cutloop-no-such-folder");
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["alone_without_the_video_engine", "--exact", "--ignored", "--nocapture"])
        .envs([("PATH", path.as_os_str()), ("LOCALAPPDATA", nowhere.as_os_str()), ("HOME", nowhere.as_os_str())])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    if said.contains("STILL HERE") {
        eprintln!("SKIPPED: FFmpeg can't be hidden here");
        return;
    }
    assert!(out.status.success() && said.contains("ALL SAID"), "{said}\n{}", String::from_utf8_lossy(&out.stderr));
}

#[tokio::test]
async fn forgetting_puts_the_wall_back_in_the_same_answer() {
    let p = Page::open().await;
    let ch = "forgets";
    vault::ensure_channel_vault(ch, ch, "General", "vod_clip", &[], "full_action");
    let mut vod = harvester::create_vod(ch, "", &p.file("forget.mp4"), "Stream").unwrap();
    (vod.status, vod.duration_sec) = ("ready".into(), 600.0);
    db::upsert_vod(&vod).unwrap();
    let loud: Vec<f64> = (0..600).map(|t| if [60, 200, 330, 470].iter().any(|b| (*b..b + 8 + b / 50).contains(&t)) { -8.0 - t as f64 / 100.0 } else { -40.0 }).collect();
    let scan = json!({"signals": {"duration": 600.0, "loudness_db": loud, "heatmap": vec![0.0; 600], "hooks": vec![0.0; 600], "scenes": vec![0.0; 600]}, "words": [], "min_len": 15.0, "max_len": 60.0, "top_k": 4});
    let dir = harvester::vod_dir(ch);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{}.scan.json", vod.id)), scan.to_string()).unwrap();
    harvester::rerank(&vod.id).unwrap();
    // Not scanned by this version: counted, and no reason to fail.
    let mut old = harvester::create_vod(ch, "", "old.mp4", "Older").unwrap();
    old.status = "ready".into();
    db::upsert_vod(&old).unwrap();

    let first = p.wall(ch).await["moments"].clone();
    assert!(first.as_array().unwrap().len() >= 3, "{first}");
    // Somebody else's taste: longer clips, started earlier, and nothing loud.
    for i in 0..8 {
        let features = serde_json::from_value(json!({"loud": 1.0, "energy": 1.0})).unwrap();
        db::save_judgement(&taste::Judgement { vod_id: "ELSEWHERE".into(), channel_slug: ch.into(), start: i as f64 * 100.0, end: i as f64 * 100.0 + 20.0, reasons: vec!["not_funny".into(), "too_short".into(), "started_late".into()], features, ..Default::default() }).unwrap();
    }
    p.post(&format!("/api/wall/resort?channel={ch}"), json!({})).await;
    assert_ne!(p.wall(ch).await["moments"], first, "the taste moved something");

    let (st, r) = p.post("/api/wall/forget", json!({"channel": ch, "what": "moments"})).await;
    assert_eq!((st, &r["changed"], &r["sorted"], &r["skipped"], &r["taste"]["bad"]), (StatusCode::OK, &json!(true), &json!(1), &json!(1), &json!(0)));
    assert_eq!(r["wall"]["moments"], first);
    assert!(first.as_array().unwrap().iter().all(|m| m["taste"].as_f64() == Some(0.0)));
}

#[tokio::test]
async fn zooms_stay_on_the_moment_when_the_sound_has_a_gap() {
    let p = Page::open().await;
    if !common::ffmpeg_available() {
        eprintln!("SKIPPED: no FFmpeg");
        return;
    }
    // Loud at 12 seconds, and no sound at all from 3 to 8.
    let src = p.home.join("gap.mkv");
    let sound = "aevalsrc='(0.02+0.6*between(t,12,13))*sin(2764*t)':s=16000:d=20,aselect='not(between(t,3,8))'";
    common::ffmpeg(&["-f", "lavfi", "-i", "color=c=gray:s=64x64:r=10:d=20", "-f", "lavfi", "-i", sound, "-c:v", "mpeg4", "-c:a", "pcm_s16le", src.to_str().unwrap()]);
    let at = cutloop::extras::big_moments(&src, &[cutloop::captions::Segment { src_start: 0.0, src_end: 20.0, speed: 1.0 }]).await;
    assert!(at.len() == 1 && (at[0] - 12.0).abs() < 0.5, "{at:?}");
}

#[tokio::test]
async fn a_streamers_name_stays_with_that_streamer() {
    let p = Page::open().await;
    let ch = "names";
    vault::ensure_channel_vault(ch, ch, "General", "vod_clip", &[], "full_action");
    let stream = |creator: &str| {
        let mut v = harvester::create_vod(ch, "", "x.mp4", "Stream").unwrap();
        v.signals = json!({"creator": creator});
        db::upsert_vod(&v).unwrap();
        v
    };
    let keep = async |id: &str, vod: &db::VodRecord, extras: Value| {
        p.clip(ch, id, json!({"source_vod": {"vod_id": vod.id}}), json!({}));
        let (st, r) = p.post(&format!("/api/clips/{id}/extras"), extras).await;
        assert_eq!(st, StatusCode::OK, "{r}");
        r
    };
    let new = |vod: Option<&db::VodRecord>| Extras::for_new_clip(&vault::load_channel_profile(ch), vod);
    let with = |name: &str| Extras { zoom: false, bar: true, name: name.into() };

    // What an older version kept could be anybody's.
    let mut prof = vault::load_channel_profile(ch);
    prof["extras"] = json!({"zoom": true, "bar": false, "name": "@whoever"});
    vault::save_channel_profile(ch, &prof).unwrap();
    let (anna, yuki, sora, upload) = (stream("Anna"), stream("ゆき"), stream("そら"), stream(""));
    assert_eq!(new(Some(&anna)), Extras { zoom: true, ..Default::default() });

    let r = keep("N-ANNA", &anna, json!({"bar": true, "name": "@anna", "always": true})).await;
    assert_eq!(r["note"], Value::Null);
    assert_eq!((new(Some(&anna)), new(Some(&stream(" anna  "))), new(Some(&stream("Ben")))), (with("@anna"), with("@anna"), with("")));
    keep("N-YUKI", &yuki, json!({"bar": true, "name": "@yuki", "always": true})).await;
    assert_eq!((new(Some(&yuki)), new(Some(&sora)), new(Some(&anna))), (with("@yuki"), with(""), with("@anna")));

    // Nobody knows whose recording this is, so the name can't be kept, and the page is told.
    let r = keep("N-UPLOAD", &upload, json!({"bar": true, "name": "@mystery", "always": true})).await;
    assert!(r["job_id"].is_string() && r["note"].as_str().unwrap().contains("only for this clip"), "{r}");
    assert_eq!((new(Some(&upload)), new(None)), (with(""), with("")));
    assert!(!vault::load_channel_profile(ch).to_string().contains("mystery"));
    // Taken off again for anna, and only for her.
    keep("N-ANNA-2", &anna, json!({"bar": true, "name": "", "always": true, "zoom": true})).await;
    assert_eq!((new(Some(&anna)).name, new(Some(&yuki)).name), (String::new(), "@yuki".to_string()));
    let ask = async |q: &str| body_json(send(&p.app, get(&format!("/api/wall/extras?channel={ch}{q}"))).await).await["name"].clone();
    assert_eq!((ask(&format!("&vod={}", yuki.id)).await, ask(&format!("&vod={}", sora.id)).await), (json!("@yuki"), json!("")));

    // The camera box is kept the same way.
    let area = facecam::Area { x: 0.1, y: 0.1, w: 0.2, h: 0.2 };
    facecam::remember(&yuki, &area);
    facecam::remember(&upload, &area);
    let cams = vault::load_channel_profile(ch)["layout"]["cams"].clone();
    assert_eq!(cams.as_object().unwrap().keys().collect::<Vec<_>>(), ["ゆき"]);
}

#[tokio::test]
async fn the_page_sees_every_job_and_whose_it_is() {
    let p = Page::open().await;
    vault::ensure_channel_vault("anna-clips", "Anna clips", "General", "vod_clip", &[], "full_action");
    vault::ensure_channel_vault("ben-clips", "Ben clips", "General", "vod_clip", &[], "full_action");
    job("ANNAS", "import_render", "anna-clips", "queued", json!({"clip_id": "A"}));
    job("LIKE", "like_clip", "", "queued", json!({}));
    for i in 0..60 {
        job(&format!("LATER-{i}"), "import_render", "ben-clips", "done", json!({}));
    }
    let w = p.wall("ben-clips").await;
    let a = find(&w["jobs"], "ANNAS");
    assert_eq!((&a["channel"], &a["channel_name"], &a["waiting_for"]), (&json!("anna-clips"), &json!("Anna clips"), &Value::Null));
    assert_eq!(find(&w["jobs"], "LIKE")["channel_name"], Value::Null);
    assert_eq!(w["jobs"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn the_sample_channel_is_not_opened_instead_of_your_own() {
    let p = Page::open().await;
    vault::ensure_channel_vault("demo-studio", "Demo Studio", "General", "vod_clip", &[], "full_action");
    vault::ensure_channel_vault("zz-mine", "Mine", "General", "vod_clip", &[], "full_action");
    assert_ne!(p.wall("").await["channel"], "demo-studio");
    // Out of the way, so the sample really is the first and only one.
    let (dir, aside) = (config::vault_dir().join("channels"), p.home.join("aside"));
    std::fs::rename(&dir, &aside).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::rename(aside.join("demo-studio"), dir.join("demo-studio")).unwrap();
    let only = p.wall("").await["channel"].clone();
    std::fs::rename(aside.join("zz-mine"), dir.join("zz-mine")).unwrap();
    let both = p.wall("").await["channel"].clone();
    for e in std::fs::read_dir(&aside).unwrap().flatten() {
        std::fs::rename(e.path(), dir.join(e.file_name())).unwrap();
    }
    assert_eq!((only, both), (json!("demo-studio"), json!("zz-mine")));
}

#[tokio::test]
async fn switching_watching_on_really_looks() {
    let p = Page::open().await;
    vault::ensure_channel_vault("watches", "watches", "General", "vod_clip", &[], "full_action");
    let mut prof = vault::load_channel_profile("watches");
    prof["autopilot"] = json!({"enabled": false, "auto_download": false, "watch_urls": []});
    vault::save_channel_profile("watches", &prof).unwrap();
    let cfg = || vault::load_channel_profile("watches")["autopilot"].clone();
    p.post("/api/wall/watch", json!({"channel": "watches", "enabled": false})).await;
    assert_eq!(cfg()["auto_download"], false);
    // An older version could leave it on without downloading. Nothing is looked for then, so it isn't on.
    prof["autopilot"]["enabled"] = json!(true);
    vault::save_channel_profile("watches", &prof).unwrap();
    assert_eq!(p.wall("watches").await["watch"]["enabled"], false);
    p.post("/api/wall/watch", json!({"channel": "watches", "enabled": true})).await;
    assert_eq!((&cfg()["enabled"], &cfg()["auto_download"]), (&json!(true), &json!(true)));
    assert_eq!(p.wall("watches").await["watch"]["enabled"], true);
}

#[tokio::test]
async fn renaming_a_clip_renames_its_post() {
    let p = Page::open().await;
    p.clip("posts", "OLD NAME", json!({}), json!({}));
    let post = |a: &str, b: &str| json!({"engine": "x", "platforms": {"youtube_shorts": {"title": a, "caption": "hi"}, "facebook": {"title": b}, "odd": 5}});
    db::save_package("OLD NAME", &post("OLD NAME", "My own words")).unwrap();
    let (st, _) = p.post("/api/wall/words", json!({"clip_id": "OLD NAME", "title": "New name", "opener": ""})).await;
    assert_eq!((st, db::get_package("OLD NAME").unwrap()), (StatusCode::OK, post("New name", "My own words")));
    // One that's being written was given the old title, and would be saved with it.
    job("WRITING", "publish_package", "posts", "running", json!({"clip_id": "OLD NAME"}));
    let (st, r) = p.post("/api/wall/words", json!({"clip_id": "OLD NAME", "title": "Newer", "opener": ""})).await;
    assert!(st == StatusCode::CONFLICT && r["error"].as_str().unwrap().contains("being written"), "{r}");
    assert_eq!(db::get_clip("OLD NAME").unwrap().title, "New name");
    db::cancel_job("WRITING");
    // A package that isn't what it should be doesn't stop the new name.
    db::save_package("OLD NAME", &json!({"platforms": "none"})).unwrap();
    assert_eq!(p.post("/api/wall/words", json!({"clip_id": "OLD NAME", "title": "Newer", "opener": ""})).await.0, StatusCode::OK);
    assert_eq!(db::get_clip("OLD NAME").unwrap().title, "Newer");
}

#[tokio::test]
async fn signed_out_people_get_none_of_it() {
    let p = Page::open().await;
    p.clip("locked", "LOCKED", json!({}), json!({}));
    let vod = harvester::create_vod("locked", "", &p.file("locked.mp4"), "").unwrap();
    job("MINE", "import_render", "locked", "queued", json!({}));
    cutloop::auth::set_password("correct horse battery").unwrap();
    let mut got = Vec::new();
    for path in ["/api/wall/clips/LOCKED/redo".to_string(), "/api/wall/jobs/MINE/stop".into(), format!("/api/wall/streams/{}/language", vod.id)] {
        got.push(p.post(&path, json!({"language": "es"})).await.0);
    }
    set("CUTLOOP_PASSWORD_HASH", "");
    assert_eq!(got, [StatusCode::UNAUTHORIZED; 3]);
    assert!(db::clip_job("LOCKED").is_none() && db::get_job("MINE").unwrap().status == "queued");
}
