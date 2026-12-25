//! Explorer/Desktop selection via COM (Gemini + ChatGPT corrections).
//!
//! v0.1.1 fix: Win11 `IShellBrowser::GetWindow()` returns the tab child
//! (`ShellTabWindowClass`), never the foreground `CabinetWClass` frame, so
//! v0.1.0's strict `browser == fg` never matched ("No file selected").
//! Ranking (pure predicate in lib, unit-tested): exact active tab >
//! exact frame (unique) > focus-inside (unique) > same-root only if
//! exactly one candidate; ambiguous fails closed. `selection_count` is
//! never a tie-break (inactive tabs keep stale selections).
//! Active view is re-queried on every Space and every arrow; no cached
//! IFolderView2. Runs on a worker thread; never in the hook callback.
#![cfg(windows)]

use crate::diag;
use quicklook_rs::{decide_candidate, SelCandidate, SelDecision};
use std::path::PathBuf;
use windows::core::{Interface, VARIANT};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IServiceProvider,
    CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    IFolderView, IFolderView2, IShellBrowser, IShellItem, IShellWindows, IWebBrowser2,
    SHCreateItemFromIDList, ShellWindows, SID_STopLevelBrowser, SIGDN_FILESYSPATH,
    SVGIO_ALLVIEW, SWC_DESKTOP, SWFO_NEEDDISPATCH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetAncestor, GetClassNameW, GetGUIThreadInfo, GetWindowThreadProcessId,
    IsChild, IsWindowVisible, GA_ROOT, GUITHREADINFO,
};

pub struct Selection {
    pub paths: Vec<PathBuf>,
}

fn sel_log(msg: String) {
    diag::log_line("SEL", &msg);
}

fn hr(e: &windows::core::Error) -> String {
    format!("0x{:08x}", e.code().0 as u32)
}

fn hwnd_isize(h: HWND) -> isize {
    h.0 as isize
}

fn class_name(h: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 128];
        let n = GetClassNameW(h, &mut buf);
        if n <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..n as usize])
        }
    }
}

fn root_of(h: HWND) -> HWND {
    unsafe {
        let r = GetAncestor(h, GA_ROOT);
        if r.0.is_null() {
            h
        } else {
            r
        }
    }
}

fn item_path(item: &IShellItem) -> Option<PathBuf> {
    unsafe {
        let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pw.to_string().ok()?;
        CoTaskMemFree(Some(pw.0 as *const _));
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }
}

/// ShellTabWindowClass descendants of the frame, enumeration (Z) order.
/// First entry is empirically the active tab (ChatGPT correction).
fn tab_children(fg: HWND) -> Vec<HWND> {
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        let out = &mut *(l.0 as *mut Vec<HWND>);
        if class_name(h) == "ShellTabWindowClass" {
            out.push(h);
        }
        BOOL(1)
    }
    let mut out: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(fg, Some(cb), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// Explorer-thread focus/caret via GetGUIThreadInfo (corroboration only).
fn focus_info(fg: HWND) -> (HWND, HWND, u32) {
    unsafe {
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gui = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        match GetGUIThreadInfo(tid, &mut gui) {
            Ok(()) => (gui.hwndFocus, gui.hwndCaret, gui.flags.0),
            Err(e) => {
                sel_log(format!("gui_thread_info hr={}", hr(&e)));
                (HWND::default(), HWND::default(), 0)
            }
        }
    }
}

struct Cand {
    browser: IShellBrowser,
    meta: SelCandidate,
}

/// Active folder view for the foreground Explorer window, or Desktop.
/// Re-queried fresh on every call; nothing COM is cached across calls.
fn active_view(fg: HWND, desktop: bool, purpose: &str) -> Option<IFolderView2> {
    unsafe {
        let shell_windows: IShellWindows = match CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)
        {
            Ok(v) => v,
            Err(e) => {
                sel_log(format!("purpose={purpose} shell_windows_create hr={}", hr(&e)));
                return None;
            }
        };
        if desktop {
            let empty = VARIANT::default();
            let mut hwnd = 0i32;
            let dispatch = match shell_windows.FindWindowSW(
                &empty,
                &empty,
                SWC_DESKTOP,
                &mut hwnd,
                SWFO_NEEDDISPATCH,
            ) {
                Ok(d) => d,
                Err(e) => {
                    sel_log(format!(
                        "purpose={purpose} desktop find_window_sw hr={} hwnd={hwnd}",
                        hr(&e)
                    ));
                    return None;
                }
            };
            sel_log(format!("purpose={purpose} desktop find_window_sw ok hwnd={hwnd}"));
            let sp = match dispatch.cast::<IServiceProvider>() {
                Ok(v) => v,
                Err(e) => {
                    sel_log(format!("desktop cast_service_provider hr={}", hr(&e)));
                    return None;
                }
            };
            let browser = match sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) {
                Ok(v) => v,
                Err(e) => {
                    sel_log(format!("desktop query_browser hr={}", hr(&e)));
                    return None;
                }
            };
            return view_of(&browser, "desktop");
        }

        let fg_root = root_of(fg);
        let tabs = tab_children(fg);
        let active_tab = tabs.first().copied();
        let (focus, caret, gui_flags) = focus_info(fg);
        sel_log(format!(
            "purpose={purpose} fg={} class={} root={} tab_children={} tabs={:?} active_tab={} focus={} focus_class={} caret={} gui_flags=0x{gui_flags:x}",
            hwnd_isize(fg),
            class_name(fg),
            hwnd_isize(fg_root),
            tabs.len(),
            tabs.iter().map(|h| hwnd_isize(*h)).collect::<Vec<_>>(),
            active_tab.map(hwnd_isize).unwrap_or(0),
            hwnd_isize(focus),
            class_name(focus),
            hwnd_isize(caret),
        ));

        let count = match shell_windows.Count() {
            Ok(c) => c,
            Err(e) => {
                sel_log(format!("shell_windows_count hr={}", hr(&e)));
                return None;
            }
        };
        let mut cands: Vec<Cand> = Vec::new();
        for i in 0..count {
            let dispatch = match shell_windows.Item(&VARIANT::from(i)) {
                Ok(d) => d,
                Err(e) => {
                    sel_log(format!("candidate i={i} item hr={}", hr(&e)));
                    continue;
                }
            };
            // IWebBrowser2 HWND is top-level only, never tab identity: log only.
            let web_hwnd = dispatch
                .cast::<IWebBrowser2>()
                .and_then(|w| w.HWND())
                .map(|v| v.0)
                .unwrap_or(0);
            let sp = match dispatch.cast::<IServiceProvider>() {
                Ok(v) => v,
                Err(e) => {
                    sel_log(format!("candidate i={i} cast_service_provider hr={}", hr(&e)));
                    continue;
                }
            };
            let browser = match sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) {
                Ok(v) => v,
                Err(e) => {
                    sel_log(format!("candidate i={i} query_browser hr={}", hr(&e)));
                    continue;
                }
            };
            let bw = match browser.GetWindow() {
                Ok(h) => h,
                Err(e) => {
                    sel_log(format!("candidate i={i} get_window hr={}", hr(&e)));
                    continue;
                }
            };
            let bw_root = root_of(bw);
            let focus_inside = !focus.0.is_null()
                && (focus == bw || IsChild(bw, focus).as_bool());
            let meta = SelCandidate {
                browser: hwnd_isize(bw),
                root: hwnd_isize(bw_root),
                exact_active_tab: active_tab == Some(bw),
                exact_frame: bw == fg,
                focus_inside,
                same_root: bw_root == fg_root,
                selection_count: 0, // filled only for the chosen view; never ranked
            };
            sel_log(format!(
                "candidate i={i} browser={} class={} root={} web_hwnd={web_hwnd} exact_active_tab={} exact_frame={} focus_inside={} same_root={} visible={}",
                meta.browser,
                class_name(bw),
                meta.root,
                meta.exact_active_tab,
                meta.exact_frame,
                meta.focus_inside,
                meta.same_root,
                IsWindowVisible(bw).as_bool(),
            ));
            cands.push(Cand { browser, meta });
        }
        sel_log(format!("candidates={}", cands.len()));
        let metas: Vec<SelCandidate> = cands.iter().map(|c| c.meta).collect();
        match decide_candidate(&metas) {
            SelDecision::Chosen(idx) => {
                sel_log(format!(
                    "decision=chosen idx={idx} browser={} exact_active_tab={} exact_frame={} focus_inside={} same_root={}",
                    metas[idx].browser,
                    metas[idx].exact_active_tab,
                    metas[idx].exact_frame,
                    metas[idx].focus_inside,
                    metas[idx].same_root,
                ));
                view_of(&cands[idx].browser, "explorer")
            }
            SelDecision::Ambiguous => {
                sel_log(
                    "decision=ambiguous fail_closed (no exact tab/frame/focus, multiple same-root)"
                        .into(),
                );
                None
            }
            SelDecision::None => {
                sel_log("decision=none fail_closed (no eligible candidate)".into());
                None
            }
        }
    }
}

fn view_of(browser: &IShellBrowser, route: &str) -> Option<IFolderView2> {
    unsafe {
        let view = match browser.QueryActiveShellView() {
            Ok(v) => v,
            Err(e) => {
                sel_log(format!("route={route} query_active_view hr={}", hr(&e)));
                return None;
            }
        };
        match view.cast::<IFolderView2>() {
            Ok(v) => Some(v),
            Err(e) => {
                sel_log(format!("route={route} cast_folder_view2 hr={}", hr(&e)));
                None
            }
        }
    }
}

fn with_sta<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
    // COM objects created inside f must drop before CoUninitialize:
    // callers return only owned paths, never COM interfaces.
    let init_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let out = f();
    if init_ok {
        unsafe { CoUninitialize() };
    }
    out
}

pub fn get_selection(fg: isize, desktop: bool) -> Option<Selection> {
    with_sta(|| unsafe {
        let view = active_view(HWND(fg as *mut _), desktop, "space")?;
        let array = match view.GetSelection(false) {
            Ok(a) => a,
            Err(e) => {
                // Empty active selection lands here on some builds.
                // Fail closed: never fall back to an inactive tab.
                sel_log(format!("get_selection hr={} sel_count=0", hr(&e)));
                return None;
            }
        };
        let count = match array.GetCount() {
            Ok(c) => c,
            Err(e) => {
                sel_log(format!("selection_get_count hr={}", hr(&e)));
                return None;
            }
        };
        sel_log(format!("sel_count={count}"));
        let mut paths = Vec::new();
        for i in 0..count.min(64) {
            match array.GetItemAt(i) {
                Ok(item) => match item_path(&item) {
                    Some(p) => paths.push(p),
                    None => sel_log(format!("selection item i={i} no_filesys_path")),
                },
                Err(e) => sel_log(format!("selection get_item_at i={i} hr={}", hr(&e))),
            }
        }
        if paths.is_empty() {
            sel_log("sel_paths=0 fail_closed".into());
            None
        } else {
            Some(Selection { paths })
        }
    })
}

/// Move Explorer selection by delta; returns the newly selected path.
/// Active view re-queried fresh on every arrow (no cached IFolderView2).
pub fn navigate(fg: isize, desktop: bool, delta: i32) -> Option<PathBuf> {
    with_sta(|| unsafe {
        let view = active_view(HWND(fg as *mut _), desktop, "navigate")?;
        let total = match view.ItemCount(SVGIO_ALLVIEW) {
            Ok(t) => t,
            Err(e) => {
                sel_log(format!("navigate item_count hr={}", hr(&e)));
                return None;
            }
        };
        if total <= 0 {
            sel_log("navigate total=0".into());
            return None;
        }
        let fv = view.cast::<IFolderView>().ok()?;
        let cur = fv.GetFocusedItem().unwrap_or(0);
        let next = (cur + delta).clamp(0, total - 1);
        // SVSI_SELECT|SVSI_FOCUSED|SVSI_ENSUREVISIBLE|SVSI_DESELECTOTHERS
        if let Err(e) = fv.SelectItem(next, 0x1 | 0x10 | 0x8 | 0x4) {
            sel_log(format!("navigate select_item next={next} hr={}", hr(&e)));
        }
        let pidl = match fv.Item(next) {
            Ok(p) => p,
            Err(e) => {
                sel_log(format!("navigate item next={next} hr={}", hr(&e)));
                return None;
            }
        };
        let item: IShellItem = match SHCreateItemFromIDList(pidl) {
            Ok(v) => v,
            Err(e) => {
                sel_log(format!("navigate create_item hr={}", hr(&e)));
                CoTaskMemFree(Some(pidl as *const _));
                return None;
            }
        };
        CoTaskMemFree(Some(pidl as *const _));
        sel_log(format!("navigate cur={cur} next={next} total={total}"));
        item_path(&item)
    })
}
