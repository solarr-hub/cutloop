#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use cutloop::config::{ensure_runtime_dirs, load_settings};
use cutloop::{agents, auth, db, jobs, renderer, scheduler, server, tasks, updater};
use std::net::SocketAddr;
use std::process::Command;
use tracing_subscriber::EnvFilter;

const HELP: &str = "\
CutLoop — native Rust AI Video Studio

USAGE:
  cutloop [--host <ip>] [--port <n>] [--desktop]   Start Web Studio (--desktop opens native app window)
  cutloop worker [--hub <url>] [--token <key>]     Headless worker node (Redis queue + optional HTTP hub heartbeat)
  cutloop version                      Print version + hardware encoder
  cutloop check-update                 Check GitHub Releases
  cutloop update [--force]             Download, SHA-256 verify and install the latest release
  cutloop set-password <password>      Lock the Studio (PBKDF2-SHA256, min 8 chars)
  cutloop backup                       Write a SQLite backup to data/backups/ now
  cutloop help                         Show this help

ENV:
  CUTLOOP_LOG=info|debug|cutloop=trace   Log filter (RUST_LOG also honoured)
  LOG_FORMAT=json                        Structured JSON logs for servers
";

fn init_tracing() {
    let filter = EnvFilter::try_from_env("CUTLOOP_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("info"));
    let json = std::env::var("LOG_FORMAT").map(|v| v.eq_ignore_ascii_case("json")).unwrap_or(false);
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_target(false);
    if json {
        builder.json().init();
    } else {
        builder.compact().init();
    }
}

/// Resolve on Ctrl+C / SIGINT / SIGTERM.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[tokio::main]
async fn main() {
    init_tracing();
    updater::cleanup_old_binary();
    ensure_runtime_dirs();
    db::init();
    agents::ensure_agent_vault();
    cutloop::workflows::ensure_default_workflow();

    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("help") | Some("--help") | Some("-h") => {
            print!("{HELP}");
            return;
        }
        Some("version") | Some("--version") | Some("-V") => {
            println!("CutLoop v{} ({}/{}, encoder: {}, schema v{})", updater::CURRENT_VERSION, std::env::consts::OS, std::env::consts::ARCH, renderer::encoder_name(), db::schema_version());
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
                Ok(st) => println!("[OK] {}", st.message),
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
                Ok(()) => println!("CutLoop Studio password updated cleanly in .env"),
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Some("backup") => {
            match server::run_backup_now() {
                Ok(p) => println!("[OK] SQLite backup written to {}", p.display()),
                Err(e) => {
                    eprintln!("[ERROR] {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Some("worker") => {
            let s = load_settings();
            let hub = args.windows(2).find(|w| w[0] == "--hub").map(|w| w[1].clone());
            let tok = args.windows(2).find(|w| w[0] == "--token").map(|w| w[1].clone()).unwrap_or_else(|| s.worker_hub_token.clone());
            if s.queue_backend != "redis" && hub.is_none() {
                eprintln!("[ERROR] `cutloop worker` needs QUEUE_BACKEND=redis (and REDIS_URL) or `--hub <url>` to connect to CutLoop HQ.");
                std::process::exit(1);
            }
            if let Some(hub_url) = hub {
                let node = cutloop::config::node_id();
                let enc = renderer::encoder_name().to_string();
                tokio::spawn(async move {
                    let client = reqwest::Client::new();
                    let url = format!("{}/api/worker/heartbeat", hub_url.trim_end_matches('/'));
                    loop {
                        let snap = tokio::task::spawn_blocking(cutloop::telemetry::snapshot).await.unwrap_or_default();
                        let body = serde_json::json!({
                            "id": node,
                            "name": node,
                            "capabilities": {"encoder": enc, "cpu_cores": snap["cpu"]["logical_cores"], "memory_gb": snap["memory"]["total_gb"], "gpus": snap["gpus"]},
                            "status": "online"
                        });
                        let mut req = client.post(&url).json(&body);
                        if !tok.is_empty() {
                            req = req.header("x-cutloop-worker-token", &tok);
                        }
                        let _ = req.send().await;
                        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                    }
                });
            }
            tracing::info!(node = %cutloop::config::node_id(), workers = s.max_concurrent_workers, "CutLoop headless worker node starting");
            if s.queue_backend == "redis" {
                jobs::start_workers();
            }
            shutdown_signal().await;
            tracing::info!("worker shutting down");
            jobs::request_shutdown();
            db::mark_interrupted_jobs();
            return;
        }
        _ => {}
    }

    let settings = load_settings();
    let mut host = settings.host.clone();
    let mut port = settings.port;
    let mut desktop_mode = false;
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
        } else if args[i] == "--desktop" {
            desktop_mode = true;
            i += 1;
        } else {
            i += 1;
        }
    }
    let addr: SocketAddr = format!("{host}:{port}").parse().unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], port)));

    println!();
    println!("======================================================");
    println!("   CutLoop v{} (100% Native Rust + mimalloc)", updater::CURRENT_VERSION);
    println!("   Web Studio : http://{addr}");
    println!("   Encoder    : {}", renderer::encoder_name());
    println!("   Workers    : {} ({} queue)", settings.max_concurrent_workers, settings.queue_backend);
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
    if !addr.ip().is_loopback() && !auth::is_password_enabled() {
        tracing::warn!("Studio is listening on {addr} WITHOUT a password — run `cutloop set-password` before exposing it.");
    }

    jobs::start_workers();
    updater::spawn_background_watcher();
    tasks::spawn_telemetry_broadcaster();
    tasks::spawn_backup_scheduler();
    scheduler::spawn_scheduler();

    let app = server::build_router();
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(error = %e, "failed to bind {addr} — is another CutLoop already running?");
            std::process::exit(1);
        }
    };

    if desktop_mode {
        let launch_url = format!("http://127.0.0.1:{}", addr.port());
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            cutloop::remote::launch_desktop_window(&launch_url);
        });
    }

    // Ctrl+C / SIGTERM → graceful shutdown (in-flight HTTP finishes, workers & tunnels stop cleanly).
    tokio::spawn(async {
        shutdown_signal().await;
        tracing::info!("shutdown signal received — stopping gracefully");
        cutloop::remote::stop_tunnel();
        updater::trigger_shutdown();
    });

    let notify = updater::shutdown_notifier();
    if let Err(e) = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move { notify.notified().await })
        .await
    {
        tracing::error!(error = %e, "server error");
    }
    let interrupted = db::mark_interrupted_jobs();
    if interrupted > 0 {
        tracing::warn!(interrupted, "jobs were interrupted by shutdown — retry them from the Studio");
    }

    if updater::restart_requested() {
        let supervised = std::env::var("CUTLOOP_SUPERVISED").map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes")).unwrap_or(false);
        if supervised {
            tracing::info!("auto-updater: exiting so systemd/Docker launches the new binary");
            return;
        }
        if let Ok(exe) = std::env::current_exe() {
            let pass_args: Vec<String> = args.into_iter().skip(1).collect();
            tracing::info!(exe = %exe.display(), "auto-updater: launching updated binary");
            let _ = Command::new(&exe).args(&pass_args).spawn();
        }
    }
    tracing::info!("CutLoop stopped");
}
