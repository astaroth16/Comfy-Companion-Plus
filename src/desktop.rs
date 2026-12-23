use crate::state::AppState;
use crate::tray::{self, TrayAction};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::windows::{EventLoopBuilderExtWindows, WindowExtWindows};
use tao::window::{Theme, WindowBuilder};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, WM_SETICON,
};
use wry::{NewWindowResponse, WebContext, WebViewBuilder};

#[derive(Debug, Clone, Copy)]
pub enum AppEvent {
    ShowWindow,
    OpenInBrowser,
    Exit,
}

pub fn is_local_navigation_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://127.0.0.1:")
        || lower.starts_with("http://127.0.0.1/")
        || lower == "http://127.0.0.1"
        || lower.starts_with("http://localhost:")
        || lower.starts_with("http://localhost/")
        || lower == "http://localhost"
        || lower == "about:blank"
        || lower.starts_with("data:")
        || lower.starts_with("blob:")
}

fn apply_window_icon(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None)
            .map(|m| HINSTANCE(m.0))
            .unwrap_or(HINSTANCE(0));
        let hwnd = HWND(hwnd_raw);
        if let Ok(big) = LoadImageW(
            hinstance,
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            64,
            64,
            LR_DEFAULTCOLOR,
        ) {
            if big.0 != 0 {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    WPARAM(ICON_BIG as usize),
                    LPARAM(big.0),
                );
            }
        }
        if let Ok(small) = LoadImageW(
            hinstance,
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            32,
            32,
            LR_DEFAULTCOLOR,
        ) {
            if small.0 != 0 {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    WPARAM(ICON_SMALL as usize),
                    LPARAM(small.0),
                );
            }
        }
    }
}

fn fallback_to_browser(state: Arc<AppState>, use_tray: bool, open_on_start: bool) {
    if open_on_start {
        let dash = state.dashboard_url();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(250));
            tray::open_url_or_path(&dash);
        });
    }
    if use_tray {
        tray::run_tray_loop(state);
    } else {
        while !state.is_shutdown() {
            thread::sleep(Duration::from_millis(250));
        }
    }
}

pub fn run_desktop_app(state: Arc<AppState>, use_tray: bool, open_on_start: bool) {
    let event_loop = EventLoopBuilder::<AppEvent>::with_user_event()
        .with_theme(Some(Theme::Dark))
        .build();

    let window = match WindowBuilder::new()
        .with_title("Comfy Companion Plus")
        .with_inner_size(LogicalSize::new(1360.0, 880.0))
        .with_min_inner_size(LogicalSize::new(960.0, 640.0))
        .with_visible(open_on_start)
        .with_theme(Some(Theme::Dark))
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(err) => {
            eprintln!("No se pudo crear la ventana nativa ({err}); usando navegador predeterminado...");
            fallback_to_browser(state, use_tray, open_on_start);
            return;
        }
    };

    apply_window_icon(window.hwnd());

    let webview_dir = state.data_dir.join("webview2");
    let _ = std::fs::create_dir_all(&webview_dir);
    let mut web_context = WebContext::new(Some(webview_dir));

    let dashboard_url = state.dashboard_url();
    let webview = match WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(&dashboard_url)
        .with_background_color((24, 20, 37, 255))
        .with_clipboard(true)
        .with_autoplay(true)
        .with_devtools(cfg!(debug_assertions))
        .with_new_window_req_handler(|url, _features| {
            let lower = url.to_ascii_lowercase();
            if lower.starts_with("http://") || lower.starts_with("https://") {
                tray::open_url_or_path(&url);
            }
            NewWindowResponse::Deny
        })
        .with_navigation_handler(|url| {
            if is_local_navigation_url(&url) {
                return true;
            }
            let lower = url.to_ascii_lowercase();
            if lower.starts_with("http://") || lower.starts_with("https://") {
                tray::open_url_or_path(&url);
            }
            false
        })
        .build(&window)
    {
        Ok(wv) => wv,
        Err(err) => {
            eprintln!(
                "WebView2 no disponible ({err}); abriendo en el navegador predeterminado..."
            );
            drop(window);
            fallback_to_browser(state, use_tray, open_on_start);
            return;
        }
    };

    if use_tray {
        let proxy = event_loop.create_proxy();
        let tray_state = Arc::clone(&state);
        thread::spawn(move || {
            let handler: Arc<dyn Fn(TrayAction) + Send + Sync> = Arc::new(move |action| {
                let ev = match action {
                    TrayAction::ShowWindow => AppEvent::ShowWindow,
                    TrayAction::OpenInBrowser => AppEvent::OpenInBrowser,
                    TrayAction::Exit => AppEvent::Exit,
                };
                let _ = proxy.send_event(ev);
            });
            tray::run_tray_loop_with_handler(tray_state, Some(handler));
        });
    }

    let _keep_webview_alive = webview;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if use_tray {
                    window.set_visible(false);
                } else {
                    state.request_shutdown();
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(AppEvent::ShowWindow) => {
                window.set_minimized(false);
                window.set_visible(true);
                window.set_focus();
            }
            Event::UserEvent(AppEvent::OpenInBrowser) => {
                tray::open_url_or_path(&state.dashboard_url());
            }
            Event::UserEvent(AppEvent::Exit) => {
                state.request_shutdown();
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                state.request_shutdown();
                if use_tray {
                    tray::stop_tray_loop();
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::is_local_navigation_url;

    #[test]
    fn local_navigation_allows_loopback_and_internal_schemes() {
        assert!(is_local_navigation_url("http://127.0.0.1:3800/"));
        assert!(is_local_navigation_url("http://127.0.0.1:3800/widgets/chat.html"));
        assert!(is_local_navigation_url("http://localhost:3800/"));
        assert!(is_local_navigation_url("http://localhost/auth/kick/callback"));
        assert!(is_local_navigation_url("about:blank"));
        assert!(is_local_navigation_url("blob:http://127.0.0.1:3800/abc-123"));
        assert!(is_local_navigation_url("data:text/html,<h1>ok</h1>"));
    }

    #[test]
    fn local_navigation_rejects_external_oauth_and_web_urls() {
        assert!(!is_local_navigation_url("https://accounts.google.com/o/oauth2/v2/auth"));
        assert!(!is_local_navigation_url("https://id.kick.com/oauth/authorize"));
        assert!(!is_local_navigation_url("https://id.twitch.tv/oauth2/authorize"));
        assert!(!is_local_navigation_url("https://kick.com/settings/developer"));
        assert!(!is_local_navigation_url("http://127.0.0.1.evil.example/"));
    }
}
