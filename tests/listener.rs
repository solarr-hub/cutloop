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

    // The settings belong to the whole program, so this one waits its turn.
    a_listener_that_does_not_work_is_offered_again(&home).await;
}

/// Stands in for the listener. It writes down each time it's started, and answers or fails.
fn stand_in(dir: &std::path::Path, works: bool) -> std::path::PathBuf {
    std::fs::create_dir_all(dir.join("Release")).unwrap();
    let program = dir.join("Release").join(if cfg!(windows) { "whisper-cli.cmd" } else { "whisper-cli" });
    let script = match (cfg!(windows), works) {
        (true, true) => "@echo off\r\necho x>> \"%~dp0started.txt\"\r\nset O=\r\n:next\r\nif \"%~1\"==\"\" goto done\r\nif \"%~1\"==\"-of\" set \"O=%~2\"\r\nshift\r\ngoto next\r\n:done\r\nif defined O echo {\"transcription\": []}> \"%O%.json\"\r\nexit /b 0\r\n",
        (true, false) => "@echo off\r\necho C:\\secret\\ggml.c failed 1>&2\r\nexit /b 3\r\n",
        (false, true) => "#!/bin/sh\necho x >> \"$(dirname \"$0\")/started.txt\"\nwhile [ $# -gt 0 ]; do [ \"$1\" = -of ] && echo '{\"transcription\": []}' > \"$2.json\"; shift; done\nexit 0\n",
        (false, false) => "#!/bin/sh\necho /secret/ggml.c failed >&2\nexit 3\n",
    };
    std::fs::write(&program, script).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    program
}

async fn a_listener_that_does_not_work_is_offered_again(home: &std::path::Path) {
    let dir = home.join("tools").join("whisper");
    let app = app();
    let ready = async || body_json(send(&app, get("/api/wall")).await).await["tools"]["words"].as_bool().unwrap();
    let use_it = |program: &std::path::Path, model: &std::path::Path| set(&[("STT_PROVIDER", "whisper_cpp"), ("WHISPER_CPP_BIN", program.to_str().unwrap()), ("WHISPER_CPP_MODEL", model.to_str().unwrap())]);

    // It arrives and then fails. The program goes, the big part stays, and it's back on the list.
    let program = stand_in(&dir, false);
    let model = dir.join("ggml-base.bin");
    std::fs::write(&model, "the big part").unwrap();
    use_it(&program, &model);
    let why = cutloop::installer::try_listener(&program, &model).await.unwrap_err();
    assert!(why.contains("doesn't work on this computer") && !why.contains("secret") && !why.contains("ggml"), "{why}");
    assert!(!program.exists() && model.is_file());
    assert!(!ready().await);
    let rep = body_json(send(&app, get("/api/setup/components")).await).await;
    assert_eq!(rep["components"].as_array().unwrap().iter().find(|c| c["id"] == "whisper").unwrap()["installed"], false);

    // One that works stays, and looking at the page a few times doesn't start it again.
    let program = stand_in(&dir, true);
    cutloop::installer::try_listener(&program, &model).await.unwrap();
    use_it(&program, &model);
    for _ in 0..3 {
        assert!(ready().await);
    }
    let started = || std::fs::read_to_string(program.with_file_name("started.txt")).unwrap().lines().count();
    assert_eq!(started(), 1);

    // An old install that can't start is noticed without anybody pressing anything.
    let broken = dir.join("Release").join(if cfg!(windows) { "whisper-cli.exe" } else { "whisper-old" });
    std::fs::write(&broken, "not a program").unwrap();
    use_it(&broken, &model);
    assert!(!ready().await);

    // One from outside CutLoop's folder isn't started to find out, but a listen that can't start it counts.
    let own = home.join(if cfg!(windows) { "mine.exe" } else { "mine" });
    std::fs::write(&own, "not a program").unwrap();
    use_it(&own, &model);
    assert!(ready().await);
    if common::ffmpeg_available() {
        let talk = home.join("talk.wav");
        common::ffmpeg(&["-f", "lavfi", "-i", "anullsrc=r=16000:cl=mono", "-t", "2", talk.to_str().unwrap()]);
        let e = cutloop::captions::transcribe(&talk).await.unwrap_err();
        assert!(!e.contains("os error"), "{e}");
        assert!(!ready().await);
    }
}
