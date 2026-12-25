//! The clip wall end to end: scan a real (generated) stream, rate moments, re-sort, make a clip,
//! fix it, and check that both kinds of learning reach the *next* clip.

mod common;

use axum::http::StatusCode;
use common::{app, body_json, ffmpeg, ffmpeg_available, get, json_req, send, setup};
use cutloop::jobs::JobCtx;
use cutloop::{db, harvester, learning, taste, vault};
use serde_json::{Value, json};

/// 4 minutes of quiet noise with loud bursts at 40, 100, 160 and 210 s.
fn stream(dir: &std::path::Path) -> std::path::PathBuf {
    let p = dir.join("stream.mp4");
    let vol = "volume='if(between(t,40,46)+between(t,100,105)+between(t,160,165)+between(t,210,214),0.9,0.02)':eval=frame";
    ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=640x360:r=15:d=240", "-f", "lavfi", "-i", "anoisesrc=d=240:c=pink:a=0.9:seed=7", "-af", vol, "-c:v", "libx264", "-preset", "ultrafast", "-g", "30", "-c:a", "aac", "-shortest", p.to_str().unwrap()]);
    p
}

async fn wall(app: &axum::Router, ch: &str) -> Value {
    let r = send(app, get(&format!("/api/wall?channel={ch}"))).await;
    assert_eq!(r.status(), StatusCode::OK);
    body_json(r).await
}

fn fresh(w: &Value) -> Vec<Value> {
    w["moments"].as_array().unwrap().iter().filter(|m| m["state"] == "new").cloned().collect()
}

#[tokio::test]
async fn the_whole_loop() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg missing; skipped");
        return;
    }
    let home = setup("wall", "");
    let app = app();
    let ch = "wally";
    vault::ensure_channel_vault(ch, ch, "General", "vod_clip", &[], "full_action");
    let src = stream(&home);
    let vod = harvester::create_vod(ch, "", src.to_str().unwrap(), "Test stream").unwrap();
    let scan = json!({"vod_id": vod.id, "min_sec": 10.0, "max_sec": 20.0, "top_k": 3, "use_transcript": false});
    harvester::job_harvest(&JobCtx::detached(), &scan).await.unwrap();

    let w = wall(&app, ch).await;
    let first = fresh(&w);
    assert_eq!(first.len(), 3);
    assert_eq!(w["taste"]["good"], 0);
    let top = &first[0];
    let win = |m: &Value| (m["start"].as_f64().unwrap(), m["end"].as_f64().unwrap());

    // Bad on the top pick, in plain words: it must not come back.
    let judge = |m: &Value, verdict: &str, reasons: Value, note: &str| json_req("POST", "/api/wall/judge", &json!({"vod_id": vod.id, "start": m["start"], "end": m["end"], "verdict": verdict, "reasons": reasons, "note": note}));
    let r = body_json(send(&app, judge(top, "bad", json!([]), "that wasn't funny")).await).await;
    assert_eq!(r["understood"], json!(["not_funny"]));
    assert_eq!(r["note_missed"], false);
    let r = body_json(send(&app, judge(top, "bad", json!(["not_funny"]), "blorp")).await).await;
    assert_eq!(r["note_missed"], true, "says so when it didn't understand");
    assert_eq!(r["taste"]["bad"], 1, "same moment is updated, not counted twice");

    let r = body_json(send(&app, json_req("POST", &format!("/api/wall/resort?channel={ch}"), &json!({}))).await).await;
    assert_eq!((r["sorted"].as_u64(), r["skipped"].as_u64()), (Some(1), Some(0)));
    let second = fresh(&r["wall"]);
    assert!(second.iter().all(|m| !taste::same_moment(win(top), win(m))), "rejected moment came back");
    assert_eq!(second.len(), 3, "and the fourth burst took its place");

    // "Too long" changes the next cut, and undo really undoes.
    let before: f64 = second.iter().map(|m| m["duration"].as_f64().unwrap()).sum::<f64>() / 3.0;
    send(&app, judge(&second[0], "bad", json!(["too_long"]), "")).await;
    let r = body_json(send(&app, json_req("POST", &format!("/api/wall/resort?channel={ch}"), &json!({}))).await).await;
    let third = fresh(&r["wall"]);
    let after: f64 = third.iter().map(|m| m["duration"].as_f64().unwrap()).sum::<f64>() / third.len() as f64;
    assert!(after < before - 1.0, "{before} -> {after}");
    assert!(third.iter().any(|m| taste::same_moment(win(&second[0]), win(m))), "a trim complaint keeps the moment");
    send(&app, judge(&second[0], "clear", json!([]), "")).await;
    assert_eq!(taste::load(ch).target_len, None);

    // Make a clip with a hand-made trim: that counts as Good and teaches the trim.
    let m = &third[0];
    let (s, e) = win(m);
    let r = send(&app, json_req("POST", "/api/wall/make", &json!({"vod_id": vod.id, "start": s - 3.0, "end": e, "from": [s, e], "layout": "full_action"}))).await;
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let made = body_json(r).await;
    assert!(taste::load(ch).lead_sec > 1.5);
    let job = db::get_job(made["job_id"].as_str().unwrap()).unwrap();
    let out = learning::job_import_render(&JobCtx::detached(), &job.payload).await.unwrap();
    let clip_id = out["clip"]["id"].as_str().unwrap().to_string();
    let w = wall(&app, ch).await;
    assert!(w["moments"].as_array().unwrap().iter().any(|x| x["clip_id"] == json!(clip_id)));
    assert!(w["clips"][0]["duration"].as_f64().unwrap() > 1.0);

    // Fix it: the cut moves, the loudness moves, and the NEXT clip starts with the new loudness.
    let old_cut = out["clip"]["plan"]["cuts"][0].clone();
    let fix = learning::job_critique(&JobCtx::detached(), &json!({"clip_id": clip_id, "critique": "overall audio is too quiet and you cut off the ending"})).await.unwrap();
    assert!(fix["clip"]["plan"]["cuts"][0]["end"].as_f64().unwrap() >= old_cut["end"].as_f64().unwrap() + 4.9);
    assert_eq!(fix["carried_over"], json!(["audio.loudness"]));
    let next = cutloop::renderer::default_plan("vod_clip", &vault::load_channel_profile(ch), "x.mp4", "t", "full_action");
    assert_eq!(next["audio"]["target_lufs"], -12.5);
    let r = body_json(send(&app, json_req("POST", "/api/wall/forget", &json!({"channel": ch, "what": "audio.loudness"}))).await).await;
    assert_eq!(r["taste"]["edits"], json!([]));
    let next = cutloop::renderer::default_plan("vod_clip", &vault::load_channel_profile(ch), "x.mp4", "t", "full_action");
    assert_eq!(next["audio"]["target_lufs"], -14.0);

    // Stills, odd input and clean-up.
    let r = send(&app, get(&format!("/media/vod/{}/frame?t=42.0", vod.id))).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-type"], "image/jpeg");
    for bad in [json!({"vod_id": vod.id, "start": 5.0, "end": 4.0, "verdict": "good"}), json!({"vod_id": "nope", "start": 1.0, "end": 4.0, "verdict": "good"}), json!({"vod_id": vod.id, "start": 1.0, "end": 4.0, "verdict": "bad"})] {
        assert_eq!(send(&app, json_req("POST", "/api/wall/judge", &bad)).await.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(send(&app, json_req("POST", "/api/wall/make", &json!({"vod_id": vod.id, "start": 5.0, "end": 5.2}))).await.status(), StatusCode::BAD_REQUEST);
    let other = harvester::create_vod(ch, "", src.to_str().unwrap(), "Outside file").unwrap();
    harvester::delete_vod(&other.id).unwrap();
    assert!(src.is_file(), "a file CutLoop didn't download is never deleted");
}

#[tokio::test]
async fn music_complaints_reach_the_next_clip() {
    setup("wall", "");
    let ch = "carry";
    vault::ensure_channel_vault(ch, ch, "General", "vod_clip", &[], "full_action");
    let plan = |ch: &str| cutloop::renderer::default_plan("vod_clip", &vault::load_channel_profile(ch), "x.mp4", "t", "full_action");
    let old = plan(ch);
    for (say, path, key) in [("the music is too loud", "/bgm/volume", "bgm.volume"), ("captions are too small", "/captions/font_size", "captions.size"), ("this is boring", "/silence_trim/min_silence_sec", "pacing.silence_trim")] {
        let (patch, _) = learning::heuristic_patch(&old, say);
        let new = learning::deep_merge_patch(&old, &patch);
        assert_eq!(learning::carry_to_profile(ch, &old, &new, &vault::classify_critique(say)), vec![key]);
        assert_eq!(plan(ch).pointer(path), new.pointer(path), "{say}");
        assert_ne!(plan(ch).pointer(path), old.pointer(path), "{say}");
    }
    assert_eq!(learning::learned_edits(ch).len(), 3);
    for k in ["bgm.volume", "captions.size", "pacing.silence_trim"] {
        assert!(learning::forget_edit(ch, k).unwrap());
    }
    assert_eq!(plan(ch), old, "forgetting restores the exact starting point");
}

#[tokio::test]
async fn watchlist_keeps_settings_and_never_duplicates() {
    setup("wall", "");
    let app = app();
    let url = "https://www.twitch.tv/somebody";
    // Paused straight away so the test never reaches the network.
    let r = send(&app, json_req("POST", "/api/wall/watch", &json!({"channel": "wl", "add": "https://www.youtube.com/watch?v=abc"}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    for _ in 0..2 {
        let cfg = json!({"channel_slug": "wl", "enabled": false, "watch_urls": [url], "clip_count": 7});
        assert_eq!(send(&app, json_req("POST", "/api/clips/autopilot/config", &cfg)).await.status(), StatusCode::OK);
    }
    assert_eq!(db::list_stream_monitors().iter().filter(|m| m["stream_url"] == url).count(), 1);
    let r = body_json(send(&app, json_req("POST", "/api/wall/watch", &json!({"channel": "wl", "remove": url}))).await).await;
    assert_eq!(r["wall"]["watch"]["creators"], json!([]));
    assert_eq!(vault::load_channel_profile("wl")["autopilot"]["clip_count"], 7, "other settings survive");
}
