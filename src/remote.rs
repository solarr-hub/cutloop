//! Native Desktop App Launcher + 1-Click Remote Phone Access Outside Wi-Fi.
//!
//! * Desktop App Mode (`--desktop`): opens CutLoop in a clean chromeless Edge/Chrome `--app=` window
//! * Remote Access (`cloudflared` Quick Tunnel / Named Tunnel + `tailscale` auto-detection)
//! * Mandatory PBKDF2 Password Gate before exposing a public HTTPS tunnel
//! * Pure-Rust SVG QR Code Generator (zero external CDN) for instant iPhone/Android pairing!

use crate::auth::is_password_enabled;
use crate::config::{data_dir, load_settings};
use qrcode::QrCode;
use qrcode::render::svg;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

struct TunnelState {
    mode: String,
    public_url: Option<String>,
    running: bool,
    /// Cloudflare has answered, so the address works.
    ready: bool,
    last_error: Option<String>,
    child: Option<Child>,
}

static PORT: AtomicU16 = AtomicU16::new(0);

/// The port the server really got, which can differ from the one in `.env`.
pub fn set_port(p: u16) {
    PORT.store(p, Ordering::Relaxed);
}

pub fn local_port() -> u16 {
    match PORT.load(Ordering::Relaxed) {
        0 => load_settings().port,
        p => p,
    }
}

pub fn is_running() -> bool {
    let mut g = TUNNEL.lock().unwrap_or_else(|p| p.into_inner());
    reap(&mut g);
    g.running
}

/// Notice when the tunnel program has stopped by itself.
fn reap(g: &mut TunnelState) {
    if let Some(ref mut child) = g.child
        && let Ok(Some(_)) = child.try_wait()
    {
        g.running = false;
        g.ready = false;
        g.child = None;
        g.last_error = Some("The tunnel stopped.".into());
    }
}

static TUNNEL: LazyLock<Mutex<TunnelState>> = LazyLock::new(|| {
    Mutex::new(TunnelState {
        mode: "off".into(),
        public_url: None,
        running: false,
        ready: false,
        last_error: None,
        child: None,
    })
});

/// Generate a crisp, scannable pure-SVG QR code for any URL (zero external dependencies/CDNs).
pub fn generate_qr_svg(url: &str) -> Result<String, String> {
    let code = QrCode::new(url.as_bytes()).map_err(|e| format!("QR encode error: {e}"))?;
    let image = code
        .render::<svg::Color>()
        .min_dimensions(220, 220)
        .dark_color(svg::Color("#0b1020"))
        .light_color(svg::Color("#ffffff"))
        .quiet_zone(true)
        .build();
    Ok(image)
}

/// Detect Tailscale IPv4 or MagicDNS URL if `tailscale` is installed & logged in.
pub fn detect_tailscale_url(port: u16) -> Option<String> {
    let out = crate::util::cmd("tailscale").args(["ip", "-4"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let ip = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().to_string();
    if ip.is_empty() {
        return None;
    }
    Some(format!("http://{ip}:{port}"))
}

/// Authority (`host[:port]`) of the currently active tunnel URL, if any (cheap — no subprocesses).
pub fn active_tunnel_authority() -> Option<String> {
    let g = TUNNEL.lock().unwrap_or_else(|p| p.into_inner());
    g.public_url.as_deref().filter(|_| g.running).and_then(crate::util::url_authority)
}

/// True while a Cloudflare tunnel (`cloudflared`) is forwarding traffic to this Studio.
pub fn cloudflare_tunnel_active() -> bool {
    let g = TUNNEL.lock().unwrap_or_else(|p| p.into_inner());
    g.running && g.mode.starts_with("cloudflare")
}

pub fn remote_status() -> Value {
    let s = load_settings();
    let tailscale_url = detect_tailscale_url(local_port());
    let mut g = TUNNEL.lock().unwrap_or_else(|p| p.into_inner());
    reap(&mut g);
    let active_url = g
        .public_url
        .clone()
        .or_else(|| if !s.public_base_url.is_empty() { Some(s.public_base_url.clone()) } else { None })
        .or_else(|| tailscale_url.clone());
    let qr_svg = active_url.as_deref().and_then(|u| generate_qr_svg(u).ok());
    json!({
        "mode": g.mode,
        "running": g.running,
        "ready": g.running && (g.ready || g.mode == "tailscale"),
        "public_url": active_url,
        "tailscale_url": tailscale_url,
        "password_enabled": is_password_enabled(),
        "cloudflared_installed": crate::domain::program().is_some(),
        "tailscale_installed": cmd_exists("tailscale"),
        "last_error": g.last_error,
        "qr_svg": qr_svg
    })
}

fn cmd_exists(bin: &str) -> bool {
    let checker = if cfg!(windows) { "where" } else { "which" };
    crate::util::cmd(checker).arg(bin).output().map(|o| o.status.success()).unwrap_or(false)
}

/// Start Cloudflare Quick Tunnel (`trycloudflare.com` — free, zero account), Named Tunnel (with token),
/// or Tailscale mode. Refuses public Cloudflare tunnels unless PBKDF2 password lock is enabled!
pub fn start_tunnel(mode: &str, token_override: Option<&str>) -> Result<Value, String> {
    let s = load_settings();
    stop_tunnel();

    match mode {
        "tailscale" => {
            let url = detect_tailscale_url(local_port())
                .ok_or("Tailscale not detected or not logged in. Install Tailscale on this machine + your phone.")?;
            let mut g = TUNNEL.lock().unwrap_or_else(|p| p.into_inner());
            g.mode = "tailscale".into();
            g.public_url = Some(url);
            g.running = true;
            g.last_error = None;
            drop(g);
            Ok(remote_status())
        }
        "cloudflare_quick" | "cloudflare_named" | "cloudflare_domain" => {
            if !is_password_enabled() {
                return Err("Security Gate: Set a Studio Password BEFORE starting a public Cloudflare Tunnel!".into());
            }
            let Some(bin) = crate::domain::program() else {
                return Err("cloudflared is not installed. Install it from https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/downloads/".into());
            };
            let local_url = format!("http://127.0.0.1:{}", local_port());
            let mut cmd = crate::util::cmd(bin);
            if mode == "cloudflare_named" {
                let tok = token_override
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or(&s.cloudflare_tunnel_token)
                    .trim();
                if tok.is_empty() {
                    return Err("Paste your Cloudflare Tunnel Token (or set CLOUDFLARE_TUNNEL_TOKEN in .env)".into());
                }
                // Not on the command line, where every program on the computer could read it.
                cmd.env("TUNNEL_TOKEN", tok).args(["tunnel", "--no-autoupdate", "--protocol", "http2", "run"]);
            } else if mode == "cloudflare_domain" {
                let conf = crate::domain::write_config()?;
                cmd.args(["tunnel", "--no-autoupdate", "--protocol", "http2", "--config"]).arg(conf).arg("run");
            } else {
                cmd.args(["tunnel", "--no-autoupdate", "--protocol", "http2", "--url", &local_url]);
            }
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
            let mut child = cmd.spawn().map_err(|e| format!("Failed starting cloudflared: {e}"))?;

            // Spawn background reader to capture the generated `https://*.trycloudflare.com` URL
            // without ever writing the secret quick-tunnel URL to world-readable logs.
            if let Some(stderr) = child.stderr.take() {
                std::thread::spawn(move || {
                    let reader = BufReader::new(stderr);
                    for line in reader.lines().map_while(Result::ok) {
                        if line.contains("Registered tunnel connection") {
                            if let Ok(mut g) = TUNNEL.lock() {
                                g.ready = true;
                                g.last_error = None;
                            }
                            crate::events::publish("remote", json!({"running": true, "ready": true}));
                        }
                        if let Some(idx) = line.find("https://") {
                            let rest = &line[idx..];
                            let url = rest.split_whitespace().next().unwrap_or("").trim_end_matches(['|', ',', ')']).to_string();
                            if url.contains("trycloudflare.com") {
                                if let Ok(mut g) = TUNNEL.lock() {
                                    g.public_url = Some(url);
                                }
                                tracing::info!("Cloudflare quick tunnel is online (URL available in authenticated Studio UI)");
                                crate::events::publish("remote", json!({"running": true, "ready": true}));
                            }
                        }
                    }
                });
            }

            {
                let mut g = TUNNEL.lock().unwrap_or_else(|p| p.into_inner());
                g.mode = mode.into();
                g.running = true;
                g.last_error = None;
                if mode != "cloudflare_quick" && !s.public_base_url.is_empty() {
                    g.public_url = Some(s.public_base_url.clone());
                } else {
                    g.public_url = None;
                }
                g.child = Some(child);
            }
            Ok(remote_status())
        }
        "off" => Ok(remote_status()),
        other => Err(format!("Unknown remote tunnel mode '{other}'")),
    }
}

pub fn stop_tunnel() {
    let mut g = TUNNEL.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(mut c) = g.child.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    g.mode = "off".into();
    g.running = false;
    g.ready = false;
    g.public_url = None;
}

/// The version of the CutLoop that's already on this port of this computer. Empty if it doesn't say.
pub fn already_open(port: u16) -> Option<String> {
    use std::io::{Read, Write};
    let wait = Duration::from_millis(700);
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), wait) else { return None };
    let _ = s.set_read_timeout(Some(wait));
    // In one piece: a quick answer between two halves would look like a dropped line.
    let ask = format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    s.write_all(ask.as_bytes()).ok()?;
    let mut said = Vec::new();
    let _ = s.take(4096).read_to_end(&mut said);
    let said = String::from_utf8_lossy(&said);
    let body: Value = serde_json::from_str(said.split_once("\r\n\r\n")?.1.trim()).ok()?;
    (body["service"] == "cutloop-rust").then(|| body["version"].as_str().unwrap_or("").to_string())
}

/// Who may work with the files in this CutLoop folder.
#[derive(Debug)]
pub enum Claim {
    /// This copy, for as long as it holds on to the file. There is none on a drive that can't lock.
    Ours(Option<std::fs::File>),
    /// Another copy, open on this port.
    Open { port: u16, version: String },
    /// Another copy that doesn't answer.
    Busy,
}

fn port_note() -> std::path::PathBuf {
    data_dir().join("cutloop.port")
}

/// Make sure only one CutLoop at a time works with this folder. Two would take each other's running
/// jobs for ones that were cut short. The system lets go of the lock when a copy ends, even in a
/// crash. One that's just closing gets `patience` to finish.
pub fn claim_folder(patience: Duration) -> Claim {
    use std::fs::{File, TryLockError};
    let until = Instant::now() + patience;
    loop {
        match File::options().create(true).truncate(false).write(true).open(data_dir().join("cutloop.lock")).map(|f| (f.try_lock(), f)) {
            Ok((Ok(()), f)) => return Claim::Ours(Some(f)),
            Ok((Err(TryLockError::WouldBlock), _)) => {}
            _ => return Claim::Ours(None),
        }
        // It may have had to take another port than the usual one.
        let port = std::fs::read_to_string(port_note()).ok().and_then(|p| p.trim().parse().ok());
        if let Some((port, version)) = port.and_then(|p| Some((p, already_open(p)?))) {
            return Claim::Open { port, version };
        }
        if Instant::now() >= until {
            return Claim::Busy;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Leave word of where this copy answers, for [`claim_folder`].
pub fn note_port(port: u16) {
    if let Err(e) = std::fs::write(port_note(), port.to_string()) {
        tracing::warn!(error = %e, "couldn't note which port this is on");
    }
}

/// This port, or the next one nothing else is using.
pub fn free_port(host: std::net::IpAddr, port: u16) -> u16 {
    (port..port.saturating_add(20)).find(|p| std::net::TcpListener::bind((host, *p)).is_ok()).unwrap_or(port)
}

/// Launch CutLoop in a clean chromeless Desktop App window (Edge/Chrome `--app=URL`, or default browser).
pub fn launch_desktop_window(url: &str) {
    #[cfg(windows)]
    {
        let app_arg = format!("--app={url}");
        let candidates = [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ];
        for exe in candidates {
            if std::path::Path::new(exe).is_file()
                && crate::util::cmd(exe).args([app_arg.as_str(), "--window-size=1440,920"]).spawn().is_ok()
            {
                return;
            }
        }
        let _ = crate::util::cmd("cmd").args(["/C", "start", "", url]).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = crate::util::cmd("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = crate::util::cmd("xdg-open").arg(url).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_port_is_told_apart_from_an_open_cutloop() {
        use std::io::{Read, Write};
        let answer = |body: &'static str| {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            std::thread::spawn(move || {
                for mut s in l.incoming().flatten() {
                    let _ = s.read(&mut [0; 512]);
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                }
            });
            port
        };
        let other = answer("hello");
        assert_eq!(already_open(answer(r#"{"ok":true,"service":"cutloop-rust","version":"1.8.0"}"#)).as_deref(), Some("1.8.0"));
        assert_eq!(already_open(answer(r#"{"ok":true,"service":"cutloop-rust"}"#)).as_deref(), Some(""), "one from before it told its version");
        assert_eq!(already_open(other), None);
        assert_eq!(already_open(answer(r#"{"service":"something else","version":"1.8.0"}"#)), None);
        assert_ne!(free_port([127, 0, 0, 1].into(), other), other);
        let quiet = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert_eq!(already_open(quiet), None);
        assert_eq!(free_port([127, 0, 0, 1].into(), quiet), quiet);
    }

    #[test]
    fn generates_valid_svg_qr_code() {
        let svg = generate_qr_svg("https://demo.trycloudflare.com").unwrap();
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
    }
}
