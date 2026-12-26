//! Your own web address for the dashboard, through a Cloudflare tunnel.
//!
//! The person logs in on Cloudflare's own page. What comes back is a certificate that
//! `cloudflared`, Cloudflare's program, keeps on this computer. CutLoop never sees a password. It
//! asks for one tunnel and one address, never replaces an address that's already in use, and
//! nothing goes online without a CutLoop password.

use crate::config::{data_dir, env_path, load_settings, read_dotenv_map, save_env_updates};
use crate::remote;
use crate::util::tokio_cmd;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};

const LOGIN_PAGE: &str = "https://dash.cloudflare.com/argotunnel";

pub fn dir() -> PathBuf {
    data_dir().join("cloudflare")
}

/// `cloudflared`, or the one named in `.env` for installs in odd places.
pub fn program() -> Option<PathBuf> {
    match read_dotenv_map(&env_path()).get("CLOUDFLARED_EXECUTABLE").map(|p| p.trim().to_string()).filter(|p| !p.is_empty()) {
        Some(p) => Some(PathBuf::from(p)).filter(|p| p.is_file()),
        None => crate::installer::find_tool("cloudflared"),
    }
}

/// Where cloudflared puts its certificate after a login.
fn usual_cert() -> PathBuf {
    if let Some(p) = read_dotenv_map(&env_path()).get("CLOUDFLARED_HOME").filter(|p| !p.trim().is_empty()) {
        return PathBuf::from(p.trim()).join("cert.pem");
    }
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default().join(".cloudflared").join("cert.pem")
}

fn has(p: &std::path::Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.len() > 0)
}

fn cert() -> Option<PathBuf> {
    [dir().join("cert.pem"), usual_cert()].into_iter().find(|p| has(p))
}

fn state() -> Value {
    std::fs::read_to_string(dir().join("tunnel.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({}))
}

pub fn config_file() -> PathBuf {
    dir().join("config.yml")
}

/// A web address like `clips.example.com`, tidied up from whatever was pasted.
pub fn tidy_host(raw: &str) -> Result<String, String> {
    let h = raw.trim().to_lowercase();
    let h = h.strip_prefix("https://").or(h.strip_prefix("http://")).unwrap_or(&h);
    let h = h.split(['/', '?', '#']).next().unwrap_or("").trim_end_matches('.').to_string();
    let part = |p: &str| (1..=63).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !p.starts_with('-') && !p.ends_with('-');
    let parts: Vec<&str> = h.split('.').collect();
    let last_ok = parts.last().is_some_and(|l| l.len() >= 2 && !l.chars().all(|c| c.is_ascii_digit()));
    if h.len() > 253 || parts.len() < 2 || !parts.iter().all(|p| part(p)) || !last_ok {
        return Err("Type an address on your domain, like clips.yourdomain.com".into());
    }
    Ok(h)
}

/// Run one cloudflared command and hand back everything it said.
async fn run(args: &[&str]) -> Result<(bool, String), String> {
    let bin = program().ok_or("Cloudflare's program isn't installed yet.")?;
    let out = tokio_cmd(bin).args(args).stdin(Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(60), out).await.map_err(|_| "Cloudflare didn't answer.".to_string())?.map_err(|e| e.to_string())?;
    Ok((out.status.success(), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
}

fn uuid_in(s: &str) -> Option<String> {
    s.split(|c: char| !(c.is_ascii_hexdigit() || c == '-')).find(|w| w.len() == 36 && uuid::Uuid::parse_str(w).is_ok()).map(String::from)
}

/// cloudflared adds the login's own domain to anything that isn't on it, so
/// `clips.other.com` quietly becomes `clips.other.com.mine.com`. Catch that.
pub fn landed_elsewhere(host: &str, said: &str) -> bool {
    said.match_indices(host).any(|(i, _)| said[i + host.len()..].strip_prefix('.').is_some_and(|r| r.starts_with(|c: char| c.is_ascii_alphanumeric())))
}

// ------------------------------------------------------------------ logging in

#[derive(Default)]
struct Login {
    link: String,
    waiting: bool,
    error: String,
}

static LOGIN: LazyLock<Mutex<Login>> = LazyLock::new(Default::default);

fn login_state<T>(f: impl FnOnce(&mut Login) -> T) -> T {
    f(&mut LOGIN.lock().unwrap_or_else(|p| p.into_inner()))
}

/// Start cloudflared's login and return Cloudflare's link. The person logs in there, not here.
pub async fn login() -> Result<String, String> {
    if login_state(|l| l.waiting && !l.link.is_empty()) {
        return Ok(login_state(|l| l.link.clone()));
    }
    let bin = program().ok_or("Cloudflare's program isn't installed yet.")?;
    // A login that's already there belongs to something else on this computer. Use it, never move it.
    if has(&usual_cert()) {
        return Err("This computer is already logged in to Cloudflare for another program, so CutLoop will use that. To use a different account, use a tunnel code.".into());
    }
    let mut child = tokio_cmd(bin).args(["tunnel", "login"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(|e| e.to_string())?;
    let err = child.stderr.take().ok_or("no output")?;
    login_state(|l| *l = Login { waiting: true, ..Default::default() });
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    tokio::spawn(async move {
        let (mut lines, mut tx) = (BufReader::new(err).lines(), Some(tx));
        let watch = async {
            while let Ok(Some(l)) = lines.next_line().await {
                if let Some(link) = l.find(LOGIN_PAGE).map(|i| l[i..].split_whitespace().next().unwrap_or("").to_string()) {
                    login_state(|s| s.link = link.clone());
                    if let Some(tx) = tx.take() {
                        let _ = tx.send(link);
                    }
                }
            }
            child.wait().await.is_ok_and(|s| s.success())
        };
        let ok = tokio::time::timeout(Duration::from_secs(900), watch).await.unwrap_or(false);
        // Keep our own copy, so another login later doesn't trip over this one.
        if ok && has(&usual_cert()) {
            let _ = std::fs::create_dir_all(dir());
            let _ = std::fs::copy(usual_cert(), dir().join("cert.pem")).and_then(|_| std::fs::remove_file(usual_cert()));
        }
        login_state(|s| *s = Login { error: if ok { String::new() } else { "The login didn't finish. Try again.".into() }, ..Default::default() });
        crate::events::publish("domain", json!({"logged_in": ok}));
    });
    tokio::time::timeout(Duration::from_secs(20), rx).await.ok().and_then(|r| r.ok()).ok_or("Cloudflare didn't give a login link. Try again.".to_string())
}

// ------------------------------------------------------------------ going online

fn locked() -> Result<(), String> {
    if crate::auth::is_password_enabled() { Ok(()) } else { Err("Set a password first. Without one, anybody who finds the address could use your CutLoop.".into()) }
}

fn plain(said: &str) -> String {
    let l = said.to_lowercase();
    if l.contains("record with that host already exists") || l.contains("already exists") {
        "That address is already used for something else. Pick another one, like studio.yourdomain.com.".into()
    } else if l.contains("authentication") || l.contains("unauthorized") || l.contains("cert") {
        "Cloudflare didn't accept the login. Log in again.".into()
    } else if l.contains("dial tcp") || l.contains("no such host") || l.contains("timeout") {
        "I couldn't reach Cloudflare. Check your internet.".into()
    } else {
        "Cloudflare said no. Try again, or use a tunnel code instead.".into()
    }
}

/// Make the tunnel if there isn't one, point the address at it, and turn it on.
pub async fn connect(raw: &str) -> Result<Value, String> {
    locked()?;
    let host = tidy_host(raw)?;
    let cert = cert().ok_or("Log in to Cloudflare first.")?;
    let cert = cert.to_string_lossy().to_string();
    std::fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
    let mut st = state();
    let keys = |id: &str| dir().join(format!("{id}.json"));
    if !st["id"].as_str().is_some_and(|id| has(&keys(id))) {
        let name = format!("cutloop-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let tmp = dir().join(format!("{name}.json"));
        let (ok, said) = run(&["tunnel", "--origincert", &cert, "create", "--output", "json", "--credentials-file", &tmp.to_string_lossy(), &name]).await?;
        let id = uuid_in(&said).filter(|_| ok && has(&tmp)).ok_or_else(|| {
            tracing::warn!("cloudflared couldn't make a tunnel");
            plain(&said)
        })?;
        std::fs::rename(&tmp, keys(&id)).map_err(|e| e.to_string())?;
        st = json!({"id": id, "name": name});
        std::fs::write(dir().join("tunnel.json"), st.to_string()).map_err(|e| e.to_string())?;
    }
    let id = st["id"].as_str().unwrap_or("").to_string();
    if st["host"] != host.as_str() {
        let (ok, said) = run(&["tunnel", "--origincert", &cert, "route", "dns", &id, &host]).await?;
        if landed_elsewhere(&host, &said) {
            return Err("That address isn't on the domain you picked when you logged in. Use that domain, or log in again and pick the other one. Cloudflare may have added an odd-looking address to your DNS list, which you can delete there.".into());
        }
        // It has to name exactly this address, or it did something else.
        if !ok || !said.contains(&host) {
            return Err(plain(&said));
        }
        st["host"] = json!(host);
        std::fs::write(dir().join("tunnel.json"), st.to_string()).map_err(|e| e.to_string())?;
    }
    go(&host, "cloudflare_domain", None)
}

/// Write cloudflared's settings for the port CutLoop has right now. It can move between starts, and
/// the old port may belong to another program by then. It's our own file, so a cloudflared the
/// person already uses for other things isn't touched.
pub fn write_config() -> Result<PathBuf, String> {
    let st = state();
    let (Some(id), Some(host)) = (st["id"].as_str(), st["host"].as_str()) else {
        return Err("Connect your domain first.".into());
    };
    let conf = json!({
        "tunnel": id, "credentials-file": dir().join(format!("{id}.json")).to_string_lossy(),
        "ingress": [{"hostname": host, "service": format!("http://127.0.0.1:{}", remote::local_port())}, {"service": "http_status:404"}],
    });
    std::fs::write(config_file(), serde_yaml::to_string(&conf).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    Ok(config_file())
}

fn go(host: &str, mode: &str, token: Option<&str>) -> Result<Value, String> {
    let mut env = HashMap::from([("PUBLIC_BASE_URL".to_string(), format!("https://{host}")), ("TUNNEL_AUTOSTART".to_string(), mode.to_string())]);
    if let Some(t) = token {
        env.insert("CLOUDFLARE_TUNNEL_TOKEN".into(), t.into());
    }
    save_env_updates(&env)?;
    remote::start_tunnel(mode, token)?;
    Ok(view())
}

/// For people who made a tunnel on Cloudflare's website: the long code it shows, and the address.
fn with_token(raw: &str, host: &str) -> Result<Value, String> {
    use base64::Engine;
    locked()?;
    let host = tidy_host(host)?;
    // People paste the whole install command. The code is the last long word in it.
    let token = raw.split_whitespace().rev().find(|w| w.len() > 80).unwrap_or(raw.trim());
    let real = base64::engine::general_purpose::STANDARD.decode(token).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).is_some_and(|v| v["t"].is_string() && v["s"].is_string());
    if !real {
        return Err("That isn't a tunnel code. It's the long one that starts with eyJ.".into());
    }
    go(&host, "cloudflare_named", Some(token))
}

/// Turn the tunnel back on after a restart, and again if it drops.
pub fn tick() {
    let mode = read_dotenv_map(&env_path()).get("TUNNEL_AUTOSTART").map(|s| s.trim().to_string()).unwrap_or_default();
    if matches!(mode.as_str(), "cloudflare_domain" | "cloudflare_named") && crate::auth::is_password_enabled() && program().is_some() && !remote::is_running()
        && let Err(e) = remote::start_tunnel(&mode, None)
    {
        tracing::warn!(why = %e, "couldn't bring the web address back");
    }
}

pub fn view() -> Value {
    let (r, st) = (remote::remote_status(), state());
    let auto = read_dotenv_map(&env_path()).get("TUNNEL_AUTOSTART").cloned().unwrap_or_default();
    json!({
        "installed": program().is_some(), "password": crate::auth::is_password_enabled(), "logged_in": cert().is_some(),
        "waiting": login_state(|l| l.waiting), "login_error": login_state(|l| l.error.clone()),
        "host": st["host"].as_str().map(String::from).or_else(|| crate::util::url_authority(&load_settings().public_base_url)),
        "on": r["running"], "ready": r["ready"], "mode": r["mode"], "url": if r["running"] == true { r["public_url"].clone() } else { Value::Null }, "qr": if r["running"] == true { r["qr_svg"].clone() } else { Value::Null },
        "error": r["last_error"], "stays_on": !auto.is_empty(), "port": remote::local_port(),
    })
}

// ------------------------------------------------------------------ web

fn answer(r: Result<Value, String>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response(),
    }
}

async fn api_view() -> Response {
    answer(tokio::task::spawn_blocking(view).await.map_err(|e| e.to_string()))
}

async fn api_login() -> Response {
    answer(login().await.map(|l| json!({"ok": true, "link": l})))
}

#[derive(Deserialize)]
struct Where {
    host: String,
    #[serde(default)]
    token: String,
}

async fn api_connect(Json(b): Json<Where>) -> Response {
    answer(if b.token.trim().is_empty() { connect(&b.host).await } else { with_token(&b.token, &b.host) })
}

/// A free address from Cloudflare that changes every time it's turned on.
async fn api_quick() -> Response {
    answer(locked().and_then(|_| save_env_updates(&HashMap::from([("TUNNEL_AUTOSTART".to_string(), String::new())]))).and_then(|_| remote::start_tunnel("cloudflare_quick", None)).map(|_| view()))
}

/// Go offline and stay offline. The setting goes first, so `tick` can't bring the tunnel back in
/// between. If saving it fails, the tunnel still stops.
pub fn turn_off() -> Result<(), String> {
    let saved = save_env_updates(&HashMap::from([("TUNNEL_AUTOSTART".to_string(), String::new())]));
    remote::stop_tunnel();
    saved
}

async fn api_off() -> Response {
    answer(turn_off().map(|_| view()))
}

pub fn routes() -> Router {
    Router::new().route("/api/domain", get(api_view).post(api_connect)).route("/api/domain/login", post(api_login)).route("/api/domain/quick", post(api_quick)).route("/api/domain/off", post(api_off))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(tidy_host(" https://Clips.Example.com/x?y ").unwrap(), "clips.example.com");
        for bad in ["", "example", "clips.example.com --flag", "-x.com", "a..com", "10.0.0.1", "clips.example.com:80", "clip$.com", "*.example.com"] {
            assert!(tidy_host(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn notices_an_address_on_the_wrong_domain() {
        assert!(landed_elsewhere("clips.other.com", "INF Added CNAME clips.other.com.mine.com which will route to this tunnel"));
        assert!(!landed_elsewhere("clips.mine.com", "INF Added CNAME clips.mine.com which will route to this tunnel. Done"));
        assert!(!landed_elsewhere("clips.mine.com", "Routed clips.mine.com."));
    }

    #[test]
    fn finds_the_tunnel_id() {
        assert_eq!(uuid_in("{\n \"id\": \"6ff42ae2-765d-4adf-8112-31c55c1551ef\",\n \"name\": \"x\"}").as_deref(), Some("6ff42ae2-765d-4adf-8112-31c55c1551ef"));
        assert_eq!(uuid_in("nothing here"), None);
    }
}
