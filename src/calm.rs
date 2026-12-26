//! Stay out of the way while someone is gaming.
//!
//! New jobs wait while a full-screen game is up, and long scans pause between steps. Everything
//! CutLoop starts also runs below normal priority (see [`crate::util::cmd`]), so whatever was
//! already going gives way to the game. Only Windows can say whether a game is full screen; on
//! other systems nothing ever waits.

use crate::{config, events};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Someone alt-tabbing out for a moment is still playing.
const AFTER_GAME: Duration = Duration::from_secs(20);
const HOUR: Duration = Duration::from_secs(3600);

#[derive(Default)]
struct State {
    game: String,
    seen: Option<Instant>,
    anyway: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { game: String::new(), seen: None, anyway: None });
/// Only the real app watches for games; tests and one-off commands never wait.
static WATCHING: AtomicBool = AtomicBool::new(false);
static WAITING: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
mod system {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHQueryUserNotificationState(state: *mut i32) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetWindowThreadProcessId(window: isize, pid: *mut u32) -> u32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn QueryFullProcessImageNameW(process: isize, flags: u32, name: *mut u16, len: *mut u32) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }

    /// The program filling the screen, if Windows says there is one.
    pub fn full_screen() -> Option<String> {
        const BUSY: i32 = 2;
        const FULL_SCREEN_3D: i32 = 3;
        const NAME_ONLY: u32 = 0x1000;
        // SAFETY: every pointer is to a live local of the type the call expects, `len` holds the
        // buffer's real length, and the process handle is closed on the one path that opens it.
        unsafe {
            let mut state = 0;
            if SHQueryUserNotificationState(&mut state) != 0 || !matches!(state, BUSY | FULL_SCREEN_3D) {
                return None;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
            let process = OpenProcess(NAME_ONLY, 0, pid);
            if process == 0 {
                // Games with anti-cheat don't let anyone look. A 3D full screen is still a game.
                return (state == FULL_SCREEN_3D).then(|| "a game".into());
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let got = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(process);
            let path = String::from_utf16_lossy(&buf[..if got != 0 { (len as usize).min(buf.len()) } else { 0 }]);
            std::path::Path::new(&path).file_stem().map(|s| s.to_string_lossy().to_string())
        }
    }
}

#[cfg(not(windows))]
mod system {
    pub fn full_screen() -> Option<String> {
        None
    }
}

/// Things people watch or work in full screen. A video isn't a reason to stop.
fn is_game(name: &str) -> bool {
    const NOT: &[&str] = &["chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "arc", "cutloop", "vlc", "mpv", "mpc-hc64", "powerpnt", "explorer", "code", "obs64", "windowsterminal", "applicationframehost", "photos", "spotify", "discord", "msedgewebview2", "lockapp", "logonui"];
    let n = name.to_lowercase();
    !n.is_empty() && !NOT.contains(&n.as_str())
}

fn on() -> bool {
    !matches!(config::read_dotenv_map(&config::env_path()).get("GAME_MODE").map(String::as_str), Some("off" | "0" | "false"))
}

/// The game to wait for, or `None` when it's fine to work.
fn game_now() -> Option<String> {
    if !WATCHING.load(Ordering::Relaxed) || !on() {
        return None;
    }
    let found = system::full_screen().filter(|n| is_game(n));
    decide(&mut STATE.lock().unwrap_or_else(|p| p.into_inner()), found, Instant::now())
}

fn decide(s: &mut State, found: Option<String>, now: Instant) -> Option<String> {
    if let Some(g) = found {
        s.game = g;
        s.seen = Some(now);
    }
    if s.anyway.is_some_and(|t| now.saturating_duration_since(t) < HOUR) {
        return None;
    }
    s.seen.filter(|t| now.saturating_duration_since(*t) < AFTER_GAME).map(|_| s.game.clone())
}

/// Start noticing games. Called once by the running app.
pub fn watch() {
    WATCHING.store(true, Ordering::Relaxed);
}

/// Act as if a game was up a moment ago. Only for tests.
#[doc(hidden)]
pub fn pretend(game: &str) {
    watch();
    let mut s = STATE.lock().unwrap_or_else(|p| p.into_inner());
    s.game = game.into();
    s.seen = Some(Instant::now());
}

/// Wait here until nobody is gaming.
pub async fn wait() {
    if game_now().is_none() {
        return;
    }
    WAITING.store(true, Ordering::Relaxed);
    events::publish("calm", status());
    while game_now().is_some() {
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    WAITING.store(false, Ordering::Relaxed);
    events::publish("calm", status());
}

pub fn status() -> Value {
    json!({"on": on(), "waiting": WAITING.load(Ordering::Relaxed), "game": game_now(), "can": cfg!(windows)})
}

#[derive(Deserialize)]
struct CalmReq {
    /// Keep working for the next hour even though a game is up.
    #[serde(default)]
    anyway: bool,
    #[serde(default)]
    on: Option<bool>,
}

async fn api_get() -> Response {
    Json(status()).into_response()
}

async fn api_set(Json(b): Json<CalmReq>) -> Response {
    if let Some(v) = b.on
        && let Err(e) = config::save_env_updates(&HashMap::from([("GAME_MODE".to_string(), if v { "on" } else { "off" }.to_string())]))
    {
        return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
    }
    STATE.lock().unwrap_or_else(|p| p.into_inner()).anyway = b.anyway.then(Instant::now);
    Json(status()).into_response()
}

pub fn routes() -> Router {
    Router::new().route("/api/calm", get(api_get).post(api_set))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_games_and_not_for_videos() {
        assert!(is_game("osu!") && is_game("RainbowSix") && is_game("a game"));
        assert!(!is_game("chrome") && !is_game("CutLoop") && !is_game("VLC") && !is_game(""));

        let t = Instant::now();
        let mut s = State::default();
        assert_eq!(decide(&mut s, None, t), None);
        assert_eq!(decide(&mut s, Some("osu!".into()), t).as_deref(), Some("osu!"));
        assert_eq!(decide(&mut s, None, t + Duration::from_secs(8)).as_deref(), Some("osu!"), "alt-tabbing out isn't the end of the game");
        assert_eq!(decide(&mut s, None, t + Duration::from_secs(25)), None);
        s.anyway = Some(t + Duration::from_secs(30));
        assert_eq!(decide(&mut s, Some("osu!".into()), t + Duration::from_secs(40)), None, "they said to carry on");
        assert!(decide(&mut s, Some("osu!".into()), t + Duration::from_secs(4000)).is_some());
    }
}
