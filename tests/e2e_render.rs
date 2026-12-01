//! End-to-end pipeline tests against real FFmpeg (skipped automatically when FFmpeg is missing):
//! import → render (silence trim + captions + bleep + ducked BGM + hook SFX) → probes → VL Eyes
//! fallback → critique loop with rule contradiction → gold manual edit → publish bundle → VOD harvest.

mod common;

use common::*;
use cutloop::captions::{Transcript, Word, transcript_cache_path};
use cutloop::jobs::JobCtx;
use cutloop::{db, harvester, learning, publisher, vault};
use serde_json::json;
use std::path::Path;

fn word(s: f64, e: f64, t: &str) -> Word {
    Word { start: s, end: e, text: t.into() }
}

#[tokio::test]
async fn full_learning_pipeline_with_real_ffmpeg() {
    if !ffmpeg_available() {
        eprintln!("SKIPPED: ffmpeg/ffprobe not on PATH");
        return;
    }
    // STT "configured" (a closed port) so the injected transcript cache drives captions + bleeps.
    let root = setup("e2e", "STT_PROVIDER=openai\nSTT_BASE_URL=http://127.0.0.1:9/v1\nVIDEO_ENCODER=libx264\nMAX_CONCURRENT_WORKERS=2");
    let ctx = JobCtx::detached();

    // --- Media fixtures -------------------------------------------------
    let src_dir = root.join("uploads/sources/e2e");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join("source.mp4");
    // 6 s 16:9 test pattern with a 440 Hz tone that goes silent between 2.0 s and 3.5 s
    ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30:duration=6",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=6",
        "-af", "volume=volume=0:enable='between(t,2,3.5)'",
        "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-shortest", src.to_str().unwrap(),
    ]);
    let bgm_dir = root.join("assets_library/bgm");
    let sfx_dir = root.join("assets_library/sfx");
    ffmpeg(&["-f", "lavfi", "-i", "sine=frequency=220:duration=4", bgm_dir.join("bed.wav").to_str().unwrap()]);
    ffmpeg(&["-f", "lavfi", "-i", "sine=frequency=880:duration=0.3", sfx_dir.join("hit.wav").to_str().unwrap()]);

    // Inject a cached word-level transcript (source timeline) with one profanity.
    let t = Transcript {
        text: "this is fucking awesome after the pause".into(),
        language: "en".into(),
        engine: "test-fixture".into(),
        words: vec![word(0.2, 0.5, "this"), word(0.5, 0.7, "is"), word(0.8, 1.2, "fucking"), word(1.3, 1.8, "awesome"), word(3.6, 3.9, "after"), word(3.9, 4.0, "the"), word(4.0, 4.4, "pause")],
    };
    std::fs::write(transcript_cache_path(&src), serde_json::to_string(&t).unwrap()).unwrap();

    // Channel profile: ducked BGM + hook SFX + highlight captions
    vault::ensure_channel_vault("e2e", "E2E", "Testing", "vod_clip", &[], "full_action");
    let mut prof = vault::load_channel_profile("e2e");
    prof["audio"]["bgm"] = json!({"enabled": true, "track": "bed.wav", "volume": 0.3, "ducking": {"enabled": true}});
    prof["audio"]["sfx"] = json!({"hook_enabled": true, "hook_file": "hit.wav"});
    prof["captions"]["enabled"] = json!(true);
    prof["captions"]["words_per_chunk"] = json!(3);
    vault::save_channel_profile("e2e", &prof).unwrap();

    // --- 1. Import + render v1 -------------------------------------------
    let res = learning::job_import_render(&ctx, &json!({"clip_id": "E2E-000001", "channel_slug": "e2e", "title": "E2E clip", "source_path": src.to_string_lossy()}))
        .await
        .expect("v1 render");
    let clip = db::get_clip("E2E-000001").unwrap();
    assert_eq!(clip.version, 1);
    assert!(Path::new(&clip.export_path).is_file());
    assert_eq!(clip.probes["video"]["width"], 1080);
    assert_eq!(clip.probes["video"]["height"], 1920);
    let dur = clip.probes["video"]["duration_sec"].as_f64().unwrap();
    assert!((4.0..5.6).contains(&dur), "1.5 s silence trimmed (minus pads): got {dur}s");
    assert!(clip.plan["bgm"]["enabled"].as_bool().unwrap(), "BGM resolved from library");
    let render = &clip.vl_report["render"];
    assert_eq!(render["captions"]["censored"], 1, "{render}");
    assert!(render["segments"].as_u64().unwrap() >= 2, "silence trim split the cut");
    let ass = std::fs::read_to_string(Path::new(&clip.export_path).with_extension("ass")).unwrap();
    assert!(ass.contains("F******") && !ass.to_lowercase().contains("fucking"));
    // VL Eyes v2 (endpoint offline → deterministic scorecard) with inspected thumbnails
    assert_eq!(clip.vl_report["engine"], "deterministic-probes-fallback");
    assert_eq!(clip.vl_report["frames"].as_array().unwrap().len(), 4);
    let eyes = learning::eyes_dir(Path::new(&clip.export_path));
    assert!(eyes.join("hook.jpg").is_file() && eyes.join("contact_sheet.jpg").is_file());
    assert!(clip.vl_report["scorecard"]["audio"].is_number());
    assert!(res["summary"].as_str().unwrap().contains("v1"));

    // --- 2. Critique: music too loud → v2, lower BGM, DPO pair, vault rule
    let v2 = learning::job_critique(&ctx, &json!({"clip_id": "E2E-000001", "critique": "the music is too loud"})).await.expect("v2");
    assert_eq!(v2["engine"], "heuristic-fallback");
    let clip2 = db::get_clip("E2E-000001").unwrap();
    assert_eq!(clip2.version, 2);
    assert!(clip2.plan["bgm"]["volume"].as_f64().unwrap() < 0.3);
    assert!(Path::new(&clip2.export_path).is_file());

    // --- 3. Contradiction: "actually louder" supersedes the old rule → v3
    learning::job_critique(&ctx, &json!({"clip_id": "E2E-000001", "critique": "actually make the music slightly louder"})).await.expect("v3");
    let clip3 = db::get_clip("E2E-000001").unwrap();
    assert!(clip3.plan["bgm"]["volume"].as_f64().unwrap() > clip2.plan["bgm"]["volume"].as_f64().unwrap());
    let rules = vault::rule_views("e2e");
    let bgm: Vec<_> = rules.iter().filter(|r| r.key == "bgm.volume").collect();
    assert_eq!(bgm.iter().filter(|r| r.status == "active").count(), 1);
    assert_eq!(bgm.iter().find(|r| r.status == "active").unwrap().direction, "increase");
    assert!(bgm.iter().any(|r| r.status == "superseded" && r.direction == "decrease"));

    // --- 4. Gold manual edit (trim) → v4 + human-gold DPO pair
    let mut plan = clip3.plan.clone();
    plan["cuts"] = json!([{"start": 0.0, "end": 4.5, "speed": 1.0}]);
    learning::job_manual_edit(&ctx, &json!({"clip_id": "E2E-000001", "plan": plan, "note": "end earlier"})).await.expect("v4");
    assert_eq!(db::get_clip("E2E-000001").unwrap().version, 4);
    let ds = learning::dataset_summary("e2e");
    assert_eq!(ds["files"]["editor_dpo.jsonl"]["count"], 3);
    assert_eq!(ds["gold_pairs"], 1);
    assert_eq!(db::list_versions("E2E-000001").len(), 4);

    // --- 5. Publish: package (LLM offline → deterministic) + thumbnail + bundle zip
    let pkg = publisher::job_package(&ctx, &json!({"clip_id": "E2E-000001"})).await.expect("package");
    let p = &pkg["package"];
    assert_eq!(p["engine"], "deterministic-fallback");
    for plat in publisher::PLATFORMS {
        assert!(p["platforms"][*plat]["caption"].as_str().unwrap().contains('#'));
    }
    let clip4 = db::get_clip("E2E-000001").unwrap();
    assert!(publisher::thumbnail_path(&clip4).is_file(), "sharpest frame saved as thumbnail");
    let zip = publisher::build_bundle(&clip4, p).await.expect("bundle");
    assert!(std::fs::metadata(&zip).unwrap().len() > std::fs::metadata(&clip4.export_path).unwrap().len());

    // --- 6. VOD Harvester on a 60 s "stream" with a loud burst at 40–45 s
    let vod_src = root.join("uploads/vods/e2e/long.mp4");
    std::fs::create_dir_all(vod_src.parent().unwrap()).unwrap();
    ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=10:duration=60",
        "-f", "lavfi", "-i", "sine=frequency=300:sample_rate=16000:duration=60",
        "-af", "volume=volume='if(between(t,40,45),1.0,0.03)':eval=frame",
        "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-shortest", vod_src.to_str().unwrap(),
    ]);
    let vod = harvester::create_vod("e2e", "", &vod_src.to_string_lossy(), "Long stream").unwrap();
    let out = harvester::job_harvest(&ctx, &json!({"vod_id": vod.id, "min_sec": 10, "max_sec": 20, "top_k": 3, "use_transcript": false})).await.expect("harvest");
    let cands = out["vod"]["candidates"].as_array().unwrap();
    assert!(!cands.is_empty());
    let best = &cands[0];
    let (s, e) = (best["start"].as_f64().unwrap(), best["end"].as_f64().unwrap());
    assert!(s <= 42.0 && e >= 42.0, "loudness burst ranked first: {best}");
    assert!(best["reasons"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().contains("Loudness")));
    assert_eq!(db::get_vod(&vod.id).unwrap().status, "ready");
}
