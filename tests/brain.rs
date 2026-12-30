//! Choosing who writes: a stand-in OpenRouter, and stand-ins for programs people already have.

mod common;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use common::{app, body_json, get as fetch, json_req, send, setup};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<Value>>>;

async fn openrouter(seen: Seen) -> String {
    let good = |h: &HeaderMap| h.get("authorization").is_some_and(|v| v == "Bearer sk-or-good");
    let r = Router::new()
        .route("/key", get(move |h: HeaderMap| async move {
            if good(&h) { Json(json!({"data": {"free_model_daily_requests": {"used": 3, "limit": 50, "remaining": 47}}})).into_response() } else { StatusCode::UNAUTHORIZED.into_response() }
        }))
        .route("/models", get(async || Json(json!({"data": [{"id": "qwen3.5:4b"}]}))))
        .route("/chat/completions", post(async |State(seen): State<Seen>, Json(b): Json<Value>| {
            seen.lock().unwrap().push(b.clone());
            if b["model"] == "maker/broke" {
                return (StatusCode::PAYMENT_REQUIRED, "no").into_response();
            }
            // Some models can't promise JSON; asking again without it has to work.
            if !b["response_format"].is_null() {
                return StatusCode::NOT_FOUND.into_response();
            }
            Json(json!({"choices": [{"message": {"content": "Sure! {\"title\": \"How did I win that\"}"}}]})).into_response()
        }))
        .with_state(seen);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    at
}

/// A program that notes what it was given and prints `out.txt`. Exits with `code` when asked to work.
fn program(dir: &Path, name: &str, prints: &str) -> PathBuf {
    let d = dir.join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("out.txt"), prints).unwrap();
    if cfg!(windows) {
        let p = d.join(format!("{name}.cmd"));
        std::fs::write(&p, "@echo off\r\necho %* > \"%~dp0args.txt\"\r\nif \"%2\"==\"status\" exit /b 0\r\nfindstr \"^\" > \"%~dp0in.txt\"\r\ntype \"%~dp0out.txt\"\r\n").unwrap();
        p
    } else {
        let p = d.join(name);
        std::fs::write(&p, "#!/bin/sh\nd=$(dirname \"$0\")\necho \"$*\" > \"$d/args.txt\"\n[ \"$2\" = status ] && exit 0\ncat > \"$d/in.txt\"\ncat \"$d/out.txt\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }
}

#[tokio::test]
async fn pick_who_writes() {
    let seen: Seen = Default::default();
    let at = openrouter(seen.clone()).await;
    let bins = tempfile::tempdir().unwrap();
    let claude = program(bins.path(), "claude", r#"{"is_error":false,"result":"{\"title\":\"From Claude\"}"}"#);
    let codex = program(bins.path(), "codex", r#"{"title":"From Codex"}"#);
    let home = setup("brain", &format!("OPENROUTER_BASE_URL={at}\nCLAUDE_EXECUTABLE={}\nCODEX_EXECUTABLE={}\nAGY_EXECUTABLE=/not/here\n", claude.display(), codex.display()));
    let app = app();
    let call = async |path: &str, v: Value| {
        let r = send(&app, json_req("POST", path, &v)).await;
        let ok = r.status().is_success();
        let b = body_json(r).await;
        if ok { Ok(b) } else { Err(b["error"].as_str().unwrap().to_string()) }
    };
    let state = async || body_json(send(&app, fetch("/api/wall/brain")).await).await;
    let one = |s: &Value, id: &str| s["brains"].as_array().unwrap().iter().find(|b| b["id"] == id).unwrap().clone();
    const SAVE: &str = "/api/wall/brain";
    const TRY: &str = "/api/wall/brain/try";

    // Starts on this PC, and says so plainly when nothing is running there.
    let s = state().await;
    assert_eq!(s["brain"], "local");
    assert_eq!((&one(&s, "claude")["ready"], &one(&s, "antigravity")["installed"], &one(&s, "openrouter")["ready"]), (&json!(true), &json!(false), &json!(false)));
    assert!(call(TRY, json!({})).await.unwrap_err().contains("still works without one"));

    // OpenRouter: a key is checked before it's kept, and never shown again.
    assert!(call(SAVE, json!({"brain": "openrouter"})).await.unwrap_err().contains("key first"));
    assert!(call(SAVE, json!({"brain": "openrouter", "key": "sk-or-bad"})).await.unwrap_err().contains("didn't accept"));
    assert!(call(SAVE, json!({"brain": "openrouter", "key": "two words"})).await.is_err());
    assert_eq!(state().await["brain"], "local", "a bad key changes nothing");
    call(SAVE, json!({"brain": "openrouter", "key": "sk-or-good"})).await.unwrap();
    let s = state().await;
    assert_eq!((&s["brain"], &one(&s, "openrouter")["today"]), (&json!("openrouter"), &json!({"used": 3, "limit": 50})));
    assert!(!s.to_string().contains("sk-or-good"));
    assert_eq!(call(TRY, json!({})).await.unwrap()["title"], "How did I win that");
    assert!(seen.lock().unwrap().iter().all(|b| b["model"] == "openrouter/free"), "free unless they name a model");
    for bad in ["nomaker", "a/b c", "a/b\nWRITER=x"] {
        assert!(call(SAVE, json!({"brain": "openrouter", "model": bad})).await.is_err(), "{bad}");
    }
    call(SAVE, json!({"brain": "openrouter", "model": "maker/broke"})).await.unwrap();
    assert!(call(TRY, json!({})).await.unwrap_err().contains("out of credit"));
    call(SAVE, json!({"brain": "openrouter", "model": ""})).await.unwrap();

    // Programs they already have. The prompt goes in through stdin, with tools off.
    let sent = seen.lock().unwrap().len();
    for (id, says) in [("claude", "From Claude"), ("codex", "From Codex")] {
        call(SAVE, json!({"brain": id})).await.unwrap();
        assert_eq!(call(TRY, json!({})).await.unwrap()["title"], says);
        let read = |f: &str| std::fs::read_to_string(bins.path().join(id).join(f)).unwrap();
        assert!(read("in.txt").contains("only had the pistol left") && !read("args.txt").contains("pistol"));
        assert!(read("args.txt").contains(if id == "claude" { "--tools" } else { "read-only" }));
    }
    assert_eq!(seen.lock().unwrap().len(), sent, "OpenRouter hears nothing once another is picked");
    std::fs::write(bins.path().join("codex/out.txt"), "").unwrap();
    assert!(call(TRY, json!({})).await.is_err());
    assert!(call(SAVE, json!({"brain": "antigravity"})).await.unwrap_err().contains("isn't installed"));
    assert!(call(SAVE, json!({"brain": "skynet"})).await.is_err());

    // Disconnecting forgets the key and goes back to this PC.
    call(SAVE, json!({"brain": "openrouter", "key": ""})).await.unwrap();
    assert_eq!(state().await["brain"], "local");
    assert!(!std::fs::read_to_string(home.join(".env")).unwrap().contains("sk-or-good"));

    // Going back to this PC is always possible, but whether an AI is there is said separately.
    let env = |pairs: &[(&str, &str)]| cutloop::config::save_env_updates(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()).unwrap();
    for (url, model, there) in [(at.as_str(), "qwen3.5:4b", true), (&at, "not-pulled:1b", false), ("http://127.0.0.1:9/v1", "qwen3.5:4b", false)] {
        env(&[("EDITOR_PROVIDER", "ollama"), ("EDITOR_BASE_URL", url), ("EDITOR_MODEL", model)]);
        let local = one(&state().await, "local");
        assert_eq!((&local["installed"], &local["ready"]), (&json!(there), &json!(true)), "{url} {model}");
    }

    // An AI in the cloud, set up in Studio, is never called the one on this computer.
    assert!(call(SAVE, json!({"brain": "studio"})).await.unwrap_err().contains("in Studio first"));
    env(&[("EDITOR_PROVIDER", "gemini"), ("EDITOR_BASE_URL", "https://cloud.example/v1"), ("EDITOR_API_KEY", "gem-key"), ("EDITOR_MODEL", "gem")]);
    let s = state().await;
    assert_eq!((&s["brain"], &one(&s, "studio")["name"]), (&json!("studio"), &json!("Google Gemini")));
    assert!(!s.to_string().contains("gem-key"));
    assert!(cutloop::brain::plain("HTTP 401: no").contains("Google Gemini didn't accept your key"));
    for b in s["brains"].as_array().unwrap() {
        assert_eq!(b["about"].as_str().unwrap().contains("what was said in your stream"), b["id"] != "local", "{b}");
    }
    // What's said about this computer is about the AI that picking it would really use.
    for (model, there) in [("not-pulled:1b", false), ("qwen3.5:4b", true)] {
        env(&[("VISION_PROVIDER", "ollama"), ("VISION_BASE_URL", &at), ("VISION_MODEL", model)]);
        assert_eq!(one(&state().await, "local")["installed"], there, "{model}");
    }
    env(&[("VISION_BASE_URL", "http://127.0.0.1:9/v1")]);
    // Picking this computer really moves the writing here.
    call(SAVE, json!({"brain": "local"})).await.unwrap();
    assert_eq!(state().await["brain"], "local");
    assert_eq!(cutloop::router::editor_endpoint(None).base_url, "http://127.0.0.1:9/v1");
    assert!(!std::fs::read_to_string(home.join(".env")).unwrap().contains("gem-key"));
    // Changed their mind: the page puts back what it was after a try that didn't work.
    assert_eq!(call(SAVE, json!({"brain": "studio"})).await.unwrap()["brain"], "studio");
    let ep = cutloop::router::editor_endpoint(None);
    assert_eq!((ep.base_url.as_str(), ep.api_key.as_str(), ep.model.as_str()), ("https://cloud.example/v1", "gem-key", "gem"));
}
