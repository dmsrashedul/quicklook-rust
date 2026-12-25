# ChatGPT cross-check corrections (2026-12-25)

Provenance: (private research chat, 2026-12-25)

- Query active Shell view on every Space (Win11 tabs); never cache selection.
  Desktop via SWC_DESKTOP route, not hardcoded Progman only.
- Hook callback minimal: no COM/decode/alloc/window creation; dedicated hook
  thread with message loop; slow callback = Windows silently removes hook.
- Eligibility: foreground Explorer/Desktop AND focused control in file-view
  hierarchy AND no caret/edit/search/rename/address/dialog. Uncertain =
  pass Space through (missed preview < broken typing). No key logging.
- Key-repeat state machine: suppress only the eligible Space down + its
  repeats + its key-up.
- IPreviewHandler is crash-risk in-process: isolate in helper process
  (same exe --preview-host mode = single installed exe) or fall back.
  Registry HKCR .ext + SystemFileAssociations; IInitializeWithStream
  preferred, then IInitializeWithFile; child host HWND; focus routing;
  Edge PDF handler not guaranteed.
- WIC: EXIF orientation, premultiplied alpha, WebP/HEIC/AVIF codec-conditional,
  GIF first frame v1, reduced decode where supported, cap 4096 / 64MP.
- Video thumbnail+metadata v1 acceptable; Media Foundation playback v2.
- RAM idle WS 25-50MB / private 15-35MB realistic target, not guarantee.
  HeapOptimizeResources measured, not blind.
- Multi-select: first item + "1 of N". Fullscreen, zoom, copy path, open.
- Build order: selection proof, hook proof, window, built-ins, PDF handler,
  polish. Cut order if COM blocks: handlers, exotic codecs, video playback.
