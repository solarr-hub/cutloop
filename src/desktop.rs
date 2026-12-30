//! Real Native Desktop Application Window (`tao` + `wry` — Microsoft Edge WebView2 on Windows,
//! Apple WKWebView on macOS).
//!
//! Double-clicking `cutloop.exe` opens a genuine standalone native desktop app window with
//! dark-mode frame, zero browser URL bar, zero Chrome dependency, and clean graceful shutdown
//! when the window closes. On Linux headless servers (e.g. Ubuntu/Docker), desktop mode falls
//! back cleanly to server mode without requiring GTK/X11 libraries.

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

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn run_native_window(url: String, on_close: impl FnOnce() + Send + 'static) {
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoop};
    use tao::window::WindowBuilder;
    use wry::WebViewBuilder;

    let event_loop = EventLoop::new();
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

    let _webview = match webview_res {
        Ok(wv) => wv,
        Err(e) => {
            tracing::warn!(error = %e, "WebView2/WKWebView init failed — opening browser fallback");
            crate::remote::launch_desktop_window(&url);
            return;
        }
    };

    let mut close_cb = Some(on_close);
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            if let Some(cb) = close_cb.take() {
                cb();
            }
            *control_flow = ControlFlow::Exit;
        }
    });
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn run_native_window(url: String, _on_close: impl FnOnce() + Send + 'static) {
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
