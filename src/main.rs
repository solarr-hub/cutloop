#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use cutloop::config::{ensure_runtime_dirs, load_settings};
use cutloop::remote::Claim;
use cutloop::{agents, auth, db, desktop, jobs, remote, renderer, scheduler, server, tasks, updater};
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::time::Duration;
use tracing_subscriber::EnvFilter;

/// Double-clicked on a Windows that opened a black window just for us? Close it. Newer versions
/// don't open one (see `build.rs`). A terminal the person is using is never touched.
#[cfg(target_os = "windows")]
fn close_our_own_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    let mut ids = [0u32; 2];
    unsafe {
        if GetConsoleProcessList(ids.as_mut_ptr(), 2) == 1 {
            FreeConsole();
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn close_our_own_console() {}

const HELP: &str = "\
CutLoop

  cutloop                    Open CutLoop
  cutloop --server           Start it without a window. Use it from a browser
  cutloop ui                 Your numbers, notes and questions, in the terminal
  cutloop start              Plan a new channel in five questions
  cutloop status             Your views, what stands out, and what to do next
  cutloop track <link>       Follow a YouTube or TikTok channel (--watch if it isn't yours)
  cutloop study <topic>      See how a niche is doing on YouTube
  cutloop tell <words>       Tell it what you think
  cutloop notes [words]      Read what it knows
  cutloop address <address>  Put your dashboard on your own domain, through Cloudflare

  To make clips, open CutLoop, or its page in a browser.

MORE:
  cutloop [--server] [--host <ip>] [--port <n>]    Pick the address and port (0.0.0.0 lets your network in)
  cutloop worker [--hub <url>] [--token <key>]     Headless worker node (Redis queue + optional HTTP hub heartbeat)
  cutloop version                      Print version + hardware encoder
  cutloop check-update                 Check GitHub Releases
  cutloop update [--force]             Download, SHA-256 verify and install the latest release
  cutloop set-password                 Lock CutLoop with a password (it asks you)
  cutloop backup                       Write a SQLite backup to data/backups/ now
  cutloop setup [--yes] [--with-remote] Auto-install FFmpeg, yt-dlp, Ollama, Whisper + AI models
  cutloop bench <links.txt> <folder> [--words] [--hours <n>]
                                       Score the picks on real streams against what viewers clipped (Twitch)
                                       or replayed (YouTube). With --words, an online AI chosen in the app is
                                       sent what was said
  cutloop face <video> <start> <end>   Show where it sees the streamer's face
  cutloop help                         Show this help

ENV:
  CUTLOOP_LOG=info|debug|cutloop=trace   Log filter (RUST_LOG also honoured)
  LOG_FORMAT=json                        Structured JSON logs for servers
";

fn init_tracing(usual: &str) {
    let filter = EnvFilter::try_from_env("CUTLOOP_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new(usual));
    let json = std::env::var("LOG_FORMAT").map(|v| v.eq_ignore_ascii_case("json")).unwrap_or(false);
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_target(false);
    if json {
        builder.json().init();
    } else {
        builder.compact().init();
    }
}

/// Resolve on Ctrl+C / SIGINT / SIGTERM, or when the terminal it runs in is closed on Windows.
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
    // Windows gives a few seconds for this. Without it the program ends on the spot, and what it had started runs on.
    #[cfg(windows)]
    let terminate = async {
        match tokio::signal::windows::ctrl_close() {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

/// Opened while another copy is running. Show that one, unless it's older than this: then somebody has
/// just updated, and would wonder why nothing changed.
fn show_the_other_one(port: u16, version: &str, window: bool) {
    if version.is_empty() || updater::is_newer(updater::CURRENT_VERSION, version) {
        cant_open("An older CutLoop is still open", &desktop::older_one_text(version), window);
    } else if window {
        return desktop::run_native_window(format!("http://127.0.0.1:{port}"), None, || {});
    } else {
        println!("CutLoop is already open: http://127.0.0.1:{port}");
    }
    // This copy isn't running, and whatever started it may want to try again.
    std::process::exit(1);
}

/// Say why there is no CutLoop to look at, in a window too if that's where the person is looking.
fn cant_open(title: &str, text: &str, window: bool) {
    eprintln!("{title}. {text}");
    if !window {
        return;
    }
    if cfg!(any(target_os = "windows", target_os = "macos")) {
        desktop::run_native_window(desktop::notice_page(title, text), None, || {});
    } else if std::io::stdin().is_terminal() {
        // Opened from the menu, the terminal it's in would be gone before anybody could read this.
        eprintln!("Press Enter to close this.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

fn main() {
    // Before anything can move the file.
    updater::exe();
    let args: Vec<String> = std::env::args().collect();
    // Asking about a command never runs it.
    if cutloop::terminal::wants_help(args.get(1..).unwrap_or_default()) {
        print!("{HELP}");
        return;
    }
    let command = args.get(1).map(String::as_str).filter(|c| cutloop::terminal::COMMANDS.contains(c));
    // Make tools installed by the Setup Wizard (CUTLOOP_HOME/tools, winget, Homebrew) visible to
    // every subprocess — must run before any thread exists.
    cutloop::installer::prepare_tool_path();
    // Asking for the version doesn't make a folder or a database.
    if matches!(args.get(1).map(String::as_str), Some("version" | "--version" | "-V")) {
        println!("CutLoop v{} ({}/{}, encoder: {}, schema v{})", updater::CURRENT_VERSION, std::env::consts::OS, std::env::consts::ARCH, renderer::encoder_name(), db::SCHEMA_VERSION);
        return;
    }
    // Log lines would only get in the way of a command someone typed.
    init_tracing(match command {
        Some("ui") => "off",
        Some(_) => "error",
        None => "info",
    });
    updater::cleanup_old_binary();
    ensure_runtime_dirs();
    db::init();
    agents::ensure_agent_vault();
    cutloop::library::install();
    cutloop::workflows::ensure_default_workflow();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    if let Some(c) = command {
        if let Err(e) = cutloop::terminal::run(&rt, c, &args[2..]) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    match args.get(1).map(|s| s.as_str()) {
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
        Some("face") => {
            match rt.block_on(cutloop::facecam::command(&args[2..])) {
                Ok(s) => println!("{s}"),
                Err(e) => {
                    eprintln!("{e}");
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
                match updater::apply_update(force).await.and_then(|st| updater::outcome(&st)) {
                    Ok(said) => println!("[OK] {said}"),
                    Err(e) => {
                        eprintln!("[ERROR] {e}");
                        std::process::exit(1);
                    }
                }
            });
            return;
        }
        Some("set-password") => {
            // Typing it on the command line still works, but leaves it in the terminal's history.
            match args.get(2).map(|pw| auth::set_password(pw)).unwrap_or_else(cutloop::terminal::new_password) {
                Ok(()) => println!("Password set."),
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
                comps = cutloop::installer::COMPONENTS.iter().filter(|c| **c != "obsidian").map(|s| s.to_string()).collect();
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
                            eprintln!("  [FAILED] {}: {}", f["name"].as_str().or(f["id"].as_str()).unwrap_or(""), f["error"].as_str().unwrap_or(""));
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
                    cutloop::calm::watch();
                    cutloop::calm::keep_awake();
                    jobs::start_workers();
                }
                shutdown_signal().await;
                tracing::info!("worker shutting down");
                jobs::request_shutdown();
                db::mark_interrupted_jobs();
            });
            return;
        }
        Some(other) if !other.starts_with('-') => {
            eprintln!("I don't know the command {other}. See them all with: cutloop help");
            std::process::exit(2);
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
    // A Linux with a screen opens the browser instead.
    let screen = cfg!(any(target_os = "windows", target_os = "macos")) || ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
    let mut headless = env_no_browser || !screen;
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
            eprintln!("I don't know {}, so I'm leaving it out. See what there is with: cutloop help", args[i]);
            i += 1;
        }
    }
    let use_native_window = !headless || explicit_desktop;
    if use_native_window {
        close_our_own_console();
    }
    if let Some(version) = remote::already_open(port) {
        return show_the_other_one(port, &version, use_native_window);
    }
    let lock = match remote::claim_folder(Duration::from_secs(8)) {
        Claim::Ours(lock) => lock,
        Claim::Open { port, version } => return show_the_other_one(port, &version, use_native_window),
        Claim::Busy => {
            cant_open("Another CutLoop is using the same files", "It isn't answering. Close it, or restart the computer if you can't find it, then open CutLoop again.", use_native_window);
            std::process::exit(1);
        }
    };
    if use_native_window && let Ok(ip) = host.parse() {
        port = remote::free_port(ip, port);
    }
    let addr: SocketAddr = format!("{host}:{port}").parse().unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], port)));

    println!();
    println!("  CutLoop {}", updater::CURRENT_VERSION);
    println!("  Open       http://{}", if addr.ip().is_unspecified() { format!("127.0.0.1:{}", addr.port()) } else { addr.to_string() });
    println!("  Encoder    {}", renderer::encoder_name());
    println!("  Password   {}", if auth::is_password_enabled() { "on" } else { "off" });
    if !addr.ip().is_loopback() && !auth::is_password_enabled() {
        println!();
        println!("  Anybody on your network can use this CutLoop. Lock it: cutloop set-password");
    }
    println!("  Stop it with Ctrl+C");
    println!();

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<u16, String>>();
    let server_args = args.clone();
    let (ended_tx, ended_rx) = std::sync::mpsc::channel::<()>();
    let server_handle = std::thread::spawn(move || {
        // Dropped at the very end, whichever way this goes. The window waits for that.
        let _ended = ended_tx;
        let served = rt.block_on(async move {
            // Before any job is looked at: a copy that can't start mustn't touch another one's.
            let listener = match tokio::net::TcpListener::bind(addr).await {
                Ok(l) => l,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("failed to bind {addr}: {e}")));
                    return false;
                }
            };
            let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(addr.port());
            remote::set_port(bound_port);
            remote::note_port(bound_port);

            cutloop::calm::watch();
            cutloop::calm::keep_awake();
            jobs::start_workers();
            tokio::spawn(cutloop::installer::autostart_ollama_if_configured());
            updater::spawn_background_watcher();
            tasks::spawn_telemetry_broadcaster();
            tasks::spawn_backup_scheduler();
            scheduler::spawn_scheduler();

            let _ = ready_tx.send(Ok(bound_port));

            tokio::spawn(async {
                shutdown_signal().await;
                tracing::info!("shutdown signal received — stopping gracefully");
                remote::stop_tunnel();
                updater::trigger_shutdown();
            });

            let mut stop = jobs::shutdown_signal();
            server::serve(listener, server::build_router(), async move { drop(stop.wait_for(|s| *s).await) }, Duration::from_millis(1500)).await;
            true
        });
        if !served {
            return;
        }
        // Every way to stop (signal, page, window, restart) comes through here, and all of it together
        // has to fit in the few seconds a closed window waits.
        // The next CutLoop wouldn't know about this tunnel, so nobody could turn it off.
        remote::stop_tunnel();
        // Looked up while they still hang together: once a job is dropped, what its program had
        // started can't be traced back to us.
        let helpers = updater::helpers();
        rt.shutdown_timeout(Duration::from_secs(1));
        let interrupted = db::mark_interrupted_jobs();
        if interrupted > 0 {
            tracing::warn!(interrupted, "jobs were interrupted by shutdown — retry them from the Studio");
        }
        cutloop::installer::stop_managed_ollama();
        updater::stop_helpers(&helpers);
        // The next copy waits for this.
        drop(lock);
        tracing::info!("CutLoop stopped");
        if updater::restart_requested() {
            let supervised = std::env::var("CUTLOOP_SUPERVISED")
                .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false);
            if !supervised {
                updater::start_again(server_args.get(1..).unwrap_or_default());
            }
        }
    });

    let bound_port = match ready_rx.recv() {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            tracing::error!(error = %e, "CutLoop failed to start");
            cant_open("CutLoop couldn't start", &format!("It can't use {addr} on this computer. Something else may be using it. Close that, or restart the computer, then open CutLoop again."), use_native_window);
            std::process::exit(1);
        }
        Err(_) => std::process::exit(1),
    };

    if use_native_window {
        let launch_url = format!("http://127.0.0.1:{bound_port}");
        // Must run on the OS main thread for Windows WebView2 & macOS AppKit!
        desktop::run_native_window(launch_url, Some(ended_rx), || {
            remote::stop_tunnel();
            updater::trigger_shutdown();
        });
    }

    let _ = server_handle.join();
}
