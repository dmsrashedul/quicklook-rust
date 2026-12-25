# Gemini architecture — Quick Look for Explorer (2026-12-25)

Provenance: Gemini chat (private research chat, 2026-12-25) .
Condensed decisions; Milo codes per this + ChatGPT cross-check.

- Single non-elevated pure-Rust Win32 exe, windows 0.58, x86_64-pc-windows-gnu,
  one NSIS Setup, install %LOCALAPPDATA%\Programs, no admin, no service,
  no Electron/WebView/Tauri, no shell-extension DLL, no RegisterHotKey(Space).
- Selection: IShellWindows -> IServiceProvider SID_STopLevelBrowser ->
  IShellBrowser::QueryActiveShellView -> IFolderView2 GetSelection/SelectItem;
  Desktop separate route. STA COM worker.
- Space: WH_KEYBOARD_LL gated on foreground Explorer/Desktop + edit-focus
  guard; Esc/Space close, Enter open, arrows navigate selection.
- Preview tiers: WIC image; own text/code/markdown (bounded); zip listing;
  folder summary; exe/dll version+icon; IPreviewHandler PDF/Office;
  video/audio shell thumbnail+metadata v1; unknown info card + hex peek.
- UI: acrylic rounded popup, <=85% work area, header 44 / footer 40,
  checkerboard alpha, system dark/light, per-monitor DPI, loading/error.
- Tray, single instance, HKCU Run autostart toggle, clean uninstall.
- Latency: popup <100ms, text/zip/folder <50ms, WIC image <150ms.

## Proper RAM management (Rashed hard requirement)
- Idle tray WS target 30-55MB; image <=32MB active (downscale to viewport,
  cap 4096 edge, never retain full-res); PDF current page <=48MB;
  video thumb v1; text bounded/mmap <=8MB; zip <=16MB.
- Thumb LRU 64 entries / 32MB; icon cache 256 / 4MB; exactly 1 active preview.
- Release everything on close; HeapOptimizeResources only on close/idle.
- Generation counter cancellation; arrow-spam coalescing (1 active + latest).
- [MEM] diag log: ws/priv/gdi/user/cache/active at idle/open/close;
  GDI/USER delta <= +2 after 20 open/close cycles.
