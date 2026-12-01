//! Real Native Desktop Application Window (`tao` + `wry` — Microsoft Edge WebView2 on Windows,
//! Apple WKWebView on macOS).
//!
//! Double-clicking `cutloop.exe` opens a genuine standalone native desktop app window with
//! dark-mode frame, zero browser URL bar, zero Chrome dependency, and clean graceful shutdown
//! when the window closes. On Linux headless servers (e.g. Ubuntu/Docker), desktop mode falls
//! back cleanly to server mode without requiring GTK/X11 libraries.

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn run_native_window(url: String, on_close: impl FnOnce() + Send + 'static) {
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoop};
    use tao::window::WindowBuilder;
    use wry::WebViewBuilder;

    let event_loop = EventLoop::new();
    let window = match WindowBuilder::new()
        .with_title("CutLoop Studio — AI Video Factory")
        .with_inner_size(LogicalSize::new(1420.0_f64, 880.0_f64))
        .with_min_inner_size(LogicalSize::new(960.0_f64, 640.0_f64))
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = %e, "Native window creation failed — falling back to default browser");
            crate::remote::launch_desktop_window(&url);
            return;
        }
    };

    // Dark obsidian background before HTML paints (zero white flash on startup)
    let webview_res = WebViewBuilder::new()
        .with_url(&url)
        .with_background_color((7, 10, 16, 255))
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
