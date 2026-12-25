#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use cutloop::config::{ensure_runtime_dirs, load_settings};
use cutloop::{agents, auth, db, desktop, jobs, renderer, scheduler, server, tasks, updater};
use std::net::SocketAddr;
use std::process::Command;
use tracing_subscriber::EnvFilter;

#[cfg(all(target_os = "windows", not(debug_assertions)))]
fn attach_parent_console_if_cli() {
    // Re-attach stdout/stderr when launched from PowerShell/CMD so CLI subcommands & --server
    // still print cleanly, while double-clicking cutloop.exe in Explorer shows ZERO black terminal!
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(all(target_os = "windows", not(debug_assertions))))]
fn attach_parent_console_if_cli() {}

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
  cutloop setup [--yes] [--with-remote] Auto-install FFmpeg, yt-dlp, Ollama, Whisper + AI models
  cutloop bench <links.txt> <folder> [--words] [--hours <n>]
                                       Score the picks on real streams against YouTube's most-replayed data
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

fn main() {
    attach_parent_console_if_cli();
    // Make tools installed by the Setup Wizard (CUTLOOP_HOME/tools, winget, Homebrew) visible to
    // every subprocess — must run before any thread exists.
    cutloop::installer::prepare_tool_path();
    init_tracing();
    updater::cleanup_old_binary();
    ensure_runtime_dirs();
    db::init();
    agents::ensure_agent_vault();
    cutloop::workflows::ensure_default_workflow();

    let args: Vec<String> = std::env::args().collect();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    match args.get(1).map(|s| s.as_str()) {
        Some("help") | Some("--help") | Some("-h") => {
            print!("{HELP}");
            return;
        }
        Some("version") | Some("--version") | Some("-V") => {
            println!("CutLoop v{} ({}/{}, encoder: {}, schema v{})", updater::CURRENT_VERSION, std::env::consts::OS, std::env::consts::ARCH, renderer::encoder_name(), db::schema_version());
            return;
        }
        Some("bench") => {
            let (Some(list), Some(dir)) = (args.get(2), args.get(3)) else {
                eprintln!("[ERROR] Usage: cutloop bench <links.txt> <folder> [--words] [--hours <n>]");
                std::process::exit(1);
            };
            let hours = args.iter().position(|a| a == "--hours").and_then(|i| args.get(i + 1)).and_then(|h| h.parse().ok()).unwrap_or(f64::MAX);
            let words = args.iter().any(|a| a == "--words");
            match rt.block_on(cutloop::bench::run(list.as_ref(), dir.as_ref(), words, hours)) {
                Ok(r) => println!("\n{r}"),
                Err(e) => {
                    eprintln!("[ERROR] {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Some("check-update") => {
            rt.block_on(async {
                let st = updater::check_for_updates().await;
                println!("Current : v{}", st.current_version);
                println!("Latest  : {}", st.latest_version.map(|v| format!("v{v}")).unwrap_or_else(|| "none".to_string()));
                println!("Status  : {} — {}", st.status, st.message);
                if let Some(url) = st.release_url {
                    println!("Release : {url}");
                }
            });
            return;
        }
        Some("update") => {
            let force = args.iter().any(|a| a == "--force");
            println!("[*] Checking GitHub Releases for CutLoop updates...");
            rt.block_on(async {
                match updater::apply_update(force).await {
                    Ok(st) => println!("[OK] {}", st.message),
                    Err(e) => {
                        eprintln!("[ERROR] {e}");
                        std::process::exit(1);
                    }
                }
            });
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
        Some("setup") => {
            let yes = args.iter().any(|a| a == "--yes" || a == "-y");
            let mut comps: Vec<String> = Vec::new();
            if args.iter().any(|a| a == "--with-remote") {
                comps = cutloop::installer::COMPONENTS.iter().map(|s| s.to_string()).collect();
            }
            rt.block_on(async {
                let rep = cutloop::installer::component_report().await;
                println!("CutLoop setup — {} / {} · hardware tier: {}", rep["os"].as_str().unwrap_or("?"), rep["arch"].as_str().unwrap_or("?"), rep["tier"].as_str().unwrap_or("?"));
                for c in rep["components"].as_array().cloned().unwrap_or_default() {
                    let mark = if c["installed"].as_bool().unwrap_or(false) { "[ok]" } else if !c["supported"].as_bool().unwrap_or(true) { "[n/a]" } else { "[missing]" };
                    println!("  {mark:<10} {}", c["name"].as_str().unwrap_or(""));
                }
                println!("  Download needed: ~{} GB · free disk: {} GB", rep["missing_download_gb"], rep["free_disk_gb"]);
                if !yes {
                    println!("
Run `cutloop setup --yes` to install everything missing (add --with-remote for cloudflared).");
                    return;
                }
                let ctx = cutloop::jobs::JobCtx::detached();
                match cutloop::installer::install(&ctx, &comps, None, None).await {
                    Ok(r) => {
                        println!("
[OK] {}", r["summary"].as_str().unwrap_or("done"));
                        for f in r["failed"].as_array().cloned().unwrap_or_default() {
                            eprintln!("  [FAILED] {}: {}", f["id"].as_str().unwrap_or(""), f["error"].as_str().unwrap_or(""));
                        }
                    }
                    Err(e) => {
                        eprintln!("[ERROR] {e}");
                        std::process::exit(1);
                    }
                }
                cutloop::installer::stop_managed_ollama();
            });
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
            rt.block_on(async {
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
            });
            return;
        }
        _ => {}
    }

    let settings = load_settings();
    let mut host = settings.host.clone();
    let mut port = settings.port;
    let env_no_browser = std::env::var("CUTLOOP_NO_BROWSER")
        .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    // On Windows & macOS, double-clicking cutloop opens the REAL native desktop window by default!
    // Pass --server / --headless / --no-browser (or set CUTLOOP_NO_BROWSER=1) for headless server mode.
    let mut headless = env_no_browser || !cfg!(any(target_os = "windows", target_os = "macos"));
    let mut explicit_desktop = false;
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
            explicit_desktop = true;
            headless = false;
            i += 1;
        } else if matches!(args[i].as_str(), "--server" | "--headless" | "--no-browser") {
            headless = true;
            i += 1;
        } else {
            i += 1;
        }
    }
    let use_native_window = !headless || explicit_desktop;
    let addr: SocketAddr = format!("{host}:{port}").parse().unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], port)));

    println!();
    println!("======================================================");
    println!("   CutLoop v{} (100% Native Rust + mimalloc)", updater::CURRENT_VERSION);
    println!("   Web Studio : http://{addr}");
    println!("   App Window : {}", if use_native_window { "Native Desktop App (WebView2/WKWebView)" } else { "Headless Server Mode" });
    println!("   Encoder    : {}", renderer::encoder_name());
    println!("   Workers    : {} ({} queue)", settings.max_concurrent_workers, settings.queue_backend);
    println!("   Password   : {}", if auth::is_password_enabled() { "LOCKED (PBKDF2)" } else { "Open (local mode)" });
    println!("======================================================");
    println!();

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<u16, String>>();
    let server_args = args.clone();
    let server_handle = std::thread::spawn(move || {
        rt.block_on(async move {
            jobs::start_workers();
            tokio::spawn(cutloop::installer::autostart_ollama_if_configured());
            updater::spawn_background_watcher();
            tasks::spawn_telemetry_broadcaster();
            tasks::spawn_backup_scheduler();
            scheduler::spawn_scheduler();

            let app = server::build_router();
            let listener = match tokio::net::TcpListener::bind(addr).await {
                Ok(l) => l,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("failed to bind {addr}: {e}")));
                    return;
                }
            };
            let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(addr.port());
            let _ = ready_tx.send(Ok(bound_port));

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
            // Every shutdown path (signal, API, window close, restart) ends here: never leave the
            // `ollama serve` we started running in the background.
            cutloop::installer::stop_managed_ollama();
            if updater::restart_requested() {
                let supervised = std::env::var("CUTLOOP_SUPERVISED")
                    .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes"))
                    .unwrap_or(false);
                if !supervised && let Ok(exe) = std::env::current_exe() {
                    let pass_args: Vec<String> = server_args.into_iter().skip(1).collect();
                    let _ = Command::new(&exe).args(&pass_args).spawn();
                }
            }
            tracing::info!("CutLoop stopped");
        });
    });

    let bound_port = match ready_rx.recv() {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            tracing::error!(error = %e, "CutLoop failed to start");
            eprintln!("[ERROR] {e}");
            std::process::exit(1);
        }
        Err(_) => std::process::exit(1),
    };

    if use_native_window {
        let launch_url = format!("http://127.0.0.1:{bound_port}");
        // Must run on the OS main thread for Windows WebView2 & macOS AppKit!
        desktop::run_native_window(launch_url, || {
            cutloop::remote::stop_tunnel();
            updater::trigger_shutdown();
        });
    }

    let _ = server_handle.join();
}
