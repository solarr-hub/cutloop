//! Integration tests for CutLoop v1.8.0 Beginner Studio:
//! * Video Style Presets ("Studio Packs") catalog, custom GitHub repo import & validation, uninstall
//! * Rich Channel Profile creation & inline update (name, handle, niche, purpose, bio, tone, default_pack_id)
//! * Full VOD Auto-Clipper configuration, watchlist persistence & URL validation

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tower::ServiceExt;

static LOCK: Mutex<()> = Mutex::const_new(());

async fn req_json(app: &axum::Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body_bytes = if let Some(b) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(b.to_string())
    } else {
        Body::empty()
    };
    let resp = app.clone().oneshot(builder.body(body_bytes).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, val)
}

#[tokio::test]
async fn v18_studio_packs_channels_and_autopilot() {
    let _g = LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    cutloop::config::set_root_override(dir.path());
    cutloop::config::ensure_runtime_dirs();
    let app = cutloop::server::build_router();

    // 1. Curated Video Style Presets catalog loads cleanly with built-in + GitHub packs
    let (st, catalog) = req_json(&app, "GET", "/api/studio/packs", None).await;
    assert_eq!(st, StatusCode::OK);
    let packs = catalog["packs"].as_array().unwrap();
    assert!(packs.len() >= 8);
    assert!(packs.iter().any(|p| p["id"] == "builtin-vod-clipper" && p["installed"] == true));
    assert!(packs.iter().any(|p| p["id"] == "stickman-director" && p["license"] == "MIT"));
    assert!(packs.iter().any(|p| p["id"] == "what-if-science"));

    // 2. Reject invalid / non-GitHub custom repo URLs
    let (st, _) = req_json(
        &app,
        "POST",
        "/api/studio/packs/custom",
        Some(json!({"repo_url": "https://evil.example.com/foo/bar"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 3. Add and remove a valid custom GitHub style preset
    let (st, added) = req_json(
        &app,
        "POST",
        "/api/studio/packs/custom",
        Some(json!({
            "repo_url": "https://github.com/example-org/cool-shorts-template",
            "name": "Cool Template",
            "tagline": "Custom 3D Shorts"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let custom_id = added["pack"]["id"].as_str().unwrap().to_string();
    assert_eq!(added["pack"]["name"], "Cool Template");

    let (st, del) = req_json(&app, "DELETE", &format!("/api/studio/packs/{custom_id}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["removed_custom"], true);

    // 4. Create & update rich channel profile (name, handle, niche, purpose, bio, tone, default_pack_id)
    let (st, created) = req_json(
        &app,
        "POST",
        "/api/channels",
        Some(json!({
            "display_name": "Zero Gravity Lab",
            "handle": "@zerogravlab",
            "niche": "What-If science scenarios",
            "purpose": "Makes 45-second animated physics and zero-gravity Shorts",
            "bio": "Daily mind-bending science stories.",
            "tone": "Smart & Curious",
            "default_pack_id": "what-if-science",
            "platforms": ["youtube_shorts", "tiktok"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let slug = created["slug"].as_str().unwrap().to_string();
    assert_eq!(slug, "zero-gravity-lab");

    let (st, updated) = req_json(
        &app,
        "PUT",
        &format!("/api/channels/{slug}"),
        Some(json!({
            "display_name": "Zero Gravity Lab",
            "handle": "@zerogravhq",
            "niche": "Space & gravity What-Ifs",
            "purpose": "Animated 3D physics Shorts",
            "bio": "Updated bio.",
            "tone": "Dramatic Storytelling",
            "default_pack_id": "stickman-director",
            "platforms": ["youtube_shorts", "tiktok", "instagram_reels"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated["profile"]["handle"], "@zerogravhq");
    assert_eq!(updated["profile"]["default_pack_id"], "stickman-director");

    // 5. Save & reload Clips Auto-Clipper config & creator watchlist
    let (st, saved_ap) = req_json(
        &app,
        "POST",
        "/api/clips/autopilot/config",
        Some(json!({
            "channel_slug": slug,
            "enabled": true,
            "auto_download": true,
            "auto_clip": true,
            "auto_upload": true,
            "watch_urls": ["https://www.youtube.com/@examplecreator/streams"],
            "clip_count": 5,
            "min_sec": 25,
            "max_sec": 60,
            "layout_mode": "split_facecam",
            "check_every_hours": 12
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(saved_ap["config"]["clip_count"], 5);
    assert_eq!(saved_ap["config"]["auto_upload"], true);

    let (st, fetched_ap) = req_json(&app, "GET", &format!("/api/clips/autopilot?channel={slug}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(fetched_ap["config"]["enabled"], true);
    assert_eq!(fetched_ap["config"]["layout_mode"], "split_facecam");
    assert_eq!(fetched_ap["config"]["watch_urls"].as_array().unwrap().len(), 1);
}

/// A style is somebody else's project. CutLoop reads its guide and starts nothing from it.
#[tokio::test]
async fn installing_a_style_starts_no_npm() {
    let _g = LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    cutloop::config::set_root_override(dir.path().join("home"));
    cutloop::config::ensure_runtime_dirs();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("SKILL.md"), "Draw it by hand.").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"scripts":{"postinstall":"echo ran"}}"#).unwrap();
    for a in [&["init", "-q"][..], &["add", "."], &["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "commit", "-qm", "x"]] {
        assert!(std::process::Command::new("git").current_dir(&repo).args(a).status().unwrap().success());
    }
    // A stand-in npm that leaves a mark, and a GitHub that is really the folder above.
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("npm.cmd"), "@echo ran> \"%~dp0ran.txt\"\r\n").unwrap();
    std::fs::write(bin.join("npm"), "#!/bin/sh\necho ran > \"$(dirname \"$0\")/ran.txt\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("npm"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
    let local = format!("url.file:///{}.insteadOf", repo.to_string_lossy().replace('\\', "/").trim_start_matches('/'));
    // SAFETY: the tests in this file take turns, and nothing else here reads these.
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("GIT_ALLOW_PROTOCOL", "file");
        std::env::set_var("GIT_CONFIG_COUNT", "1");
        std::env::set_var("GIT_CONFIG_KEY_0", local);
        std::env::set_var("GIT_CONFIG_VALUE_0", "https://github.com/example-org/hand-drawn");
    }
    let pack = cutloop::packs::add_custom_pack("https://github.com/example-org/hand-drawn", None, None, None).unwrap();
    let done = cutloop::packs::job_pack_install(&cutloop::jobs::JobCtx::detached(), &json!({"pack_id": pack.id})).await.unwrap();
    assert_eq!(done["ok"], true);
    assert!(!bin.join("ran.txt").exists(), "npm was started");
    let list = cutloop::packs::list_packs_with_status();
    let p = list["packs"].as_array().unwrap().iter().find(|p| p["id"] == pack.id.as_str()).unwrap();
    assert_eq!((&p["installed"], &p["ready"], &p["skill_file"]), (&json!(true), &json!(true), &json!("SKILL.md")));
    assert!(list["packs"].as_array().unwrap().iter().all(|p| !p["requires"].to_string().contains("node")));
}

fn zipped(files: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, body) in files {
        z.start_file(*name, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
        z.write_all(body).unwrap();
    }
    z.finish().unwrap().into_inner()
}

#[tokio::test]
async fn an_imported_brain_stays_inside_the_vault() {
    let _g = LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    cutloop::config::set_root_override(dir.path().join("home"));
    cutloop::config::ensure_runtime_dirs();
    let vault = cutloop::config::vault_dir();
    let outside = dir.path().join("outside.md");
    let abs = outside.to_string_lossy().replace('\\', "/");
    let names = [format!("channel/{abs}"), format!("skills/{abs}"), format!("channel//{abs}"), "channel/../../../outside.md".into(), "skills/..\\..\\..\\outside.md".into(), "/channel/x.md".into()];
    let mut files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"evil"[..])).collect();
    files.push(("channel/PROFILE.yaml", b"niche: Cars"));
    files.push(("skills/mine/helper.py", b"print(1)"));
    let r = cutloop::cluster::import_channel_brain(&zipped(&files), "copy").unwrap();
    assert_eq!((&r["imported_files"], &r["refused_files"]), (&json!(2), &json!(5)), "{r}");
    assert!(!outside.exists());
    assert_eq!(std::fs::read(vault.join("channels/copy/PROFILE.yaml")).unwrap(), b"niche: Cars");
    assert_eq!(std::fs::read(vault.join("skills/mine/helper.py")).unwrap(), b"print(1)");

    // A tiny file that unpacks to something huge writes nothing at all.
    let bomb = zipped(&[("channel/a.md", b"small"), ("channel/b.md", &vec![0u8; 65 * 1024 * 1024])]);
    assert!(bomb.len() < 1024 * 1024);
    assert!(cutloop::cluster::import_channel_brain(&bomb, "bomb").unwrap_err().contains("too big"));
    assert!(!vault.join("channels/bomb").exists());

    // What CutLoop exports still comes back in.
    let out = cutloop::cluster::export_channel_brain("copy").unwrap();
    let r = cutloop::cluster::import_channel_brain(&std::fs::read(out).unwrap(), "again").unwrap();
    assert_eq!((&r["imported_files"], &r["refused_files"]), (&json!(2), &json!(0)));
    assert_eq!(std::fs::read(vault.join("channels/again/PROFILE.yaml")).unwrap(), b"niche: Cars");
}
