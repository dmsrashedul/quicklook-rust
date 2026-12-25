# Gemini fix-2 — video thumbnail upside down + no playback (2026-12-25)

Evidence (Rashed PC, v0.1.1): selection works; a portrait mp4
540x960 preview thumbnail upside down; video does not play (v1 was
thumbnail+metadata only, per original Gemini/ChatGPT v1 cut).

## Thumbnail orientation
- HBITMAP conversion must respect DIB row order: DIBSECTION
  `dsBmih.biHeight` sign (negative = top-down, positive = bottom-up, flip).
- `GetDIBits` fallback with preset negative `biHeight` (top-down request,
  GDI normalizes orientation) — never the zero-dims probe (Spotlight fix-7).
- Alpha normalize: all-zero alpha -> 255 (opaque), else keep premultiplied.
- Audit ALL HBITMAP paths (shell thumbnail, app/file icon, PDF fallback,
  exe icon) through the same helper; unit-test synthetic bottom-up/top-down.
- WIC EXIF orientation already applied for images; verify no double-flip.

## Playback — IMFMediaEngine, NORMAL HWND mode
- `MF_MEDIA_ENGINE_PLAYBACK_HWND` attribute with a child HWND; NOT
  TransferVideoFrame/D3D frame copying.
- `MFStartup` once; factory `CoCreateInstance(CLSID_MFMediaEngineClassFactory)`;
  `MFCreateAttributes`; callback `IMFMediaEngineNotify` implemented in Rust,
  posts a message to the UI thread (no UI work / no Shutdown in callback).
- `CreateInstance`, file URL properly encoded, `SetSource` + `Load`.
- Events: LOADEDMETADATA / CANPLAY / ERROR / ENDED. Autoplay, audio on.
- Play/Pause/GetCurrentTime/GetDuration/SetCurrentTime/SetVolume/SetMuted,
  HasVideo/HasAudio.
- GNU link proof first: if MediaEngine GUID/link fails, fallback MFPlay
  `IMFPMediaPlayer` (`MFPCreateMediaPlayer`, HWND); only if both fail,
  thumbnail fallback labelled + exact linker error reported (never fake).

## UI / teardown / RAM
- Video child window in body, aspect fit; controls bar: play/pause (click
  video toggles), seek bar click/drag, time/duration, mute. Audio: same
  engine + metadata + controls.
- Keyboard: Space/Esc close (QuickLook), P pause/play, Shift+Left/Right
  seek ±5s, M mute, Up/Down volume (media), Left/Right navigate stops
  media first. Footer hints update for media.
- Teardown on navigate/close: stop timer, Pause, Shutdown engine, release
  callback, destroy child. One engine only, no neighbour preload.
  Error/unsupported codec -> thumbnail+metadata fallback label.
  `[VIDEO]` stage log (HRESULT/events, no full path).
- RAM: engine only on media preview, released on close, `[MEM]` log,
  no frame Vec buffering.
