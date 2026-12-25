//! IMFMediaEngine playback (v0.1.2), NORMAL HWND mode:
//! MF_MEDIA_ENGINE_PLAYBACK_HWND child window, no TransferVideoFrame/D3D,
//! no frame Vec buffering (RAM). One engine, only while a media preview
//! is open; Shutdown + child destroy on navigate/close.
//!
//! The notify callback is a hand-rolled COM object (windows 0.58 Win32
//! bindings have no _Impl traits): EventNotify may fire on MF threads,
//! so it ONLY PostMessages the UI HWND — no engine/UI calls inside.
#![cfg(windows)]

use crate::diag;
use quicklook_rs::file_url;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Once;
use windows::core::{BSTR, GUID, HRESULT, Interface};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFMediaEngine,
    IMFMediaEngineClassFactory, IMFMediaEngineNotify, MFCreateAttributes, MFStartup,
    MFSTARTUP_FULL, MF_MEDIA_ENGINE_AUDIOONLY, MF_MEDIA_ENGINE_CALLBACK,
    MF_MEDIA_ENGINE_PLAYBACK_HWND, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, PostMessageW, ShowWindow, SW_HIDE, SW_SHOW,
    WINDOW_EX_STYLE, WS_CHILD, WS_CLIPSIBLINGS,
};

pub const WM_MEDIA_EVENT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 10;
pub const WM_MEDIA_CLICK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 11;

// MF_MEDIA_ENGINE_EVENT values used by the UI.
pub const EV_ERROR: u32 = 5;
pub const EV_LOADEDMETADATA: u32 = 10;
pub const EV_CANPLAY: u32 = 14;
pub const EV_ENDED: u32 = 19;

const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_NOTIFY: GUID = GUID::from_u128(0xfee7c112_e776_42b5_9bbf_0048524e2bd5);
const S_OK: HRESULT = HRESULT(0);
const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002u32 as i32);

#[repr(C)]
struct NotifyVtbl {
    query_interface: unsafe extern "system" fn(
        *mut Notify,
        *const GUID,
        *mut *mut core::ffi::c_void,
    ) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Notify) -> u32,
    release: unsafe extern "system" fn(*mut Notify) -> u32,
    event_notify: unsafe extern "system" fn(*mut Notify, u32, usize, u32) -> HRESULT,
}

#[repr(C)]
struct Notify {
    vtbl: *const NotifyVtbl,
    refs: AtomicU32,
    ui_hwnd: isize,
}

unsafe extern "system" fn notify_qi(
    this: *mut Notify,
    iid: *const GUID,
    out: *mut *mut core::ffi::c_void,
) -> HRESULT {
    if out.is_null() {
        return HRESULT(0x8000_4003u32 as i32); // E_POINTER
    }
    let iid = &*iid;
    if *iid == IID_IUNKNOWN || *iid == IID_NOTIFY {
        *out = this as *mut core::ffi::c_void;
        notify_add_ref(this);
        S_OK
    } else {
        *out = std::ptr::null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn notify_add_ref(this: *mut Notify) -> u32 {
    (*this).refs.fetch_add(1, Ordering::SeqCst) + 1
}

unsafe extern "system" fn notify_release(this: *mut Notify) -> u32 {
    let prev = (*this).refs.fetch_sub(1, Ordering::SeqCst);
    if prev == 1 {
        drop(Box::from_raw(this));
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn notify_event(
    this: *mut Notify,
    event: u32,
    param1: usize,
    _param2: u32,
) -> HRESULT {
    // MF thread: post only. param1 carries the error code on EV_ERROR.
    let hwnd = (*this).ui_hwnd;
    if hwnd != 0 {
        let _ = PostMessageW(
            HWND(hwnd as *mut _),
            WM_MEDIA_EVENT,
            WPARAM(event as usize),
            LPARAM(param1 as isize),
        );
    }
    S_OK
}

static NOTIFY_VTBL: NotifyVtbl = NotifyVtbl {
    query_interface: notify_qi,
    add_ref: notify_add_ref,
    release: notify_release,
    event_notify: notify_event,
};

fn make_notify(ui_hwnd: isize) -> IMFMediaEngineNotify {
    let boxed = Box::new(Notify {
        vtbl: &NOTIFY_VTBL,
        refs: AtomicU32::new(1), // owned by the returned interface
        ui_hwnd,
    });
    unsafe { IMFMediaEngineNotify::from_raw(Box::into_raw(boxed) as *mut _) }
}

static MF_ONCE: Once = Once::new();
static mut MF_OK: bool = false;

fn mf_startup() -> bool {
    MF_ONCE.call_once(|| unsafe {
        // UI thread STA (engine + HWND rendering live here).
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        match MFStartup(MF_VERSION, MFSTARTUP_FULL) {
            Ok(()) => {
                MF_OK = true;
                diag::log_line("VIDEO", "MFStartup ok");
            }
            Err(e) => diag::log_line("VIDEO", &format!("MFStartup failed hr={:#010x}", e.code().0 as u32)),
        }
    });
    unsafe { MF_OK }
}

pub struct MediaPlayer {
    engine: IMFMediaEngine,
    _notify: IMFMediaEngineNotify,
    pub child: HWND,
    pub audio_only: bool,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Create engine + child window and start loading `path` (autoplay).
/// Err string is shown in the fallback label / log; caller then paints
/// poster + metadata. No full path is logged.
pub fn start(
    parent: HWND,
    ui_hwnd: isize,
    path: &Path,
    audio_only: bool,
    volume: f64,
    muted: bool,
) -> Result<MediaPlayer, String> {
    if !mf_startup() {
        return Err("Media Foundation unavailable".into());
    }
    unsafe {
        let class = wide("QuickLookMediaChild");
        let child = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::PCWSTR(class.as_ptr()),
            windows::core::PCWSTR::null(),
            WS_CHILD | WS_CLIPSIBLINGS,
            0,
            0,
            320,
            180,
            parent,
            None,
            windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
                .map(|h| windows::Win32::Foundation::HINSTANCE(h.0))
                .unwrap_or_default(),
            None,
        )
        .map_err(|e| format!("video window failed ({:#010x})", e.code().0 as u32))?;

        let result = (|| -> Result<MediaPlayer, String> {
            let factory: IMFMediaEngineClassFactory = CoCreateInstance(
                &CLSID_MFMediaEngineClassFactory,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .map_err(|e| {
                diag::log_line("VIDEO", &format!("factory failed hr={:#010x}", e.code().0 as u32));
                "Media engine factory unavailable".to_string()
            })?;
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2)
                .map_err(|e| format!("attributes failed ({:#010x})", e.code().0 as u32))?;
            let attrs = attrs.ok_or("attributes null")?;
            let notify = make_notify(ui_hwnd);
            attrs
                .SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)
                .map_err(|e| format!("callback failed ({:#010x})", e.code().0 as u32))?;
            attrs
                .SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, child.0 as u64)
                .map_err(|e| format!("hwnd attr failed ({:#010x})", e.code().0 as u32))?;
            let flags = if audio_only {
                MF_MEDIA_ENGINE_AUDIOONLY.0 as u32
            } else {
                0
            };
            let engine = factory.CreateInstance(flags, &attrs).map_err(|e| {
                diag::log_line(
                    "VIDEO",
                    &format!("CreateInstance failed hr={:#010x}", e.code().0 as u32),
                );
                "Media engine creation failed".to_string()
            })?;
            let _ = engine.SetAutoPlay(true);
            let _ = engine.SetVolume(volume.clamp(0.0, 1.0));
            let _ = engine.SetMuted(muted);
            let url = file_url(&path.to_string_lossy());
            engine
                .SetSource(&BSTR::from(url.as_str()))
                .map_err(|e| format!("SetSource failed ({:#010x})", e.code().0 as u32))?;
            // Load is best-effort: some implementations return
            // E_NOTIMPL yet still load via SetSource/autoplay; a real
            // failure arrives as the ERROR event -> fallback label.
            if let Err(e) = engine.Load() {
                diag::log_line(
                    "VIDEO",
                    &format!("Load hr={:#010x} (continuing)", e.code().0 as u32),
                );
            }
            diag::log_line(
                "VIDEO",
                &format!(
                    "engine started audio_only={audio_only} file={}",
                    path.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ),
            );
            if audio_only {
                let _ = ShowWindow(child, SW_HIDE);
            } else {
                let _ = ShowWindow(child, SW_SHOW);
            }
            Ok(MediaPlayer {
                engine,
                _notify: notify,
                child,
                audio_only,
            })
        })();
        if result.is_err() {
            let _ = DestroyWindow(child);
        }
        result
    }
}

impl MediaPlayer {
    pub fn play(&self) {
        unsafe {
            let _ = self.engine.Play();
        }
    }
    pub fn pause(&self) {
        unsafe {
            let _ = self.engine.Pause();
        }
    }
    pub fn is_paused(&self) -> bool {
        unsafe { self.engine.IsPaused().as_bool() }
    }
    pub fn is_ended(&self) -> bool {
        unsafe { self.engine.IsEnded().as_bool() }
    }
    pub fn current(&self) -> f64 {
        unsafe { self.engine.GetCurrentTime() }
    }
    pub fn duration(&self) -> f64 {
        unsafe { self.engine.GetDuration() }
    }
    pub fn seek(&self, secs: f64) {
        unsafe {
            let _ = self.engine.SetCurrentTime(secs);
        }
    }
    pub fn set_volume(&self, v: f64) {
        unsafe {
            let _ = self.engine.SetVolume(v.clamp(0.0, 1.0));
        }
    }
    pub fn set_muted(&self, m: bool) {
        unsafe {
            let _ = self.engine.SetMuted(m);
        }
    }
    pub fn has_video(&self) -> bool {
        unsafe { self.engine.HasVideo().as_bool() }
    }
    pub fn has_audio(&self) -> bool {
        unsafe { self.engine.HasAudio().as_bool() }
    }
    pub fn native_size(&self) -> Option<(u32, u32)> {
        unsafe {
            let (mut w, mut h) = (0u32, 0u32);
            self.engine
                .GetNativeVideoSize(Some(&mut w), Some(&mut h))
                .ok()?;
            if w > 0 && h > 0 {
                Some((w, h))
            } else {
                None
            }
        }
    }
    /// Pause + Shutdown + destroy child. Notify/engine COM refs drop
    /// with the struct right after (callback released last).
    pub fn shutdown(self) {
        unsafe {
            let _ = self.engine.Pause();
            let _ = self.engine.Shutdown();
            let _ = DestroyWindow(self.child);
        }
        diag::log_line("VIDEO", "engine shutdown");
    }
}
