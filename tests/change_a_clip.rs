//! Everything behind "Change something": words, look, shape, extras, going back, and searching.

mod common;

use axum::http::StatusCode;
use common::{app, body_json, ffmpeg, ffmpeg_available, get, json_req, send, setup};
use cutloop::captions::{self, Transcript, Word, transcript_cache_path};
use cutloop::jobs::JobCtx;
use cutloop::{calm, db, facecam, harvester, jobs, learning, renderer, vault};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

const CH: &str = "changes";
static ASKED: AtomicUsize = AtomicUsize::new(0);

/// A listener that always hears "tick" at 1 s and "tock" at 5 s of whatever it's sent.
async fn listener() -> u16 {
    let hear = async |_: axum::body::Bytes| {
        ASKED.fetch_add(1, Ordering::SeqCst);
        axum::Json(json!({"text": "tick tock", "words": [{"word": "tick", "start": 1.0, "end": 1.4}, {"word": "tock", "start": 5.0, "end": 5.4}]}))
    };
    let app = axum::Router::new().route("/v1/audio/transcriptions", axum::routing::post(hear)).layer(axum::extract::DefaultBodyLimit::disable());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await });
    port
}

#[tokio::test]
async fn change_everything_about_a_clip() {
    let port = listener().await;
    let home = setup("change_a_clip", &format!("STT_PROVIDER=openai\nSTT_BASE_URL=http://127.0.0.1:{port}/v1\nVIDEO_ENCODER=libx264"));
    if !ffmpeg_available() {
        eprintln!("SKIPPED: ffmpeg/ffprobe not on PATH");
        return;
    }
    let app = app();
    let call = async |method: &str, path: &str, v: Value| {
        let r = send(&app, json_req(method, path, &v)).await;
        (r.status(), body_json(r).await)
    };
    vault::ensure_channel_vault(CH, CH, "General", "vod_clip", &[], "full_action");

    let src = home.join("stream.mp4");
    ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=20", "-f", "lavfi", "-i", "sine=f=300:d=20", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-shortest", src.to_str().unwrap()]);
    let said = "well um hello jinxy that was the wildest thing I have ever seen in this game bro.";
    let words: Vec<Word> = said.split(' ').enumerate().map(|(i, w)| Word { start: 2.0 + i as f64 * 0.5, end: 2.4 + i as f64 * 0.5, text: w.into() }).collect();
    let t = Transcript { text: said.into(), language: "en".into(), engine: "test".into(), words: words.clone() };
    std::fs::write(transcript_cache_path(&src), serde_json::to_string(&t).unwrap()).unwrap();

    let mut vod = harvester::create_vod(CH, "", src.to_str().unwrap(), "A stream").unwrap();
    vod.status = "ready".into();
    vod.duration_sec = 20.0;
    vod.signals = json!({"creator": "Somebody"});
    db::upsert_vod(&vod).unwrap();
    let dir = harvester::vod_dir(CH);
    std::fs::create_dir_all(&dir).unwrap();
    let scan = json!({"signals": {"duration": 20.0, "loudness_db": [], "heatmap": [], "hooks": [], "scenes": []}, "words": words, "min_len": 5.0, "max_len": 15.0, "top_k": 3});
    std::fs::write(dir.join(format!("{}.scan.json", vod.id)), scan.to_string()).unwrap();

    // Run whatever was queued last for a clip.
    let run = async |job: &Value| {
        let j = db::get_job(job["job_id"].as_str().unwrap()).unwrap();
        let ctx = JobCtx::detached();
        let r = if j.kind == "import_render" { learning::job_import_render(&ctx, &j.payload).await } else { learning::job_manual_edit(&ctx, &j.payload).await };
        db::finish_job(&j.id, "done", "", "", &json!({}), "");
        r.unwrap()
    };
    let len = |c: &str| db::get_clip(c).unwrap().probes["video"]["duration_sec"].as_f64().unwrap();

    // Drawn by hand, the camera box is used and remembered for this streamer.
    let bx = json!({"x": 0.0, "y": 0.6, "w": 0.3, "h": 0.4});
    let (st, made) = call("POST", "/api/wall/make", json!({"vod_id": vod.id, "start": 1.5, "end": 11.5, "layout": "split_facecam", "cam": bx})).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{made}");
    run(&made).await;
    let id = made["clip_id"].as_str().unwrap().to_string();
    let c = db::get_clip(&id).unwrap();
    assert_eq!(c.plan["composition"]["mode"], "split_facecam");
    assert_eq!(c.plan["composition"]["facecam_crop"], json!({"x": 0.0, "y": 216.0, "w": 192.0, "h": 144.0}));
    assert_eq!(vault::load_channel_profile(CH)["layout"]["cams"]["somebody"]["w"], 0.3);
    let full = len(&id);

    // Cross out "um", fix the name, and remember it.
    let (_, w) = call("GET", &format!("/api/clips/{id}/words"), Value::Null).await;
    let list = w["words"].as_array().unwrap();
    assert_eq!((list[1]["um"].as_bool(), list[3]["text"].as_str()), (Some(true), Some("jinxy")));
    let mut typed: Vec<String> = list.iter().map(|w| w["text"].as_str().unwrap().to_string()).collect();
    let (st, e) = call("POST", &format!("/api/clips/{id}/words"), json!({"words": typed, "crossed": []})).await;
    assert_eq!((st, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some("Nothing is changed yet.")));
    let everything: Vec<usize> = (0..typed.len()).collect();
    assert_eq!(call("POST", &format!("/api/clips/{id}/words"), json!({"words": typed, "crossed": everything})).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call("POST", &format!("/api/clips/{id}/words"), json!({"words": ["one"], "crossed": []})).await.0, StatusCode::CONFLICT);
    typed[3] = "Jynxzi".into();
    let (_, j) = call("POST", &format!("/api/clips/{id}/words"), json!({"words": typed, "crossed": [1, 4, 5], "always": true})).await;
    assert_eq!(j["remembered"], 1);
    run(&j).await;
    assert!((full - len(&id) - 1.5).abs() < 0.2, "three half-second words are gone: {full} -> {}", len(&id));
    let ass = std::fs::read_to_string(std::path::Path::new(&db::get_clip(&id).unwrap().export_path).with_extension("ass")).unwrap();
    assert!(ass.contains("JYNXZI") && !ass.contains("JINXY") && !ass.contains("UM\n"));
    assert_eq!(vault::load_channel_profile(CH)["spelling"]["jinxy"], "Jynxzi");
    let (_, w) = call("GET", &format!("/api/clips/{id}/words"), Value::Null).await;
    assert_eq!((w["words"][1]["cut"].as_bool(), w["words"][3]["text"].as_str()), (Some(true), Some("Jynxzi")));

    // Zoom, bar, name; then another look; then the whole picture.
    let (_, j) = call("POST", &format!("/api/clips/{id}/extras"), json!({"zoom": true, "bar": true, "name": "@somebody", "always": true})).await;
    run(&j).await;
    let (_, d) = call("GET", &format!("/api/wall/extras?channel={CH}"), Value::Null).await;
    assert_eq!(d, json!({"zoom": true, "bar": true, "name": "@somebody"}));
    let (_, j) = call("POST", "/api/looks/use", json!({"clip": id, "look": "tape"})).await;
    run(&j).await;
    // The box on screen is the one that's used, even when another was drawn for this streamer since.
    facecam::remember(&vod, &facecam::Area { x: 0.6, y: 0.0, w: 0.3, h: 0.4 });
    let (_, j) = call("POST", &format!("/api/clips/{id}/shape"), json!({"shape": "split_facecam"})).await;
    let job = db::get_job(j["job_id"].as_str().unwrap()).unwrap();
    assert_eq!((&job.payload["composition"]["cam"], &job.payload["composition"]["by_hand"]), (&bx, &json!(true)));
    db::finish_job(&job.id, "done", "", "", &json!({}), "");
    // What the Studio set on one cut gives way to a new shape for the whole clip.
    let mut c = db::get_clip(&id).unwrap();
    c.plan["cuts"][0]["layout_mode"] = json!("split_facecam");
    c.plan["cuts"][0]["facecam_crop"] = json!({"x": 0, "y": 0, "w": 100, "h": 100});
    db::upsert_clip(&c).unwrap();
    let (_, j) = call("POST", &format!("/api/clips/{id}/shape"), json!({"shape": "fit"})).await;
    run(&j).await;
    let now = db::get_clip(&id).unwrap();
    assert_eq!((&now.plan["cuts"][0]["layout_mode"], &now.plan["cuts"][0]["facecam_crop"]), (&Value::Null, &Value::Null));
    assert_eq!((now.version, now.plan["composition"]["mode"].as_str(), now.plan["captions"]["look"].as_str()), (5, Some("fit"), Some("tape")));
    assert_eq!((now.probes["video"]["width"].as_i64(), now.probes["video"]["height"].as_i64()), (Some(1080), Some(1920)));
    assert_eq!(call("POST", &format!("/api/clips/{id}/shape"), json!({"shape": "banana"})).await.0, StatusCode::BAD_REQUEST);

    // Back to the first one, without losing the fifth.
    let (st, r) = call("POST", &format!("/api/clips/{id}/restore"), json!({"version": 1})).await;
    assert_eq!((st, r["version"].as_i64()), (StatusCode::OK, Some(6)));
    let back = db::get_clip(&id).unwrap();
    assert!((len(&id) - full).abs() < 0.01 && std::path::Path::new(&back.export_path).is_file());
    assert_eq!(back.plan["composition"]["mode"], "split_facecam");
    assert!(db::get_version(&id, 5).is_some());
    assert_eq!(call("POST", &format!("/api/clips/{id}/restore"), json!({"version": 99})).await.0, StatusCode::NOT_FOUND);

    // Search, space, game mode.
    let s = body_json(send(&app, get(&format!("/api/wall/search?channel={CH}&q=wildest%20thing"))).await).await;
    assert_eq!((s["hits"][0]["said"].as_str(), s["hits"].as_array().unwrap().len()), (Some("wildest thing"), 1));
    let s = body_json(send(&app, get("/api/wall/space")).await).await;
    assert_eq!(s["streams"][0]["clips"], 1);
    let s = body_json(send(&app, get("/api/calm")).await).await;
    assert_eq!((s["waiting"].as_bool(), &s["game"]), (Some(false), &Value::Null));

    // Forty minutes is heard in four pieces, with every word at its real time.
    let long = home.join("long.wav");
    ffmpeg(&["-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono", "-t", "2400", long.to_str().unwrap()]);
    let t = captions::transcribe(&long).await.unwrap();
    assert_eq!(ASKED.load(Ordering::SeqCst), 4);
    let ticks: Vec<f64> = t.words.iter().map(|w| w.start).collect();
    // Later pieces start 3 s early, so their "tick" belongs to the piece before.
    assert_eq!(ticks, vec![1.0, 5.0, 602.0, 1202.0, 1802.0], "{ticks:?}");
    let left = std::fs::read_dir(&home).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".part.json")).count();
    assert_eq!(left, 0, "the pieces are tidied up");
    // A short clip from a stream nobody has listened to only hears that part, once.
    let other = home.join("other.wav");
    std::fs::copy(&long, &other).unwrap();
    for _ in 0..2 {
        let t = captions::transcribe_part(&other, 1000.0, 1030.0).await.unwrap();
        assert_eq!(t.words.iter().map(|w| w.start).collect::<Vec<_>>(), vec![1003.0]);
    }
    assert_eq!(ASKED.load(Ordering::SeqCst), 5);

    // A filter graph longer than a Windows command still reaches FFmpeg.
    let out = home.join("short.wav");
    let graph = format!("{}[0:a]anull[a]", " ".repeat(33_000));
    let args = ["-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-t", "0.1", "-i", "anullsrc=r=8000:cl=mono", "-filter_complex", graph.as_str(), "-map", "[a]", out.to_str().unwrap()].map(String::from);
    renderer::run_ffmpeg(&args, None, 0.1, &JobCtx::detached(), 0.0, 100.0, "Test").await.unwrap();
    assert!(out.is_file());

    // A game is up: making clips waits, posting doesn't, even when it was asked for later.
    jobs::start_workers();
    calm::pretend("osu!");
    let clip = jobs::enqueue("critique", CH, "", json!({})).await.unwrap();
    let post = jobs::enqueue("publish_package", CH, "", json!({})).await.unwrap();
    let state = |id: &str| db::get_job(id).unwrap().status;
    for _ in 0..50 {
        if state(&post.id) == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    // With no clip to work on it fails, but it had its turn.
    assert_eq!((state(&post.id).as_str(), state(&clip.id).as_str()), ("failed", "queued"));
}
