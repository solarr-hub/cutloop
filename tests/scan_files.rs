//! What a scan makes of real files: sound without a picture, recordings that broke off, pretend
//! downloads that get stopped, and what stays when viewers can't be asked. All media is made here, and
//! a small stand-in plays the downloader, so nothing goes online.

mod common;

use common::{app, body_json, ffmpeg, ffmpeg_available, get, multipart, send, setup};
use cutloop::captions::Word;
use cutloop::jobs::JobCtx;
use cutloop::router::Endpoint;
use cutloop::{calm, db, harvester, jobs, judge, vault};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Plays yt-dlp. What it answers with are files in its own folder: `info.json` about a video,
/// `<name>.json` for the clips of a Twitch name, `video.mp4` to download. With `stuck` there, a
/// download never ends, and a helper it started keeps adding to `alive`.
const STAND_IN: &str = r#"
use std::{env, fs, io::Write, path::{Path, PathBuf}, process::{exit, Command}, thread::sleep, time::Duration};
fn main() {
    let me = env::current_exe().unwrap();
    let dir: PathBuf = me.parent().unwrap().into();
    let a: Vec<String> = env::args().skip(1).collect();
    let has = |x: &str| a.iter().any(|y| y == x);
    let after = |x: &str| a.iter().position(|y| y == x).map(|i| a[i + 1].clone()).unwrap_or_default();
    let show = |p: PathBuf| match fs::read_to_string(p) {
        Ok(t) => print!("{t}"),
        Err(_) => { eprintln!("ERROR: getaddrinfo failed"); exit(1) }
    };
    if has("helper") {
        loop {
            writeln!(fs::OpenOptions::new().create(true).append(true).open(dir.join("alive")).unwrap(), "x").unwrap();
            sleep(Duration::from_millis(20));
        }
    }
    let url = a.last().unwrap().clone();
    if has("--flat-playlist") {
        let name = url.split("twitch.tv/").nth(1).unwrap_or("").split('/').next().unwrap().to_string();
        writeln!(fs::OpenOptions::new().create(true).append(true).open(dir.join("asked")).unwrap(), "{name}").unwrap();
        return show(dir.join(format!("{name}.json")));
    }
    if has("-J") { return show(dir.join("info.json")); }
    if has("--skip-download") { exit(1) }
    if has("--print-to-file") {
        let (at, tsv) = (a.iter().position(|x| x == "--").unwrap(), a[a.iter().position(|x| x == "--print-to-file").unwrap() + 2].clone());
        let mut out = String::new();
        for u in &a[at + 1..] {
            let f = u.rsplit('/').next().unwrap();
            let to = format!("{}-{f}", tsv.trim_end_matches(".tsv"));
            if fs::copy(dir.join(f), &to).is_ok() { out += &format!("{u}\t{to}\n"); }
        }
        return fs::write(tsv, out).unwrap();
    }
    let to = after("-o");
    if dir.join("stuck").exists() {
        let _part = fs::File::create(format!("{to}.part")).unwrap();
        let _other = fs::File::create(Path::new(&to).with_extension("f140.m4a.part")).unwrap();
        println!("[download]  12.0% of 9.00GiB");
        let _ = Command::new(&me).arg("helper").spawn().unwrap().wait();
    }
    fs::write(Path::new(&to).with_extension("f299.mp4.part"), "old").unwrap();
    fs::copy(dir.join("video.mp4"), to).unwrap();
}
"#;

/// The real one, when this computer has it. Only ever used offline.
static REAL: LazyLock<Option<PathBuf>> = LazyLock::new(|| cutloop::installer::find_tool("yt-dlp"));

static STAGE: LazyLock<PathBuf> = LazyLock::new(|| {
    LazyLock::force(&REAL);
    let dir = std::env::temp_dir().join(format!("cutloop-stand-in-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.rs"), STAND_IN).unwrap();
    let rustc = std::env::var_os("CARGO").map(|c| Path::new(&c).with_file_name(if cfg!(windows) { "rustc.exe" } else { "rustc" })).filter(|p| p.is_file()).unwrap_or("rustc".into());
    let bin = dir.join(if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" });
    assert!(std::process::Command::new(rustc).args(["--edition", "2021", "-o"]).arg(&bin).arg(dir.join("main.rs")).status().unwrap().success());
    let path = std::env::join_paths(std::iter::once(dir.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
    // SAFETY: the tests here take turns, and each one starts with this.
    unsafe { std::env::set_var("PATH", path) };
    dir
});

/// Takes a turn, with nothing left of the test before it.
async fn turn() -> Option<(tokio::sync::MutexGuard<'static, ()>, PathBuf)> {
    let one = ONE_AT_A_TIME.lock().await;
    if !ffmpeg_available() {
        eprintln!("SKIPPED: ffmpeg/ffprobe not on PATH");
        return None;
    }
    let home = setup("scan-files", "VIDEO_ENCODER=libx264");
    for f in std::fs::read_dir(&*STAGE).unwrap().flatten().filter(|f| !f.file_name().to_string_lossy().starts_with("yt-dlp")) {
        let _ = std::fs::remove_file(f.path());
    }
    Some((one, home))
}

fn on_stage(name: &str, v: &Value) {
    std::fs::write(STAGE.join(name), v.to_string()).unwrap();
}

/// Noise with a loud burst every 40 seconds.
fn stream(to: &Path, seconds: u32) {
    let (video, sound) = (format!("testsrc2=s=320x180:r=10:d={seconds}"), format!("anoisesrc=d={seconds}:c=pink:a=0.9:seed=7"));
    ffmpeg(&["-f", "lavfi", "-i", &video, "-f", "lavfi", "-i", &sound, "-af", "volume='if(lt(mod(t,40),6),0.9,0.02+0.02*sin(t))':eval=frame", "-c:v", "libx264", "-preset", "ultrafast", "-g", "20", "-c:a", "aac", "-shortest", to.to_str().unwrap()]);
}

async fn scan(vod: &db::VodRecord) -> Result<Value, String> {
    harvester::job_harvest(&JobCtx::detached(), &json!({"vod_id": vod.id, "min_sec": 10, "max_sec": 20, "top_k": 4, "use_transcript": false})).await
}

fn left_in(ch: &str) -> Vec<String> {
    std::fs::read_dir(harvester::vod_dir(ch)).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()
}

#[tokio::test]
async fn files_that_are_no_video_say_so() {
    let Some((_one, home)) = turn().await else { return };
    let at = |n: &str| home.join(n).to_string_lossy().to_string();
    ffmpeg(&["-f", "lavfi", "-i", "color=red:s=64x64:d=1", "-frames:v", "1", &at("red.png")]);
    ffmpeg(&["-f", "lavfi", "-i", "sine=d=20", "-c:a", "aac", &at("talk.m4a")]);
    ffmpeg(&["-i", &at("talk.m4a"), "-i", &at("red.png"), "-map", "0", "-map", "1", "-c", "copy", "-disposition:v:0", "attached_pic", &at("song.m4a")]);
    std::fs::copy(at("red.png"), at("photo.mp4")).unwrap();
    std::fs::write(at("notes.mp4"), "these are notes").unwrap();
    stream(Path::new(&at("whole.mp4")), 20);
    let whole = std::fs::read(at("whole.mp4")).unwrap();
    std::fs::write(at("half.mp4"), &whole[..whole.len() / 2]).unwrap();

    for (file, says) in [("talk.m4a", "only has sound"), ("song.m4a", "only has sound"), ("photo.mp4", "didn't finish copying"), ("notes.mp4", "didn't finish copying"), ("half.mp4", "didn't finish copying")] {
        let vod = harvester::create_vod("odd-files", "", &at(file), file).unwrap();
        let e = scan(&vod).await.unwrap_err();
        assert!(e.contains(says), "{file}: {e}");
        let v = db::get_vod(&vod.id).unwrap();
        assert_eq!((v.status.as_str(), v.signals["error"].as_str()), ("failed", Some(e.as_str())), "{file}");
        assert!(Path::new(&at(file)).is_file() && left_in("odd-files").is_empty(), "{file}: {:?}", left_in("odd-files"));
    }

    // No sound is no reason to stop, but it's said.
    ffmpeg(&["-i", &at("whole.mp4"), "-an", "-c", "copy", &at("silent.mp4")]);
    let r = scan(&harvester::create_vod("odd-files", "", &at("silent.mp4"), "").unwrap()).await.unwrap();
    assert!(r["summary"].as_str().unwrap().contains("no sound"), "{}", r["summary"]);
    let cut = json!({"channel_slug": "odd-files", "source_path": at("silent.mp4"), "cuts": [{"start": 1.0, "end": 4.0}], "vod": {"vod_id": r["vod"]["id"]}});
    let clip = cutloop::learning::job_import_render(&JobCtx::detached(), &cut).await.unwrap();
    assert!(Path::new(clip["clip"]["export_path"].as_str().unwrap()).is_file(), "and it can still be made into a clip");
}

#[tokio::test]
async fn a_recording_that_broke_off_is_fixed_in_a_copy() {
    let Some((_one, home)) = turn().await else { return };
    let mp4 = home.join("rec.mp4");
    stream(&mp4, 120);
    // What a recorder leaves when the PC goes down: no length, and the end missing.
    let out = std::process::Command::new("ffmpeg").args(["-loglevel", "error", "-i", mp4.to_str().unwrap(), "-c", "copy", "-f", "matroska", "pipe:1"]).output().unwrap().stdout;
    let broken = &out[..out.len() * 7 / 10];
    let theirs = home.join("OBS recording.mkv");
    std::fs::write(&theirs, broken).unwrap();
    assert_eq!(cutloop::probes::media_duration(&theirs), 0.0);

    let ch = "broke-off";
    let vod = harvester::create_vod(ch, "", theirs.to_str().unwrap(), "Rec").unwrap();
    let r = scan(&vod).await.unwrap();
    assert!(r["summary"].as_str().unwrap().contains("cut short. I fixed what was there."), "{}", r["summary"]);
    let v = db::get_vod(&vod.id).unwrap();
    assert!((60.0..120.0).contains(&v.duration_sec) && !v.candidates.as_array().unwrap().is_empty(), "{v:?}");
    assert_eq!(std::fs::read(&theirs).unwrap(), broken, "their own file is never touched");
    let copy = PathBuf::from(&v.source_path);
    assert!(copy.parent() == Some(harvester::vod_dir(ch).as_path()) && copy.is_file());
    assert!(left_in(ch).iter().all(|f| !f.contains(".part.")), "{:?}", left_in(ch));

    // One that was uploaded is CutLoop's own copy already, so the broken one goes.
    let vod = harvester::create_vod(ch, "", "", "Up").unwrap();
    let own = harvester::vod_dir(ch).join(format!("{}_up.mkv", vod.id));
    std::fs::write(&own, broken).unwrap();
    db::upsert_vod(&db::VodRecord { source_path: own.to_string_lossy().into(), ..vod.clone() }).unwrap();
    scan(&vod).await.unwrap();
    assert!(!own.exists());
    harvester::delete_vod(&vod.id).unwrap();
    assert!(left_in(ch).iter().all(|f| !f.contains(&vod.id)), "{:?}", left_in(ch));

    // Without sound too, both are said, and a second scan of the fixed copy still says both.
    let silent = home.join("silent.mkv");
    let out = std::process::Command::new("ffmpeg").args(["-loglevel", "error", "-i", mp4.to_str().unwrap(), "-an", "-c", "copy", "-f", "matroska", "pipe:1"]).output().unwrap().stdout;
    std::fs::write(&silent, &out[..out.len() * 7 / 10]).unwrap();
    let vod = harvester::create_vod(ch, "", silent.to_str().unwrap(), "Quiet").unwrap();
    for _ in 0..2 {
        scan(&vod).await.unwrap();
        let note = db::get_vod(&vod.id).unwrap().signals["note"].to_string();
        assert!(note.contains("cut short") && note.contains("no sound"), "{note}");
    }
}

/// Nothing is downloaded: the real yt-dlp picks from lists written here, when it's installed.
#[tokio::test]
async fn the_biggest_version_that_fits_is_downloaded() {
    let _one = ONE_AT_A_TIME.lock().await;
    for f in [harvester::formats(true), harvester::formats(false)] {
        assert_eq!(f[..2], ["-f", "bv*[ext=mp4]+ba[ext=m4a]/b"]);
        assert!(f[2] == "-S" && f[3].starts_with("res:1080"), "{f:?}");
    }
    assert!(harvester::formats(true)[3].contains("hdr:SDR") && harvester::formats(true)[3].contains("vcodec:h264"));
    let Some(bin) = REAL.as_ref() else {
        eprintln!("SKIPPED the rest: no yt-dlp here");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let v = |id: &str, w: u32, h: u32, codec: &str, hdr: &str| json!({"format_id": id, "url": "http://127.0.0.1:9/v", "ext": "mp4", "width": w, "height": h, "fps": 60, "vcodec": codec, "acodec": "none", "dynamic_range": hdr, "protocol": "https"});
    let pick = |list: Vec<Value>, watch: bool| {
        let mut formats = vec![json!({"format_id": "a", "url": "http://127.0.0.1:9/a", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "protocol": "https"})];
        formats.extend(list);
        let p = dir.path().join("info.json");
        std::fs::write(&p, json!({"id": "x", "title": "x", "extractor": "generic", "extractor_key": "Generic", "webpage_url": "http://127.0.0.1:9/", "formats": formats}).to_string()).unwrap();
        let out = std::process::Command::new(bin).args(["--ignore-config", "--simulate", "--print", "format_id"]).args(harvester::formats(watch)).arg("--load-info-json").arg(&p).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let (h264, av1) = ("avc1.64002a", "av01.0.09M.08");
    let wide = || vec![v("w720", 1280, 720, h264, "SDR"), v("w1080", 1920, 1080, h264, "SDR"), v("w1080av1", 1920, 1080, av1, "SDR"), v("w1080hdr", 1920, 1080, av1, "HDR10"), v("w1440", 2560, 1440, av1, "SDR")];
    assert_eq!(pick(wide(), true), "w1080+a");
    assert!(!pick(wide(), false).contains("1440"));
    let tall = || vec![v("t608", 608, 1080, h264, "SDR"), v("t1080", 1080, 1920, h264, "SDR"), v("t1440", 1440, 2560, av1, "SDR")];
    assert_eq!((pick(tall(), true), pick(tall(), false)), ("t1080+a".into(), "t1080+a".into()), "an upright video in full size");
    assert_eq!(pick(vec![v("s720", 720, 720, h264, "SDR"), v("s1080", 1080, 1080, h264, "SDR"), v("s1440", 1440, 1440, h264, "SDR")], true), "s1080+a");
    assert_eq!(pick(vec![v("hdr", 1920, 1080, av1, "HDR10"), v("sdr", 1920, 1080, av1, "SDR")], true), "sdr+a");
}

#[tokio::test]
async fn stopping_a_download_leaves_nothing_behind() {
    let Some((_one, _home)) = turn().await else { return };
    let ch = "stopped";
    on_stage("info.json", &json!({"title": "Long one", "uploader": "x"}));
    std::fs::write(STAGE.join("stuck"), "").unwrap();
    jobs::start_workers();
    let vod = harvester::create_vod(ch, "https://example.com/v/1", "", "").unwrap();
    let job = jobs::enqueue("vod_harvest", ch, "", json!({"vod_id": vod.id})).await.unwrap();
    let alive = || std::fs::metadata(STAGE.join("alive")).map(|m| m.len()).unwrap_or(0);
    for _ in 0..600 {
        if alive() > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(alive() > 0, "the download started: {:?}", db::get_job(&job.id));
    assert_eq!((left_in(ch).len(), db::get_vod(&vod.id).unwrap().status.as_str()), (2, "analyzing"));

    jobs::cancel(&job.id).unwrap();
    for _ in 0..200 {
        if left_in(ch).is_empty() && jobs::busy_workers() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(left_in(ch).is_empty(), "{:?}", left_in(ch));
    let then = alive();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(alive(), then, "the helper it started is still going");
    let v = db::get_vod(&vod.id).unwrap();
    assert_eq!((v.status.as_str(), db::get_job(&job.id).unwrap().status.as_str()), ("failed", "cancelled"));

    // Trying again works, and tidies up what other tries left.
    std::fs::remove_file(STAGE.join("stuck")).unwrap();
    stream(&STAGE.join("video.mp4"), 60);
    scan(&vod).await.unwrap();
    let mut left = left_in(ch);
    left.sort();
    assert_eq!(left, [format!("{}.mp4", vod.id), format!("{}.scan.json", vod.id)]);

    // Closing CutLoop isn't stopping: what's there of a long download stays, for trying again.
    std::fs::write(STAGE.join("stuck"), "").unwrap();
    let _ = std::fs::remove_file(STAGE.join("alive"));
    let vod = harvester::create_vod(ch, "https://example.com/v/3", "", "").unwrap();
    let v = vod.clone();
    let work = tokio::spawn(async move { scan(&v).await });
    for _ in 0..600 {
        if alive() > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    jobs::request_shutdown();
    work.abort();
    assert!(work.await.unwrap_err().is_cancelled());
    assert_eq!(left_in(ch).iter().filter(|f| f.starts_with(&vod.id) && f.ends_with(".part")).count(), 2, "{:?}", left_in(ch));
}

/// The clips of one Twitch name: `(file on the stage, title)`, all from about now.
fn clips_of(name: &str, clips: &[(&str, &str)]) {
    let now = db::now_f64();
    let list: Vec<Value> = clips.iter().map(|(f, t)| json!({"url": format!("https://clips.twitch.tv/{f}"), "title": t, "view_count": 500, "timestamp": now})).collect();
    on_stage(&format!("{name}.json"), &json!({"entries": list}));
}

#[tokio::test]
async fn viewer_clips_stay_when_nobody_could_look() {
    let Some((_one, home)) = turn().await else { return };
    let ch = "two-streamers";
    vault::ensure_channel_vault(ch, ch, "General", "vod_clip", &[], "full_action");
    let named = |name: &str| {
        let mut p = vault::load_channel_profile(ch);
        p["twitch"] = json!(name);
        vault::save_channel_profile(ch, &p).unwrap();
    };
    let make = |who: &str, seed: u32| {
        let f = home.join(format!("{who}.mp4"));
        let sound = format!("anoisesrc=d=180:c=pink:a=0.9:seed={seed}");
        let vol = format!("volume='0.3+0.25*sin(t*{seed})*sin(t*1.7)':eval=frame");
        ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x180:r=10:d=180", "-f", "lavfi", "-i", &sound, "-af", &vol, "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-shortest", f.to_str().unwrap()]);
        ffmpeg(&["-ss", "60", "-t", "20", "-i", f.to_str().unwrap(), "-vn", "-c:a", "aac", STAGE.join(format!("{who}.m4a")).to_str().unwrap()]);
        harvester::create_vod(ch, "", f.to_str().unwrap(), who).unwrap()
    };
    let (anna, ben) = (make("anna", 3), make("ben", 5));
    let from_viewers = |id: &str| {
        let v = db::get_vod(id).unwrap();
        let n = v.candidates.as_array().unwrap().iter().filter(|c| c["reasons"].to_string().contains("clipped this")).count();
        (n, v.signals["twitch"].as_str().unwrap_or("").to_string(), v.signals["viewer_clips"].clone())
    };
    clips_of("anna", &[("anna.m4a", "she fell off")]);
    clips_of("ben", &[("ben.m4a", "he won it")]);

    named("anna");
    scan(&anna).await.unwrap();
    named("ben");
    scan(&ben).await.unwrap();
    let (a, b) = (from_viewers(&anna.id), from_viewers(&ben.id));
    assert_eq!((a.0, a.1.as_str(), b.0, b.1.as_str()), (1, "anna", 1, "ben"), "{a:?} {b:?}");

    // The channel now says ben. Anna's stream is still anna's.
    std::fs::remove_file(STAGE.join("asked")).unwrap();
    scan(&anna).await.unwrap();
    assert_eq!(from_viewers(&anna.id).0, 1);
    assert_eq!(from_viewers(&anna.id).1, "anna");
    assert!(!std::fs::read_to_string(STAGE.join("asked")).unwrap().contains("ben"));

    // Twitch can't be reached: what was found before stays, and it's said that looking failed.
    std::fs::remove_file(STAGE.join("anna.json")).unwrap();
    std::fs::remove_file(STAGE.join("ben.json")).unwrap();
    scan(&anna).await.unwrap();
    let (n, name, note) = from_viewers(&anna.id);
    assert_eq!((n, name.as_str(), &note["clips"]), (1, "anna", &json!(1)));
    assert!(note["error"].is_string(), "{note}");

    // The name was wrong all along, and the right one answers: the wrong streamer's clips go.
    clips_of("carol", &[]);
    named("carol");
    let mut v = db::get_vod(&anna.id).unwrap();
    v.signals["twitch"] = json!("carol");
    db::upsert_vod(&v).unwrap();
    scan(&anna).await.unwrap();
    assert_eq!((from_viewers(&anna.id).0, from_viewers(&anna.id).1.as_str()), (0, "carol"));
}

#[tokio::test]
async fn replays_and_the_title_stay_when_the_video_page_is_gone() {
    let Some((_one, _home)) = turn().await else { return };
    let ch = "gone-page";
    stream(&STAGE.join("video.mp4"), 200);
    let heat: Vec<Value> = (0..20).map(|i| json!({"start_time": i * 10, "end_time": i * 10 + 10, "value": if i == 12 { 1.0 } else { 0.1 }})).collect();
    on_stage("info.json", &json!({"title": "Night one", "uploader": "x", "heatmap": heat}));
    let vod = harvester::create_vod(ch, "https://example.com/v/2", "", "").unwrap();
    scan(&vod).await.unwrap();
    let replayed = || {
        let v = db::get_vod(&vod.id).unwrap();
        (v.signals["has_heatmap"] == true, v.candidates.as_array().unwrap().iter().any(|c| c["reasons"].to_string().contains("replay")))
    };
    assert_eq!(replayed(), (true, true));
    std::fs::remove_file(STAGE.join("info.json")).unwrap();
    scan(&vod).await.unwrap();
    assert_eq!(replayed(), (true, true), "the page can't be read any more");
}

#[tokio::test]
async fn automatic_clips_only_claim_what_is_lined_up() {
    let Some((_one, home)) = turn().await else { return };
    let ch = "auto";
    vault::ensure_channel_vault(ch, ch, "General", "vod_clip", &[], "full_action");
    let src = home.join("auto.mp4");
    stream(&src, 60);
    let mut vod = harvester::create_vod(ch, "", src.to_str().unwrap(), "Ranked with Sam").unwrap();
    vod.candidates = json!([{"index": 0, "start": 0.0, "end": 5.0}, {"index": 1, "start": 40.0, "end": 45.0}]);
    vod.duration_sec = 60.0;
    db::upsert_vod(&vod).unwrap();
    let account = |id: &str, platform: &str, enabled: bool| {
        db::upsert_social_account(&db::SocialAccount { id: id.into(), channel_slug: ch.into(), platform: platform.into(), account_name: format!("My {id}"), credentials_enc: cutloop::auth::encrypt_secret(r#"{"url":"http://127.0.0.1:9/hook"}"#), rate_limit_per_day: 50, enabled, ..Default::default() }).unwrap();
    };
    let run = async || harvester::job_vod_autopilot(&JobCtx::detached(), &json!({"channel_slug": ch, "vod_id": vod.id, "auto_upload": true, "clip_count": 2})).await.unwrap();
    let said = |r: &Value| r["summary"].as_str().unwrap().to_string();

    // Bleeping is wanted and there's no listener here, so nothing may go out by itself.
    account("hook", "webhook", true);
    let r = run().await;
    assert_eq!((&r["uploaded"], &r["queued"]), (&json!(0), &json!(0)));
    assert!(said(&r).starts_with("Made 2 clips. None are lined up to be posted. Swearing may still be heard in this clip"), "{}", said(&r));
    assert!(db::list_scheduled_posts(Some(ch), 50).is_empty());
    assert_eq!(r["clips"][1]["title"], "Ranked with Sam @0:40");

    let mut p = vault::load_channel_profile(ch);
    p["captions"]["censor"] = json!(false);
    vault::save_channel_profile(ch, &p).unwrap();

    // Only reminders: nowhere to post.
    db::delete_social_account("hook");
    account("nudge", "reminder", true);
    let r = run().await;
    assert_eq!(r["uploaded"], 0);
    assert!(said(&r).contains("No account is connected yet"), "{}", said(&r));

    // One that's paused says so, once.
    account("resting", "webhook", false);
    let r = run().await;
    assert_eq!(r["uploaded"], 0);
    assert_eq!(said(&r), "Made 2 clips. None are lined up to be posted. My resting: That account is paused.");

    account("hook", "webhook", true);
    let r = run().await;
    let lined_up = db::list_scheduled_posts(Some(ch), 50).len() as u64;
    assert!(lined_up > 0);
    assert_eq!((r["queued"].as_u64(), r["uploaded"].as_u64()), (Some(lined_up), Some(lined_up)), "{}", said(&r));
}

#[tokio::test]
async fn trying_again_goes_on_with_the_same_stream() {
    let Some((_one, _home)) = turn().await else { return };
    let ch = "again";
    vault::ensure_channel_vault(ch, ch, "General", "vod_clip", &[], "auto");
    let payload = json!({"channel_slug": ch, "url": "https://example.com/v/4", "clip_count": 1, "min_sec": 10, "max_sec": 20});
    let job = db::JobRecord { id: db::new_job_id(), kind: "vod_autopilot".into(), channel_slug: ch.into(), status: "running".into(), payload, ..Default::default() };
    db::queue_job(&job).unwrap();
    // What Retry does: the same job, with what it has written down by now.
    let go = async || harvester::job_vod_autopilot(&JobCtx::new(&job), &db::get_job(&job.id).unwrap().payload).await;
    let streams = || db::list_vods(Some(ch));

    go().await.unwrap_err();
    assert_eq!((streams().len(), streams()[0].status.as_str()), (1, "failed"));
    let first = streams()[0].id.clone();

    on_stage("info.json", &json!({"title": "Night two", "uploader": "x"}));
    stream(&STAGE.join("video.mp4"), 60);
    let r = go().await.unwrap();
    assert_eq!((&r["vod"]["id"], streams().len()), (&json!(first), 1), "not a second copy of it");
    assert!(r["summary"].as_str().unwrap().starts_with("Made 1 clip."), "{}", r["summary"]);

    // It's scanned already, so nothing is asked for again. And no clips at all isn't a success.
    std::fs::remove_file(STAGE.join("info.json")).unwrap();
    std::fs::remove_file(&streams()[0].source_path).unwrap();
    let e = go().await.unwrap_err();
    assert!(e.starts_with("The clip couldn't be made: "), "{e}");
    assert_eq!((streams().len(), streams()[0].status.as_str()), (1, "ready"));

    // A creator's page: once it's known which stream is meant, a failed download doesn't forget it.
    on_stage("dora.json", &json!({"entries": [{"url": "https://example.com/v/5", "title": "Night three", "duration": 60}]}));
    on_stage("info.json", &json!({"title": "Night three", "uploader": "dora"}));
    std::fs::remove_file(STAGE.join("video.mp4")).unwrap();
    let vod = harvester::create_vod(ch, "https://www.twitch.tv/dora", "", "").unwrap();
    scan(&vod).await.unwrap_err();
    let v = db::get_vod(&vod.id).unwrap();
    assert_eq!((v.status.as_str(), v.source_url.as_str(), v.title.as_str()), ("failed", "https://example.com/v/5", "Night three"));
}

/// Game mode: the AI waits, and the wait doesn't use up its time.
#[tokio::test]
async fn the_ai_waits_for_a_game_without_losing_time() {
    use axum::{Json, Router, routing::post};
    let _one = ONE_AT_A_TIME.lock().await;
    setup("scan-files", "");
    let on = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ep = Endpoint { name: "ollama".into(), base_url: format!("http://{}", on.local_addr().unwrap()), api_key: String::new(), model: "m".into() };
    let fake = Router::new().route("/api/chat", post(|| async { Json(json!({"message": {"content": "7"}})) }));
    tokio::spawn(async move { axum::serve(on, fake).await.unwrap() });
    let words: Vec<Word> = (0..90).map(|i| Word { start: i as f64, end: i as f64 + 0.5, text: "word".into() }).collect();
    calm::pretend("osu!");
    let from = std::time::Instant::now();
    let m = judge::marks_within(Duration::from_secs(10), &ep, &words, &[(0.0, 25.0), (30.0, 55.0), (60.0, 85.0)], &[], |_| ()).await.unwrap();
    assert_eq!(m.len(), 3);
    assert!(from.elapsed() > Duration::from_secs(10), "it didn't wait");
}

#[tokio::test]
async fn the_routes_for_the_old_browser_are_gone_and_big_files_say_so() {
    let _one = ONE_AT_A_TIME.lock().await;
    setup("scan-files", "");
    let app = app();
    let w = body_json(send(&app, get("/api/workflows")).await).await;
    assert!(w["chrome_available"].is_null() && w["definitions"].is_array());
    let big = vec![0u8; 65 * 1024 * 1024];
    for uri in ["/api/brains/x/import", "/api/clips/x/voice-critique"] {
        let r = send(&app, multipart(uri, &[], Some(("big.zip", &big)))).await;
        assert_eq!(r.status(), axum::http::StatusCode::BAD_REQUEST, "{uri}");
        assert!(body_json(r).await["error"].as_str().unwrap().contains("too big"), "{uri}");
    }
}
