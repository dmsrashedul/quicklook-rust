# ChatGPT cross-check — fix-2 video (corrections applied over Gemini)

- Thumbnail: do not trust direct `bmBits` row order alone. `GetObjectW`
  into DIBSECTION only proves a DIB section when the return value equals
  `sizeof(DIBSECTION)`; otherwise `dsBmih` is not filled and its
  `biHeight` sign is meaningless (zeroed) — flipping on that guess is
  exactly how a shell thumbnail ends up upside down. Prefer `GetDIBits`
  with preset dims and negative `biHeight` (GDI returns top-down rows
  regardless of source orientation); DIBSECTION direct read only as
  fallback with the sizeof check + `biHeight` sign + 32bpp/stride checks.
  All-zero alpha -> opaque 255. Same helper for thumbnail/icon/PDF/exe.
- EXIF: WIC flip-rotator mapping must cover all 8 orientations
  (4 = flip vertical, 5/7 = rotate + flip), applied once in the WIC
  chain only — shell thumbnails must not get a second flip.
- MediaEngine callback: `IMFMediaEngineNotify::EventNotify` may fire on
  MF threads; it must only `PostMessage` to the UI HWND. No engine calls,
  no `Shutdown`, no UI state access inside the callback.
- File URL: percent-encode properly (space, `#`, `?`, `%`, non-ASCII
  UTF-8); a raw path with spaces/Bangla breaks `SetSource` silently.
  UNC paths become `file://server/share`.
- Autoplay: `SetAutoPlay(true)` + `Play()` on CANPLAY if not user-paused;
  ENDED leaves last frame + controls (P restarts from 0).
- Error path is a first-class state: ERROR event / creation failure ->
  teardown engine, show upright thumbnail + metadata + honest label,
  never a black box. Codec support is whatever Windows MF has installed
  (mp4/h264/aac typical; mkv/webm/hevc depend on installed codecs).
- One engine, created only for the active media preview, Shutdown +
  child-window destroy on navigate/close; progress timer only while
  media is open. No neighbour preload (RAM).
- Keyboard conflicts: Space stays Close (QuickLook habit), so P is
  play/pause; Shift+arrows seek so plain Left/Right still navigate;
  Up/Down is volume only while media engine is active, otherwise the
  existing scroll/navigate behaviour is unchanged.
