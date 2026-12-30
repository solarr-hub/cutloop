//! Voice services against a stand-in server: the right address, key and model each time,
//! plain messages when things go wrong, and a voice that really ends up in the clip.

mod common;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use common::{app, body_bytes, body_json, ffmpeg, ffmpeg_available, get, json_req, send, setup};
use cutloop::jobs::JobCtx;
use cutloop::{db, learning, vault};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<(String, String, String)>>>;

/// Pretends to be all three services. Remembers `(path, interesting headers, body)`.
async fn fake(State((log, tone)): State<(Log, Arc<Vec<u8>>)>, req: Request) -> Response {
    let path = req.uri().to_string();
    let seen = {
        let h = |k: &str| req.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        format!("{}|{}|{}|{}", h("authorization"), h("model"), h("xi-api-key"), h("ocp-apim-subscription-key"))
    };
    let post = req.method() == "POST";
    let body = String::from_utf8_lossy(&axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap()).to_string();
    log.lock().unwrap().push((path.clone(), seen.clone(), body));
    if seen.contains("wrong") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if post {
        return tone.as_ref().clone().into_response();
    }
    axum::Json(if path.contains("/model") {
        json!({"items": [{"_id": "abc123", "title": "Calm <b>Narrator</b>", "languages": ["en"]}]})
    } else if path.contains("/v2/voices") {
        json!({"voices": [{"voice_id": "rachel1", "name": "Rachel", "category": "premade"}]})
    } else {
        json!([{"ShortName": "de-DE-KatjaNeural", "DisplayName": "Katja", "LocaleName": "German", "Gender": "Female"}, {"ShortName": "en-US-AvaNeural", "DisplayName": "Ava", "LocaleName": "English (United States)", "Gender": "Female"}])
    })
    .into_response()
}

fn volume(p: &str, from: &str, len: &str, filter: &str) -> f64 {
    let o = std::process::Command::new("ffmpeg").args(["-hide_banner", "-ss", from, "-t", len, "-i", p, "-af", &format!("{filter}volumedetect"), "-f", "null", "-"]).output().unwrap();
    let t = String::from_utf8_lossy(&o.stderr).to_string();
    t.split("mean_volume: ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap()
}

#[tokio::test]
async fn voices_from_key_to_clip() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg missing; skipped");
        return;
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let home = setup("voices", &format!("FISH_BASE_URL={base}\nELEVENLABS_BASE_URL={base}\nAZURE_SPEECH_BASE_URL={base}/az"));
    // The "voice" is a 3 kHz beep, so it can be told apart from the 200 Hz stream underneath.
    let tone = home.join("tone.mp3");
    ffmpeg(&["-f", "lavfi", "-i", "sine=f=3000:d=2", "-b:a", "96k", tone.to_str().unwrap()]);
    let log: Log = Log::default();
    let srv = axum::Router::new().fallback(fake).with_state((log.clone(), Arc::new(std::fs::read(&tone).unwrap())));
    tokio::spawn(async move { axum::serve(l, srv).await.unwrap() });
    let last = || log.lock().unwrap().last().cloned().unwrap();

    let app = app();
    let save = |v: Value| json_req("POST", "/api/wall/voices", &v);
    let hear = |p: &str, v: &str| json_req("POST", "/api/wall/voices/preview", &json!({"provider": p, "voice": v, "text": "Hello & <bye>"}));
    let error = async |r: axum::response::Response| body_json(r).await["error"].as_str().unwrap().to_string();

    // Nothing connected: says so, calls nobody.
    let r = send(&app, hear("fish", "")).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert!(error(r).await.contains("Connect Fish Audio first"));
    assert!(log.lock().unwrap().is_empty());

    // Fish: free model unless paid was switched on, and the key never comes back out.
    let r = body_bytes(send(&app, save(json!({"provider": "fish", "key": " fishkey99 "}))).await).await;
    assert!(!String::from_utf8_lossy(&r).contains("fishkey99"));
    let st = body_json(send(&app, get("/api/wall/voices")).await).await;
    assert_eq!((st["provider"].as_str(), st["fish_paid"].as_bool()), (Some("fish"), Some(false)));
    let v = body_json(send(&app, get("/api/wall/voices/fish")).await).await;
    assert_eq!(v["voices"][0]["id"], "abc123");
    assert!(last().0.contains("source=licensed&source=voice_design"));
    assert_eq!(send(&app, hear("fish", "abc123")).await.status(), StatusCode::OK);
    let (path, headers, body) = last();
    assert_eq!((path.as_str(), headers.as_str()), ("/v1/tts", "Bearer fishkey99|s3-pro-free||"));
    assert!(body.contains("\"reference_id\":\"abc123\""));
    send(&app, save(json!({"provider": "fish", "paid": true}))).await;
    send(&app, hear("fish", "abc123")).await;
    assert!(last().1.contains("|s3-pro|"));

    // Azure and ElevenLabs.
    assert_eq!(send(&app, save(json!({"provider": "azure", "key": "azkey", "region": "evil.com/x"}))).await.status(), StatusCode::BAD_REQUEST);
    send(&app, save(json!({"provider": "azure", "key": "azkey", "region": "East US"}))).await;
    let v = body_json(send(&app, get("/api/wall/voices/azure")).await).await;
    assert_eq!(v["voices"][0]["id"], "en-US-AvaNeural", "English first");
    assert_eq!(send(&app, hear("azure", "en-US-AvaNeural")).await.status(), StatusCode::OK);
    assert_eq!((last().0.as_str(), last().1.as_str()), ("/az/v1", "|||azkey"));
    assert!(last().2.contains("Hello &amp; &lt;bye&gt;"));
    send(&app, save(json!({"provider": "elevenlabs", "key": "elkey"}))).await;
    assert!(error(send(&app, hear("elevenlabs", "")).await).await.contains("Pick an ElevenLabs voice"));
    assert_eq!(send(&app, hear("elevenlabs", "rachel1")).await.status(), StatusCode::OK);
    assert_eq!((last().0.as_str(), last().1.as_str()), ("/v1/text-to-speech/rachel1?output_format=mp3_44100_128", "||elkey|"));
    assert_eq!(send(&app, hear("elevenlabs", "../user")).await.status(), StatusCode::BAD_REQUEST);
    send(&app, save(json!({"provider": "elevenlabs", "key": "wrong"}))).await;
    assert!(error(send(&app, hear("elevenlabs", "rachel1")).await).await.contains("didn't accept that key"));

    // On a real clip: the beep is there, the stream drops underneath it, and both undo.
    let ch = "vox";
    vault::ensure_channel_vault(ch, ch, "General", "vod_clip", &[], "full_action");
    let src = home.join("src.mp4");
    ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=640x360:r=15:d=8", "-f", "lavfi", "-i", "sine=f=200:d=8", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-shortest", src.to_str().unwrap()]);
    let out = learning::job_import_render(&JobCtx::detached(), &json!({"channel_slug": ch, "source_path": src, "title": "T", "eyes": false})).await.unwrap();
    let id = out["clip"]["id"].as_str().unwrap().to_string();
    let put = |text: &str, at: f64| json_req("POST", "/api/wall/voice", &json!({"clip_id": id, "provider": "azure", "voice": "en-US-AvaNeural", "text": text, "at": at}));
    assert!(error(send(&app, put("hi", 7.0)).await).await.contains("Make it shorter"));
    assert!(error(send(&app, put("", 0.0)).await).await.contains("no voice"));
    let run = async |req| {
        let r = send(&app, req).await;
        assert_eq!(r.status(), StatusCode::ACCEPTED);
        let job = db::get_job(body_json(r).await["job_id"].as_str().unwrap()).unwrap();
        let clip = learning::job_manual_edit(&JobCtx::detached(), &job.payload).await.unwrap()["clip"].clone();
        db::finish_job(&job.id, "done", "", "", &json!({}), "");
        clip
    };
    let rules = std::fs::read_dir(home.join("vault/channels").join(ch).join("patterns")).map(|d| d.count()).unwrap_or(0);
    let c = run(put("watch this", 3.0)).await;
    let p = c["export_path"].as_str().unwrap();
    let (hi, lo) = ("highpass=f=1500:p=2,highpass=f=1500:p=2,", "lowpass=f=500:p=2,lowpass=f=500:p=2,");
    let (on, off) = (volume(p, "3.4", "1", hi), volume(p, "0.5", "1.5", hi));
    assert!(on > off + 20.0, "voice is audible: {on} vs {off}, {}", c["plan"]["voice_line"]);
    let drop = volume(p, "0.5", "1.5", lo) - volume(p, "3.4", "1", lo);
    assert!((9.0..18.0).contains(&drop), "stream should dip about 13 dB, dipped {drop}");
    // Compared with the same clip before the voice, since loudness levelling drifts a little by itself.
    let v1 = out["clip"]["export_path"].as_str().unwrap();
    let step = |f: &str| volume(f, "6", "1.5", lo) - volume(f, "0.5", "1.5", lo);
    assert!((step(p) - step(v1)).abs() < 1.5, "stream should come back: {} vs {}", step(p), step(v1));
    assert_eq!(std::fs::read_dir(home.join("vault/channels").join(ch).join("patterns")).map(|d| d.count()).unwrap_or(0), rules, "a voice isn't an editing lesson");

    // Fixing something else keeps the voice; taking it off removes it.
    let c = learning::job_critique(&JobCtx::detached(), &json!({"clip_id": id, "critique": "overall audio is too quiet"})).await.unwrap();
    assert_eq!(c["clip"]["plan"]["voice_line"]["text"], "watch this");
    // While something else is being done to the clip, nothing is spoken and no file is left behind.
    let voices = || std::fs::read_dir(home.join("exports").join(ch).join("voices")).unwrap().count();
    let before = (voices(), log.lock().unwrap().len());
    let busy = cutloop::jobs::enqueue("critique", ch, &id, json!({"clip_id": id})).await.unwrap();
    let r = send(&app, put("me too", 1.0)).await;
    assert_eq!((r.status(), error(r).await.as_str()), (StatusCode::CONFLICT, db::CLIP_BUSY));
    assert_eq!((voices(), log.lock().unwrap().len()), before);
    db::finish_job(&busy.id, "done", "", "", &json!({}), "");
    let c = run(put("", 0.0)).await;
    let p = c["export_path"].as_str().unwrap();
    assert!(volume(p, "3.4", "1", hi) < on - 20.0, "voice is gone");

    // A finished clip always has a picture.
    let r = send(&app, get(&format!("/media/{id}/thumb"))).await;
    assert_eq!((r.status(), r.headers()["content-type"].to_str().unwrap()), (StatusCode::OK, "image/jpeg"));
}

#[cfg(windows)]
#[tokio::test]
async fn windows_voices_really_speak() {
    let s = cutloop::config::settings_from_map(&Default::default());
    let a = cutloop::voices::speak(&s, "system", "", "Hello there. It's $(1+1) o'clock.").await.unwrap();
    assert!(a.starts_with(b"RIFF") && a.len() > 40_000, "{} bytes", a.len());
}
