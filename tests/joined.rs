//! Where two parts of CutLoop meet: names kept for a streamer, and moments picked by their times.

mod common;

use axum::http::StatusCode;
use common::{app, body_json, json_req, send, setup};
use cutloop::jobs::JobCtx;
use cutloop::{db, harvester, learning, vault};
use serde_json::{Value, json};

fn ffmpeg_missing() -> bool {
    cutloop::installer::find_tool("ffmpeg").is_none()
}

#[tokio::test]
async fn a_name_goes_only_on_clips_of_its_streamer() {
    let home = setup("joined", "");
    if ffmpeg_missing() {
        eprintln!("ffmpeg missing; skipped");
        return;
    }
    let ch = "names";
    vault::ensure_channel_vault(ch, ch, "General", "vod_clip", &[], "auto");
    let mut prof = vault::load_channel_profile(ch);
    // The single name is what older versions kept. It could be anybody's.
    prof["extras"] = json!({"bar": true, "name": "Somebody", "names": {"ann": "ANN LIVE"}});
    vault::save_channel_profile(ch, &prof).unwrap();
    let src = home.join("s.mp4");
    let made = std::process::Command::new(cutloop::installer::find_tool("ffmpeg").unwrap())
        .args(["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=15:d=4", "-c:v", "libx264", "-preset", "ultrafast"])
        .arg(&src)
        .status()
        .unwrap();
    assert!(made.success());
    for (who, name) in [("Ann", "ANN LIVE"), ("Bob", "")] {
        let mut vod = harvester::create_vod(ch, "", src.to_str().unwrap(), who).unwrap();
        vod.signals = json!({"creator": who});
        db::upsert_vod(&vod).unwrap();
        let r = learning::job_import_render(&JobCtx::detached(), &json!({"channel_slug": ch, "clip_id": who, "source_path": src, "layout_mode": "full_action", "eyes": false, "cuts": [{"start": 0.0, "end": 3.0, "speed": 1.0}], "vod": {"vod_id": vod.id}})).await.unwrap();
        assert_eq!((&r["clip"]["plan"]["extras"]["name"], &r["clip"]["plan"]["extras"]["bar"]), (&json!(name), &json!(true)), "{who}");
    }

    // Ticked moments are found by their times, wherever they are in the list by now.
    let app = app();
    let mut vod = harvester::create_vod(ch, "", src.to_str().unwrap(), "Sorted").unwrap();
    vod.candidates = json!([{"index": 0, "start": 2.0, "end": 3.5}, {"index": 1, "start": 0.0, "end": 1.5}]);
    db::upsert_vod(&vod).unwrap();
    let ask = async |b: Value| send(&app, json_req("POST", &format!("/api/vods/{}/render", vod.id), &b)).await;
    let r = body_json(ask(json!({"indices": [0], "moments": [{"start": 0.0, "end": 1.5}]})).await).await;
    let job = db::get_job(r["queued"][0]["job_id"].as_str().unwrap()).unwrap();
    assert_eq!((&job.payload["cuts"][0]["start"], &job.payload["layout_mode"]), (&json!(0.0), &json!("auto")));
    let r = body_json(ask(json!({"indices": [0]})).await).await;
    assert_eq!(db::get_job(r["queued"][0]["job_id"].as_str().unwrap()).unwrap().payload["cuts"][0]["start"], 2.0, "an older page still works");
    assert_eq!(ask(json!({"indices": [0], "moments": [{"start": 9.0, "end": 12.0}]})).await.status(), StatusCode::CONFLICT);
    assert_eq!(ask(json!({"indices": []})).await.status(), StatusCode::BAD_REQUEST);
}
