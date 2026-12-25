# Gemini Fix 1 — Explorer selection (v0.1.1)

Evidence (Rashed's PC, v0.1.0): Space opens the preview window every time,
but always "No file selected". Hook is fine; selection never matches.

Root cause: `selection.rs` required `IShellBrowser::GetWindow() == fg`
(foreground `CabinetWClass`). On Win11 with tabs, `GetWindow()` returns the
tab child window (`ShellTabWindowClass`), never the top-level frame, so the
strict equality never matches. The re-validation repeated the same check.
There was no stage logging, so the failure was invisible in the diag log.

Gemini fix instruction:
- `IShellWindows` yields one item per tab, not per frame.
- Match by root equivalence: `GetAncestor(hwnd, GA_ROOT)` of the browser
  window vs root of the foreground frame.
- Visibility/focus tie-break among same-root candidates.
- Desktop: keep `SWC_DESKTOP` route as fallback/direct route.
- Add `[SEL]` stage logging at every step.
- Navigation reuses the same active-view resolution.
- Unit-test the match predicate.

Applied with ChatGPT corrections on top — see CHATGPT-FIX1-CROSSCHECK.md,
which overrides the visibility/selection-count tie-breaks.
