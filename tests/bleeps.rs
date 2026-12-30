//! What gets bleeped, what language is heard, and how captions look in other scripts.

mod common;

use common::{app, body_json, ffmpeg, ffmpeg_available, get, json_req, send, setup};
use cutloop::captions::{self, CaptionStyle, Transcript, Word, transcript_cache_path};
use cutloop::jobs::JobCtx;
use cutloop::renderer::render_plan;
use cutloop::{db, harvester, titles, vault};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

/// The settings belong to the whole program, so the tests that change them take turns.
static TURN: Mutex<()> = Mutex::new(());

fn start() -> Option<(PathBuf, MutexGuard<'static, ()>)> {
    let turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
    let home = setup("bleeps", "VIDEO_ENCODER=libx264");
    if !ffmpeg_available() {
        eprintln!("SKIPPED: ffmpeg/ffprobe not on PATH");
        return None;
    }
    Some((home, turn))
}

fn set(pairs: &[(&str, &str)]) {
    cutloop::config::save_env_updates(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>()).unwrap();
}

/// A listener program that writes down which language it was asked for and answers with
/// `heard.<language>.json` from its own folder, or fails when there isn't one.
fn install_listener(home: &Path, name: &str) -> PathBuf {
    let dir = home.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let program = dir.join(if cfg!(windows) { "whisper-cli.cmd" } else { "whisper-cli" });
    let script = if cfg!(windows) {
        ["@echo off", "setlocal", "set \"D=%~dp0\"", "set L=none", ":next", "if \"%~1\"==\"\" goto done", "if \"%~1\"==\"-l\" set \"L=%~2\"", "if \"%~1\"==\"-of\" set \"O=%~2\"", "shift", "goto next", ":done", ">>\"%D%asked.txt\" echo %L%", "copy /y \"%D%heard.%L%.json\" \"%O%.json\" >nul", ""].join("\r\n")
    } else {
        "#!/bin/sh\nd=$(dirname \"$0\"); l=none\nwhile [ $# -gt 0 ]; do\n  [ \"$1\" = -l ] && l=$2\n  [ \"$1\" = -of ] && o=$2\n  shift\ndone\necho \"$l\" >> \"$d/asked.txt\"\ncp \"$d/heard.$l.json\" \"$o.json\"\n".to_string()
    };
    std::fs::write(&program, script).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let model = dir.join("ggml-base.bin");
    std::fs::write(&model, "x").unwrap();
    set(&[("STT_PROVIDER", "whisper_cpp"), ("WHISPER_CPP_BIN", program.to_str().unwrap()), ("WHISPER_CPP_MODEL", model.to_str().unwrap())]);
    dir
}

/// Fourteen words over half a minute, in the listener's own format.
fn answer(language: &str, word: &str) -> String {
    let said: Vec<Value> = (0..14).map(|i| json!({"offsets": {"from": 1000 + i * 2000, "to": 1500 + i * 2000}, "text": format!(" {word}{i}")})).collect();
    json!({"result": {"language": language}, "transcription": said}).to_string()
}

fn asked(dir: &Path) -> Vec<String> {
    let all = std::fs::read_to_string(dir.join("asked.txt")).unwrap_or_default();
    let _ = std::fs::remove_file(dir.join("asked.txt"));
    all.split_whitespace().map(String::from).collect()
}

fn quiet(path: &Path, seconds: u32) {
    ffmpeg(&["-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono", "-t", &seconds.to_string(), path.to_str().unwrap()]);
}

fn hidden(dir: &Path, of: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with(&format!(".{of}."))).collect();
    names.sort();
    names
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn the_language_is_worked_out_once() {
    let Some((home, _turn)) = start() else { return };
    let ear = install_listener(&home, "ear");
    std::fs::write(ear.join("heard.auto.json"), answer("es", "hola")).unwrap();
    std::fs::write(ear.join("heard.es.json"), answer("es", "hola")).unwrap();
    std::fs::write(ear.join("heard.fr.json"), answer("fr", "salut")).unwrap();

    // Forty minutes: two samples that agree, then every piece in that language.
    let long = home.join("long.wav");
    quiet(&long, 2400);
    let t = captions::transcribe(&long).await.unwrap();
    assert_eq!(asked(&ear), ["auto", "auto", "es", "es", "es", "es"]);
    assert_eq!((t.language.as_str(), captions::language_of(&long).as_deref()), ("es", Some("es")));
    assert!(t.text.starts_with("hola0 hola1"));
    // Everything it keeps still goes when the stream goes: that looks for these names.
    let kept = hidden(&home, "long.wav");
    assert!(kept.len() == 2 && kept.iter().all(|n| n.ends_with(".transcript.json")), "{kept:?}");
    assert!(!transcript_cache_path(&long).exists(), "the plain name is for English");
    // Nothing is heard twice, not even for a clip.
    captions::transcribe(&long).await.unwrap();
    captions::transcribe_part(&long, 100.0, 130.0).await.unwrap();
    assert!(asked(&ear).is_empty());

    // Somebody knows better: it listens again. Going back is instant.
    captions::set_language(&long, Some("French")).unwrap();
    assert!(captions::transcribe(&long).await.unwrap().text.starts_with("salut0"));
    assert_eq!(asked(&ear), ["fr", "fr", "fr", "fr"]);
    captions::set_language(&long, Some("es")).unwrap();
    assert!(captions::transcribe(&long).await.unwrap().text.starts_with("hola0"));
    assert!(asked(&ear).is_empty());
    assert!(captions::set_language(&long, Some("Klingon")).is_err());
    assert_eq!(captions::language_of(&long).as_deref(), Some("es"));
    captions::set_language(&long, None).unwrap();
    captions::set_language(&long, Some("")).unwrap();
    assert_eq!(captions::language_of(&long), None);

    // Clips from a stream nobody has listened to: the first one works out the language for all of them.
    let other = home.join("other.wav");
    quiet(&other, 1200);
    captions::transcribe_part(&other, 300.0, 330.0).await.unwrap();
    captions::transcribe_part(&other, 700.0, 730.0).await.unwrap();
    captions::transcribe_part(&other, 700.0, 730.0).await.unwrap();
    assert_eq!(asked(&ear), ["auto", "auto", "es", "es"]);

    // Music and quiet say nothing about the language, so nothing is written down.
    std::fs::write(ear.join("heard.auto.json"), json!({"result": {"language": "ko"}, "transcription": [{"offsets": {"from": 0, "to": 500}, "text": " la"}]}).to_string()).unwrap();
    let song = home.join("song.wav");
    quiet(&song, 300);
    captions::transcribe(&song).await.unwrap();
    assert_eq!((asked(&ear), captions::language_of(&song)), (vec!["auto".to_string(); 5], None));

    // Heard before there was a choice, when everything was heard as English.
    let old = home.join("old.wav");
    quiet(&old, 300);
    let before = Transcript { text: "we won".into(), language: String::new(), engine: "whisper.cpp".into(), words: vec![Word { start: 1.0, end: 2.0, text: "we".into() }, Word { start: 2.0, end: 3.0, text: "won".into() }] };
    std::fs::write(transcript_cache_path(&old), serde_json::to_string(&before).unwrap()).unwrap();
    assert_eq!(captions::transcribe(&old).await.unwrap().text, "we won");
    captions::set_language(&old, Some("en")).unwrap();
    assert_eq!(captions::transcribe_part(&old, 0.0, 30.0).await.unwrap().text, "we won");
    assert!(asked(&ear).is_empty());

    // A Spanish stream from those days: asking for the language to be worked out listens again, once.
    std::fs::write(ear.join("heard.auto.json"), answer("es", "hola")).unwrap();
    captions::set_language(&old, None).unwrap();
    assert!(captions::transcribe(&old).await.unwrap().text.starts_with("hola0"));
    assert!(captions::transcribe(&old).await.unwrap().text.starts_with("hola0"));
    assert_eq!(asked(&ear), ["auto", "auto", "es"]);

    // Half a letter in the answer costs that letter, not the whole listen.
    let mut raw = br#"{"result": {"language": "ja"}, "transcription": [{"offsets": {"from": 0, "to": 900}, "text": " ok"#.to_vec();
    raw.extend([0xE3, 0x81]);
    raw.extend(br#""}, {"offsets": {"from": 900, "to": 1500}, "text": " fine"}]}"#);
    std::fs::write(ear.join("heard.auto.json"), raw).unwrap();
    let short = home.join("short.wav");
    quiet(&short, 10);
    assert_eq!(captions::transcribe(&short).await.unwrap().text, "ok fine");
}

/// `(at, word)` pairs as a transcript kept next to a new copy of `video`.
fn heard(home: &Path, video: &Path, name: &str, language: &str, words: &[(f64, f64, &str)]) -> PathBuf {
    let copy = home.join(name);
    std::fs::copy(video, &copy).unwrap();
    let words: Vec<Word> = words.iter().map(|(s, e, t)| Word { start: *s, end: *e, text: t.to_string() }).collect();
    let t = Transcript { text: String::new(), language: language.into(), engine: "test".into(), words };
    std::fs::write(transcript_cache_path(&copy), serde_json::to_string(&t).unwrap()).unwrap();
    copy
}

fn plan(src: &Path) -> Value {
    json!({
        "pipeline": "vod_clip", "source_path": src.to_string_lossy(), "composition": {"mode": "full_action"},
        "captions": {"enabled": true, "censor": true}, "silence_trim": {"enabled": false}, "cuts": [{"start": 0.0, "end": 5.0, "speed": 1.0}]
    })
}

/// How loud the bleep's own note is between two times, in dB.
fn bleep_at(video: &Path, from: f64, to: f64) -> f64 {
    level(video, 1000, from, to)
}

/// The filter is a gentle one: a loud 1000 Hz note still reads about 27 dB lower at 200 Hz.
fn level(video: &Path, note: u32, from: f64, to: f64) -> f64 {
    let filter = format!("atrim={from}:{to},bandpass=f={note}:width_type=h:w=40,volumedetect");
    let out = Command::new("ffmpeg").args(["-hide_banner", "-nostats", "-i"]).arg(video).args(["-vn", "-af", &filter, "-f", "null", "-"]).output().unwrap();
    let log = String::from_utf8_lossy(&out.stderr).to_string();
    log.split("mean_volume: ").nth(1).and_then(|l| l.split(' ').next()).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{log}"))
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn swearing_is_bleeped_whatever_the_caption_says() {
    let Some((home, _turn)) = start() else { return };
    set(&[("STT_PROVIDER", "openai"), ("STT_BASE_URL", "http://127.0.0.1:9/v1")]);
    let ctx = JobCtx::detached();
    let video = home.join("talk.mp4");
    // A hum, with 1.2 s of silence in it.
    ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x180:r=15:d=5", "-f", "lavfi", "-i", "sine=f=200:sample_rate=48000:d=5", "-af", "volume=volume=0:enable='between(t,1.2,2.4)'", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", video.to_str().unwrap()]);
    let render = async |name: &str, plan: &Value| {
        let out = home.join(format!("{name}.out.mp4"));
        let r = render_plan(plan, &out, &ctx).await.unwrap().to_json();
        let ass = std::fs::read_to_string(out.with_extension("ass")).unwrap_or_default();
        (r["captions"].clone(), ass, out)
    };

    // The same word: a slur in one language, everyday in two others.
    for (language, word, bleeps) in [("en", "retard", 1), ("fr", "retard", 0), ("es", "negro", 0), ("english", "nigga", 1)] {
        let src = heard(&home, &video, &format!("{language}-{word}.mp4"), language, &[(0.2, 0.6, "un"), (0.7, 1.1, word), (2.5, 2.9, "ok")]);
        let (cap, ass, _) = render(&format!("{language}-{word}"), &plan(&src)).await;
        assert_eq!((&cap["censored"], &cap["bleep_wanted"]), (&json!(bleeps), &json!(true)), "{language} {word}: {cap}");
        assert_eq!(ass.contains(&word.to_uppercase()), bleeps == 0, "{language} {word}");
    }

    // Near the end, and only there: the last seconds used to be bleeped late, whole or not at all.
    let src = heard(&home, &video, "late.mp4", "en", &[(0.2, 0.6, "we"), (3.6, 4.0, "fucking"), (4.1, 4.5, "won")]);
    let (_, _, out) = render("late", &plan(&src)).await;
    let (hum, note) = (|a, b| level(&out, 200, a, b), |a, b| bleep_at(&out, a, b));
    assert!(note(3.65, 3.95) > -30.0 && hum(3.65, 3.95) < note(3.65, 3.95) - 20.0, "the word is covered: {} {}", note(3.65, 3.95), hum(3.65, 3.95));
    for (a, b) in [(0.2, 1.1), (2.6, 3.5), (4.1, 4.8)] {
        assert!(note(a, b) < -35.0 && hum(a, b) > -30.0, "nothing else is, at {a}: {} {}", note(a, b), hum(a, b));
    }

    // Written down as lasting through the pause after it, which is then trimmed away.
    let src = heard(&home, &video, "pause.mp4", "en", &[(0.2, 0.6, "oh"), (0.8, 2.4, "shit"), (2.5, 2.8, "he"), (2.9, 3.3, "won")]);
    let mut p = plan(&src);
    p["silence_trim"] = json!({"enabled": true, "min_silence_sec": 0.4, "keep_pad_sec": 0.08, "noise_db": -35.0});
    let (cap, ass, out) = render("pause", &p).await;
    assert_eq!(cap["censored"], 1, "{cap}");
    assert!(ass.contains("S***"));
    let (on, off) = (bleep_at(&out, 0.85, 1.15), bleep_at(&out, 1.6, 2.4));
    assert!(on > off + 20.0, "the bleep is where the word was: {on} dB, and {off} dB after it");

    // Hidden, starred and rewritten on screen: still bleeped. Only saying so clears it.
    for (name, text, no_bleep, bleeps) in [("blank", "", None, 1), ("starred", "sh*t", None, 1), ("other", "heck", None, 1), ("cleared", "ship", Some("shit"), 0)] {
        p["words"] = json!({"fix": [{"at": 0.8, "text": text}], "no_bleep": no_bleep.into_iter().collect::<Vec<_>>()});
        let (cap, ass, out) = render(name, &p).await;
        assert_eq!(cap["censored"], bleeps, "{name}: {cap}");
        assert_eq!(bleep_at(&out, 0.85, 1.15) > off + 20.0, bleeps == 1, "{name}");
        assert!(!ass.contains("SHIT"), "{name}");
    }

    // The listener is set up and doesn't work, or was never there: the clip is made, and says so.
    let deaf = home.join("deaf.mp4");
    std::fs::copy(&video, &deaf).unwrap();
    let (cap, _, _) = render("deaf", &plan(&deaf)).await;
    assert!(cap["bleep_wanted"] == true && cap["error"].as_str().unwrap().contains("swearing isn't bleeped") && cap["skipped"].is_null(), "{cap}");
    set(&[("STT_PROVIDER", "none")]);
    let (cap, _, _) = render("none", &plan(&deaf)).await;
    assert!(cap["bleep_wanted"] == true && cap["skipped"].is_string() && cap["error"].is_null(), "{cap}");
    let mut p = plan(&deaf);
    p["captions"] = json!({"enabled": true, "censor": false});
    let (cap, _, _) = render("no-bleeps", &p).await;
    assert!(cap["bleep_wanted"] == false && !cap["skipped"].as_str().unwrap().contains("bleeped"), "{cap}");
    // No sound at all: nothing to hear, so nothing is missing.
    let mute = home.join("mute.mp4");
    ffmpeg(&["-i", video.to_str().unwrap(), "-an", "-c:v", "copy", mute.to_str().unwrap()]);
    let (cap, _, _) = render("mute", &plan(&mute)).await;
    assert!(cap["bleep_wanted"] == false && cap["error"].is_null() && cap["skipped"].is_null(), "{cap}");
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn the_word_editor_can_clear_a_bleep_and_titles_use_the_fixes() {
    let Some((home, _turn)) = start() else { return };
    set(&[("STT_PROVIDER", "openai"), ("STT_BASE_URL", "http://127.0.0.1:9/v1")]);
    const CH: &str = "bleeps";
    vault::ensure_channel_vault(CH, CH, "General", "vod_clip", &[], "full_action");
    let mut prof = vault::load_channel_profile(CH);
    prof["spelling"] = json!({"jinxy": "Jynxzi"});
    vault::save_channel_profile(CH, &prof).unwrap();
    let app = app();

    let video = home.join("editor.mp4");
    ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x180:r=15:d=12", "-f", "lavfi", "-i", "sine=f=200:d=12", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", video.to_str().unwrap()]);
    let said = "How did jinxy ever win that round? I never lost a shit in my whole life here.";
    let words: Vec<(f64, f64, &str)> = said.split(' ').enumerate().map(|(i, w)| (i as f64 * 0.6, i as f64 * 0.6 + 0.5, w)).collect();
    // The last word is written down as lasting long past the end of the clip.
    let mut kept = words.clone();
    kept.last_mut().unwrap().1 = 40.0;
    let src = heard(&home, &video, "stream.mp4", "english", &kept);
    let vod = harvester::create_vod(CH, "", src.to_str().unwrap(), "Ranked").unwrap();
    let dir = harvester::vod_dir(CH);
    std::fs::create_dir_all(&dir).unwrap();
    let list: Vec<Value> = words.iter().map(|(s, e, t)| json!({"start": s, "end": e, "text": t})).collect();
    let scan = json!({"signals": {"duration": 12.0, "loudness_db": [], "heatmap": [], "hooks": [], "scenes": []}, "words": list, "min_len": 5.0, "max_len": 12.0, "top_k": 3});
    std::fs::write(dir.join(format!("{}.scan.json", vod.id)), scan.to_string()).unwrap();

    // A name put right once is right in the title too, and the right name isn't "one nobody said".
    let m = titles::of_stream(&vod, 0.0, 12.0);
    assert_eq!(titles::best(&m).as_deref(), Some("How did Jynxzi ever win that round?"));
    assert_eq!(titles::problem("How did Jynxzi win that round", &m, 60), None);
    // A line that was crossed out can't be the title.
    let mut clip = db::ClipRecord { id: "BLEEP".into(), channel_slug: CH.into(), pipeline: "vod_clip".into(), title: "T".into(), status: "pending".into(), version: 1, source_path: src.to_string_lossy().into(), export_path: String::new(), plan: json!({"cuts": [{"start": 0.0, "end": 12.0, "speed": 1.0}], "captions": {"enabled": true}, "source_vod": {"vod_id": vod.id}, "words": {"cut": [[0.0, 4.1]]}}), probes: json!({}), vl_report: json!({}), reject_count: 0, created_at: 0.0, updated_at: 0.0 };
    assert!(!titles::from_clip(&titles::material(&clip)).titles.iter().any(|t| t.contains("Jynxzi")));
    clip.plan["words"] = json!({});
    db::upsert_clip(&clip).unwrap();

    let open = async || body_json(send(&app, get("/api/clips/BLEEP/words")).await).await;
    let save = async |v: Value| {
        let r = body_json(send(&app, json_req("POST", "/api/clips/BLEEP/words", &v)).await).await;
        let job = r["job_id"].as_str().and_then(db::get_job);
        // Nothing renders here, so call it done: a clip takes one change at a time.
        if let Some(j) = &job {
            db::finish_job(&j.id, "done", "", "", &json!({}), "");
        }
        (r, job.map(|j| j.payload["words"].clone()).unwrap_or_default())
    };
    let now = open().await;
    let bleeped = |v: &Value| v["words"].as_array().unwrap().iter().filter(|w| w["bleep"] == true).map(|w| w["heard"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!((bleeped(&now), &now["no_bleep"]), (vec!["shit".to_string()], &json!([])));
    let last = now["words"].as_array().unwrap().last().unwrap();
    assert_eq!((&last["heard"], &last["end"]), (&json!("here."), &json!(12.0)), "every word on screen is listed");
    let texts: Vec<Value> = now["words"].as_array().unwrap().iter().map(|w| w["text"].clone()).collect();
    // Only words from this clip, however they're written.
    let (_, saved) = save(json!({"words": texts, "crossed": [], "no_bleep": ["Shit!", "fuck", ""]})).await;
    assert_eq!(saved["no_bleep"], json!(["shit"]));
    clip.plan["words"] = saved;
    db::upsert_clip(&clip).unwrap();
    let now = open().await;
    assert_eq!((bleeped(&now), &now["no_bleep"]), (Vec::new(), &json!(["shit"])));
    // A page that doesn't know about it changes nothing, and an empty list brings the bleep back.
    let (r, _) = save(json!({"words": texts, "crossed": []})).await;
    assert_eq!(r["error"], "Nothing is changed yet.");
    let (_, saved) = save(json!({"words": texts, "crossed": [], "no_bleep": []})).await;
    assert_eq!(saved["no_bleep"], json!([]));
}

/// A listener that hears swearing wherever the first sound is, half a second long.
async fn hears_the_first_sound() -> u16 {
    let hear = async |body: axum::body::Bytes| {
        let after = |from: usize, name: &[u8]| from + body[from..].windows(4).position(|w| w == name).unwrap();
        let data = after(after(0, b"RIFF"), b"data") + 8;
        let loud = body[data..].chunks(2).position(|s| s.len() == 2 && i16::from_le_bytes([s[0], s[1]]).abs() > 1000).unwrap();
        let at = loud as f64 / 16_000.0;
        axum::Json(json!({"text": "fuck", "language": "english", "words": [{"word": "fuck", "start": at, "end": at + 0.5}]}))
    };
    let app = axum::Router::new().route("/v1/audio/transcriptions", axum::routing::post(hear)).layer(axum::extract::DefaultBodyLimit::disable());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await });
    port
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn a_gap_in_the_sound_moves_nothing() {
    let Some((home, _turn)) = start() else { return };
    let port = hears_the_first_sound().await;
    set(&[("STT_PROVIDER", "openai"), ("STT_BASE_URL", &format!("http://127.0.0.1:{port}/v1"))]);
    // Something is said at 12 s. The sound from 4 to 8 s never arrived.
    let src = home.join("gap.mp4");
    ffmpeg(&["-f", "lavfi", "-i", "color=c=black:s=320x180:r=15:d=16", "-f", "lavfi", "-i", "sine=f=200:d=16:r=48000,volume=volume=0:enable='not(between(t,12,12.5))',aselect='not(between(t,4,8))'", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", src.to_str().unwrap()]);
    let t = captions::transcribe(&src).await.unwrap();
    assert!((t.words[0].start - 12.0).abs() < 0.1, "heard at {}", t.words[0].start);

    // In the clip the picture, the sound and the bleep agree, in one piece and in two.
    for (name, cut) in [("gap-one", json!([])), ("gap-two", json!([[1.0, 2.0]]))] {
        let (mut p, moved) = (plan(&src), if name == "gap-two" { 1.0 } else { 0.0 });
        p["cuts"] = json!([{"start": 0.0, "end": 16.0, "speed": 1.0}]);
        p["words"] = json!({"cut": cut});
        let out = home.join(format!("{name}.mp4"));
        let r = render_plan(&p, &out, &JobCtx::detached()).await.unwrap().to_json();
        let (a, b) = (12.05 - moved, 12.45 - moved);
        assert!(bleep_at(&out, a, b) > -30.0 && level(&out, 200, a, b) < bleep_at(&out, a, b) - 20.0, "{name}: {} {} {r}", bleep_at(&out, a, b), level(&out, 200, a, b));
        assert!(level(&out, 200, 5.0, 11.9 - moved) < -60.0 && level(&out, 200, 12.6 - moved, 14.8) < -60.0, "{name}: it's heard nowhere else");
    }
}

/// A server that answers in English to the first question, which is music, and in Spanish after that.
/// It writes down which language it was asked for.
async fn hears_music_first(asked: std::sync::Arc<Mutex<Vec<String>>>) -> u16 {
    let hear = async move |body: axum::body::Bytes| {
        let form = String::from_utf8_lossy(&body).to_string();
        let lang = form.split("name=\"language\"\r\n\r\n").nth(1).map_or("none", |l| l.split("\r\n").next().unwrap()).to_string();
        let mut asked = asked.lock().unwrap();
        asked.push(lang);
        let (language, word) = if asked.len() == 1 { ("english", "la") } else { ("spanish", "hola") };
        let words: Vec<Value> = (0..14).map(|i| json!({"word": word, "start": 10 + i, "end": 10.5 + i as f64})).collect();
        axum::Json(json!({"text": word, "language": language, "words": words}))
    };
    let app = axum::Router::new().route("/v1/audio/transcriptions", axum::routing::post(hear)).layer(axum::extract::DefaultBodyLimit::disable());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await });
    port
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn a_song_at_the_start_does_not_decide_the_language() {
    let Some((home, _turn)) = start() else { return };
    let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
    let port = hears_music_first(asked.clone()).await;
    set(&[("STT_PROVIDER", "openai"), ("STT_BASE_URL", &format!("http://127.0.0.1:{port}/v1"))]);
    let long = home.join("intro.wav");
    quiet(&long, 2400);
    let t = captions::transcribe(&long).await.unwrap();
    assert_eq!(*asked.lock().unwrap(), ["none", "none", "none", "es"]);
    assert_eq!((t.language.as_str(), captions::language_of(&long).as_deref()), ("es", Some("es")));
}

/// Draw captions on black and return, for one moment, the columns with a pixel that `is` right.
fn columns(dir: &Path, ass: &str, at: f64, is: fn(&[u8]) -> bool) -> (usize, usize) {
    std::fs::write(dir.join("draw.ass"), ass).unwrap();
    let out = Command::new("ffmpeg")
        .current_dir(dir)
        .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=1080x1920:r=10:d=4", "-vf", "ass=draw.ass", "-ss", &at.to_string(), "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let hit: Vec<usize> = out.stdout.chunks(3).enumerate().filter(|(_, p)| is(p)).map(|(i, _)| i % 1080).collect();
    (*hit.iter().min().expect("nothing was drawn"), *hit.iter().max().unwrap())
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn other_scripts_read_right_and_stay_in_the_picture() {
    let Some((home, _turn)) = start() else { return };
    let words = |t: &[&str]| t.iter().enumerate().map(|(i, t)| Word { start: i as f64, end: i as f64 + 0.9, text: t.to_string() }).collect::<Vec<_>>();
    let yellow = |p: &[u8]| p[0] > 200 && p[1] > 180 && p[2] < 90;
    let ink = |p: &[u8]| p[0] > 60 || p[1] > 60 || p[2] > 60;

    // Arabic starts on the right, so the first word said lights up there.
    let ass = captions::build_ass(&words(&["ذهبت", "إلى", "البيت"]), &CaptionStyle::default());
    let (first, last) = (columns(&home, &ass, 0.5, yellow), columns(&home, &ass, 2.5, yellow));
    assert!(first.0 > last.1, "first word at {first:?}, last at {last:?}");
    let ass = captions::build_ass(&words(&["one", "two", "three"]), &CaptionStyle::default());
    assert!(columns(&home, &ass, 0.5, yellow).1 < columns(&home, &ass, 2.5, yellow).0, "English is as it was");
    let ass = captions::with_opener(&captions::build_ass(&[], &CaptionStyle::default()), "one", 2.0, &CaptionStyle::default());
    assert!(ass.lines().filter(|l| l.starts_with("Style:")).all(|l| l.ends_with(",-1")), "{ass}");

    // The listener writes a Japanese sentence as one long word.
    let ear = install_listener(&home, "japanese");
    let line = "今日は本当に面白いゲームをみんなでやっていきます";
    std::fs::write(ear.join("heard.auto.json"), json!({"result": {"language": "ja"}, "transcription": [{"offsets": {"from": 0, "to": 3800}, "text": line}]}).to_string()).unwrap();
    let wav = home.join("ja.wav");
    quiet(&wav, 4);
    let t = captions::transcribe(&wav).await.unwrap();
    assert_eq!((t.text.as_str(), t.language.as_str()), (line, "ja"));
    for size in [92, 160] {
        let ass = captions::build_ass(&t.words, &CaptionStyle { font_size: size, ..Default::default() });
        for at in [0.3, 1.5, 3.0] {
            let (a, b) = columns(&home, &ass, at, ink);
            assert!(a >= 60 && b <= 1020, "size {size} at {at} s runs from {a} to {b}");
        }
    }
}
