use crate::state::AppState;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, BOOL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HBRUSH,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, HICON,
    HMENU, ICONINFO, IMAGE_ICON, LoadImageW, LR_DEFAULTCOLOR, MF_CHECKED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    OpenInBrowser,
    Exit,
}

const WM_TRAY_ICON: u32 = WM_USER + 1;
const WM_SHOW_EXISTING_WINDOW: u32 = WM_USER + 2;
const ID_TRAY_OPEN_DASHBOARD: usize = 1001;
const ID_TRAY_COPY_MUSIC_URL: usize = 1002;
const ID_TRAY_COPY_ALERTS_URL: usize = 1003;
const ID_TRAY_OPEN_SKINS: usize = 1004;
const ID_TRAY_OPEN_MEDIA: usize = 1005;
const ID_TRAY_EXIT: usize = 1006;
const ID_TRAY_OPEN_BROWSER: usize = 1007;
const ID_TRAY_SKIN_BASE: usize = 2000;
const CF_UNICODETEXT_ID: u32 = 13;

static TRAY_STATE: OnceLock<Arc<AppState>> = OnceLock::new();
static TRAY_CALLBACK: OnceLock<Arc<dyn Fn(TrayAction) + Send + Sync>> = OnceLock::new();
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn open_url_or_path(target: &str) {
    let w_open = to_wide_null("open");
    let w_target = to_wide_null(target);
    unsafe {
        ShellExecuteW(
            HWND(0),
            PCWSTR(w_open.as_ptr()),
            PCWSTR(w_target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn copy_text_to_clipboard(text: &str) -> bool {
    let wide = to_wide_null(text);
    let byte_len = wide.len() * size_of::<u16>();
    unsafe {
        if OpenClipboard(HWND(0)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return false;
        }
        copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
        let res = SetClipboardData(
            CF_UNICODETEXT_ID,
            windows::Win32::Foundation::HANDLE(hmem.0 as isize),
        );
        if res.is_err() {
            let _ = GlobalFree(hmem);
        }
        let _ = CloseClipboard();
        res.is_ok()
    }
}

pub fn focus_existing_window() -> bool {
    unsafe {
        let tray_hwnd = FindWindowW(w!("ComfyCompanionTrayClass"), None);
        if tray_hwnd.0 != 0 {
            let _ = PostMessageW(
                tray_hwnd,
                WM_SHOW_EXISTING_WINDOW,
                WPARAM(0),
                LPARAM(0),
            );
            return true;
        }
        let main_hwnd = FindWindowW(None, w!("Comfy Companion Plus"));
        if main_hwnd.0 != 0 {
            let _ = ShowWindow(main_hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(main_hwnd);
            return true;
        }
    }
    false
}

pub fn stop_tray_loop() {
    let raw = TRAY_HWND.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(HWND(raw), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn run_tray_loop(state: Arc<AppState>) {
    run_tray_loop_with_handler(state, None);
}

pub fn run_tray_loop_with_handler(
    state: Arc<AppState>,
    on_action: Option<Arc<dyn Fn(TrayAction) + Send + Sync>>,
) {
    let _ = TRAY_STATE.set(Arc::clone(&state));
    if let Some(cb) = on_action {
        let _ = TRAY_CALLBACK.set(cb);
    }

    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None)
            .map(|m| HINSTANCE(m.0))
            .unwrap_or(HINSTANCE(0));
        let class_name = w!("ComfyCompanionTrayClass");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance,
            hbrBackground: HBRUSH(0),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("Comfy Companion Plus Tray"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            HWND(0),
            HMENU(0),
            hinstance,
            None,
        );

        if hwnd.0 == 0 {
            return;
        }
        TRAY_HWND.store(hwnd.0, Ordering::SeqCst);

        let hicon = LoadImageW(
            hinstance,
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            32,
            32,
            LR_DEFAULTCOLOR,
        )
        .ok()
        .filter(|h| h.0 != 0)
        .map(|h| HICON(h.0))
        .unwrap_or_else(|| create_synth_icon());

        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: hicon,
            ..Default::default()
        };

        let tip = format!(
            "Comfy Companion Plus v3.2.0 (127.0.0.1:{})",
            state.bound_port()
        );
        let tip_u16: Vec<u16> = tip.encode_utf16().take(127).collect();
        for (i, &c) in tip_u16.iter().enumerate() {
            nid.szTip[i] = c;
        }

        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, HWND(0), 0, 0).0;
            if ret <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        TRAY_HWND.store(0, Ordering::SeqCst);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        if hicon.0 != 0 {
            let _ = DestroyIcon(hicon);
        }
    }
}

fn trigger_open_dashboard(st: &AppState) {
    if let Some(cb) = TRAY_CALLBACK.get() {
        cb(TrayAction::ShowWindow);
    } else {
        open_url_or_path(&st.dashboard_url());
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SHOW_EXISTING_WINDOW => {
            if let Some(st) = TRAY_STATE.get() {
                trigger_open_dashboard(st);
            }
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            let event = (lparam.0 as u32) & 0xFFFF;
            if event == WM_LBUTTONDBLCLK {
                if let Some(st) = TRAY_STATE.get() {
                    trigger_open_dashboard(st);
                }
            } else if event == WM_RBUTTONUP {
                show_context_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd_id = (wparam.0 & 0xFFFF) as usize;
            if let Some(st) = TRAY_STATE.get() {
                match cmd_id {
                    ID_TRAY_OPEN_DASHBOARD => {
                        trigger_open_dashboard(st);
                    }
                    ID_TRAY_OPEN_BROWSER => {
                        if let Some(cb) = TRAY_CALLBACK.get() {
                            cb(TrayAction::OpenInBrowser);
                        } else {
                            open_url_or_path(&st.dashboard_url());
                        }
                    }
                    ID_TRAY_COPY_MUSIC_URL => {
                        copy_text_to_clipboard(&st.widget_url());
                    }
                    ID_TRAY_COPY_ALERTS_URL => {
                        let url = format!("http://127.0.0.1:{}/widgets/alerts.html", st.bound_port());
                        copy_text_to_clipboard(&url);
                    }
                    ID_TRAY_OPEN_SKINS => {
                        let dir = st.skins_dir.to_string_lossy().to_string();
                        open_url_or_path(&dir);
                    }
                    ID_TRAY_OPEN_MEDIA => {
                        let dir = st.media_dir.to_string_lossy().to_string();
                        open_url_or_path(&dir);
                    }
                    ID_TRAY_EXIT => {
                        st.request_shutdown();
                        let _ = DestroyWindow(hwnd);
                        if let Some(cb) = TRAY_CALLBACK.get() {
                            cb(TrayAction::Exit);
                        }
                    }
                    id if id >= ID_TRAY_SKIN_BASE => {
                        let idx = id - ID_TRAY_SKIN_BASE;
                        let skins = st.skins_snapshot();
                        if let Some(skin) = skins.get(idx) {
                            let _ = st.set_active_skin(&skin.id);
                        }
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let Some(st) = TRAY_STATE.get() else {
        return;
    };
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let Ok(skins_sub) = CreatePopupMenu() else {
        let _ = DestroyMenu(menu);
        return;
    };

    let active_skin = st.config_snapshot().active_skin;
    let skins = st.skins_snapshot();
    for (idx, skin) in skins.iter().enumerate() {
        let flags = if skin.id == active_skin {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING | MF_UNCHECKED
        };
        let label = to_wide_null(&skin.name);
        let _ = AppendMenuW(
            skins_sub,
            flags,
            ID_TRAY_SKIN_BASE + idx,
            PCWSTR(label.as_ptr()),
        );
    }

    let has_desktop_cb = TRAY_CALLBACK.get().is_some();
    let w_open = to_wide_null(if has_desktop_cb {
        "Abrir Comfy Companion Plus"
    } else {
        "Abrir Panel de Control"
    });
    let w_open_browser = to_wide_null("Abrir en navegador web");
    let w_copy_music = to_wide_null("Copiar URL Widget Música (OBS)");
    let w_copy_alerts = to_wide_null("Copiar URL Widget Alertas (OBS)");
    let w_skins = to_wide_null("Skin de Música");
    let w_skins_dir = to_wide_null("Abrir carpeta de Skins");
    let w_media_dir = to_wide_null("Abrir carpeta de Multimedia");
    let w_exit = to_wide_null("Salir");

    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN_DASHBOARD, PCWSTR(w_open.as_ptr()));
    if has_desktop_cb {
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_TRAY_OPEN_BROWSER,
            PCWSTR(w_open_browser.as_ptr()),
        );
    }
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_COPY_MUSIC_URL, PCWSTR(w_copy_music.as_ptr()));
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_COPY_ALERTS_URL, PCWSTR(w_copy_alerts.as_ptr()));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    if AppendMenuW(menu, MF_POPUP, skins_sub.0 as usize, PCWSTR(w_skins.as_ptr())).is_err() {
        let _ = DestroyMenu(skins_sub);
    }
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN_SKINS, PCWSTR(w_skins_dir.as_ptr()));
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN_MEDIA, PCWSTR(w_media_dir.as_ptr()));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_EXIT, PCWSTR(w_exit.as_ptr()));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
}

unsafe fn create_synth_icon() -> HICON {
    const W: i32 = 32;
    const H: i32 = 32;

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: W,
            biHeight: -H,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = null_mut();
    let hdc = CreateCompatibleDC(None);
    if hdc.is_invalid() {
        return HICON(0);
    }
    let Ok(hbm_color) = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
        let _ = DeleteDC(hdc);
        return HICON(0);
    };

    if !bits_ptr.is_null() {
        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (W * H * 4) as usize);
        for y in 0..H {
            for x in 0..W {
                let idx = ((y * W + x) * 4) as usize;
                let dx = if x < 9 { 9 - x } else if x > 22 { x - 22 } else { 0 };
                let dy = if y < 9 { 9 - y } else if y > 22 { y - 22 } else { 0 };
                let outside_corner = dx * dx + dy * dy > 56;
                let inside = (2..30).contains(&x) && (2..30).contains(&y) && !outside_corner;

                if !inside {
                    pixels[idx..idx + 4].fill(0);
                    continue;
                }

                let t = (x + y) as f32 / 62.0;
                let mut r = (36.0 + 50.0 * t) as u8;
                let mut g = (8.0 + 16.0 * t) as u8;
                let mut b = (78.0 + 65.0 * t) as u8;

                // Synthwave sun / neon bars
                let bar_hit = ((7..=10).contains(&x) && (14..=24).contains(&y))
                    || ((12..=15).contains(&x) && (8..=24).contains(&y))
                    || ((17..=20).contains(&x) && (11..=24).contains(&y))
                    || ((22..=25).contains(&x) && (16..=24).contains(&y));

                if bar_hit {
                    let bar_t = (24 - y) as f32 / 16.0;
                    r = (255.0 * (1.0 - bar_t) + 255.0 * bar_t) as u8;
                    g = (42.0 * (1.0 - bar_t) + 184.0 * bar_t) as u8;
                    b = (133.0 * (1.0 - bar_t) + 0.0 * bar_t) as u8;
                }

                pixels[idx] = b;
                pixels[idx + 1] = g;
                pixels[idx + 2] = r;
                pixels[idx + 3] = 255;
            }
        }
    }

    let mask_bits = [0u8; ((W * H) / 8) as usize];
    let hbm_mask: HBITMAP = CreateBitmap(W, H, 1, 1, Some(mask_bits.as_ptr() as *const c_void));
    if hbm_mask.is_invalid() {
        let _ = DeleteObject(hbm_color);
        let _ = DeleteDC(hdc);
        return HICON(0);
    }
    let info = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };

    let hicon = CreateIconIndirect(&info).unwrap_or(HICON(0));
    let _ = DeleteObject(hbm_mask);
    let _ = DeleteObject(hbm_color);
    let _ = DeleteDC(hdc);
    hicon
}
