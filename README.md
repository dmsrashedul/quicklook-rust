# QuickLookRS — Quick Look for Windows Explorer

Select a file in Explorer or on the Desktop, press **Space**, get an instant
preview — macOS Quick Look style, for Windows 11. Pure Rust, native Win32,
no Electron/WebView, no service.

> **Codename:** `quicklook-rust` / QuickLookRS. The final product name is
> still to be chosen by the author (Rashed).

Current version: **0.1.3**

## Features

- **Space to preview** the selected file in Explorer (including Windows 11
  tabs) or on the Desktop. Space/Esc closes, Left/Right moves to the
  previous/next file, Enter opens, Ctrl+Enter reveals in Explorer,
  F fullscreen, C copies the path.
- **Typing is never hijacked:** in rename, the search box, or the address
  bar, Space types a space as normal. The hook only activates when the
  Explorer file view (or Desktop) has focus and no text caret is active;
  when in doubt, Space passes through.
- **Modern UI:** acrylic rounded popup, system dark/light theme,
  per-monitor DPI, professional category icons per file type, real shell
  icon for programs.
- **Tray app:** single instance, optional start with Windows, per-user
  install — **no admin/UAC prompt**.

## Preview types

| Type | Preview |
| --- | --- |
| Image (png/jpg/gif/bmp/tiff/webp/ico; heic/avif if codec installed) | WIC decode, EXIF orientation, transparency checkerboard, wheel zoom + drag pan |
| Video / audio | Real playback via Windows Media Foundation (`IMFMediaEngine`), autoplay with sound, controls bar |
| Text / code / Markdown | Line numbers, UTF-8/UTF-16 BOM detection, scrolling |
| ZIP | Entry listing with sizes (no extraction) |
| Folder | Item count, size, top types, contents summary |
| EXE / DLL | Product, version, company + large icon |
| PDF / Office (docx/xlsx/pptx…) | Registered Windows preview handler in an isolated helper process (same exe, `--preview-host`); thumbnail + info fallback when no handler is registered |
| Unknown | Info card + hex peek |

### Video/audio controls

Autoplay with sound. **P** or click the video to play/pause,
**Shift+Left/Right** seeks ±5 s, seek bar click/drag, **M** mute,
**Up/Down** volume. Navigating to another file or closing stops playback
and releases the media engine immediately.

Codec support depends on the codecs installed in Windows: MP4 (H.264/AAC)
plays out of the box; MKV/WebM/HEVC/AV1 need the corresponding Windows
codec extensions. Unsupported media falls back to an upright thumbnail +
metadata with a clear label — never a black box.

## Proper RAM management

Hard caps in code, not hopes:

- Idle tray target **25–55 MB** working set, idle CPU ~0 (no polling;
  the keyboard hook is callback-only).
- Image decode is downscaled (max 2048 px edge) — a 100 MP photo never
  keeps a full-resolution bitmap in RAM.
- Text read capped at 2 MB, ZIP reads only the central directory
  (16 MB cap), folder scan capped at 10k entries, thumbnail cache
  LRU 64 entries / 32 MB.
- Exactly **one active preview**; closing drops all preview memory
  (plus `HeapOptimizeResources` after large previews).
- Arrow-key spam is coalesced with a generation counter — stale previews
  are discarded, never queued.
- Diagnostic log with `[MEM]` lines (idle/open/close working set, private
  bytes, GDI/USER objects, cache, active preview size):
  `%LOCALAPPDATA%\QuickLookRS\logs\ql-diag.log`

Measured under Wine (real PC numbers differ): idle working set ~31 MB,
image preview open ~40 MB.

## Install

Download **QuickLookRS-Setup.exe** from the
[Releases](../../releases) page and run it. It installs per-user to
`%LOCALAPPDATA%\Programs\QuickLookRS`, starts in the tray, and can start
with Windows (toggle in the tray menu). Uninstall is clean (process, Run
key, files, logs).

The build is unsigned, so SmartScreen may warn on first run:
**More info → Run anyway**.

Note: Windows caches icons aggressively — if the tray or Start Menu still
shows an old icon after upgrading, restart Explorer (or the PC).

## Build from source

Requires Rust with the `x86_64-pc-windows-gnu` target, MinGW-w64
(`x86_64-w64-mingw32-gcc` + `windres`), Python 3 (icon generation), and
NSIS for the installer.

```bash
python3 tools/make_icons.py   # regenerate assets/app.ico + app-256.png
cargo test --lib              # 21 unit tests
cargo build --release --target x86_64-pc-windows-gnu
makensis installer.nsi        # -> dist/QuickLookRS-Setup.exe
```

## Architecture

- **Selection:** `IShellWindows` → active Shell view → `IFolderView2`
  `GetSelection`, re-queried on every Space (Windows 11 tabs: exact
  active-tab match, never an inactive tab's stale selection; ambiguous
  cases fail closed). Desktop via `SWC_DESKTOP`.
- **Space hook:** `WH_KEYBOARD_LL` on a dedicated thread; the callback
  does no COM, no decoding, no allocation-heavy work — it only decides
  eligibility and posts a message.
- **Preview engines:** built-in renderers first (WIC images, own
  text/ZIP/folder/PE views), Media Foundation for video/audio,
  registered `IPreviewHandler` (isolated helper process) for PDF/Office,
  shell thumbnail, then an info card.
- **Design docs:** architecture and fix notes are in the repo
  (`GEMINI-QUICKLOOK.md`, `CHATGPT-CROSSCHECK.md`, and the `*-FIX*-*.md`
  files) — the plan was researched with Gemini and cross-checked with
  ChatGPT before coding.

## Verified vs. limits

Verified on the author's Windows 11 PC: Explorer selection + Space
preview, video playback upright with sound and controls.

Known limits:

- PDF/Office preview depends on a registered Windows preview handler
  (Edge/Office/third-party); without one you get the labelled fallback.
- Video/audio codecs depend on installed Windows codecs (see above).
- GIF shows the first frame; WebP/HEIC/AVIF need their Windows codec
  extensions.
- File-dialog and third-party file-manager previews are not supported yet.

## License

[MIT](LICENSE) © 2026 Rashedul Islam. Contributions welcome.
