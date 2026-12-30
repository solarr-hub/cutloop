//! The setup, numbers, notes and web address pages, with stand-ins for Cloudflare's program.

mod common;

use axum::http::StatusCode;
use common::{app, body_json, get, json_req, send, setup};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

async fn ask(app: &axum::Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let r = send(app, if method == "GET" { get(path) } else { json_req(method, path, &body) }).await;
    (r.status(), body_json(r).await)
}

const ID: &str = "6ff42ae2-765d-4adf-8112-31c55c1551ef";

/// Acts like cloudflared for the few commands we use, and writes down what it was asked.
/// An address with "taken" in it is refused, and one with "other" lands on the wrong domain.
fn cloudflared(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir.join("cf")).unwrap();
    if cfg!(windows) {
        let p = dir.join("cloudflared.cmd");
        std::fs::write(&p, format!(r#"@echo off
echo %* TOKEN=%TUNNEL_TOKEN%>> "%~dp0asked.txt"
if "%2"=="login" (
  echo Please open the following URL and log in with your Cloudflare account: 1>&2
  echo https://dash.cloudflare.com/argotunnel?aud=^&callback=x 1>&2
  ping -n 2 127.0.0.1 >nul
  echo cert> "%~dp0cf\cert.pem"
  exit /b 0
)
if "%4"=="create" (
  echo {{}}> "%~8"
  echo {{"id":"{ID}"}}
  exit /b 0
)
if "%4"=="route" (
  if "%7"=="taken.mine.com" goto taken
  if "%7"=="clips.other.com" (
    echo Added CNAME %7.mine.com which will route to this tunnel 1>&2
    exit /b 0
  )
  echo Added CNAME %7 which will route to this tunnel 1>&2
  exit /b 0
)
echo INF Registered tunnel connection connIndex=0 1>&2
ping -n 20 127.0.0.1 >nul
exit /b 0
:taken
echo An A, AAAA, or CNAME record with that host already exists. 1>&2
exit /b 1
"#).replace('\n', "\r\n")).unwrap();
        p
    } else {
        let p = dir.join("cloudflared");
        std::fs::write(&p, format!(r#"#!/bin/sh
d=$(dirname "$0")
echo "$* TOKEN=$TUNNEL_TOKEN" >> "$d/asked.txt"
if [ "$2" = login ]; then
  echo 'https://dash.cloudflare.com/argotunnel?aud=&callback=x' >&2; sleep 1; echo cert > "$d/cf/cert.pem"; exit 0
fi
if [ "$4" = create ]; then echo '{{}}' > "$8"; echo '{{"id":"{ID}"}}'; exit 0; fi
if [ "$4" = route ]; then
  case "$7" in
    *taken*) echo "record with that host already exists" >&2; exit 1;;
    *other*) echo "Added CNAME $7.mine.com which will route to this tunnel" >&2; exit 0;;
  esac
  echo "Added CNAME $7 which will route to this tunnel" >&2; exit 0
fi
echo "INF Registered tunnel connection connIndex=0" >&2
exec sleep 20
"#)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }
}

async fn until(app: &axum::Router, what: &str, want: Value) -> Value {
    for _ in 0..80 {
        let (_, v) = ask(app, "GET", "/api/domain", json!({})).await;
        if v[what] == want {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{what} never became {want}");
}

/// People paste this one straight from the web, where a byte order mark at the start breaks it.
#[test]
fn the_windows_installer_can_be_pasted() {
    let text = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install.ps1")).unwrap();
    assert!(text.starts_with(b"# Install CutLoop") && text.is_ascii());
}

/// An install that was already running can cover part of what's asked for, and a second one does the
/// rest. The page isn't ready until both are. Needs Node, which the test machines have.
#[test]
fn the_page_follows_every_install() {
    let js = include_str!("../assets/web/hub.js").replace("\r\n", "\n");
    let from = js.find("  async function install(").unwrap();
    let install = &js[from..from + js[from..].find("\n  }\n").unwrap() + 4];
    let test = r#"
const esc = String, linked = String, gone = "gone", setTimeout = (f) => queueMicrotask(f);
async function run(reply, jobs, running) {
  const seen = [], left = structuredClone(jobs), box = {};
  const api = async (path) => {
    if (path === "/api/setup/install") return reply;
    const id = path.split("/").pop(); seen.push(id);
    if (left[id][0] === gone) { left[id].shift(); throw new Error(gone); }
    return { job: left[id].length > 1 ? left[id].shift() : left[id][0] };
  };
  INSTALL
  let ok = null; await install(["yt_dlp", "whisper"], box, (x) => { ok = x; }, running);
  return JSON.stringify([ok, seen, /didn't install/.test(box.innerHTML) && /Video engine, Listener/.test(box.innerHTML)]);
}
const busy = { status: "running", progress_pct: 5 }, done = { status: "done", result: {} }, part = { status: "done", result: { failed: [{ id: "ffmpeg", name: "Video engine", error: "no room" }, { id: "whisper", name: "Listener", error: "no room" }] } };
const say = async (...a) => console.log(await run(...a));
(async () => {
  await say({ job: { id: "a" } }, { a: [busy, done] });
  await say({ job: { id: "b" }, jobs: ["a", "b"] }, { a: [done], b: [busy, done] });
  await say({ job: { id: "b" }, jobs: ["a", "b"] }, { a: [done], b: [part] });
  await say({ job: { id: "b" }, jobs: ["a", "b"] }, { a: [done], b: [{ status: "failed", error: "x" }] });
  // CutLoop was away for a moment, and an install that was running before the page was opened.
  await say({ job: { id: "a" } }, { a: [busy, gone, busy, done] });
  await say(null, { a: [busy, done] }, ["a"]);
})();
"#;
    let Ok(out) = std::process::Command::new("node").args(["-e", &test.replace("INSTALL", install)]).output() else {
        eprintln!("skipped: there's no Node here");
        return;
    };
    let said = String::from_utf8_lossy(&out.stdout);
    let want = [r#"[true,["a","a"],false]"#, r#"[true,["a","b","b"],false]"#, r#"[false,["a","b"],true]"#, r#"[false,["a","b"],false]"#, r#"[true,["a","a","a","a"],false]"#, r#"[true,["a","a"],false]"#];
    assert_eq!(said.lines().collect::<Vec<_>>(), want, "{}", String::from_utf8_lossy(&out.stderr));
}

/// An AI that starts unticked is an extra: a computer with everything else is ready.
#[test]
fn only_what_is_really_needed_counts_as_missing() {
    let js = std::fs::read_to_string("assets/web/hub.js").unwrap();
    let wants = js.lines().find(|l| l.trim_start().starts_with("const wants = ")).unwrap();
    let test = wants.to_string() + r#"
const ask = (needs, on) => wants({ tools: needs.map((need) => ({ need })), ai: { on } });
console.log(JSON.stringify([ask([], true), ask(["extra"], true), ask(["ai", "extra"], false), ask(["ai"], true), ask(["must", "ai"], false)]));
"#;
    let Ok(out) = std::process::Command::new("node").args(["-e", &test]).output() else {
        eprintln!("skipped: no Node");
        return;
    };
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[false,false,false,true,true]", "{}", String::from_utf8_lossy(&out.stderr));
}

/// Before there's a channel, the Clips page sends people to /start. The set-up page must not point them
/// there and back.
#[test]
fn setting_up_first_leads_on_to_the_channel() {
    let js = std::fs::read_to_string("assets/web/hub.js").unwrap();
    let onward = js.lines().find(|l| l.trim_start().starts_with("const onward = ")).unwrap();
    let test = onward.to_string() + "console.log(onward({ done: false })[0], onward({ done: true })[0]);";
    let Ok(out) = std::process::Command::new("node").args(["-e", &test]).output() else {
        eprintln!("skipped: no Node");
        return;
    };
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "/start /", "{}", String::from_utf8_lossy(&out.stderr));
    assert!(js.contains(r#"id="toclips" href="${to}""#));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_whole_trip() {
    let bin = std::env::temp_dir().join(format!("cutloop-hub-{}", std::process::id()));
    let exe = cloudflared(&bin);
    let env = format!("CLOUDFLARED_EXECUTABLE={}\nCLOUDFLARED_HOME={}\n", exe.display(), bin.join("cf").display());
    setup("hub", &env);
    cutloop::library::install();
    let app = app();

    // Every page opens without a session, but holds nothing private, and allows no inline script.
    for p in ["/start", "/numbers", "/notes", "/address"] {
        let r = send(&app, get(p)).await;
        assert_eq!(r.status(), StatusCode::OK, "{p}");
        assert!(r.headers()["content-security-policy"].to_str().unwrap().contains("script-src 'self'"), "{p}");
    }

    // ---- setup
    let (_, s) = ask(&app, "GET", "/api/start", json!({})).await;
    assert!(s["niches"].as_array().unwrap().len() >= 20 && s["languages"].as_array().unwrap().len() > 5);
    // Somebody with their own AI can add this one, but it isn't ticked for them.
    let provider = |p: &str| cutloop::config::save_env_updates(&std::collections::HashMap::from([("EDITOR_PROVIDER".to_string(), p.to_string())])).unwrap();
    provider("anthropic");
    let (_, s) = ask(&app, "GET", "/api/start", json!({})).await;
    assert!(s["ai"]["on"] == false && s["ai"]["why"].as_str().unwrap().contains("stays in charge"), "{}", s["ai"]);
    provider("ollama");

    // Somebody who already has a channel gets one with a name, and nothing made up around it. The
    // set-up page asks for the same list as before, and makes no channel.
    let names = async || { let (_, w) = ask(&app, "GET", "/api/wall", json!({})).await; (w["first_time"].clone(), w["channels"].clone()) };
    assert_eq!(names().await, (json!(true), json!([])));
    assert_eq!(send(&app, get("/start?setup=1")).await.status(), StatusCode::OK);
    assert_eq!(ask(&app, "GET", "/api/start", json!({})).await.1["done"], false);
    assert_eq!(names().await, (json!(true), json!([])));
    let (st, p) = ask(&app, "POST", "/api/start", json!({"have": true, "name": " "})).await;
    assert_eq!((st, &p["plan"]["name"], &p["plan"]["niche"]), (StatusCode::OK, &json!("My clips"), &json!("Stream clips")), "{p}");
    assert_eq!(names().await, (json!(false), json!([{"slug": "my-clips", "name": "My clips"}])));
    assert!(!cutloop::vault::channel_dir("my-clips").join("Your plan.md").exists());
    let prof = cutloop::vault::load_channel_profile("my-clips");
    assert_eq!((&prof["pipeline"], prof["plan"].is_null()), (&json!("vod_clip"), true), "{prof}");
    // Another one without a name can be told apart from the first.
    let (_, p) = ask(&app, "POST", "/api/start", json!({"have": true})).await;
    assert_eq!((&p["plan"]["name"], &p["plan"]["slug"]), (&json!("My clips 2"), &json!("my-clips-2")), "{p}");
    // What's still missing is offered afterwards too.
    let (_, s) = ask(&app, "GET", "/api/start", json!({})).await;
    assert!(s["done"] == true && s["tools"].is_array() && s["ai"]["why"].is_string());
    let (st, p) = ask(&app, "POST", "/api/start", json!({"niche": "Cars", "platforms": [], "language": "en", "time": "little", "name": "Loud Garage"})).await;
    assert_eq!(st, StatusCode::OK, "{p}");
    let slug = p["plan"]["slug"].as_str().unwrap().to_string();
    assert!(p["plan"]["ideas"].as_array().unwrap().len() >= 5);
    let (_, l) = ask(&app, "GET", "/api/library", json!({})).await;
    assert!(l["notes"].as_array().unwrap().iter().any(|n| n["path"] == format!("channels/{slug}/Your plan.md")), "the plan should be a note");

    // ---- notes
    let (_, n) = ask(&app, "GET", "/api/library/note?path=Library/Start%20here.md", json!({})).await;
    assert!(n["body"].as_str().unwrap().contains("CutLoop"));
    for bad in ["../.env", "Library/../../.env", "/etc/passwd", "C:/Windows/win.ini"] {
        let (st, _) = ask(&app, "GET", &format!("/api/library/note?path={bad}"), json!({})).await;
        assert!(st.is_client_error(), "{bad}");
        let (st, _) = ask(&app, "PUT", "/api/library/note", json!({"path": bad, "body": "x"})).await;
        assert!(st.is_client_error(), "{bad}");
    }

    // ---- numbers
    let (_, v) = ask(&app, "GET", "/api/stats", json!({})).await;
    assert_eq!(v["total"]["channels"], 0);
    let (st, e) = ask(&app, "POST", "/api/stats", json!({"link": "https://instagram.com/me"})).await;
    assert!(st.is_client_error() && e["error"].as_str().unwrap().contains("Posted"), "{e}");
    let now = cutloop::db::now_f64();
    let t = |id: &str, mine| cutloop::stats::Tracked { id: id.into(), slug: slug.clone(), platform: "youtube".into(), url: "https://www.youtube.com/@x".into(), name: id.into(), list: id.into(), mine, checked: now, ..Default::default() };
    let rows: Vec<_> = (0..30).map(|i| cutloop::stats::Row { id: format!("v{i}"), title: format!("Car {i}"), url: "https://www.youtube.com/watch?v=v".into(), seconds: 30.0, posted: now - (3.0 + i as f64) * 86400.0, exact: true, views: if i == 4 { 5000 } else { 500 + i } }).collect();
    for (id, mine) in [("Me", true), ("Them", false)] {
        cutloop::db::save_tracked(&t(id, mine)).unwrap();
        cutloop::db::save_tracked_rows(id, &rows, now).unwrap();
        cutloop::db::keep_day(id, "2026-01-01").unwrap();
    }
    // A rough date never replaces an exact one, but views still move.
    let rough = cutloop::stats::Row { posted: 5.0, exact: false, views: 900, ..rows[0].clone() };
    cutloop::db::save_tracked_rows("Me", &[rough], now).unwrap();
    let got = cutloop::db::tracked_rows("Me").into_iter().find(|r| r.id == "v0").unwrap();
    assert!(got.exact && got.posted > 1000.0 && got.views == 900);

    let (_, v) = ask(&app, "GET", &format!("/api/stats?channel={slug}"), json!({})).await;
    assert_eq!((v["total"]["channels"].as_i64(), v["total"]["videos"].as_i64()), (Some(1), Some(30)), "someone else's channel stays out of the totals");
    assert_eq!(v["channels"].as_array().unwrap().len(), 2);
    let todo = v["todo"].to_string();
    assert!(todo.contains("Car 4") && !todo.contains("Them"), "{todo}");

    // Counts from three weeks ago say so, and don't tell somebody who posts every day to post.
    let day = 86400.0;
    cutloop::db::save_tracked(&cutloop::stats::Tracked { read: now - 21.0 * day, checked: now - 60.0, error: "I couldn't get online.".into(), ..t("Old", true) }).unwrap();
    let rows: Vec<_> = (0..12).map(|i| cutloop::stats::Row { id: format!("o{i}"), title: format!("Old {i}"), seconds: 30.0, posted: now - (22.0 + i as f64) * day, exact: true, views: 500, ..Default::default() }).collect();
    cutloop::db::save_tracked_rows("Old", &rows, now - 21.0 * day).unwrap();
    let (_, v) = ask(&app, "GET", &format!("/api/stats?channel={slug}"), json!({})).await;
    let c = v["channels"].as_array().unwrap().iter().find(|c| c["id"] == "Old").unwrap();
    assert_eq!((c["old"].as_bool(), c["when"].as_str(), c["month"].as_i64()), (Some(true), Some("21 days ago"), Some(12)), "{c}");
    assert_eq!(v["total"]["old"], true);
    assert!(!v["todo"].to_string().contains("Post something on Old"), "{}", v["todo"]);
    let words = cutloop::terminal::status(&v);
    assert!(words.contains("Last read 21 days ago") && words.contains("I couldn't get online."), "{words}");
    cutloop::db::save_tracked(&cutloop::stats::Tracked { read: now - day, checked: now - day, ..t("Waiting", false) }).unwrap();
    let due: Vec<_> = cutloop::stats::due().into_iter().map(|t| t.id).collect();
    assert_eq!(due, ["Waiting", "Old"], "a failed read gets another go, after the ones that waited longer");
    cutloop::db::drop_tracked("Old");
    cutloop::db::drop_tracked("Waiting");

    // The terminal and the web page look a niche up the same way.
    let cars = cutloop::study::search_for("cars");
    assert!(cars.0 == "Cars" && cars.1.contains("engineering"), "{cars:?}");
    assert_eq!(cutloop::study::search_for("chess traps"), ("chess traps".into(), "chess traps".into()));

    // Saying something is kept, even with no AI to answer.
    let (st, a) = ask(&app, "POST", "/api/stats/tell", json!({"text": "the turbo\nvideos feel slow", "channel": slug})).await;
    assert_eq!(st, StatusCode::OK, "{a}");
    assert!(a["answer"].as_str().unwrap().starts_with("Saved"), "{a}");
    assert!(cutloop::stats::said(&slug, 5).contains("the turbo videos feel slow"));
    let (_, v) = ask(&app, "GET", &format!("/api/stats?channel={slug}"), json!({})).await;
    assert_eq!(v["talk"].as_array().unwrap().len(), 2);
    assert_eq!(ask(&app, "DELETE", "/api/stats/Them", json!({})).await.0, StatusCode::OK);
    assert!(cutloop::db::tracked_rows("Them").is_empty() && !cutloop::db::tracked_rows("Me").is_empty());

    // ---- web address: nothing goes online without a password
    let token = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(json!({"a": "x".repeat(32), "t": ID, "s": "y".repeat(40)}).to_string())
    };
    for (path, body) in [("/api/domain", json!({"host": "clips.mine.com"})), ("/api/domain", json!({"host": "clips.mine.com", "token": token})), ("/api/domain/quick", json!({}))] {
        let (st, e) = ask(&app, "POST", path, body).await;
        assert!(st.is_client_error() && e["error"].as_str().unwrap().contains("password"), "{path} {e}");
    }
    assert!(!bin.join("asked.txt").exists(), "cloudflared ran before there was a password");

    let r = send(&app, json_req("POST", "/api/auth/set-password", &json!({"password": "long enough one"}))).await;
    let cookie = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert_eq!(ask(&app, "GET", "/api/domain", json!({})).await.0, StatusCode::UNAUTHORIZED, "now it's locked");
    let app = app.layer(axum::middleware::from_fn(move |mut q: axum::extract::Request, n: axum::middleware::Next| {
        let c = cookie.clone();
        async move {
            q.headers_mut().insert("cookie", c.parse().unwrap());
            n.run(q).await
        }
    }));

    let (st, e) = ask(&app, "POST", "/api/domain", json!({"host": "clips.mine.com"})).await;
    assert!(st.is_client_error() && e["error"].as_str().unwrap().contains("Log in"), "{e}");
    let (st, d) = ask(&app, "POST", "/api/domain/login", json!({})).await;
    assert_eq!(st, StatusCode::OK, "{d}");
    assert!(d["link"].as_str().unwrap().starts_with("https://dash.cloudflare.com/argotunnel?"));
    until(&app, "logged_in", json!(true)).await;

    let (_, e) = ask(&app, "POST", "/api/domain", json!({"host": "taken.mine.com"})).await;
    assert!(e["error"].as_str().unwrap().contains("already used"), "{e}");
    let (_, e) = ask(&app, "POST", "/api/domain", json!({"host": "clips.other.com"})).await;
    assert!(e["error"].as_str().unwrap().contains("isn't on the domain"), "{e}");
    let (st, d) = ask(&app, "POST", "/api/domain", json!({"host": "https://Clips.Mine.com/"})).await;
    assert_eq!(st, StatusCode::OK, "{d}");
    let v = until(&app, "ready", json!(true)).await;
    assert_eq!((v["url"].as_str(), v["stays_on"].as_bool()), (Some("https://clips.mine.com"), Some(true)));
    let conf = std::fs::read_to_string(cutloop::domain::config_file()).unwrap();
    assert!(conf.contains("clips.mine.com") && conf.contains(ID) && conf.contains("http_status:404"), "{conf}");
    let asked = std::fs::read_to_string(bin.join("asked.txt")).unwrap();
    assert_eq!(asked.matches(" create ").count(), 1, "one tunnel, however many tries:\n{asked}");
    assert!(!asked.contains("overwrite"), "never take over an address in use");

    // CutLoop starts again on another port. The old one may be somebody else's by now.
    cutloop::remote::stop_tunnel();
    cutloop::remote::set_port(8437);
    cutloop::domain::tick();
    assert!(cutloop::remote::is_running(), "it comes back by itself");
    let conf = std::fs::read_to_string(cutloop::domain::config_file()).unwrap();
    assert!(conf.contains("http://127.0.0.1:8437") && conf.contains("clips.mine.com") && conf.contains(ID), "{conf}");

    // Stop Tunnel in the Studio is an off switch too, so it doesn't come back.
    assert_eq!(ask(&app, "POST", "/api/remote/stop", json!({})).await.0, StatusCode::OK);
    cutloop::domain::tick();
    let (_, v) = ask(&app, "GET", "/api/domain", json!({})).await;
    assert_eq!((v["on"].as_bool(), v["stays_on"].as_bool()), (Some(false), Some(false)), "{v}");
    let (st, d) = ask(&app, "POST", "/api/domain", json!({"host": "clips.mine.com"})).await;
    assert_eq!(st, StatusCode::OK, "{d}");

    let (_, v) = ask(&app, "POST", "/api/domain/off", json!({})).await;
    assert_eq!((v["on"].as_bool(), v["stays_on"].as_bool()), (Some(false), Some(false)));

    // A tunnel code goes in through the environment, never where other programs can read it.
    let (_, e) = ask(&app, "POST", "/api/domain", json!({"host": "clips.mine.com", "token": "eyJnope"})).await;
    assert!(e["error"].as_str().unwrap().contains("tunnel code"), "{e}");
    let (st, d) = ask(&app, "POST", "/api/domain", json!({"host": "clips.mine.com", "token": format!("cloudflared service install {token}")})).await;
    assert_eq!(st, StatusCode::OK, "{d}");
    until(&app, "ready", json!(true)).await;
    let last = std::fs::read_to_string(bin.join("asked.txt")).unwrap().lines().last().unwrap().to_string();
    let (args, env) = last.split_once("TOKEN=").unwrap();
    assert!(!args.contains("eyJ") && env.trim() == token, "{last}");
    ask(&app, "POST", "/api/domain/off", json!({})).await;
    let _ = std::fs::remove_dir_all(&bin);
}
