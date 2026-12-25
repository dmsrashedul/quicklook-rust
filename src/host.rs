//! Isolated IPreviewHandler host: same exe re-executed as
//! `quicklook.exe --preview-host <parent_hwnd> <path>`.
//! A third-party handler crash/hang kills only this process;
//! the main app detects exit and shows thumbnail fallback.
//! (ChatGPT correction: never host unknown handlers in-process.)
#![cfg(windows)]

use std::path::Path;
use windows::core::{Interface, GUID, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CLASSES_ROOT, RRF_RT_REG_SZ};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IInitializeWithFile, IInitializeWithStream,
};
use windows::Win32::UI::Shell::{IPreviewHandler, SHCreateStreamOnFileEx};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetMessageW, IsWindow, KillTimer, PostQuitMessage, RegisterClassW, SetParent, SetTimer,
    SetWindowPos, ShowWindow, TranslateMessage, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_DESTROY, WM_TIMER, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN,
    WS_VISIBLE,
};

use crate::diag;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn parse_guid(s: &str) -> Option<GUID> {
    let t = s.trim().trim_matches(|c| c == '{' || c == '}');
    let parts: Vec<&str> = t.split('-').collect();
    if parts.len() != 5 {
        return None;
    }
    let d1 = u32::from_str_radix(parts[0], 16).ok()?;
    let d2 = u16::from_str_radix(parts[1], 16).ok()?;
    let d3 = u16::from_str_radix(parts[2], 16).ok()?;
    let d4a = u16::from_str_radix(parts[3], 16).ok()?;
    let d4b = u64::from_str_radix(parts[4], 16).ok()?;
    Some(GUID {
        data1: d1,
        data2: d2,
        data3: d3,
        data4: [
            (d4a >> 8) as u8,
            d4a as u8,
            (d4b >> 40) as u8,
            (d4b >> 32) as u8,
            (d4b >> 24) as u8,
            (d4b >> 16) as u8,
            (d4b >> 8) as u8,
            d4b as u8,
        ],
    })
}

fn reg_default(subkey: &str) -> Option<String> {
    unsafe {
        let wsub = wide(subkey);
        let mut buf = vec![0u16; 512];
        let mut len = (buf.len() * 2) as u32;
        let status = RegGetValueW(
            HKEY_CLASSES_ROOT,
            PCWSTR(wsub.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        );
        if status.is_err() {
            return None;
        }
        let n = (len as usize / 2).saturating_sub(1).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }
}

/// Registered preview handler CLSID for an extension (HKCR merged view:
/// .ext\ShellEx\{8895...} then SystemFileAssociations).
fn handler_clsid(ext: &str) -> Option<GUID> {
    const PREVIEW_SHELLEX: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";
    for sub in [
        format!(".{ext}\\ShellEx\\{PREVIEW_SHELLEX}"),
        format!("SystemFileAssociations\\.{ext}\\ShellEx\\{PREVIEW_SHELLEX}"),
    ] {
        if let Some(v) = reg_default(&sub) {
            if let Some(g) = parse_guid(&v) {
                diag::log_line("HOST", &format!("handler ext={ext} clsid={v} via {sub}"));
                return Some(g);
            }
        }
    }
    diag::log_line("HOST", &format!("no preview handler registered ext={ext}"));
    None
}

struct HostState {
    parent: HWND,
    handler: Option<IPreviewHandler>,
}

static mut STATE: Option<HostState> = None;

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER => {
            // Follow parent size; exit if parent died. Timer only while
            // a handler preview is open (idle CPU stays ~0 otherwise).
            let state = &mut *(&raw mut STATE);
            if let Some(st) = state {
                if !IsWindow(st.parent).as_bool() {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                let mut rc = RECT::default();
                if GetClientRect(st.parent, &mut rc).is_ok() {
                    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
                    let mut cur = RECT::default();
                    let _ = GetClientRect(hwnd, &mut cur);
                    if cur.right != w || cur.bottom != h {
                        let _ = SetWindowPos(
                            hwnd,
                            HWND(std::ptr::null_mut()),
                            0,
                            0,
                            w,
                            h,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                        if let Some(handler) = &st.handler {
                            let rect = RECT {
                                left: 0,
                                top: 0,
                                right: w,
                                bottom: h,
                            };
                            let _ = handler.SetRect(&rect);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let state = &mut *(&raw mut STATE);
            if let Some(st) = state.take() {
                if let Some(handler) = st.handler {
                    let _ = handler.Unload();
                }
            }
            let _ = KillTimer(hwnd, 1);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run(parent_raw: isize, path: &Path) -> i32 {
    let parent = HWND(parent_raw as *mut _);
    let ext = quicklook_rs::extension_lower(path);
    let Some(clsid) = handler_clsid(&ext) else {
        return 2; // no handler: main shows fallback
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let handler: IPreviewHandler =
            match CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER) {
                Ok(h) => h,
                Err(e) => {
                    diag::log_line("HOST", &format!("CoCreateInstance failed {e}"));
                    return 3;
                }
            };
        // Initialize: stream preferred (read-only), file fallback.
        let wpath = wide(&path.to_string_lossy());
        let mut initialized = false;
        if let Ok(init) = handler.cast::<IInitializeWithStream>() {
            // STGM_READ = 0
            if let Ok(stream) =
                SHCreateStreamOnFileEx(PCWSTR(wpath.as_ptr()), 0, 0, false, None)
            {
                initialized = init.Initialize(&stream, 0).is_ok();
            }
        }
        if !initialized {
            if let Ok(init) = handler.cast::<IInitializeWithFile>() {
                initialized = init.Initialize(PCWSTR(wpath.as_ptr()), 0).is_ok();
            }
        }
        if !initialized {
            diag::log_line("HOST", "handler initialize failed");
            return 4;
        }

        let class_name = wide("QuickLookRSHost");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let mut rc = RECT::default();
        let _ = GetClientRect(parent, &mut rc);
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0),
            0,
            0,
            (rc.right - rc.left).max(10),
            (rc.bottom - rc.top).max(10),
            parent,
            None,
            None,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return 5,
        };
        let _ = SetParent(hwnd, parent);
        let rect = RECT {
            left: 0,
            top: 0,
            right: (rc.right - rc.left).max(10),
            bottom: (rc.bottom - rc.top).max(10),
        };
        if handler.SetWindow(hwnd, &rect).is_err() || handler.DoPreview().is_err() {
            diag::log_line("HOST", "SetWindow/DoPreview failed");
            let _ = handler.Unload();
            return 6;
        }
        diag::log_line("HOST", &format!("preview live {}", path.display()));
        *(&mut *(&raw mut STATE)) = Some(HostState {
            parent,
            handler: Some(handler),
        });
        let _ = ShowWindow(hwnd, SW_SHOW);
        SetTimer(hwnd, 1, 120, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        0
    }
}
