#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod auth;
mod config;
mod db;
mod learning;
mod probes;
mod renderer;
mod router;
mod server;
mod updater;
mod vault;

use config::{ensure_runtime_dirs, load_settings};
use std::net::SocketAddr;
use std::process::Command;

#[tokio::main]
async fn main() {
    updater::cleanup_old_binary();
    ensure_runtime_dirs();
    db::init();

    let args: Vec<String> = std::env::args().collect();

    // CLI subcommands: version | check-update | update | set-password
    match args.get(1).map(|s| s.as_str()) {
        Some("version") | Some("--version") | Some("-V") => {
            println!(
                "CutLoop v{} ({}/{}, encoder: {})",
                updater::CURRENT_VERSION,
                std::env::consts::OS,
                std::env::consts::ARCH,
                renderer::encoder_name()
            );
            return;
        }
        Some("check-update") => {
            let st = updater::check_for_updates().await;
            println!("Current : v{}", st.current_version);
            println!("Latest  : {}", st.latest_version.map(|v| format!("v{v}")).unwrap_or_else(|| "none".to_string()));
            println!("Status  : {} — {}", st.status, st.message);
            if let Some(url) = st.release_url {
                println!("Release : {url}");
            }
            return;
        }
        Some("update") => {
            let force = args.iter().any(|a| a == "--force");
            println!("[*] Checking GitHub Releases for CutLoop updates...");
            match updater::apply_update(force).await {
                Ok(st) => {
                    println!("[OK] {}", st.message);
                }
                Err(e) => {
                    eprintln!("[ERROR] {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Some("set-password") => {
            let Some(pw) = args.get(2) else {
                eprintln!("Usage: cutloop set-password <password_min_8_chars>");
                std::process::exit(1);
            };
            match auth::set_password(pw) {
                Ok(()) => {
                    println!("CutLoop Studio password updated cleanly in .env");
                    return;
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
        }
        _ => {}
    }

    let settings = load_settings();
    let mut host = settings.host;
    let mut port = settings.port;

    let mut i = 1;
    while i < args.len() {
        if args[i] == "--host" && i + 1 < args.len() {
            host = args[i + 1].clone();
            i += 2;
        } else if args[i] == "--port" && i + 1 < args.len() {
            if let Ok(p) = args[i + 1].parse() {
                port = p;
            }
            i += 2;
        } else {
            i += 1;
        }
    }

    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], port)));

    println!();
    println!("======================================================");
    println!("   CutLoop v{} (100% Native Rust + mimalloc)", updater::CURRENT_VERSION);
    println!("   Web Studio : http://{addr}");
    println!("   Encoder    : {}", renderer::encoder_name());
    println!("   Password   : {}", if auth::is_password_enabled() { "LOCKED (PBKDF2)" } else { "Open (local mode)" });
    println!(
        "   Updates    : {}",
        if settings.auto_update {
            format!("AUTO-UPDATE ON (every {}m)", settings.update_check_interval_min.max(15))
        } else if settings.update_check_enabled {
            format!("Auto-check ON (every {}m)", settings.update_check_interval_min.max(15))
        } else {
            "Disabled".to_string()
        }
    );
    println!("======================================================");
    println!();

    // Start background GitHub Releases checker / auto-updater
    updater::spawn_background_watcher();

    let app = server::build_router();
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind CutLoop server address");

    let notify = updater::shutdown_notifier();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            notify.notified().await;
        })
        .await
        .expect("Server error");

    if updater::restart_requested() {
        let supervised = std::env::var("CUTLOOP_SUPERVISED")
            .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        if supervised {
            println!("[Auto-Updater] Exiting cleanly so systemd/Docker supervisor launches the new binary...");
            return;
        }
        if let Ok(exe) = std::env::current_exe() {
            let pass_args: Vec<String> = args.into_iter().skip(1).collect();
            println!("[Auto-Updater] Launching updated binary: {}", exe.display());
            let _ = Command::new(&exe).args(&pass_args).spawn();
        }
    }
}
