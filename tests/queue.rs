//! The job queue: who waits for whom, one change per clip, stopping, and what Free up space may delete.
//! Pretend work stands in for the real thing, so nothing is downloaded, installed or rendered.

mod common;

use axum::http::StatusCode;
use common::{app, body_json, get, json_req, send, setup};
use cutloop::jobs::JobCtx;
use cutloop::{config, db, events, harvester, installer, jobs, telemetry};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// The workers live as long as the first test that starts them, so every test shares one runtime.
static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build().unwrap());
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
/// What pretend work is waiting for.
static LET_GO: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
static DROPPED: AtomicUsize = AtomicUsize::new(0);
static STARTED: LazyLock<Mutex<Vec<String>>> = LazyLock::new(Default::default);

struct Work;
impl Drop for Work {
    fn drop(&mut self) {
        DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}

async fn wait_for(name: &str) {
    while !LET_GO.lock().unwrap().contains(name) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn let_go(name: &str) {
    LET_GO.lock().unwrap().insert(name.into());
}

async fn part(name: &'static str) -> Result<String, String> {
    wait_for(name).await;
    if LET_GO.lock().unwrap().contains(&format!("{name} fails")) { Err("no".into()) } else { Ok("in".into()) }
}

/// `hold` waits to be let go, and `parts` installs pretend parts.
fn pretend(ctx: JobCtx, job: db::JobRecord) -> Option<std::pin::Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>> {
    STARTED.lock().unwrap().push(job.id.clone());
    Some(Box::pin(async move {
        let _work = Work;
        if job.payload["panic"] == true {
            panic!("on purpose");
        }
        if let Some(name) = job.payload["hold"].as_str() {
            wait_for(name).await;
        }
        if let Some(parts) = job.payload["parts"].as_array() {
            let order: Vec<&'static str> = installer::COMPONENTS.iter().copied().filter(|c| parts.iter().any(|p| p == c)).collect();
            installer::in_turn(&ctx, &order, |c, _, _| part(c)).await;
        }
        Ok(json!({"summary": "did it"}))
    }))
}

fn run(test: impl Future<Output = ()>) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    setup("queue", "MAX_CONCURRENT_WORKERS=1");
    LET_GO.lock().unwrap().clear();
    RT.block_on(async {
        static START: std::sync::Once = std::sync::Once::new();
        START.call_once(|| {
            jobs::pretend(pretend);
            jobs::start_workers();
        });
        test.await;
        // Nothing may be left for the next test.
        for j in db::unfinished_jobs() {
            let _ = jobs::cancel(&j.id);
        }
        until("everything ended", || jobs::busy_workers() == 0).await;
    });
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never happened: {what}");
}

fn status(id: &str) -> String {
    db::get_job(id).unwrap().status
}

async fn add(kind: &str, clip: &str, payload: Value) -> String {
    jobs::enqueue(kind, "ch", clip, payload).await.unwrap().id
}

/// Long enough for a waiting job to have started if it was going to.
async fn a_moment() {
    tokio::time::sleep(Duration::from_millis(700)).await;
}

fn clip(id: &str, status: &str, version: i64, source: &str, export: &str) -> db::ClipRecord {
    let c = db::ClipRecord {
        id: id.into(),
        channel_slug: "ch".into(),
        pipeline: "vod_clip".into(),
        title: id.into(),
        status: status.into(),
        version,
        source_path: source.into(),
        export_path: export.into(),
        plan: json!({"captions": {}}),
        ..Default::default()
    };
    db::upsert_clip(&c).unwrap()
}

#[test]
fn clips_and_installs_do_not_wait_for_a_scan() {
    run(async {
        let scan = add("vod_harvest", "", json!({"hold": "scan"})).await;
        until("the scan runs", || status(&scan) == "running").await;
        let next_scan = add("vod_autopilot", "", json!({})).await;

        let (a, b) = (add("import_render", "A", json!({"hold": "a"})).await, add("critique", "B", json!({})).await);
        until("a clip is made during the scan", || status(&a) == "running").await;
        let install = add("install_deps", "", json!({"components": ["cloudflared"]})).await;
        let post = add("publish_package", "A", json!({})).await;
        until("installing and posting too", || status(&install) == "done" && status(&post) == "done").await;
        assert_eq!((jobs::busy_workers(), jobs::worker_capacity()), (2, 4));

        assert_eq!(status(&b), "queued", "clips are made one at a time");
        let_go("a");
        until("the next clip gets its turn", || status(&b) == "done").await;
        assert_eq!((status(&a).as_str(), status(&scan).as_str(), status(&next_scan).as_str()), ("done", "running", "queued"));
        let_go("scan");
        until("then the next stream", || status(&next_scan) == "done").await;
    });
}

#[test]
fn a_scan_waits_for_the_essentials_and_not_for_the_ai() {
    run(async {
        let all = json!(["ffmpeg", "whisper", "ollama"]);
        let install = add("install_deps", "", json!({"components": all, "parts": all})).await;
        until("it installs", || status(&install) == "running").await;
        let (scan, make) = (add("vod_harvest", "", json!({})).await, add("import_render", "C", json!({})).await);
        let_go("ffmpeg");
        a_moment().await;
        assert_eq!((status(&scan).as_str(), status(&make).as_str()), ("queued", "queued"), "the listener isn't in yet");
        let_go("whisper");
        until("both start", || status(&scan) == "done" && status(&make) == "done").await;
        assert_eq!(status(&install), "running", "the AI is still on its way");
        // More that's waiting behind the big download doesn't hold up a scan either.
        let more = add("install_deps", "", json!({"components": ["yt_dlp"], "parts": []})).await;
        let scan = add("vod_harvest", "", json!({})).await;
        until("it's scanned", || status(&scan) == "done").await;
        assert_eq!(status(&more), "queued");
        let_go("ollama");
        until("installed", || status(&more) == "done").await;

        // One that didn't make it is nothing to wait for.
        LET_GO.lock().unwrap().clear();
        let_go("ffmpeg fails");
        let install = add("install_deps", "", json!({"components": ["ffmpeg", "models"], "parts": ["ffmpeg", "models"]})).await;
        let scan = add("vod_harvest", "", json!({})).await;
        a_moment().await;
        assert_eq!(status(&scan), "queued");
        let_go("ffmpeg");
        until("it's scanned anyway", || status(&scan) == "done").await;
        assert_eq!(status(&install), "running");
        assert!(!installer::essentials_pending());
    });
}

#[test]
fn a_clip_is_changed_by_one_job_at_a_time() {
    run(async {
        let app = app();
        clip("ONE", "pending", 1, "", "");
        let first = add("manual_edit", "ONE", json!({"hold": "first"})).await;
        assert_eq!(db::clip_job("ONE").unwrap().id, first);
        for kind in ["manual_edit", "critique", "import_render"] {
            assert_eq!(jobs::enqueue(kind, "ch", "ONE", json!({})).await.unwrap_err(), "This clip is already being changed. Try again when that's done.");
        }
        let r = body_json(send(&app, json_req("POST", "/api/clips/ONE/critique", &json!({"verdict": "RE_EDIT", "critique": "too loud"}))).await).await;
        assert_eq!(r["error"], db::CLIP_BUSY, "the page is told the same");
        // 250 jobs that finished later don't hide it.
        for i in 0..250 {
            db::insert_job(&db::JobRecord { id: format!("OLD-{i}"), kind: "manual_edit".into(), clip_id: "ONE".into(), status: "done".into(), ..Default::default() }).unwrap();
        }
        assert_eq!(db::clip_job("ONE").unwrap().id, first);
        // Getting it ready to post isn't a change, and another clip is free.
        add("publish_package", "ONE", json!({})).await;
        add("manual_edit", "OTHER", json!({})).await;
        assert!(jobs::retry("OLD-3").await.is_err(), "trying an old change again counts too");
        let_go("first");
        until("it's free again", || db::clip_job("ONE").is_none()).await;
        jobs::retry("OLD-3").await.unwrap();
        until("and it can be changed", || status("OLD-3") == "done").await;

        // All at once, and only one gets in.
        let tries: Vec<_> = (0..12).map(|_| tokio::spawn(jobs::enqueue("critique", "ch", "ONE", json!({"hold": "many"})))).collect();
        let mut ok = 0;
        for t in tries {
            ok += t.await.unwrap().is_ok() as usize;
        }
        assert_eq!(ok, 1);
        // Jobs without a clip aren't limited.
        add("critique", "", json!({"hold": "many"})).await;
        add("critique", "", json!({})).await;
        assert!(db::clip_job("").is_none());

        // A mistake in the work doesn't lock the clip.
        let_go("many");
        until("free", || db::clip_job("ONE").is_none()).await;
        let bad = add("critique", "ONE", json!({"panic": true})).await;
        until("it failed", || status(&bad) == "failed").await;
        assert!(db::clip_job("ONE").is_none());
    });
}

#[test]
fn a_stopped_job_stays_stopped() {
    run(async {
        let mut heard = events::subscribe();
        let first_scan = harvester::create_vod("ch", "https://example.com/1", "", "New").unwrap();
        let mut scanned = harvester::create_vod("ch", "https://example.com/2", "", "Scanned before").unwrap();
        scanned.status = "analyzing".into();
        scanned.candidates = json!([{"start": 1.0}]);
        db::upsert_vod(&scanned).unwrap();

        let going = add("vod_harvest", "", json!({"hold": "never", "vod_id": scanned.id})).await;
        until("it runs", || status(&going) == "running").await;
        // Next in line, so it's already been handed to the lane.
        let next = add("vod_harvest", "", json!({"vod_id": first_scan.id})).await;
        a_moment().await;
        jobs::cancel(&next).unwrap();
        assert_eq!(status(&next), "cancelled");
        let v = db::get_vod(&first_scan.id).unwrap();
        assert_eq!((v.status.as_str(), v.signals["error"].as_str()), ("failed", Some("You stopped this before it finished.")));

        let dropped = DROPPED.load(Ordering::SeqCst);
        jobs::cancel(&going).unwrap();
        assert_eq!(status(&going), "cancelled", "right away");
        until("its work was let go", || DROPPED.load(Ordering::SeqCst) == dropped + 1).await;
        until("the stream keeps the picks it had", || db::get_vod(&scanned.id).unwrap().status == "ready").await;
        assert!(!db::finish_job(&going, "done", "", "late", &json!({}), ""), "work that ends late changes nothing");
        db::update_job_progress(&going, 50.0, "late");
        let j = db::get_job(&going).unwrap();
        assert_eq!((j.status.as_str(), j.progress_text.as_str()), ("cancelled", "Stopped"));
        assert_eq!(jobs::cancel(&going).unwrap_err(), "That's already finished.");
        assert!(jobs::cancel("nothing").is_err());

        // Its place in the lane is free, and the stopped one in line never ran.
        let after = add("vod_harvest", "", json!({})).await;
        until("the next one runs", || status(&after) == "done").await;
        assert_eq!(status(&next), "cancelled");
        assert!(!STARTED.lock().unwrap().contains(&next));
        let mut told = Vec::new();
        while let Ok(e) = heard.try_recv() {
            if e.kind == "job" && e.data["status"] == "cancelled" {
                told.push(e.data["job_id"].as_str().unwrap().to_string());
            }
        }
        assert_eq!(told, [next.clone(), going]);

        // It can be tried again, and is tidied up like any other finished job.
        jobs::retry(&next).await.unwrap();
        until("tried again", || status(&next) == "done").await;
        let old = add("vod_harvest", "", json!({"hold": "never"})).await;
        jobs::cancel(&old).unwrap();
        db::prune_jobs(-1.0);
        assert!(db::get_job(&old).is_none());
    });
}

#[test]
fn a_job_that_is_in_line_twice_runs_once() {
    run(async {
        let scan = add("vod_harvest", "", json!({"hold": "never"})).await;
        until("it runs", || status(&scan) == "running").await;
        // With more than one worker, its second turn can come while the first is going on.
        jobs::execute(db::get_job(&scan).unwrap()).await;
        assert_eq!((status(&scan).as_str(), jobs::busy_workers()), ("running", 1));
        let dropped = DROPPED.load(Ordering::SeqCst);
        jobs::cancel(&scan).unwrap();
        until("it can still be stopped", || DROPPED.load(Ordering::SeqCst) == dropped + 1).await;
    });
}

#[test]
fn a_new_version_does_not_bring_back_a_thrown_away_clip() {
    run(async {
        clip("GONE", "trashed", 1, "", "");
        assert_eq!(clip("GONE", "pending", 2, "", "").status, "trashed", "the one who saved it is told");
        let c = db::get_clip("GONE").unwrap();
        assert_eq!((c.status.as_str(), c.version), ("trashed", 2));
        clip("GONE", "pending", 2, "", "");
        assert_eq!(db::get_clip("GONE").unwrap().status, "pending", "somebody took it back on purpose");
        clip("GONE", "approved", 3, "", "");
        assert_eq!(db::get_clip("GONE").unwrap().status, "approved");
    });
}

#[test]
fn a_second_install_adds_only_what_is_missing() {
    run(async {
        let app = app();
        // The workers are busy with something else, so these stay in line.
        let other = add("install_deps", "", json!({"components": ["obsidian"], "hold": "obsidian"})).await;
        until("busy", || status(&other) == "running").await;
        let ask = async |v: Value| {
            let r = send(&app, json_req("POST", "/api/setup/install", &v)).await;
            (r.status(), body_json(r).await)
        };
        let (st, video) = ask(json!({"components": ["ffmpeg"]})).await;
        assert_eq!(st, StatusCode::ACCEPTED);
        let (_, links) = ask(json!({"components": ["yt_dlp"]})).await;
        assert_ne!(links["job"]["id"], video["job"]["id"], "the second button does something");
        let (st, again) = ask(json!({"components": ["yt_dlp"]})).await;
        assert_eq!((st, &again["already_running"], &again["job"]["id"], &again["jobs"]), (StatusCode::OK, &json!(true), &links["job"]["id"], &json!([links["job"]["id"]])));

        let (_, all) = ask(json!({})).await;
        let left: Vec<&str> = all["job"]["payload"]["components"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
        assert!(!left.contains(&"ffmpeg") && !left.contains(&"yt_dlp") && left.contains(&"ollama") && left.contains(&"models"), "{left:?}");
        assert_eq!(all["jobs"], json!([video["job"]["id"], links["job"]["id"], all["job"]["id"]]), "everything to wait for, the last one last");
        assert_eq!(ask(json!({})).await.1["already_running"], true);
        assert_eq!(ask(json!({"components": ["models"], "editor_model": "qwen3:14b"})).await.0, StatusCode::ACCEPTED, "that's another model");

        // Pressed twice at the same moment.
        let twice = json!({"components": ["cloudflared"]});
        let (a, b) = tokio::join!(ask(twice.clone()), ask(twice));
        assert_eq!(a.1["job"]["id"], b.1["job"]["id"]);
    });
}

fn file(p: PathBuf) -> String {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, "video").unwrap();
    p.to_string_lossy().into()
}

#[test]
fn free_up_space_takes_only_what_nobody_can_see() {
    run(async {
        let app = app();
        let (out, ups) = (config::exports_dir().join("ch"), config::uploads_dir());
        let (raw, elsewhere) = (|n: &str| file(ups.join(n)), config::data_dir().join("not-ours.mp4"));
        // Every version of a clip has its own file.
        let make = |id: &str, status: &str, versions: i64, source: &str| -> Vec<String> {
            (1..=versions)
                .map(|v| {
                    let f = file(out.join(format!("{id}_v{v}.mp4")));
                    let mut c = clip(id, "pending", v, source, &f);
                    db::record_version(&c, "", "").unwrap();
                    if v == versions {
                        c.status = status.into();
                        db::upsert_clip(&c).unwrap();
                    }
                    f
                })
                .collect()
        };
        let (shared, lonely, busy, theirs, own) = (raw("shared.mp4"), raw("lonely.mp4"), raw("busy.mp4"), raw("theirs.mp4"), raw("own.mp4"));
        let good = make("GOOD", "approved", 2, &own);
        let open = make("OPEN", "pending", 2, &shared);
        let gone = make("BIN", "trashed", 2, &shared);
        make("BIN2", "trashed", 1, &lonely);
        let going = make("BUSY", "trashed", 1, &busy);
        make("BIN3", "trashed", 1, &theirs);
        // The stream of a thrown-away clip, with 201 newer ones in another channel.
        let mut stream = harvester::create_vod("quiet", "", &theirs, "Still wanted").unwrap();
        stream.created_at = 1000.0;
        db::delete_vod(&stream.id).unwrap();
        db::upsert_vod(&stream).unwrap();
        for i in 0..201 {
            db::upsert_vod(&db::VodRecord { id: format!("NEW-{i}"), channel_slug: "loud".into(), source_url: format!("https://example.com/{i}"), ..Default::default() }).unwrap();
        }
        assert_eq!(db::list_vods(Some("quiet")).len(), 1, "a loud channel doesn't push out a quiet one");
        assert_eq!((db::list_vods(Some("loud")).len(), db::stream_urls("loud").len()), (200, 201));
        let space = body_json(send(&app, get("/api/wall/space")).await).await;
        assert!(space["streams"].as_array().unwrap().iter().any(|s| s["id"] == stream.id.as_str()), "it can still be found and deleted");
        // One that's outside CutLoop's folders.
        let not_ours = file(elsewhere);
        db::record_version(&clip("OUT", "trashed", 1, "", &not_ours), "", "").unwrap();
        // One that's being changed right now.
        add("critique", "BUSY", json!({"hold": "busy"})).await;

        // Back to version 1 of a finished clip, and then finished again.
        let r = send(&app, json_req("POST", "/api/clips/GOOD/restore", &json!({"version": 1}))).await;
        assert_eq!(r.status(), StatusCode::OK);
        let mut back = db::get_clip("GOOD").unwrap();
        back.status = "approved".into();
        db::upsert_clip(&back).unwrap();

        let v = body_json(send(&app, json_req("POST", "/api/wall/space", &json!({}))).await).await;
        assert!(v["freed"].as_u64().unwrap() > 0);
        let there = |p: &String| Path::new(p).is_file();
        assert_eq!(std::fs::read_to_string(&back.export_path).unwrap(), "video", "the version that was brought back plays");
        assert_eq!(good.iter().map(there).collect::<Vec<_>>(), [false, false], "older versions of a finished clip go");
        assert_eq!(open.iter().map(there).collect::<Vec<_>>(), [true, true], "both are there to compare");
        assert_eq!(gone.iter().map(there).collect::<Vec<_>>(), [false, false]);
        assert!(there(&own) && there(&shared), "a clip still uses it");
        assert!(there(&theirs), "a stream still uses it");
        assert!(!there(&lonely), "nothing uses it");
        assert!(going.iter().all(there) && there(&busy), "it's being changed");
        assert!(there(&not_ours));
        assert!(telemetry::cleanup_candidates().is_empty());
    });
}

#[test]
fn deleting_a_stream_takes_only_its_own_files() {
    run(async {
        let dir = harvester::vod_dir("bin");
        let made = |title: &str| {
            let mut v = harvester::create_vod("bin", "https://example.com/x", "", title).unwrap();
            v.source_path = file(dir.join(format!("{}.mp4", v.id)));
            db::upsert_vod(&v).unwrap();
            let own: Vec<String> = [format!("{}.scan.json", v.id), format!("{}.mp4.part", v.id), format!(".{}.mp4.transcript.json", v.id), format!("frames/{}/1.jpg", v.id)].iter().map(|n| file(dir.join(n))).chain([v.source_path.clone()]).collect();
            (v, own)
        };
        let ((a, mine), (b, theirs)) = (made("A"), made("B"));
        add("vod_harvest", "", json!({"hold": "scan"})).await;
        let scan = add("vod_harvest", "", json!({"vod_id": a.id})).await;
        assert!(harvester::delete_vod(&a.id).is_err(), "it's in line to be scanned");
        jobs::cancel(&scan).unwrap();
        harvester::delete_vod(&a.id).unwrap();
        assert!(mine.iter().all(|f| !Path::new(f).exists()), "{mine:?}");
        assert!(theirs.iter().all(|f| Path::new(f).is_file()), "the other stream is whole");
        assert!(db::get_vod(&a.id).is_none() && db::get_vod(&b.id).is_some());
    });
}
