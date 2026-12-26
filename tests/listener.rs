//! A new computer has nothing to listen with. The Clips page has to notice, or nobody gets captions.

mod common;

use common::{app, body_json, get, send, setup};
use std::collections::HashMap;

fn set(pairs: &[(&str, &str)]) {
    cutloop::config::save_env_updates(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>()).unwrap();
}

#[tokio::test]
async fn a_missing_listener_is_offered() {
    let home = setup("listener", "");
    set(&[("STT_PROVIDER", "auto")]); // what a new install has; the other tests run with it off
    let app = app();
    let ready = async || body_json(send(&app, get("/api/wall")).await).await["tools"]["words"].as_bool().unwrap();
    assert!(!ready().await, "nothing is installed yet");

    // Installed: a program and its speech model.
    let (program, model) = (home.join(if cfg!(windows) { "whisper-cli.exe" } else { "whisper-cli" }), home.join("ggml-base.bin"));
    std::fs::write(&program, "x").unwrap();
    std::fs::write(&model, "x").unwrap();
    set(&[("STT_PROVIDER", "whisper_cpp"), ("WHISPER_CPP_BIN", program.to_str().unwrap()), ("WHISPER_CPP_MODEL", model.to_str().unwrap())]);
    assert!(ready().await);

    // Half of it is gone, so it's offered again.
    std::fs::remove_file(&model).unwrap();
    assert!(!ready().await);

    // Somebody's own server counts, and so does turning it off.
    set(&[("STT_PROVIDER", "auto"), ("STT_BASE_URL", "http://127.0.0.1:9/v1")]);
    assert!(ready().await);

    // 1.8.0 saved this address for everybody, so it only counts while a server answers there.
    set(&[("STT_BASE_URL", "http://127.0.0.1:8080/v1")]);
    if std::net::TcpStream::connect("127.0.0.1:8080").is_err()
        && let Ok(server) = std::net::TcpListener::bind("127.0.0.1:8080")
    {
        assert!(ready().await, "a real server on the old address still counts");
        drop(server);
        assert!(!ready().await, "nothing is listening there");
    }

    set(&[("STT_PROVIDER", "none")]);
    assert!(!ready().await);
}
