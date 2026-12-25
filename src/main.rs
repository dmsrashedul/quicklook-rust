//! QuickLookRS — Quick Look for Windows Explorer, pure Rust.
//! Codename quicklook-rust (final name Rashed's pick).
//! Explorer/Desktop + Space = instant preview. Proper RAM: bounded
//! loaders, 1 active preview, drop on close, [MEM] diag log.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod diag;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod media;
#[cfg(windows)]
mod preview;
#[cfg(windows)]
mod selection;

#[cfg(not(windows))]
fn main() {
    eprintln!("QuickLookRS is a Windows app; build with --target x86_64-pc-windows-gnu");
}

#[cfg(windows)]
fn main() {
    win::run();
}

#[cfg(windows)]
mod win {
    use crate::diag;
    use crate::host;
    use crate::media::{self, MediaPlayer};
    use crate::preview::{self, Bitmap, Content, Loaded};
    use crate::selection;
    use quicklook_rs::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::Mutex;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        COLORREF, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT,
        RECT, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW, DWMWA_BORDER_COLOR,
        DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{
        GetProcessHeap, GlobalAlloc, GlobalLock, GlobalUnlock, HeapSetInformation,
        GMEM_MOVEABLE, HEAP_INFORMATION_CLASS,
    };
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Registry::{
        RegDeleteValueW, RegGetValueW, RegSetValueExW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
    };
    use windows::Win32::System::Threading::{
        CreateMutexW, GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS,
    };
    use windows::Win32::UI::HiDpi::{
        GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_MENU,
        VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
    };
    use windows::Win32::UI::Shell::{
        ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
        NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;

    const WM_TOGGLE: u32 = WM_APP + 1;
    const WM_KEYACT: u32 = WM_APP + 2;
    const WM_LOADED: u32 = WM_APP + 3;
    const WM_SELECTION: u32 = WM_APP + 4;
    const WM_NAVIGATED: u32 = WM_APP + 5;
    const WM_REPAINT: u32 = WM_APP + 6;
    const WM_HOOKDIAG: u32 = WM_APP + 9;
    const WM_TRAY: u32 = WM_APP + 20;

    const ACT_CLOSE: usize = 1;
    const ACT_OPEN: usize = 2;
    const ACT_REVEAL: usize = 3;
    const ACT_LEFT: usize = 4;
    const ACT_RIGHT: usize = 5;
    const ACT_UP: usize = 6;
    const ACT_DOWN: usize = 7;
    const ACT_FULL: usize = 8;
    const ACT_COPY: usize = 9;
    const ACT_PGUP: usize = 10;
    const ACT_PGDN: usize = 11;
    const ACT_HOME: usize = 12;
    const ACT_END: usize = 13;
    const ACT_PLAYPAUSE: usize = 14;
    const ACT_MUTE: usize = 15;
    const ACT_SEEK_BACK: usize = 16;
    const ACT_SEEK_FWD: usize = 17;

    static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
    static PREVIEW_OPEN: AtomicBool = AtomicBool::new(false);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }
    fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
        COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
    }

    struct App {
        hwnd: HWND,
        placeholder: HWND,
        loaded: Option<Loaded>,
        gen: u64,
        open: bool,
        standalone: bool,
        dark: bool,
        scroll: i32,
        zoom: f64,
        pan: (i32, i32),
        dragging: Option<(i32, i32, i32, i32)>,
        fullscreen: Option<RECT>,
        host_child: Option<std::process::Child>,
        host_path: Option<PathBuf>,
        fg: isize,
        desktop: bool,
        multi: Vec<PathBuf>,
        multi_idx: usize,
        bmp_cache: Option<(u64, HBITMAP, u32, u32)>,
        /// One cached header icon (category tile or real exe shell icon).
        header_icon: Option<(String, HBITMAP, u32, u32)>,
        media: Option<MediaPlayer>,
        media_error: Option<String>,
        media_user_paused: bool,
        volume: f64,
        muted: bool,
        seek_drag: bool,
        loading_name: String,
        needs_paint: bool,
    }

    // App is only touched on the UI thread (wndproc); Mutex for statics.
    unsafe impl Send for App {}
    static APP: Mutex<Option<App>> = Mutex::new(None);

    fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
        let mut g = APP.lock().unwrap_or_else(|e| e.into_inner());
        g.as_mut().map(f)
    }

    /// For WM_PAINT/WM_SIZE which can re-enter synchronously from
    /// SetWindowPos inside a with_app closure (Mutex is not reentrant).
    fn with_app_try<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
        let mut g = APP.try_lock().ok()?;
        g.as_mut().map(f)
    }

    fn mem_log(phase: &str, kind: &str, active_bytes: usize) {
        unsafe {
            let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
            let ok = GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
            .is_ok();
            let gdi = GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS);
            let user = GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS);
            if ok {
                diag::log_line(
                    "MEM",
                    &format!(
                        "phase={phase} kind={kind} ws_mb={:.1} priv_mb={:.1} gdi={gdi} user={user} cache_thumb_mb={:.1} active_preview_mb={:.1}",
                        counters.WorkingSetSize as f64 / 1_048_576.0,
                        counters.PrivateUsage as f64 / 1_048_576.0,
                        preview::thumb_cache_bytes() as f64 / 1_048_576.0,
                        active_bytes as f64 / 1_048_576.0,
                    ),
                );
            }
        }
    }

    fn heap_optimize() {
        unsafe {
            // HeapOptimizeResources = 3 (measured use: only after big drop).
            #[repr(C)]
            struct Info {
                version: u32,
                flags: u32,
            }
            let info = Info { version: 1, flags: 0 };
            let _ = HeapSetInformation(
                GetProcessHeap().unwrap_or_default(),
                HEAP_INFORMATION_CLASS(3),
                Some(&info as *const _ as *const _),
                std::mem::size_of::<Info>(),
            );
        }
    }

    fn system_dark() -> bool {
        unsafe {
            let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
            let name = wide("AppsUseLightTheme");
            let mut value = 1u32;
            let mut len = 4u32;
            let status = RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                PCWSTR(name.as_ptr()),
                windows::Win32::System::Registry::RRF_RT_REG_DWORD,
                None,
                Some(&mut value as *mut _ as *mut _),
                Some(&mut len),
            );
            status.is_ok() && value == 0
        }
    }

    fn autostart_enabled() -> bool {
        unsafe {
            let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
            let name = wide("QuickLookRS");
            let mut buf = vec![0u16; 512];
            let mut len = (buf.len() * 2) as u32;
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut len),
            )
            .is_ok()
        }
    }

    fn set_autostart(on: bool) {
        unsafe {
            let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
            let name = wide("QuickLookRS");
            let mut key = windows::Win32::System::Registry::HKEY::default();
            if windows::Win32::System::Registry::RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                0,
                windows::Win32::System::Registry::KEY_SET_VALUE,
                &mut key,
            )
            .is_ok()
            {
                if on {
                    if let Ok(exe) = std::env::current_exe() {
                        let value = wide(&format!("\"{}\"", exe.display()));
                        let bytes = std::slice::from_raw_parts(
                            value.as_ptr() as *const u8,
                            value.len() * 2,
                        );
                        let _ = RegSetValueExW(key, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(bytes));
                    }
                } else {
                    let _ = RegDeleteValueW(key, PCWSTR(name.as_ptr()));
                }
                let _ = windows::Win32::System::Registry::RegCloseKey(key);
            }
        }
    }

    // ---------------- hook thread ----------------
    fn class_name(hwnd: HWND) -> String {
        unsafe {
            let mut buf = [0u16; 128];
            let n = GetClassNameW(hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..n.max(0) as usize])
        }
    }

    /// (eligible, fg, desktop, diag) — uncertain = pass Space through.
    fn space_eligibility() -> (bool, isize, bool, String) {
        unsafe {
            let fg = GetForegroundWindow();
            let fg_class = class_name(fg);
            let desktop = matches!(fg_class.as_str(), "Progman" | "WorkerW");
            let explorer = matches!(fg_class.as_str(), "CabinetWClass" | "ExploreWClass");
            if !desktop && !explorer {
                return (false, fg.0 as isize, false, format!("fg={fg_class}"));
            }
            let tid = GetWindowThreadProcessId(fg, None);
            let mut gui = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let mut focus_class = String::new();
            let mut caret = false;
            if GetGUIThreadInfo(tid, &mut gui).is_ok() {
                focus_class = class_name(gui.hwndFocus);
                caret = gui.flags.0 & 0x0001 != 0; // GUI_CARETBLINKING
            }
            let edit_like = focus_class.contains("Edit")
                || focus_class.contains("Search")
                || focus_class.contains("RichEdit")
                || focus_class.contains("TextBox");
            let view_like = matches!(
                focus_class.as_str(),
                "DirectUIHWND"
                    | "SysListView32"
                    | "ShellTabWindowClass"
                    | "CabinetWClass"
                    | "ExploreWClass"
                    | "Progman"
                    | "WorkerW"
                    | "SHELLDLL_DefView"
                    | ""
            );
            let eligible = view_like && !edit_like && !caret;
            (
                eligible,
                fg.0 as isize,
                desktop,
                format!("fg={fg_class} focus={focus_class} caret={caret}"),
            )
        }
    }

    fn modifiers_down() -> bool {
        unsafe {
            [VK_CONTROL, VK_MENU, VK_SHIFT]
                .iter()
                .any(|k| GetAsyncKeyState(k.0 as i32) as u16 & 0x8000 != 0)
                || GetAsyncKeyState(0x5B) as u16 & 0x8000 != 0 // VK_LWIN
                || GetAsyncKeyState(0x5C) as u16 & 0x8000 != 0
        }
    }

    fn post(msg: u32, w: usize, l: isize) {
        let hwnd = MAIN_HWND.load(Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd as *mut _),
                    msg,
                    WPARAM(w),
                    LPARAM(l),
                );
            }
        }
    }

    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code < 0 {
            return CallNextHookEx(None, code, wparam, lparam);
        }
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        // Ignore injected/synthetic keys.
        if kb.flags.0 & 0x10 != 0 {
            return CallNextHookEx(None, code, wparam, lparam);
        }
        let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
        let up = wparam.0 as u32 == WM_KEYUP || wparam.0 as u32 == WM_SYSKEYUP;
        static HOOK_STATE: Mutex<HookState> = Mutex::new(HookState {
            space_down: false,
            suppress_space: false,
        });
        let vk = kb.vkCode as i32;
        let open = PREVIEW_OPEN.load(Ordering::SeqCst);

        if vk == VK_SPACE.0 as i32 {
            if down {
                if modifiers_down() && !open {
                    return CallNextHookEx(None, code, wparam, lparam);
                }
                let (eligible, fg, desktop, diag) = if open {
                    // Close only if Explorer/Desktop/preview is foreground
                    // and not typing in an edit control.
                    let (e, fg, d, diag) = space_eligibility();
                    let fg_main = GetForegroundWindow().0 as isize == MAIN_HWND.load(Ordering::SeqCst);
                    (e || fg_main, fg, d, diag)
                } else {
                    space_eligibility()
                };
                let action = HOOK_STATE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .on_space_down(eligible);
                match action {
                    HookAction::ToggleSuppress => {
                        // Pack fg+desktop: fg in wparam via separate post order.
                        post(WM_TOGGLE, fg as usize, desktop as isize);
                        return LRESULT(1);
                    }
                    HookAction::Suppress => return LRESULT(1),
                    HookAction::Pass => {
                        if !open && diag.contains("CabinetWClass") || diag.contains("Progman") {
                            let boxed = Box::new(diag);
                            post(WM_HOOKDIAG, 0, Box::into_raw(boxed) as isize);
                        }
                    }
                }
            } else if up {
                let action = HOOK_STATE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .on_space_up();
                if action == HookAction::Suppress {
                    return LRESULT(1);
                }
            }
            return CallNextHookEx(None, code, wparam, lparam);
        }

        if open && down {
            let (eligible, _, _, _) = space_eligibility();
            let fg_main = GetForegroundWindow().0 as isize == MAIN_HWND.load(Ordering::SeqCst);
            if eligible || fg_main {
                let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000 != 0;
                let shift = GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000 != 0;
                let act = match vk {
                    x if x == VK_ESCAPE.0 as i32 => Some(ACT_CLOSE),
                    x if x == VK_RETURN.0 as i32 => {
                        Some(if ctrl { ACT_REVEAL } else { ACT_OPEN })
                    }
                    x if x == VK_LEFT.0 as i32 && shift => Some(ACT_SEEK_BACK),
                    x if x == VK_RIGHT.0 as i32 && shift => Some(ACT_SEEK_FWD),
                    x if x == VK_LEFT.0 as i32 => Some(ACT_LEFT),
                    x if x == VK_RIGHT.0 as i32 => Some(ACT_RIGHT),
                    x if x == VK_UP.0 as i32 => Some(ACT_UP),
                    x if x == VK_DOWN.0 as i32 => Some(ACT_DOWN),
                    x if x == VK_PRIOR.0 as i32 => Some(ACT_PGUP),
                    x if x == VK_NEXT.0 as i32 => Some(ACT_PGDN),
                    x if x == VK_HOME.0 as i32 => Some(ACT_HOME),
                    x if x == VK_END.0 as i32 => Some(ACT_END),
                    0x46 if !ctrl => Some(ACT_FULL), // F
                    0x43 if !ctrl => Some(ACT_COPY), // C
                    0x50 if !ctrl => Some(ACT_PLAYPAUSE), // P
                    0x4D if !ctrl => Some(ACT_MUTE), // M
                    _ => None,
                };
                if let Some(act) = act {
                    post(WM_KEYACT, act, 0);
                    return LRESULT(1);
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    fn hook_thread() {
        unsafe {
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0);
            match hook {
                Ok(h) => {
                    diag::log_line("HOOK", "WH_KEYBOARD_LL installed");
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    let _ = UnhookWindowsHookEx(h);
                }
                Err(e) => diag::log_line("HOOK", &format!("install failed {e}")),
            }
        }
    }

    // ---------------- preview lifecycle ----------------
    fn scale(hwnd: HWND) -> f64 {
        unsafe { (GetDpiForWindow(hwnd) as f64 / 96.0).max(0.5) }
    }

    fn work_area(hwnd: HWND) -> RECT {
        unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                info.rcWork
            } else {
                RECT { left: 0, top: 0, right: 1280, bottom: 800 }
            }
        }
    }

    fn size_for(loaded: Option<&Loaded>, work: RECT, s: f64) -> (i32, i32) {
        let max_w = ((work.right - work.left) as f64 * 0.85) as i32;
        let max_h = ((work.bottom - work.top) as f64 * 0.85) as i32;
        let (mut w, mut h) = match loaded.map(|l| &l.content) {
            Some(Content::Image { orig_w, orig_h, .. }) => {
                let (iw, ih) = fit_size(
                    *orig_w,
                    *orig_h,
                    (max_w as f64 * 0.92) as u32,
                    ((max_h as f64 - 96.0 * s) * 0.96) as u32,
                    1.6,
                );
                (
                    (iw as i32 + (36.0 * s) as i32).max((520.0 * s) as i32),
                    ih as i32 + (96.0 * s) as i32,
                )
            }
            Some(Content::Media { vw, vh, .. }) if *vw > 0 && *vh > 0 => {
                let (iw, ih) = fit_size(
                    *vw,
                    *vh,
                    (max_w as f64 * 0.92) as u32,
                    ((max_h as f64 - 144.0 * s) * 0.96).max(120.0) as u32,
                    1.6,
                );
                (
                    (iw as i32 + (36.0 * s) as i32).max((560.0 * s) as i32),
                    ih as i32 + (144.0 * s) as i32,
                )
            }
            Some(Content::Media { .. }) => ((760.0 * s) as i32, (560.0 * s) as i32),
            Some(Content::Text { .. }) => ((920.0 * s) as i32, (700.0 * s) as i32),
            Some(Content::Rows { .. }) => ((880.0 * s) as i32, (660.0 * s) as i32),
            Some(Content::Handler) => ((980.0 * s) as i32, (780.0 * s) as i32),
            Some(Content::Info { bmp: Some(b), .. }) if b.w > 400 => {
                ((900.0 * s) as i32, (720.0 * s) as i32)
            }
            _ => ((760.0 * s) as i32, (560.0 * s) as i32),
        };
        w = w.min(max_w).max(320);
        h = h.min(max_h).max(300);
        (w, h)
    }

    fn show_window(app: &mut App, _loaded: Option<&Loaded>) {
        unsafe {
            let s = scale(app.hwnd);
            let work = work_area(app.hwnd);
            if app.fullscreen.is_none() {
                let (w, h) = size_for(app.loaded.as_ref(), work, s);
                let x = work.left + ((work.right - work.left) - w) / 2;
                let y = work.top + ((work.bottom - work.top) - h) / 2;
                let _ = SetWindowPos(
                    app.hwnd,
                    HWND_TOPMOST,
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            let _ = ShowWindow(app.hwnd, SW_SHOWNOACTIVATE);
            layout_placeholder(app);
            layout_media(app);
            app.needs_paint = true;
            let _ = InvalidateRect(app.hwnd, None, false);
            // Repaint after the App lock is released (re-entrant paint
            // during SetWindowPos is skipped by with_app_try).
            let _ = PostMessageW(app.hwnd, WM_REPAINT, WPARAM(0), LPARAM(0));
        }
    }

    fn layout_placeholder(app: &App) {
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(app.hwnd, &mut rc);
            let s = scale(app.hwnd);
            let top = (52.0 * s) as i32;
            let bottom = (36.0 * s) as i32;
            let _ = SetWindowPos(
                app.placeholder,
                HWND(std::ptr::null_mut()),
                0,
                top,
                rc.right - rc.left,
                (rc.bottom - rc.top - top - bottom).max(10),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn kill_host(app: &mut App) {
        if let Some(mut child) = app.host_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        app.host_path = None;
        unsafe {
            let _ = ShowWindow(app.placeholder, SW_HIDE);
        }
    }


    // ---------------- media playback (v0.1.2) ----------------
    fn body_rect(app: &App) -> RECT {
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(app.hwnd, &mut rc);
            let s = scale(app.hwnd);
            RECT {
                left: 0,
                top: (52.0 * s) as i32,
                right: rc.right - rc.left,
                bottom: rc.bottom - rc.top - (36.0 * s) as i32,
            }
        }
    }

    fn controls_h(s: f64) -> i32 {
        (48.0 * s) as i32
    }

    /// (bar, play, seek, mute) rects inside body.
    fn media_controls(body: RECT, s: f64) -> (RECT, RECT, RECT, RECT) {
        let bar = RECT {
            left: body.left,
            top: body.bottom - controls_h(s),
            right: body.right,
            bottom: body.bottom,
        };
        let play = RECT {
            left: bar.left + (10.0 * s) as i32,
            top: bar.top + (6.0 * s) as i32,
            right: bar.left + (54.0 * s) as i32,
            bottom: bar.bottom - (6.0 * s) as i32,
        };
        let mute = RECT {
            left: bar.right - (86.0 * s) as i32,
            top: play.top,
            right: bar.right - (10.0 * s) as i32,
            bottom: play.bottom,
        };
        let seek = RECT {
            left: play.right + (12.0 * s) as i32,
            top: bar.top + (20.0 * s) as i32,
            right: (mute.left - (118.0 * s) as i32).max(play.right + (40.0 * s) as i32),
            bottom: bar.top + (28.0 * s) as i32,
        };
        (bar, play, seek, mute)
    }

    fn layout_media(app: &App) {
        let Some(m) = &app.media else { return };
        if m.audio_only {
            return; // child stays hidden; poster+rows paint instead
        }
        unsafe {
            let s = scale(app.hwnd);
            let body = body_rect(app);
            let area = RECT {
                left: body.left + (16.0 * s) as i32,
                top: body.top + (12.0 * s) as i32,
                right: body.right - (16.0 * s) as i32,
                bottom: body.bottom - controls_h(s) - (8.0 * s) as i32,
            };
            let (vw, vh) = m
                .native_size()
                .or_else(|| match app.loaded.as_ref().map(|l| &l.content) {
                    Some(Content::Media { vw, vh, .. }) if *vw > 0 && *vh > 0 => {
                        Some((*vw, *vh))
                    }
                    _ => None,
                })
                .unwrap_or((16, 9));
            let (dw, dh) = fit_size(
                vw,
                vh,
                (area.right - area.left).max(10) as u32,
                (area.bottom - area.top).max(10) as u32,
                4.0,
            );
            let x = area.left + ((area.right - area.left) - dw as i32) / 2;
            let y = area.top + ((area.bottom - area.top) - dh as i32) / 2;
            let _ = SetWindowPos(
                m.child,
                HWND(std::ptr::null_mut()),
                x,
                y,
                dw as i32,
                dh as i32,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn stop_media(app: &mut App) {
        if let Some(m) = app.media.take() {
            unsafe {
                let _ = KillTimer(app.hwnd, 9);
            }
            m.shutdown(); // Pause + Shutdown + destroy child + release refs
            mem_log("media-close", "media", 0);
        }
        app.seek_drag = false;
    }

    fn start_media(app: &mut App, path: PathBuf, kind: Kind) {
        stop_media(app);
        app.media_error = None;
        app.media_user_paused = false;
        match media::start(
            app.hwnd,
            app.hwnd.0 as isize,
            &path,
            kind == Kind::Audio,
            app.volume,
            app.muted,
        ) {
            Ok(player) => {
                app.media = Some(player);
                layout_media(app);
                unsafe {
                    SetTimer(app.hwnd, 9, 250, None); // progress bar only
                }
                mem_log("media-open", kind.label(), 0);
            }
            Err(e) => {
                diag::log_line("VIDEO", &format!("start failed: {e}"));
                app.media_error = Some(format!(
                    "Playback unavailable ({e}) — thumbnail only. Enter opens the file."
                ));
            }
        }
        invalidate(app);
    }

    fn toggle_play(app: &mut App) {
        let Some(m) = &app.media else { return };
        if m.is_ended() {
            m.seek(0.0);
            m.play();
            app.media_user_paused = false;
        } else if m.is_paused() {
            m.play();
            app.media_user_paused = false;
        } else {
            m.pause();
            app.media_user_paused = true;
        }
        invalidate(app);
    }

    fn seek_by(app: &mut App, delta: f64) {
        if let Some(m) = &app.media {
            let target = clamp_seek(m.current() + delta, m.duration());
            m.seek(target);
            invalidate(app);
        }
    }

    fn seek_to_fraction(app: &mut App, frac: f64) {
        if let Some(m) = &app.media {
            let content_dur = match app.loaded.as_ref().map(|l| &l.content) {
            Some(Content::Media { duration, .. }) => *duration,
            _ => 0.0,
        };
        let engine_dur = m.duration();
        let dur = if engine_dur.is_finite() && engine_dur > 0.0 {
            engine_dur
        } else {
            content_dur
        };
            if dur.is_finite() && dur > 0.0 {
                m.seek(clamp_seek(frac.clamp(0.0, 1.0) * dur, dur));
                invalidate(app);
            }
        }
    }

    fn start_load(app: &mut App, path: PathBuf) {
        stop_media(app); // navigate: media stops before the next preview
        app.media_error = None;
        app.media_user_paused = false;
        kill_host(app);
        app.gen += 1;
        let gen = app.gen;
        app.loading_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        app.scroll = 0;
        app.zoom = 1.0;
        app.pan = (0, 0);
        app.open = true;
        PREVIEW_OPEN.store(true, Ordering::SeqCst);
        show_window(app, None);
        let hwnd = app.hwnd.0 as isize;
        std::thread::spawn(move || {
            let loaded = preview::load(&path);
            let boxed = Box::new(loaded);
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd as *mut _),
                    WM_LOADED,
                    WPARAM(gen as usize),
                    LPARAM(Box::into_raw(boxed) as isize),
                );
            }
        });
    }

    fn close_preview(app: &mut App) {
        let active = app.loaded.as_ref().map(|l| l.active_bytes()).unwrap_or(0);
        let kind = app
            .loaded
            .as_ref()
            .map(|l| l.kind.label().to_string())
            .unwrap_or_else(|| "none".into());
        stop_media(app);
        kill_host(app);
        app.loaded = None; // drop the one active preview (RAM release)
        if let Some((_, hbmp, _, _)) = app.bmp_cache.take() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(hbmp.0));
            }
        }
        if let Some((_, hbmp, _, _)) = app.header_icon.take() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(hbmp.0));
            }
        }
        app.open = false;
        app.gen += 1; // invalidate in-flight loads
        app.fullscreen = None;
        PREVIEW_OPEN.store(false, Ordering::SeqCst);
        unsafe {
            let _ = ShowWindow(app.hwnd, SW_HIDE);
        }
        if active > 8 * 1024 * 1024 {
            heap_optimize();
        }
        mem_log("close", &kind, 0);
        if app.standalone {
            unsafe { PostQuitMessage(0) };
        }
    }

    fn open_current(app: &mut App, reveal: bool) {
        let Some(loaded) = &app.loaded else { return };
        let path = loaded.path.clone();
        unsafe {
            if reveal {
                let arg = wide(&format!("/select,\"{}\"", path.display()));
                let exe = wide("explorer.exe");
                ShellExecuteW(
                    None,
                    PCWSTR::null(),
                    PCWSTR(exe.as_ptr()),
                    PCWSTR(arg.as_ptr()),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            } else {
                let wpath = wide(&path.to_string_lossy());
                ShellExecuteW(
                    None,
                    PCWSTR::null(),
                    PCWSTR(wpath.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            }
        }
        close_preview(app);
    }

    fn copy_path(app: &App) {
        let Some(loaded) = &app.loaded else { return };
        unsafe {
            if OpenClipboard(app.hwnd).is_ok() {
                let _ = EmptyClipboard();
                let text = wide(&loaded.path.display().to_string());
                if let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2) {
                    let ptr = GlobalLock(mem) as *mut u16;
                    if !ptr.is_null() {
                        std::ptr::copy_nonoverlapping(text.as_ptr(), ptr, text.len());
                        let _ = GlobalUnlock(mem);
                        let _ = SetClipboardData(13, HANDLE(mem.0));
                    }
                }
                let _ = CloseClipboard();
            }
        }
    }

    fn siblings(path: &PathBuf) -> Vec<PathBuf> {
        let Some(parent) = path.parent() else {
            return vec![path.clone()];
        };
        let mut items: Vec<PathBuf> = std::fs::read_dir(parent)
            .map(|rd| {
                rd.flatten()
                    .take(5000)
                    .map(|e| e.path())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        items.sort_by_key(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default()
        });
        if items.is_empty() {
            items.push(path.clone());
        }
        items
    }

    fn navigate_action(app: &mut App, delta: i32) {
        // Multi-selection: walk the selection list.
        if app.multi.len() > 1 {
            let next = (app.multi_idx as i32 + delta)
                .clamp(0, app.multi.len() as i32 - 1) as usize;
            if next != app.multi_idx {
                app.multi_idx = next;
                let path = app.multi[next].clone();
                start_load(app, path);
            }
            return;
        }
        if app.standalone {
            if let Some(loaded) = &app.loaded {
                let sibs = siblings(&loaded.path);
                if let Some(pos) = sibs.iter().position(|p| p == &loaded.path) {
                    let next = (pos as i32 + delta).clamp(0, sibs.len() as i32 - 1) as usize;
                    if next != pos {
                        let path = sibs[next].clone();
                        start_load(app, path);
                    }
                }
            }
            return;
        }
        // Explorer: move real selection (async COM worker).
        let (fg, desktop, hwnd) = (app.fg, app.desktop, app.hwnd.0 as isize);
        let current = app.loaded.as_ref().map(|l| l.path.clone());
        std::thread::spawn(move || {
            let next = selection::navigate(fg, desktop, delta).or_else(|| {
                // Fallback: sibling walk if COM navigation unavailable.
                let cur = current?;
                let sibs = siblings(&cur);
                let pos = sibs.iter().position(|p| p == &cur)?;
                let n = (pos as i32 + delta).clamp(0, sibs.len() as i32 - 1) as usize;
                if n == pos {
                    None
                } else {
                    Some(sibs[n].clone())
                }
            });
            if let Some(path) = next {
                let boxed = Box::new(path);
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd as *mut _),
                        WM_NAVIGATED,
                        WPARAM(0),
                        LPARAM(Box::into_raw(boxed) as isize),
                    );
                }
            }
        });
    }

    fn key_action(app: &mut App, act: usize) {
        if !app.open {
            return;
        }
        match act {
            ACT_CLOSE => close_preview(app),
            ACT_OPEN => open_current(app, false),
            ACT_REVEAL => open_current(app, true),
            ACT_LEFT => navigate_action(app, -1),
            ACT_RIGHT => navigate_action(app, 1),
            ACT_UP if app.media.is_some() => {
                app.volume = (app.volume + 0.1).clamp(0.0, 1.0);
                if let Some(m) = &app.media {
                    m.set_volume(app.volume);
                }
                invalidate(app);
            }
            ACT_DOWN if app.media.is_some() => {
                app.volume = (app.volume - 0.1).clamp(0.0, 1.0);
                if let Some(m) = &app.media {
                    m.set_volume(app.volume);
                }
                invalidate(app);
            }
            ACT_UP => scroll_by(app, -3),
            ACT_DOWN => scroll_by(app, 3),
            ACT_PGUP => scroll_by(app, -24),
            ACT_PGDN => scroll_by(app, 24),
            ACT_HOME => {
                app.scroll = 0;
                invalidate(app);
            }
            ACT_END => {
                app.scroll = i32::MAX / 2;
                invalidate(app);
            }
            ACT_FULL => toggle_fullscreen(app),
            ACT_COPY => copy_path(app),
            ACT_PLAYPAUSE => toggle_play(app),
            ACT_MUTE => {
                app.muted = !app.muted;
                if let Some(m) = &app.media {
                    m.set_muted(app.muted);
                }
                invalidate(app);
            }
            ACT_SEEK_BACK => seek_by(app, -5.0),
            ACT_SEEK_FWD => seek_by(app, 5.0),
            _ => {}
        }
    }

    fn scroll_by(app: &mut App, delta: i32) {
        // Up/Down on image/info navigates files; on text/rows scrolls.
        let scrollable = matches!(
            app.loaded.as_ref().map(|l| &l.content),
            Some(Content::Text { .. }) | Some(Content::Rows { .. })
        );
        if scrollable {
            app.scroll = (app.scroll + delta).max(0);
            invalidate(app);
        } else if delta.abs() <= 3 {
            navigate_action(app, delta.signum());
        }
    }

    fn invalidate(app: &App) {
        unsafe {
            let _ = InvalidateRect(app.hwnd, None, false);
        }
    }

    fn toggle_fullscreen(app: &mut App) {
        unsafe {
            if let Some(prev) = app.fullscreen.take() {
                let _ = SetWindowPos(
                    app.hwnd,
                    HWND_TOPMOST,
                    prev.left,
                    prev.top,
                    prev.right - prev.left,
                    prev.bottom - prev.top,
                    SWP_NOACTIVATE,
                );
            } else {
                let mut rc = RECT::default();
                let _ = GetWindowRect(app.hwnd, &mut rc);
                app.fullscreen = Some(rc);
                let monitor = MonitorFromWindow(app.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut info).as_bool() {
                    let m = info.rcMonitor;
                    let _ = SetWindowPos(
                        app.hwnd,
                        HWND_TOPMOST,
                        m.left,
                        m.top,
                        m.right - m.left,
                        m.bottom - m.top,
                        SWP_NOACTIVATE,
                    );
                }
            }
            layout_placeholder(app);
            layout_media(app);
            invalidate(app);
        }
    }

    fn spawn_handler_host(app: &mut App, path: PathBuf) {
        unsafe {
            let _ = ShowWindow(app.placeholder, SW_SHOW);
        }
        layout_placeholder(app);
        let parent = app.placeholder.0 as isize;
        match std::env::current_exe() {
            Ok(exe) => {
                match std::process::Command::new(exe)
                    .arg("--preview-host")
                    .arg(parent.to_string())
                    .arg(&path)
                    .spawn()
                {
                    Ok(child) => {
                        diag::log_line("HOST", &format!("spawned pid={} {}", child.id(), path.display()));
                        app.host_child = Some(child);
                        app.host_path = Some(path);
                        // Watchdog timer: host exit -> fallback.
                        unsafe {
                            SetTimer(app.hwnd, 7, 250, None);
                        }
                    }
                    Err(e) => {
                        diag::log_line("HOST", &format!("spawn failed {e}"));
                        handler_fallback(app, path);
                    }
                }
            }
            Err(_) => handler_fallback(app, path),
        }
    }

    fn handler_fallback(app: &mut App, path: PathBuf) {
        kill_host(app);
        app.gen += 1;
        let gen = app.gen;
        let hwnd = app.hwnd.0 as isize;
        std::thread::spawn(move || {
            let loaded = preview::load_handler_fallback(&path);
            let boxed = Box::new(loaded);
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd as *mut _),
                    WM_LOADED,
                    WPARAM(gen as usize),
                    LPARAM(Box::into_raw(boxed) as isize),
                );
            }
        });
    }

    // ---------------- painting ----------------
    struct Palette {
        bg: COLORREF,
        panel: COLORREF,
        text: COLORREF,
        muted: COLORREF,
        accent: COLORREF,
        border: COLORREF,
        checker_a: COLORREF,
        checker_b: COLORREF,
    }
    fn palette(dark: bool) -> Palette {
        if dark {
            Palette {
                bg: rgb(28, 28, 32),
                panel: rgb(38, 38, 44),
                text: rgb(240, 240, 245),
                muted: rgb(160, 160, 170),
                accent: rgb(99, 102, 241),
                border: rgb(70, 70, 80),
                checker_a: rgb(52, 52, 58),
                checker_b: rgb(40, 40, 46),
            }
        } else {
            Palette {
                bg: rgb(248, 248, 250),
                panel: rgb(238, 238, 242),
                text: rgb(24, 24, 28),
                muted: rgb(105, 105, 115),
                accent: rgb(79, 70, 229),
                border: rgb(205, 205, 212),
                checker_a: rgb(255, 255, 255),
                checker_b: rgb(222, 222, 228),
            }
        }
    }

    fn font(size: i32, weight: i32, mono: bool) -> HFONT {
        unsafe {
            let name = wide(if mono { "Consolas" } else { "Segoe UI" });
            CreateFontW(
                -size,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                1, // DEFAULT_CHARSET
                0,
                0,
                5, // CLEARTYPE_QUALITY
                0,
                PCWSTR(name.as_ptr()),
            )
        }
    }

    fn draw_text(
        dc: HDC,
        text: &str,
        rect: &mut RECT,
        color: COLORREF,
        f: HFONT,
        flags: DRAW_TEXT_FORMAT,
    ) {
        if text.is_empty() {
            return;
        }
        unsafe {
            let old = SelectObject(dc, HGDIOBJ(f.0));
            SetTextColor(dc, color);
            SetBkMode(dc, TRANSPARENT);
            let mut wtext: Vec<u16> = text.encode_utf16().collect();
            let _ = DrawTextW(dc, &mut wtext, rect, flags);
            SelectObject(dc, old);
        }
    }

    fn fill_rect(dc: HDC, rect: &RECT, color: COLORREF) {
        unsafe {
            let brush = CreateSolidBrush(color);
            FillRect(dc, rect, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }

    fn bitmap_hbitmap(bmp: &Bitmap) -> Option<HBITMAP> {
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: bmp.w as i32,
                    biHeight: -(bmp.h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbmp = CreateDIBSection(
                None,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            )
            .ok()?;
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(hbmp.0));
                return None;
            }
            std::ptr::copy_nonoverlapping(bmp.bgra.as_ptr(), bits as *mut u8, bmp.bgra.len());
            Some(hbmp)
        }
    }

    fn paint(app: &mut App) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(app.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(app.hwnd, &mut rc);
            let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
            // Double buffer.
            let mem = CreateCompatibleDC(dc);
            let membmp = CreateCompatibleBitmap(dc, w.max(1), h.max(1));
            let old_bmp = SelectObject(mem, HGDIOBJ(membmp.0));
            paint_into(app, mem, w, h);
            let _ = BitBlt(dc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(HGDIOBJ(membmp.0));
            let _ = DeleteDC(mem);
            let _ = EndPaint(app.hwnd, &ps);
        }
    }

    fn paint_into(app: &mut App, dc: HDC, w: i32, h: i32) {
        let s = scale(app.hwnd);
        let pal = palette(app.dark);
        let header_h = (52.0 * s) as i32;
        let footer_h = (36.0 * s) as i32;
        let body = RECT {
            left: 0,
            top: header_h,
            right: w,
            bottom: h - footer_h,
        };
        fill_rect(dc, &RECT { left: 0, top: 0, right: w, bottom: h }, pal.bg);
        // Header panel + border line.
        fill_rect(dc, &RECT { left: 0, top: 0, right: w, bottom: header_h }, pal.panel);
        fill_rect(dc, &RECT { left: 0, top: header_h - 1, right: w, bottom: header_h }, pal.border);
        fill_rect(dc, &RECT { left: 0, top: h - footer_h, right: w, bottom: h }, pal.panel);
        fill_rect(dc, &RECT { left: 0, top: h - footer_h, right: w, bottom: h - footer_h + 1 }, pal.border);

        let title_font = font((16.0 * s) as i32, 600, false);
        let sub_font = font((12.0 * s) as i32, 400, false);
        let body_font = font((14.0 * s) as i32, 400, false);
        let mono_font = font((13.0 * s) as i32, 400, true);
        let small_font = font((12.0 * s) as i32, 400, false);

        let (name, subtitle) = match &app.loaded {
            Some(l) => {
                let mut sub = l.subtitle.clone();
                if app.multi.len() > 1 {
                    sub = format!("{} · {} of {}", sub, app.multi_idx + 1, app.multi.len());
                }
                (l.name.clone(), sub)
            }
            None => (app.loading_name.clone(), "Loading...".into()),
        };
        paint_header_icon(app, dc, s, header_h);
        let mut title_rect = RECT {
            left: (58.0 * s) as i32,
            top: (6.0 * s) as i32,
            right: w - (16.0 * s) as i32,
            bottom: (30.0 * s) as i32,
        };
        draw_text(dc, &name, &mut title_rect, pal.text, title_font,
                  DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_VCENTER);
        let mut sub_rect = RECT {
            left: (58.0 * s) as i32,
            top: (29.0 * s) as i32,
            right: w - (16.0 * s) as i32,
            bottom: header_h - (4.0 * s) as i32,
        };
        draw_text(dc, &subtitle, &mut sub_rect, pal.muted, sub_font,
                  DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_VCENTER);

        // Footer hints.
        let mut foot_rect = RECT {
            left: (16.0 * s) as i32,
            top: h - footer_h,
            right: w - (16.0 * s) as i32,
            bottom: h,
        };
        let footer = if app.media.is_some() {
            "Space/Esc Close    P Play/Pause    Shift+Left/Right Seek    M Mute    Up/Down Volume    Left/Right Navigate"
        } else {
            "Space / Esc  Close      Left/Right  Navigate      Enter  Open      Ctrl+Enter  Reveal      F  Fullscreen      C  Copy path"
        };
        draw_text(
            dc,
            footer,
            &mut foot_rect,
            pal.muted,
            small_font,
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_VCENTER,
        );

        match app.loaded.as_ref().map(|l| &l.content) {
            None => {
                let mut r = body;
                draw_text(dc, "Loading preview...", &mut r, pal.muted, body_font,
                          DT_CENTER | DT_SINGLELINE | DT_VCENTER);
            }
            Some(Content::Handler) => {
                // Host child window covers body; paint only if host missing.
                if app.host_child.is_none() {
                    let mut r = body;
                    draw_text(dc, "Loading document preview...", &mut r, pal.muted, body_font,
                              DT_CENTER | DT_SINGLELINE | DT_VCENTER);
                }
            }
            Some(Content::Error(msg)) => {
                let mut r = RECT {
                    left: body.left + (32.0 * s) as i32,
                    right: body.right - (32.0 * s) as i32,
                    ..body
                };
                let msg = msg.clone();
                draw_text(dc, &msg, &mut r, pal.text, body_font,
                          DT_CENTER | DT_WORDBREAK | DT_VCENTER);
            }
            Some(Content::Image { .. }) => paint_image(app, dc, body, &pal, s),
            Some(Content::Text { .. }) => {
                paint_text(app, dc, body, &pal, s, mono_font, small_font)
            }
            Some(Content::Rows { .. }) => {
                paint_rows(app, dc, body, &pal, s, body_font, small_font, false)
            }
            Some(Content::Info { .. }) => {
                paint_info(app, dc, body, &pal, s, body_font, mono_font, small_font)
            }
            Some(Content::Media { .. }) => {
                paint_media(app, dc, body, &pal, s, body_font, mono_font, small_font)
            }
        }

        unsafe {
            for f in [title_font, sub_font, body_font, mono_font, small_font] {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
        }
    }

    fn cached_hbitmap(app: &mut App, bmp: &Bitmap) -> Option<HBITMAP> {
        if let Some((gen, hbmp, w, h)) = app.bmp_cache {
            if gen == app.gen && w == bmp.w && h == bmp.h {
                return Some(hbmp);
            }
            unsafe {
                let _ = DeleteObject(HGDIOBJ(hbmp.0));
            }
            app.bmp_cache = None;
        }
        let hbmp = bitmap_hbitmap(bmp)?;
        app.bmp_cache = Some((app.gen, hbmp, bmp.w, bmp.h));
        Some(hbmp)
    }

    fn blit_bitmap(dc: HDC, hbmp: HBITMAP, bmp_w: u32, bmp_h: u32, dest: RECT) {
        unsafe {
            let src = CreateCompatibleDC(dc);
            let old = SelectObject(src, HGDIOBJ(hbmp.0));
            SetStretchBltMode(dc, HALFTONE);
            let _ = StretchBlt(
                dc,
                dest.left,
                dest.top,
                dest.right - dest.left,
                dest.bottom - dest.top,
                src,
                0,
                0,
                bmp_w as i32,
                bmp_h as i32,
                SRCCOPY,
            );
            SelectObject(src, old);
            let _ = DeleteDC(src);
        }
    }

    /// AlphaBlend a premultiplied BGRA bitmap (category tile / shell icon)
    /// over the header panel: rounded corners stay transparent, no black box.
    fn blit_alpha(dc: HDC, hbmp: HBITMAP, bmp_w: u32, bmp_h: u32, dest: RECT) {
        unsafe {
            let src = CreateCompatibleDC(dc);
            let old = SelectObject(src, HGDIOBJ(hbmp.0));
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = AlphaBlend(
                dc,
                dest.left,
                dest.top,
                dest.right - dest.left,
                dest.bottom - dest.top,
                src,
                0,
                0,
                bmp_w as i32,
                bmp_h as i32,
                blend,
            );
            SelectObject(src, old);
            let _ = DeleteDC(src);
        }
    }

    /// Header category icon (v0.1.3): professional tile per kind, real
    /// shell icon for exe/app when the loader got one. One cached bitmap.
    fn paint_header_icon(app: &mut App, dc: HDC, s: f64, header_h: i32) {
        let size = ((32.0 * s).round() as u32).clamp(16, 96);
        let (key, bmp): (String, Bitmap) = match &app.loaded {
            Some(l) if l.kind == Kind::Exe => {
                if let Content::Info { bmp: Some(real), .. } = &l.content {
                    (format!("exe|{}", l.path.display()), real.clone())
                } else {
                    (format!("cat|{:?}|{size}", IconKind::Exe),
                     Bitmap { w: size, h: size, bgra: render_icon(IconKind::Exe, size) })
                }
            }
            Some(l) => {
                let ik = icon_kind(l.kind, &extension_lower(&l.path));
                (format!("cat|{ik:?}|{size}"),
                 Bitmap { w: size, h: size, bgra: render_icon(ik, size) })
            }
            None => (format!("cat|{:?}|{size}", IconKind::Brand),
                     Bitmap { w: size, h: size, bgra: render_icon(IconKind::Brand, size) }),
        };
        let cached = app.header_icon.as_ref().map(|(k, _, _, _)| k == &key).unwrap_or(false);
        if !cached {
            if let Some((_, old, _, _)) = app.header_icon.take() {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(old.0));
                }
            }
            if let Some(hbmp) = bitmap_hbitmap(&bmp) {
                app.header_icon = Some((key, hbmp, bmp.w, bmp.h));
            }
        }
        if let Some((_, hbmp, bw, bh)) = app.header_icon {
            let box_px = size as i32;
            let (dw, dh) = fit_size(bw, bh, box_px as u32, box_px as u32, 8.0);
            let x = (14.0 * s) as i32 + (box_px - dw as i32) / 2;
            let y = (header_h - dh as i32) / 2;
            blit_alpha(dc, hbmp, bw, bh, RECT {
                left: x,
                top: y,
                right: x + dw as i32,
                bottom: y + dh as i32,
            });
        }
    }

    fn paint_image(app: &mut App, dc: HDC, body: RECT, pal: &Palette, s: f64) {
        // Checkerboard for transparency.
        let cell = (12.0 * s) as i32;
        let mut y = body.top;
        let mut row = 0;
        while y < body.bottom {
            let mut x = body.left;
            let mut col = 0;
            while x < body.right {
                let color = if (row + col) % 2 == 0 { pal.checker_a } else { pal.checker_b };
                fill_rect(dc, &RECT {
                    left: x,
                    top: y,
                    right: (x + cell).min(body.right),
                    bottom: (y + cell).min(body.bottom),
                }, color);
                x += cell;
                col += 1;
            }
            y += cell;
            row += 1;
        }
        let Some(Content::Image { bmp, .. }) =
            app.loaded.as_ref().map(|l| &l.content)
        else {
            return;
        };
        let (bw, bh) = (bmp.w, bmp.h);
        let need_clone = app.bmp_cache.map(|(g, _, _, _)| g) != Some(app.gen);
        let bmp_clone = if need_clone { Some(bmp.clone()) } else { None };
        let hbmp = match &bmp_clone {
            Some(b) => cached_hbitmap(app, b),
            None => app.bmp_cache.map(|(_, h, _, _)| h),
        };
        let Some(hbmp) = hbmp else {
            return;
        };
        let avail_w = (body.right - body.left - (24.0 * s) as i32).max(10);
        let avail_h = (body.bottom - body.top - (24.0 * s) as i32).max(10);
        let (fit_w, fit_h) = fit_size(bw, bh, avail_w as u32, avail_h as u32, 4.0);
        let dw = (fit_w as f64 * app.zoom) as i32;
        let dh = (fit_h as f64 * app.zoom) as i32;
        let cx = body.left + (body.right - body.left) / 2 + app.pan.0;
        let cy = body.top + (body.bottom - body.top) / 2 + app.pan.1;
        blit_bitmap(dc, hbmp, bw, bh, RECT {
            left: cx - dw / 2,
            top: cy - dh / 2,
            right: cx - dw / 2 + dw,
            bottom: cy - dh / 2 + dh,
        });
    }

    fn paint_text(
        app: &mut App,
        dc: HDC,
        body: RECT,
        pal: &Palette,
        s: f64,
        mono_font: HFONT,
        small_font: HFONT,
    ) {
        let Some(Content::Text { preview, note }) =
            app.loaded.as_ref().map(|l| &l.content)
        else {
            return;
        };
        let line_h = (19.0 * s) as i32;
        let gutter = (58.0 * s) as i32;
        let note_h = (22.0 * s) as i32;
        // Note bar.
        fill_rect(dc, &RECT {
            left: body.left,
            top: body.bottom - note_h,
            right: body.right,
            bottom: body.bottom,
        }, pal.panel);
        let mut note_rect = RECT {
            left: body.left + (14.0 * s) as i32,
            top: body.bottom - note_h,
            right: body.right - (14.0 * s) as i32,
            bottom: body.bottom,
        };
        let note = note.clone();
        draw_text(dc, &note, &mut note_rect, pal.muted, small_font,
                  DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);

        let visible = ((body.bottom - body.top - note_h - (16.0 * s) as i32) / line_h).max(1) as usize;
        let max_scroll = preview.lines.len().saturating_sub(visible);
        if app.scroll as usize > max_scroll {
            app.scroll = max_scroll as i32;
        }
        let start = app.scroll.max(0) as usize;
        for (i, line) in preview.lines.iter().skip(start).take(visible).enumerate() {
            let y = body.top + (8.0 * s) as i32 + i as i32 * line_h;
            let mut num_rect = RECT {
                left: body.left,
                top: y,
                right: body.left + gutter - (10.0 * s) as i32,
                bottom: y + line_h,
            };
            draw_text(dc, &format!("{}", start + i + 1), &mut num_rect, pal.muted,
                      mono_font, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);
            let color = if line.trim_start().starts_with('#') {
                pal.accent
            } else {
                pal.text
            };
            let mut line_rect = RECT {
                left: body.left + gutter,
                top: y,
                right: body.right - (12.0 * s) as i32,
                bottom: y + line_h,
            };
            draw_text(dc, line, &mut line_rect, color, mono_font,
                      DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        }
        paint_scrollbar(dc, body, pal, s, start, visible, preview.lines.len());
    }

    fn paint_scrollbar(
        dc: HDC,
        body: RECT,
        pal: &Palette,
        s: f64,
        start: usize,
        visible: usize,
        total: usize,
    ) {
        if total <= visible || total == 0 {
            return;
        }
        let track_h = body.bottom - body.top;
        let thumb_h = (track_h as f64 * visible as f64 / total as f64).max(24.0) as i32;
        let max_start = total - visible;
        let thumb_y = body.top
            + ((track_h - thumb_h) as f64 * start as f64 / max_start.max(1) as f64) as i32;
        let wbar = (5.0 * s) as i32;
        fill_rect(dc, &RECT {
            left: body.right - wbar - (4.0 * s) as i32,
            top: thumb_y,
            right: body.right - (4.0 * s) as i32,
            bottom: thumb_y + thumb_h,
        }, pal.muted);
    }

    fn paint_rows(
        app: &mut App,
        dc: HDC,
        body: RECT,
        pal: &Palette,
        s: f64,
        body_font: HFONT,
        small_font: HFONT,
        _mono: bool,
    ) {
        let Some(Content::Rows { rows, .. }) =
            app.loaded.as_ref().map(|l| &l.content)
        else {
            return;
        };
        let row_h = (26.0 * s) as i32;
        let visible = ((body.bottom - body.top - (16.0 * s) as i32) / row_h).max(1) as usize;
        let max_scroll = rows.len().saturating_sub(visible);
        if app.scroll as usize > max_scroll {
            app.scroll = max_scroll as i32;
        }
        let start = app.scroll.max(0) as usize;
        for (i, (a, b)) in rows.iter().skip(start).take(visible).enumerate() {
            let y = body.top + (8.0 * s) as i32 + i as i32 * row_h;
            if i % 2 == 0 {
                fill_rect(dc, &RECT {
                    left: body.left + (10.0 * s) as i32,
                    top: y,
                    right: body.right - (10.0 * s) as i32,
                    bottom: y + row_h,
                }, pal.panel);
            }
            let mut a_rect = RECT {
                left: body.left + (20.0 * s) as i32,
                top: y,
                right: body.right - (150.0 * s) as i32,
                bottom: y + row_h,
            };
            draw_text(dc, a, &mut a_rect, pal.text, body_font,
                      DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            let mut b_rect = RECT {
                left: body.right - (150.0 * s) as i32,
                top: y,
                right: body.right - (20.0 * s) as i32,
                bottom: y + row_h,
            };
            draw_text(dc, b, &mut b_rect, pal.muted, small_font,
                      DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        }
        paint_scrollbar(dc, body, pal, s, start, visible, rows.len());
    }

    fn paint_info(
        app: &mut App,
        dc: HDC,
        body: RECT,
        pal: &Palette,
        s: f64,
        body_font: HFONT,
        mono_font: HFONT,
        small_font: HFONT,
    ) {
        let (bmp_owned, rows, hex) = match app.loaded.as_ref().map(|l| &l.content) {
            Some(Content::Info { bmp, rows, hex }) => {
                (bmp.clone(), rows.clone(), hex.clone())
            }
            Some(Content::Media { bmp, rows, .. }) => {
                (bmp.clone(), rows.clone(), Vec::new())
            }
            _ => return,
        };
        let bmp = &bmp_owned;
        let mut top = body.top + (16.0 * s) as i32;
        if let Some(bmp) = bmp {
            let max_h = ((body.bottom - body.top) as f64 * 0.52) as u32;
            let (dw, dh) = fit_size(
                bmp.w,
                bmp.h,
                (body.right - body.left - (48.0 * s) as i32).max(10) as u32,
                max_h,
                2.0,
            );
            let need_clone = app.bmp_cache.map(|(g, _, _, _)| g) != Some(app.gen);
            let bmp_clone = if need_clone { Some(bmp.clone()) } else { None };
            let hbmp = match &bmp_clone {
                Some(b) => cached_hbitmap(app, b),
                None => app.bmp_cache.map(|(_, h, _, _)| h),
            };
            if let Some(hbmp) = hbmp {
                let cx = body.left + (body.right - body.left) / 2;
                blit_bitmap(dc, hbmp, bmp.w, bmp.h, RECT {
                    left: cx - dw as i32 / 2,
                    top,
                    right: cx - dw as i32 / 2 + dw as i32,
                    bottom: top + dh as i32,
                });
                top += dh as i32 + (14.0 * s) as i32;
            }
        }
        let row_h = (24.0 * s) as i32;
        for (a, b) in rows.iter() {
            if top + row_h > body.bottom {
                break;
            }
            let mut a_rect = RECT {
                left: body.left + (24.0 * s) as i32,
                top,
                right: body.left + (150.0 * s) as i32,
                bottom: top + row_h,
            };
            draw_text(dc, a, &mut a_rect, pal.muted, small_font,
                      DT_LEFT | DT_SINGLELINE | DT_VCENTER);
            let mut b_rect = RECT {
                left: body.left + (150.0 * s) as i32,
                top,
                right: body.right - (24.0 * s) as i32,
                bottom: top + row_h,
            };
            draw_text(dc, b, &mut b_rect, pal.text, body_font,
                      DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            top += row_h;
        }
        if !hex.is_empty() && top + ((20.0 * s) as i32) < body.bottom {
            top += (8.0 * s) as i32;
            for line in hex.iter() {
                if top + ((18.0 * s) as i32) > body.bottom {
                    break;
                }
                let mut r = RECT {
                    left: body.left + (24.0 * s) as i32,
                    top,
                    right: body.right - (24.0 * s) as i32,
                    bottom: top + (18.0 * s) as i32,
                };
                draw_text(dc, line, &mut r, pal.muted, mono_font,
                          DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                top += (18.0 * s) as i32;
            }
        }
    }


    fn paint_media(
        app: &mut App,
        dc: HDC,
        body: RECT,
        pal: &Palette,
        s: f64,
        body_font: HFONT,
        mono_font: HFONT,
        small_font: HFONT,
    ) {
        if app.media.is_some() {
            let audio = app.media.as_ref().map(|m| m.audio_only).unwrap_or(false);
            if audio {
                // Poster + metadata above the controls bar.
                let area = RECT {
                    bottom: body.bottom - controls_h(s),
                    ..body
                };
                paint_info(app, dc, area, pal, s, body_font, mono_font, small_font);
            }
            // Video: child HWND renders frames; parent paints only the
            // surrounding background (WS_CLIPCHILDREN) + controls bar.
            paint_media_controls(app, dc, body, pal, s, small_font);
            return;
        }
        // Fallback: upright poster + metadata + honest label.
        paint_info(app, dc, body, pal, s, body_font, mono_font, small_font);
        if let Some(err) = app.media_error.clone() {
            let bar_h = (30.0 * s) as i32;
            let bar = RECT {
                left: body.left,
                top: body.bottom - bar_h,
                right: body.right,
                bottom: body.bottom,
            };
            fill_rect(dc, &bar, pal.panel);
            let mut r = RECT {
                left: bar.left + (16.0 * s) as i32,
                right: bar.right - (16.0 * s) as i32,
                ..bar
            };
            draw_text(dc, &err, &mut r, pal.text, small_font,
                      DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        }
    }

    fn paint_media_controls(
        app: &App,
        dc: HDC,
        body: RECT,
        pal: &Palette,
        s: f64,
        small_font: HFONT,
    ) {
        let Some(m) = &app.media else { return };
        let (bar, play, seek, mute) = media_controls(body, s);
        fill_rect(dc, &bar, pal.panel);
        fill_rect(dc, &RECT { bottom: bar.top + 1, ..bar }, pal.border);
        // Play triangle / pause bars on a subtle circular button.
        unsafe {
            let btn_brush = CreateSolidBrush(pal.border);
            let btn_old = SelectObject(dc, HGDIOBJ(btn_brush.0));
            let btn_pen = CreatePen(PS_SOLID, 1, pal.border);
            let btn_old_pen = SelectObject(dc, HGDIOBJ(btn_pen.0));
            let bcx = (play.left + play.right) / 2;
            let bcy = (play.top + play.bottom) / 2;
            let br = (17.0 * s) as i32;
            let _ = Ellipse(dc, bcx - br, bcy - br, bcx + br, bcy + br);
            SelectObject(dc, btn_old);
            SelectObject(dc, btn_old_pen);
            let _ = DeleteObject(HGDIOBJ(btn_brush.0));
            let _ = DeleteObject(HGDIOBJ(btn_pen.0));
        }
        unsafe {
            let brush = CreateSolidBrush(pal.accent);
            let old = SelectObject(dc, HGDIOBJ(brush.0));
            let pen = CreatePen(PS_SOLID, 1, pal.accent);
            let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
            let cx = (play.left + play.right) / 2;
            let cy = (play.top + play.bottom) / 2;
            let r = (8.0 * s) as i32;
            if m.is_paused() || m.is_ended() {
                let pts = [
                    POINT { x: cx - r / 2, y: cy - r },
                    POINT { x: cx - r / 2, y: cy + r },
                    POINT { x: cx + r, y: cy },
                ];
                let _ = Polygon(dc, &pts);
            } else {
                let bw = (5.0 * s) as i32;
                fill_rect(dc, &RECT {
                    left: cx - bw - (3.0 * s) as i32, top: cy - r,
                    right: cx - (3.0 * s) as i32, bottom: cy + r,
                }, pal.accent);
                fill_rect(dc, &RECT {
                    left: cx + (3.0 * s) as i32, top: cy - r,
                    right: cx + bw + (3.0 * s) as i32, bottom: cy + r,
                }, pal.accent);
            }
            SelectObject(dc, old);
            SelectObject(dc, old_pen);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
        // Seek track + progress + knob.
        let frac = seek_fraction(m.current(), m.duration());
        fill_rect(dc, &seek, pal.border);
        let fill_w = ((seek.right - seek.left) as f64 * frac) as i32;
        if fill_w > 0 {
            fill_rect(dc, &RECT { right: seek.left + fill_w, ..seek }, pal.accent);
        }
        unsafe {
            let brush = CreateSolidBrush(pal.accent);
            let old = SelectObject(dc, HGDIOBJ(brush.0));
            let pen = CreatePen(PS_SOLID, 1, pal.accent);
            let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
            let kx = seek.left + fill_w;
            let ky = (seek.top + seek.bottom) / 2;
            let kr = (7.0 * s) as i32;
            let _ = Ellipse(dc, kx - kr, ky - kr, kx + kr, ky + kr);
            let wbrush = CreateSolidBrush(rgb(255, 255, 255));
            let wold = SelectObject(dc, HGDIOBJ(wbrush.0));
            let wpen = CreatePen(PS_SOLID, 1, rgb(255, 255, 255));
            let wold_pen = SelectObject(dc, HGDIOBJ(wpen.0));
            let wr = (2.5 * s) as i32;
            let _ = Ellipse(dc, kx - wr, ky - wr, kx + wr, ky + wr);
            SelectObject(dc, wold);
            SelectObject(dc, wold_pen);
            let _ = DeleteObject(HGDIOBJ(wbrush.0));
            let _ = DeleteObject(HGDIOBJ(wpen.0));
            SelectObject(dc, old);
            SelectObject(dc, old_pen);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
        // Time + mute/volume.
        let dur = m.duration();
        let time_text = format!(
            "{} / {}",
            format_duration(m.current()),
            if dur.is_finite() && dur > 0.0 {
                format_duration(dur)
            } else {
                "--:--".into()
            }
        );
        let mut time_rect = RECT {
            left: seek.right + (10.0 * s) as i32,
            top: bar.top,
            right: mute.left - (6.0 * s) as i32,
            bottom: bar.bottom,
        };
        draw_text(dc, &time_text, &mut time_rect, pal.muted, small_font,
                  DT_LEFT | DT_SINGLELINE | DT_VCENTER);
        // Speaker glyph (waves, or slash when muted) + volume %.
        unsafe {
            let gx = mute.left + (4.0 * s) as i32;
            let gy = (mute.top + mute.bottom) / 2;
            let u = s;
            let brush = CreateSolidBrush(pal.text);
            let old = SelectObject(dc, HGDIOBJ(brush.0));
            let pen = CreatePen(PS_SOLID, 1, pal.text);
            let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
            let pts = [
                POINT { x: gx, y: gy - (3.0 * u) as i32 },
                POINT { x: gx + (4.0 * u) as i32, y: gy - (3.0 * u) as i32 },
                POINT { x: gx + (10.0 * u) as i32, y: gy - (8.0 * u) as i32 },
                POINT { x: gx + (10.0 * u) as i32, y: gy + (8.0 * u) as i32 },
                POINT { x: gx + (4.0 * u) as i32, y: gy + (3.0 * u) as i32 },
                POINT { x: gx, y: gy + (3.0 * u) as i32 },
            ];
            let _ = Polygon(dc, &pts);
            SelectObject(dc, old);
            SelectObject(dc, old_pen);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let _ = DeleteObject(HGDIOBJ(pen.0));
            let wave_pen = CreatePen(PS_SOLID, (2.0 * u).max(1.0) as i32,
                                     if app.muted { pal.muted } else { pal.accent });
            let wold = SelectObject(dc, HGDIOBJ(wave_pen.0));
            if app.muted {
                let _ = MoveToEx(dc, gx + (13.0 * u) as i32, gy - (6.0 * u) as i32, None);
                let _ = LineTo(dc, gx + (21.0 * u) as i32, gy + (6.0 * u) as i32);
                let _ = MoveToEx(dc, gx + (21.0 * u) as i32, gy - (6.0 * u) as i32, None);
                let _ = LineTo(dc, gx + (13.0 * u) as i32, gy + (6.0 * u) as i32);
            } else {
                for (rad, span) in [(6.0f64, 0.9f64), (10.0, 0.9)] {
                    let mut arc: Vec<POINT> = Vec::new();
                    for i in 0..=10 {
                        let ang = -span + 2.0 * span * (i as f64 / 10.0);
                        arc.push(POINT {
                            x: gx + (11.0 * u) as i32 + (rad * u * ang.cos()) as i32,
                            y: gy + (rad * u * ang.sin()) as i32,
                        });
                    }
                    let _ = Polyline(dc, &arc);
                }
            }
            SelectObject(dc, wold);
            let _ = DeleteObject(HGDIOBJ(wave_pen.0));
        }
        let mute_text = if app.muted {
            "Muted".to_string()
        } else {
            format!("{}%", (app.volume * 100.0).round() as i32)
        };
        let mut mute_rect = RECT { left: mute.left + (26.0 * s) as i32, ..mute };
        draw_text(dc, &mute_text, &mut mute_rect, pal.text, small_font,
                  DT_LEFT | DT_SINGLELINE | DT_VCENTER);
    }

    // ---------------- tray ----------------
    fn tray_icon(hwnd: HWND, add: bool) {
        unsafe {
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_TRAY,
                ..Default::default()
            };
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            data.hIcon = LoadIconW(windows::Win32::Foundation::HINSTANCE(hinst.0), PCWSTR(1 as *const u16))
                .unwrap_or_default();
            let tip = "QuickLookRS — Explorer-e file select kore Space";
            for (i, c) in tip.encode_utf16().take(120).enumerate() {
                data.szTip[i] = c;
            }
            let _ = Shell_NotifyIconW(if add { NIM_ADD } else { NIM_DELETE }, &data);
        }
    }

    fn tray_menu(app: &mut App) {
        unsafe {
            let menu = CreatePopupMenu().unwrap_or_default();
            let items: [(u32, &str); 5] = [
                (101, "Preview file..."),
                (102, "Start with Windows"),
                (103, "Open log folder"),
                (104, "About QuickLookRS"),
                (105, "Exit"),
            ];
            for (id, label) in items {
                let wlabel = wide(label);
                let mut flags = MF_STRING;
                if id == 102 && autostart_enabled() {
                    flags |= MF_CHECKED;
                }
                let _ = AppendMenuW(menu, flags, id as usize, PCWSTR(wlabel.as_ptr()));
            }
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(app.hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                0,
                app.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            match cmd.0 {
                101 => pick_file(app),
                102 => set_autostart(!autostart_enabled()),
                103 => {
                    let dir = diag::log_path()
                        .parent()
                        .map(|p| p.to_path_buf())
                        .unwrap_or_default();
                    let wdir = wide(&dir.to_string_lossy());
                    ShellExecuteW(None, PCWSTR::null(), PCWSTR(wdir.as_ptr()),
                                  PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
                }
                104 => {
                    let text = wide("QuickLookRS 0.1.3 (codename quicklook-rust)\n\nExplorer / Desktop-e file select kore Space chaplei instant preview.\nSpace/Esc close - Left/Right navigate · Enter open · F fullscreen · C copy path\n\nPure Rust. Proper RAM: bounded preview, close-e memory release.");
                    let title = wide("QuickLookRS");
                    MessageBoxW(app.hwnd, PCWSTR(text.as_ptr()),
                                PCWSTR(title.as_ptr()), MB_OK | MB_ICONINFORMATION);
                }
                105 => {
                    tray_icon(app.hwnd, false);
                    PostQuitMessage(0);
                }
                _ => {}
            }
        }
    }

    fn pick_file(app: &mut App) {
        unsafe {
            let mut buf = vec![0u16; 4096];
            let filter = wide("All files\0*.*\0\0");
            // OPENFILENAMEW via comdlg32 FFI (avoid extra feature churn).
            #[repr(C)]
            struct OpenFileNameW {
                l_struct_size: u32,
                hwnd_owner: HWND,
                h_instance: HANDLE,
                lpstr_filter: *const u16,
                lpstr_custom_filter: *mut u16,
                n_max_cust_filter: u32,
                n_filter_index: u32,
                lpstr_file: *mut u16,
                n_max_file: u32,
                lpstr_file_title: *mut u16,
                n_max_file_title: u32,
                lpstr_initial_dir: *const u16,
                lpstr_title: *const u16,
                flags: u32,
                n_file_offset: u16,
                n_file_extension: u16,
                lpstr_def_ext: *const u16,
                l_cust_data: isize,
                lpfn_hook: usize,
                lp_template_name: *const u16,
                pv_reserved: *mut std::ffi::c_void,
                dw_reserved: u32,
                flags_ex: u32,
            }
            extern "system" {
                fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
            }
            let title = wide("Preview file");
            let mut ofn = OpenFileNameW {
                l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
                hwnd_owner: app.hwnd,
                h_instance: HANDLE::default(),
                lpstr_filter: filter.as_ptr(),
                lpstr_custom_filter: std::ptr::null_mut(),
                n_max_cust_filter: 0,
                n_filter_index: 1,
                lpstr_file: buf.as_mut_ptr(),
                n_max_file: buf.len() as u32,
                lpstr_file_title: std::ptr::null_mut(),
                n_max_file_title: 0,
                lpstr_initial_dir: std::ptr::null(),
                lpstr_title: title.as_ptr(),
                flags: 0x00001000 | 0x00000800, // FILEMUSTEXIST | PATHMUSTEXIST
                n_file_offset: 0,
                n_file_extension: 0,
                lpstr_def_ext: std::ptr::null(),
                l_cust_data: 0,
                lpfn_hook: 0,
                lp_template_name: std::ptr::null(),
                pv_reserved: std::ptr::null_mut(),
                dw_reserved: 0,
                flags_ex: 0,
            };
            if GetOpenFileNameW(&mut ofn) != 0 {
                let path = String::from_utf16_lossy(
                    &buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)],
                );
                if !path.is_empty() {
                    app.multi.clear();
                    start_load(app, PathBuf::from(path));
                }
            }
        }
    }

    // ---------------- window proc ----------------
    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_TOGGLE => {
                with_app(|app| {
                    if app.open {
                        close_preview(app);
                    } else {
                        app.fg = wparam.0 as isize;
                        app.desktop = lparam.0 != 0;
                        let (fg, desktop) = (app.fg, app.desktop);
                        let main = app.hwnd.0 as isize;
                        app.loading_name = "Selected file".into();
                        app.open = true;
                        PREVIEW_OPEN.store(true, Ordering::SeqCst);
                        show_window(app, None);
                        std::thread::spawn(move || {
                            let sel = selection::get_selection(fg, desktop);
                            let paths = sel.map(|s| s.paths).unwrap_or_default();
                            let boxed = Box::new(paths);
                            unsafe {
                                let _ = PostMessageW(
                                    HWND(main as *mut _),
                                    WM_SELECTION,
                                    WPARAM(0),
                                    LPARAM(Box::into_raw(boxed) as isize),
                                );
                            }
                        });
                    }
                });
                LRESULT(0)
            }
            WM_SELECTION => {
                let paths = *Box::from_raw(lparam.0 as *mut Vec<PathBuf>);
                with_app(|app| {
                    if !app.open {
                        return;
                    }
                    if paths.is_empty() {
                        diag::log_line("SEL", "no selection / COM failed");
                        app.loaded = Some(Loaded {
                            path: PathBuf::new(),
                            kind: Kind::Unknown,
                            name: "No file selected".into(),
                            size: 0,
                            subtitle: "QuickLookRS".into(),
                            content: Content::Error(
                                "Explorer-e ekta file select kore Space chapen.\n(No selection found — see log if this repeats.)"
                                    .into(),
                            ),
                        });
                        show_window(app, None);
                        invalidate(app);
                    } else {
                        diag::log_line(
                            "SEL",
                            &format!(
                                "selected {} item(s), first={}",
                                paths.len(),
                                paths[0]
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            ),
                        );
                        app.multi = paths;
                        app.multi_idx = 0;
                        let first = app.multi[0].clone();
                        start_load(app, first);
                    }
                });
                LRESULT(0)
            }
            WM_LOADED => {
                let loaded = *Box::from_raw(lparam.0 as *mut Loaded);
                with_app(|app| {
                    if wparam.0 as u64 != app.gen || !app.open {
                        return; // stale generation dropped (arrow spam)
                    }
                    let is_handler = matches!(loaded.content, Content::Handler);
                    let is_media = matches!(loaded.content, Content::Media { .. });
                    let path = loaded.path.clone();
                    let kind = loaded.kind;
                    let active = loaded.active_bytes();
                    app.loaded = Some(loaded);
                    if let Some((_, hbmp, _, _)) = app.bmp_cache.take() {
                        let _ = DeleteObject(HGDIOBJ(hbmp.0));
                    }
                    show_window(app, None);
                    mem_log("open", kind.label(), active);
                    if is_handler {
                        spawn_handler_host(app, path);
                    } else if is_media {
                        let _ = ShowWindow(app.placeholder, SW_HIDE);
                        start_media(app, path, kind);
                    } else {
                        let _ = ShowWindow(app.placeholder, SW_HIDE);
                    }
                });
                LRESULT(0)
            }
            WM_NAVIGATED => {
                let path = *Box::from_raw(lparam.0 as *mut PathBuf);
                with_app(|app| {
                    if app.open {
                        start_load(app, path);
                    }
                });
                LRESULT(0)
            }
            x if x == media::WM_MEDIA_EVENT => {
                let event = wparam.0 as u32;
                let param = lparam.0;
                with_app(|app| {
                    diag::log_line("VIDEO", &format!("event={event} param={param}"));
                    match event {
                        media::EV_CANPLAY => {
                            if !app.media_user_paused {
                                if let Some(m) = &app.media {
                                    m.play();
                                }
                            }
                            layout_media(app);
                            invalidate(app);
                        }
                        media::EV_LOADEDMETADATA => {
                            if let Some(m) = &app.media {
                                diag::log_line(
                                    "VIDEO",
                                    &format!(
                                        "metadata has_video={} has_audio={} native={:?} duration={:.1}",
                                        m.has_video(),
                                        m.has_audio(),
                                        m.native_size(),
                                        m.duration()
                                    ),
                                );
                            }
                            layout_media(app);
                            invalidate(app);
                        }
                        media::EV_ERROR => {
                            stop_media(app);
                            app.media_error = Some(format!(
                                "Playback failed (codec/format not supported by Windows, error {param}) — thumbnail only. Enter opens the file."
                            ));
                            invalidate(app);
                        }
                        media::EV_ENDED => invalidate(app),
                        _ => {}
                    }
                });
                LRESULT(0)
            }
            x if x == media::WM_MEDIA_CLICK => {
                with_app(|app| toggle_play(app));
                LRESULT(0)
            }
            WM_KEYACT => {
                with_app(|app| key_action(app, wparam.0));
                LRESULT(0)
            }
            WM_REPAINT => {
                let _ = RedrawWindow(
                    hwnd,
                    None,
                    None,
                    RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN,
                );
                LRESULT(0)
            }
            WM_HOOKDIAG => {
                let diag_text = *Box::from_raw(lparam.0 as *mut String);
                diag::log_line("HOOK", &format!("space passed through: {diag_text}"));
                LRESULT(0)
            }
            WM_TRAY => {
                let event = (lparam.0 & 0xFFFF) as u32;
                if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
                    with_app(|app| tray_menu(app));
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == 9 {
                    // Media progress bar refresh (only while playing).
                    with_app(|app| {
                        if app.media.is_some() {
                            invalidate(app);
                        }
                    });
                    return LRESULT(0);
                }
                with_app(|app| {
                    // Host watchdog + foreground auto-close.
                    if let Some(child) = &mut app.host_child {
                        if let Ok(Some(status)) = child.try_wait() {
                            diag::log_line("HOST", &format!("host exited {status}; fallback"));
                            app.host_child = None;
                            if let Some(path) = app.host_path.take() {
                                if app.open {
                                    handler_fallback(app, path);
                                }
                            }
                            let _ = KillTimer(app.hwnd, 7);
                        }
                    }
                    if app.open && app.needs_paint {
                        app.needs_paint = false;
                        let _ = RedrawWindow(
                            app.hwnd,
                            None,
                            None,
                            RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN,
                        );
                    }
                    if app.open && !app.standalone {
                        let fg = GetForegroundWindow();
                        let fg_class = class_name(fg);
                        let ok = fg == app.hwnd
                            || matches!(
                                fg_class.as_str(),
                                "CabinetWClass" | "ExploreWClass" | "Progman" | "WorkerW"
                            );
                        if !ok {
                            close_preview(app);
                        }
                    }
                });
                LRESULT(0)
            }
            WM_PAINT => {
                if with_app_try(|app| paint(app)).is_none() {
                    // Re-entrant paint while App locked: validate region;
                    // caller invalidates again after releasing the lock.
                    let mut ps = PAINTSTRUCT::default();
                    BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                    let _ = InvalidateRect(hwnd, None, false);
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => {
                let dc = HDC(wparam.0 as *mut _);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                fill_rect(dc, &rc, palette(system_dark()).bg);
                LRESULT(1)
            }
            WM_SIZE => {
                if with_app_try(|app| {
                    layout_placeholder(app);
                    layout_media(app);
                    invalidate(app);
                })
                .is_none()
                {
                    let _ = PostMessageW(hwnd, WM_REPAINT, WPARAM(0), LPARAM(0));
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as i16) as i32;
                with_app(|app| {
                    let is_image = matches!(
                        app.loaded.as_ref().map(|l| &l.content),
                        Some(Content::Image { .. })
                    );
                    if is_image {
                        let factor = if delta > 0 { 1.12 } else { 1.0 / 1.12 };
                        app.zoom = (app.zoom * factor).clamp(0.1, 8.0);
                        invalidate(app);
                    } else {
                        app.scroll = (app.scroll - delta / 40).max(0);
                        invalidate(app);
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                with_app(|app| {
                    let _ = SetForegroundWindow(app.hwnd);
                    if app.media.is_some() {
                        let s = scale(app.hwnd);
                        let body = body_rect(app);
                        let (bar, play, seek, mute) = media_controls(body, s);
                        let in_rect = |r: RECT| {
                            x >= r.left && x < r.right && y >= r.top && y < r.bottom
                        };
                        if in_rect(play) {
                            toggle_play(app);
                            return;
                        }
                        if in_rect(mute) {
                            app.muted = !app.muted;
                            if let Some(m) = &app.media {
                                m.set_muted(app.muted);
                            }
                            invalidate(app);
                            return;
                        }
                        // Seek: generous vertical hit area around the track.
                        let seek_hit = RECT {
                            top: bar.top,
                            bottom: bar.bottom,
                            ..seek
                        };
                        if in_rect(seek_hit) {
                            app.seek_drag = true;
                            let frac = (x - seek.left) as f64
                                / (seek.right - seek.left).max(1) as f64;
                            seek_to_fraction(app, frac);
                            { extern "system" { fn SetCapture(h: HWND) -> HWND; } SetCapture(app.hwnd); }
                            return;
                        }
                        if in_rect(bar) {
                            return; // controls bar clicks don't pan
                        }
                    }
                    app.dragging = Some((x, y, app.pan.0, app.pan.1));
                    { extern "system" { fn SetCapture(h: HWND) -> HWND; } SetCapture(app.hwnd); }
                });
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                with_app(|app| {
                    if app.seek_drag && app.media.is_some() {
                        let s = scale(app.hwnd);
                        let body = body_rect(app);
                        let (_, _, seek, _) = media_controls(body, s);
                        let frac = (x - seek.left) as f64
                            / (seek.right - seek.left).max(1) as f64;
                        seek_to_fraction(app, frac);
                        return;
                    }
                    if let Some((sx, sy, px, py)) = app.dragging {
                        app.pan = (px + x - sx, py + y - sy);
                        invalidate(app);
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                with_app(|app| {
                    app.dragging = None;
                    app.seek_drag = false;
                    { extern "system" { fn ReleaseCapture() -> i32; } ReleaseCapture(); }
                });
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as i32;
                let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000 != 0;
                let shift = GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000 != 0;
                let act = match vk {
                    x if x == VK_ESCAPE.0 as i32 || x == VK_SPACE.0 as i32 => Some(ACT_CLOSE),
                    x if x == VK_RETURN.0 as i32 => {
                        Some(if ctrl { ACT_REVEAL } else { ACT_OPEN })
                    }
                    x if x == VK_LEFT.0 as i32 && shift => Some(ACT_SEEK_BACK),
                    x if x == VK_RIGHT.0 as i32 && shift => Some(ACT_SEEK_FWD),
                    x if x == VK_LEFT.0 as i32 => Some(ACT_LEFT),
                    x if x == VK_RIGHT.0 as i32 => Some(ACT_RIGHT),
                    x if x == VK_UP.0 as i32 => Some(ACT_UP),
                    x if x == VK_DOWN.0 as i32 => Some(ACT_DOWN),
                    x if x == VK_PRIOR.0 as i32 => Some(ACT_PGUP),
                    x if x == VK_NEXT.0 as i32 => Some(ACT_PGDN),
                    x if x == VK_HOME.0 as i32 => Some(ACT_HOME),
                    x if x == VK_END.0 as i32 => Some(ACT_END),
                    0x46 => Some(ACT_FULL),
                    0x43 => Some(ACT_COPY),
                    0x50 => Some(ACT_PLAYPAUSE),
                    0x4D => Some(ACT_MUTE),
                    _ => None,
                };
                if let Some(act) = act {
                    with_app(|app| key_action(app, act));
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_SETTINGCHANGE => {
                with_app(|app| {
                    app.dark = system_dark();
                    invalidate(app);
                });
                LRESULT(0)
            }
            WM_CLOSE => {
                with_app(|app| close_preview(app));
                LRESULT(0)
            }
            WM_DESTROY => {
                tray_icon(hwnd, false);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// Video surface child: engine renders here; click toggles play.
    unsafe extern "system" fn media_child_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_LBUTTONDOWN => {
                let parent = GetParent(hwnd).unwrap_or_default();
                if !parent.is_invalid() {
                    let _ = PostMessageW(parent, media::WM_MEDIA_CLICK, WPARAM(0), LPARAM(0));
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => {
                let dc = HDC(wparam.0 as *mut _);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                fill_rect(dc, &rc, rgb(0, 0, 0));
                LRESULT(1)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn run() {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--version") {
            diag::log_line("APP", "QuickLookRS 0.1.3");
            return;
        }
        if let Some(pos) = args.iter().position(|a| a == "--preview-host") {
            if let (Some(parent), Some(path)) = (args.get(pos + 1), args.get(pos + 2)) {
                let parent: isize = parent.parse().unwrap_or(0);
                std::process::exit(host::run(parent, std::path::Path::new(path)));
            }
            return;
        }
        let preview_arg = args
            .iter()
            .position(|a| a == "--preview")
            .and_then(|pos| args.get(pos + 1))
            .cloned();

        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if preview_arg.is_none() {
                let mutex_name = wide(r"Local\QuickLookRS-SingleInstance");
                let _mutex = CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr()));
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    diag::log_line("APP", "already running; exit");
                    return;
                }
                // Leak mutex handle intentionally for process lifetime.
            }

            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let class_name = wide("QuickLookRSWindow");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: windows::Win32::Foundation::HINSTANCE(hinst.0),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                hIcon: LoadIconW(windows::Win32::Foundation::HINSTANCE(hinst.0), PCWSTR(1 as *const u16))
                    .unwrap_or_default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let media_class = wide("QuickLookMediaChild");
            let media_wc = WNDCLASSW {
                lpfnWndProc: Some(media_child_proc),
                hInstance: windows::Win32::Foundation::HINSTANCE(hinst.0),
                lpszClassName: PCWSTR(media_class.as_ptr()),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassW(&media_wc);
            let title = wide("QuickLookRS");
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                760,
                560,
                None,
                None,
                windows::Win32::Foundation::HINSTANCE(hinst.0),
                None,
            )
            .expect("create window");
            // Acrylic + rounded corners + neutral border.
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                std::mem::size_of_val(&corner) as u32,
            );
            let backdrop = DWMSBT_TRANSIENTWINDOW;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &backdrop as *const _ as *const _,
                std::mem::size_of_val(&backdrop) as u32,
            );
            let border = rgb(90, 90, 100).0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border as *const _ as *const _,
                4,
            );
            // Handler placeholder child (host reparents under it).
            let static_class = wide("STATIC");
            let placeholder = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(static_class.as_ptr()),
                PCWSTR::null(),
                WS_CHILD | WS_CLIPCHILDREN,
                0,
                52,
                760,
                460,
                hwnd,
                None,
                windows::Win32::Foundation::HINSTANCE(hinst.0),
                None,
            )
            .unwrap_or_default();

            MAIN_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
            let standalone = preview_arg.is_some();
            *APP.lock().unwrap_or_else(|e| e.into_inner()) = Some(App {
                hwnd,
                placeholder,
                loaded: None,
                gen: 0,
                open: false,
                standalone,
                dark: system_dark(),
                scroll: 0,
                zoom: 1.0,
                pan: (0, 0),
                dragging: None,
                fullscreen: None,
                host_child: None,
                host_path: None,
                fg: 0,
                desktop: false,
                multi: Vec::new(),
                multi_idx: 0,
                bmp_cache: None,
                header_icon: None,
                media: None,
                media_error: None,
                media_user_paused: false,
                volume: 1.0,
                muted: false,
                seek_drag: false,
                loading_name: String::new(),
                needs_paint: false,
            });
            diag::log_line("APP", &format!("start standalone={standalone}"));
            mem_log("idle", "none", 0);
            // Foreground watchdog only matters while open; 400ms timer is
            // negligible and keeps auto-close reliable.
            SetTimer(hwnd, 8, 400, None);

            if let Some(path) = preview_arg {
                with_app(|app| start_load(app, PathBuf::from(path)));
            } else {
                tray_icon(hwnd, true);
                std::thread::spawn(hook_thread);
            }

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            with_app(|app| {
                stop_media(app);
                kill_host(app);
                tray_icon(app.hwnd, false);
            });
            mem_log("idle", "exit", 0);
        }
    }
}
