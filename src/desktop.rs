//! Real Native Desktop Application Window (`tao` + `wry` — Microsoft Edge WebView2 on Windows,
//! Apple WKWebView on macOS).
//!
//! Double-clicking `cutloop.exe` opens a genuine standalone native desktop app window with
//! dark-mode frame, zero browser URL bar, zero Chrome dependency, and clean graceful shutdown
//! when the window closes. On Linux headless servers (e.g. Ubuntu/Docker), desktop mode falls
//! back cleanly to server mode without requiring GTK/X11 libraries.

use std::sync::mpsc::Receiver;

/// How long the program may take to finish once its window is closed.
#[cfg(any(target_os = "windows", target_os = "macos"))]
const LAST_WORK: std::time::Duration = std::time::Duration::from_secs(5);

/// Where a link that asks for its own window goes.
#[cfg(any(target_os = "windows", target_os = "macos", test))]
#[derive(Debug, PartialEq)]
enum Opens {
    Here,
    /// The person's own browser, where they're logged in and their passwords are.
    TheirBrowser(String),
    Nowhere,
}

/// `home` is CutLoop's own address. Whole addresses are compared, so a look-alike doesn't pass.
#[cfg(any(target_os = "windows", target_os = "macos", test))]
fn opens(link: &str, home: &str) -> Opens {
    let Ok(u) = reqwest::Url::parse(link) else { return Opens::Nowhere };
    let ours = reqwest::Url::parse(home).is_ok_and(|h| u.origin() == h.origin());
    match u.scheme() {
        "http" | "https" | "blob" if ours => Opens::Here,
        "http" | "https" => Opens::TheirBrowser(u.into()),
        _ => Opens::Nowhere,
    }
}

/// The first window's width and height, and whether to fill the screen instead. `screen` is in the
/// same units, after Windows' own scaling.
#[cfg(any(target_os = "windows", target_os = "macos", test))]
fn first_size(screen: Option<(f64, f64)>) -> (f64, f64, bool) {
    let (w, h) = (1420.0, 880.0);
    // Room for the frame and the taskbar.
    let Some((sw, sh)) = screen.map(|(sw, sh)| (sw - 40.0, sh - 100.0)) else { return (w, h, false) };
    (w.min(sw).max(SMALLEST.0), h.min(sh).max(SMALLEST.1), sw < w || sh < h)
}

/// The page still works at this size.
#[cfg(any(target_os = "windows", target_os = "macos", test))]
const SMALLEST: (f64, f64) = (640.0, 480.0);

/// A page with only a few words on it, for when CutLoop can't open. The words are never from outside.
pub fn notice_page(title: &str, text: &str) -> String {
    let page = format!(
        "<!doctype html><meta charset=utf-8><title>CutLoop</title>\
         <body style='margin:0;min-height:100vh;display:grid;place-content:center;background:#24101d;color:#fdeee4;font:18px/1.5 Segoe UI,system-ui,sans-serif'>\
         <main style='max-width:560px;padding:24px'><h1 style='font-size:28px;margin:0 0 12px'>{title}</h1><p>{text}</p></main>"
    );
    format!("data:text/html;base64,{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, page))
}

/// `version` comes from whatever answered, so only what a version is made of is repeated.
pub fn older_one_text(version: &str) -> String {
    let v: String = version.chars().filter(|c| c.is_ascii_alphanumeric() || ".-+".contains(*c)).take(20).collect();
    let which = if v.is_empty() { String::new() } else { format!("It's version {v}, and this one is {}. ", crate::updater::CURRENT_VERSION) };
    format!("{which}Close the older one, then open CutLoop again. If you can't find it, restart the computer first.")
}

/// Show `url` in a window of its own, and end the program when that window is closed.
///
/// `ended` hears when the server in this program is done (or gone), after which the window closes
/// too: that's how an update or a stop from the page leaves no dead window behind. Closing the window
/// calls `on_close` and waits for the same word, up to [`LAST_WORK`]. Without a server in this program
/// it's `None`, and there is nothing to wait for.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn run_native_window(url: String, ended: Option<Receiver<()>>, on_close: impl FnOnce() + Send + 'static) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use tao::dpi::LogicalSize;
    use tao::event::{Event, StartCause, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::window::WindowBuilder;
    use wry::WebViewBuilder;

    let event_loop = EventLoopBuilder::<()>::with_user_event().build();
    let screen = event_loop.primary_monitor().map(|m| m.size().to_logical::<f64>(m.scale_factor())).map(|s| (s.width, s.height));
    let (width, height, fill) = first_size(screen);
    let window = match WindowBuilder::new()
        .with_title("CutLoop")
        .with_inner_size(LogicalSize::new(width, height))
        .with_min_inner_size(LogicalSize::new(SMALLEST.0, SMALLEST.1))
        .with_maximized(fill)
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = %e, "Native window creation failed — falling back to default browser");
            crate::remote::launch_desktop_window(&url);
            return;
        }
    };

    // The page's own background before HTML paints (zero white flash on startup)
    let home = url.clone();
    let webview_res = WebViewBuilder::new()
        .with_url(&url)
        .with_hotkeys_zoom(true)
        .with_new_window_req_handler(move |link| match opens(&link, &home) {
            Opens::Here => true,
            Opens::TheirBrowser(link) => {
                if let Err(e) = crate::library::start_link(&link) {
                    tracing::warn!(error = %e, "couldn't open a link in the browser");
                }
                false
            }
            Opens::Nowhere => false,
        })
        .with_background_color((36, 16, 29, 255))
        .with_devtools(cfg!(debug_assertions))
        .build(&window);

    let mut webview = match webview_res {
        Ok(wv) => Some(wv),
        Err(e) => {
            tracing::warn!(error = %e, "WebView2/WKWebView init failed — opening browser fallback");
            crate::remote::launch_desktop_window(&url);
            return;
        }
    };

    let done = Arc::new(AtomicBool::new(ended.is_none()));
    if let Some(ended) = ended {
        let (done, tell) = (done.clone(), event_loop.create_proxy());
        std::thread::spawn(move || {
            let _ = ended.recv();
            done.store(true, Ordering::SeqCst);
            let _ = tell.send_event(());
        });
    }
    let mut close_cb = Some(on_close);
    // `run` ends the whole program when the loop does, so whatever has to happen first happens in here.
    event_loop.run(move |event, _, control_flow| match event {
        // It keeps to this until told otherwise, instead of asking over and over.
        Event::NewEvents(StartCause::Init) => *control_flow = ControlFlow::Wait,
        Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
            window.set_visible(false);
            // Its open connections go with it.
            drop(webview.take());
            if let Some(cb) = close_cb.take() {
                cb();
            }
            *control_flow = if done.load(Ordering::SeqCst) { ControlFlow::Exit } else { ControlFlow::WaitUntil(Instant::now() + LAST_WORK) };
        }
        Event::UserEvent(()) => {
            window.set_visible(false);
            drop(webview.take());
            close_cb = None;
            *control_flow = ControlFlow::Exit;
        }
        // Only ever waited for after the window was closed.
        Event::NewEvents(StartCause::ResumeTimeReached { .. }) => *control_flow = ControlFlow::Exit,
        Event::LoopDestroyed => {
            // Quitting from the Mac's Dock comes straight here.
            if let Some(cb) = close_cb.take() {
                cb();
                let until = Instant::now() + LAST_WORK;
                while !done.load(Ordering::SeqCst) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            if !done.load(Ordering::SeqCst) {
                tracing::warn!("CutLoop didn't finish in time, so it's stopped here");
                crate::updater::stop_helpers(&[]);
            }
        }
        _ => {}
    });
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn run_native_window(url: String, _ended: Option<Receiver<()>>, _on_close: impl FnOnce() + Send + 'static) {
    crate::remote::launch_desktop_window(&url);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outside_links_go_to_the_persons_browser() {
        let home = "http://127.0.0.1:8420";
        let to = |link: &str| opens(link, home);
        let out = |link: &str| Opens::TheirBrowser(link.into());
        assert_eq!(to("http://127.0.0.1:8420/notes?open=x"), Opens::Here);
        assert_eq!(to("blob:http://127.0.0.1:8420/6ff42ae2"), Opens::Here);
        assert_eq!(to("https://studio.youtube.com/"), out("https://studio.youtube.com/"));
        // These only start like CutLoop's own address.
        assert_eq!(opens("http://127.0.0.1:8420/", "http://127.0.0.1:842"), out("http://127.0.0.1:8420/"));
        assert_eq!(to("http://127.0.0.1:9000/"), out("http://127.0.0.1:9000/"));
        assert_eq!(to("http://127.0.0.1:8420.evil.com/"), Opens::Nowhere, "not an address at all");
        assert_eq!(to("http://127.0.0.1.evil.com:8420/"), out("http://127.0.0.1.evil.com:8420/"));
        assert_eq!(to("http://127.0.0.1:8420@evil.com/"), out("http://127.0.0.1:8420@evil.com/"));
        for no in ["", "about:blank", "javascript:alert(1)", "file:///C:/Windows/win.ini", "blob:https://evil.com/x", "ms-settings:", "data:text/html,hi"] {
            assert_eq!(to(no), Opens::Nowhere, "{no}");
        }
    }

    #[test]
    fn an_older_copy_is_named_and_nothing_else_it_says_is_repeated() {
        let said = older_one_text("1.8.0");
        assert!(said.contains("version 1.8.0") && said.contains(crate::updater::CURRENT_VERSION) && said.contains("Close the older one"), "{said}");
        assert!(older_one_text("").starts_with("Close the older one"));
        assert!(!older_one_text("1<script>alert(1)</script>").contains(['<', '(']));
    }

    #[test]
    fn the_first_window_fits_the_screen() {
        assert_eq!(first_size(None), (1420.0, 880.0, false));
        assert_eq!(first_size(Some((2560.0, 1440.0))), (1420.0, 880.0, false));
        assert_eq!(first_size(Some((1920.0, 1080.0))), (1420.0, 880.0, false));
        // The same laptop screen at 125% and 150%.
        for (sw, sh) in [(1536.0, 864.0), (1280.0, 720.0), (1366.0, 768.0), (1093.0, 614.0)] {
            let (w, h, fill) = first_size(Some((sw, sh)));
            assert!(fill && w <= sw && h <= sh - 80.0, "{sw}x{sh}: {w}x{h}");
        }
        assert_eq!(first_size(Some((300.0, 200.0))), (640.0, 480.0, true));
    }
}
