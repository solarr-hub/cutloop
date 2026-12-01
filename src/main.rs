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
mod vault;

use config::{ensure_runtime_dirs, load_settings};
use std::net::SocketAddr;

#[tokio::main]
async fn main() {
    ensure_runtime_dirs();
    db::init();

    let args: Vec<String> = std::env::args().collect();

    // CLI subcommand: cutloop set-password <new_password>
    if args.get(1).map(|s| s.as_str()) == Some("set-password") {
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
    println!("   CutLoop v{} (100% Native Rust + mimalloc)", env!("CARGO_PKG_VERSION"));
    println!("   Web Studio : http://{addr}");
    println!("   Encoder    : {}", renderer::encoder_name());
    println!("   Password   : {}", if auth::is_password_enabled() { "LOCKED (PBKDF2)" } else { "Open (local mode)" });
    println!("======================================================");
    println!();

    let app = server::build_router();
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind CutLoop server address");
    axum::serve(listener, app).await.expect("Server error");
}
