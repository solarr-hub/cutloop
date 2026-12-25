//! Titles, first lines and "beat your usual", through the same doors the dashboard uses.

mod common;

use axum::http::StatusCode;
use common::{app, body_json, ffmpeg, ffmpeg_available, get, json_req, send, setup};
use cutloop::jobs::JobCtx;
use cutloop::{db, harvester, learning, vault};
use serde_json::{Value, json};

const CH: &str = "wordy";

/// How far the top part of a frame is from the flat grey the test video is made of.
fn label_at(video: &str, t: f64, dir: &std::path::Path) -> f64 {
    let out = dir.join("f.gray");
    ffmpeg(&["-y", "-ss", &format!("{t}"), "-i", video, "-frames:v", "1", "-vf", "crop=iw:ih*0.35:0:ih*0.1,scale=108:67", "-f", "rawvideo", "-pix_fmt", "gray", out.to_str().unwrap()]);
    let px = std::fs::read(&out).unwrap();
    px.iter().filter(|p| **p > 190).count() as f64 / px.len() as f64
}

#[tokio::test]
async fn titles_first_lines_and_top_posts() {
    let home = setup("words_views", "");
    vault::ensure_channel_vault(CH, CH, "General", "vod_clip", &[], "full_action");
    let app = app();
    let call = async |path: &str, v: Value| {
        let r = send(&app, json_req("POST", path, &v)).await;
        let ok = r.status().is_success();
        let b = body_json(r).await;
        if ok { Ok(b) } else { Err(b["error"].as_str().unwrap().to_string()) }
    };

    // A scanned stream where something quotable was said.
    let src = home.join("s.mp4");
    let real = ffmpeg_available();
    if real {
        ffmpeg(&["-f", "lavfi", "-i", "color=c=0x303030:s=640x360:r=15:d=40", "-f", "lavfi", "-i", "sine=f=300:d=40", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-shortest", src.to_str().unwrap()]);
    } else {
        std::fs::write(&src, b"x").unwrap();
    }
    let mut vod = harvester::create_vod(CH, "", src.to_str().unwrap(), "Ranked until I win").unwrap();
    let words: Vec<Value> = "Okay so, how is a gold player in an emerald lobby? I don't even understand. Then we lost the whole round.".split(' ').enumerate().map(|(i, w)| json!({"start": 10.0 + i as f64 * 0.5, "end": 10.4 + i as f64 * 0.5, "text": w})).collect();
    let scan = json!({"signals": {"duration": 40.0, "loudness_db": vec![-30.0; 40], "heatmap": vec![0.0; 40], "hooks": vec![0.0; 40], "scenes": vec![0.0; 40]}, "words": words, "min_len": 10.0, "max_len": 30.0, "top_k": 3});
    let dir = harvester::vod_dir(CH);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{}.scan.json", vod.id)), scan.to_string()).unwrap();
    vod.status = "ready".into();
    vod.duration_sec = 40.0;
    vod.signals = json!({"creator": "Jynxzi"});
    vod.candidates = json!([{"start": 9.5, "end": 22.0, "reasons": ["Chat went wild"]}]);
    db::upsert_vod(&vod).unwrap();

    // The clip is named after what was said, not the stream.
    let made = call("/api/wall/make", json!({"vod_id": vod.id, "start": 9.5, "end": 22.0})).await.unwrap();
    let job = db::get_job(made["job_id"].as_str().unwrap()).unwrap();
    assert_eq!(job.payload["title"], "How is a gold player in an emerald lobby?");
    // Nothing said there: the old label, rather than something made up.
    let quiet = call("/api/wall/make", json!({"vod_id": vod.id, "start": 28.0, "end": 38.0})).await.unwrap();
    assert_eq!(db::get_job(quiet["job_id"].as_str().unwrap()).unwrap().payload["title"], "Ranked until I win @0:28");

    let clip = |id: &str, title: &str| {
        db::upsert_clip(&db::ClipRecord { id: id.into(), channel_slug: CH.into(), pipeline: "vod_clip".into(), title: title.into(), status: "pending".into(), version: 1, source_path: src.to_string_lossy().into(), export_path: src.to_string_lossy().into(), plan: json!({"pipeline": "vod_clip", "source_path": src.to_string_lossy(), "composition": {"mode": "full_action"}, "cuts": [{"start": 9.5, "end": 22.0, "speed": 1.0}], "source_vod": {"vod_id": vod.id, "start": 9.5, "end": 22.0}}), probes: json!({}), vl_report: json!({}), reject_count: 0, created_at: 0.0, updated_at: 0.0 }).unwrap()
    };
    // Clips made before this still get a real suggestion; a name somebody chose is left alone.
    clip("OLD", "Ranked until I win @0:09");
    clip("NAMED", "My own title");
    let draft = async |id: &str| body_json(send(&app, get(&format!("/api/wall/posting?channel={CH}&clip={id}"))).await).await["draft"].clone();
    let d = draft("OLD").await;
    assert_eq!(d["title"], "How is a gold player in an emerald lobby?");
    assert!(d["ideas"]["openers"].as_array().unwrap().contains(&json!("Chat lost it over this")), "{d}");
    assert!(d["ideas"]["titles"].to_string().contains("Jynxzi: "));
    assert_eq!(draft("NAMED").await["title"], "My own title");

    // No writing model here: says so, and still helps.
    let i = call("/api/wall/ideas", json!({"clip_id": "OLD"})).await.unwrap();
    assert_eq!(i["written"], false);
    assert!(i["note"].as_str().unwrap().contains("lines from the clip") && !i["ideas"]["titles"].as_array().unwrap().is_empty());

    // Renaming is instant. Words on screen need a new version, and only one at a time.
    let words = |title: &str, opener: &str| json!({"clip_id": "OLD", "title": title, "opener": opener});
    assert_eq!(call("/api/wall/words", words("Better", "")).await.unwrap()["job_id"], Value::Null);
    assert_eq!(db::get_clip("OLD").unwrap().title, "Better");
    assert!(call("/api/wall/words", words("  ", "")).await.unwrap_err().contains("title"));
    assert!(call("/api/wall/words", words("Better", &"word ".repeat(20))).await.unwrap_err().contains("60"));
    let j = call("/api/wall/words", words("Better", "Chat lost {it} over this")).await.unwrap();
    let job = db::get_job(j["job_id"].as_str().unwrap()).unwrap();
    assert!(call("/api/wall/words", words("Better", "Again")).await.unwrap_err().contains("still being worked on"));
    if real {
        let out = learning::job_manual_edit(&JobCtx::detached(), &job.payload).await.unwrap();
        let c = db::get_clip("OLD").unwrap();
        assert_eq!((c.version, c.title.as_str(), out["rule"].is_null()), (2, "Better", true), "nothing learned from one clip's words");
        let (on, off) = (label_at(&c.export_path, 1.2, &home), label_at(&c.export_path, 4.0, &home));
        assert!(on > 0.05 && off < 0.01, "there at first, then gone: {on} {off}");
    }

    // --- Views. Typed in, on reminders, measured against this account's own posts.
    let st = body_json(send(&app, get(&format!("/api/wall/posting?channel={CH}"))).await).await;
    let acc = st["accounts"].as_array().unwrap().iter().find(|a| a["platform"] == "tiktok").unwrap()["id"].as_str().unwrap().to_string();
    let now = db::now_f64();
    let posted = |days: f64| {
        let p = db::create_scheduled_post("NAMED", CH, &acc, "reminder", now - days * 86_400.0).unwrap();
        db::update_scheduled_post(&p.id, "posted", 0, "", "", "", None);
        db::set_post_options(&p.id, &json!({"title": "T", "out_at": now - days * 86_400.0}));
        p.id
    };
    let ids: Vec<String> = [30.0, 6.0, 5.0, 4.0].into_iter().map(posted).collect();
    let views = |id: &str| format!("/api/wall/posting/{id}/views");
    let look = async || body_json(send(&app, get(&format!("/api/wall/posting?channel={CH}"))).await).await;
    for (id, v) in ids.iter().zip(["3.2k", "1,000", "900"]) {
        call(&views(id), json!({"text": v})).await.unwrap();
    }
    let st = look().await;
    assert_eq!((&st["top"]["need"][0]["more"], &st["top"]["need"][0]["where"], &st["top"]["posts"]), (&json!(1), &json!("TikTok"), &json!([])), "three posts aren't enough to know");
    call(&views(&ids[3]), json!({"text": "1100"})).await.unwrap();
    let st = look().await;
    assert_eq!(st["top"]["posts"], json!([ids[0]]));
    let p = st["posts"].as_array().unwrap().iter().find(|p| p["id"] == json!(ids[0])).expect("a top post stays listed after two weeks");
    assert_eq!((p["seen"]["times"].as_f64(), p["seen"]["usual"].as_f64(), p["seen"]["by"].as_str()), (Some(3.0), Some(1050.0), Some("you")));
    // Nonsense, other sites, and posts that aren't out yet.
    for bad in ["lots", "https://example.com/video/1", "http://127.0.0.1:8420/api", "https://www.youtube.com/shorts/abc", "-4"] {
        assert!(call(&views(&ids[0]), json!({"text": bad})).await.is_err(), "{bad}");
    }
    let waiting = db::create_scheduled_post("NAMED", CH, &acc, "reminder", now + 9000.0).unwrap().id;
    assert!(call(&views(&waiting), json!({"text": "5"})).await.unwrap_err().contains("hasn't been posted"));
    assert_eq!(send(&app, json_req("POST", "/api/wall/posting/nope/views", &json!({"text": "5"}))).await.status(), StatusCode::BAD_REQUEST);
}
