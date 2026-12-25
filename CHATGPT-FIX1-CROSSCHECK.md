# ChatGPT cross-check — selection fix (v0.1.1), applied over Gemini

Corrections that override/extend GEMINI-FIX-1-SELECTION.md:

1. Exact active-tab match is strongest: enumerate `ShellTabWindowClass`
   children of the foreground frame; first in Z-order is empirically the
   active tab. A candidate whose browser HWND equals it wins outright.
2. Exact frame match (`GetWindow() == fg`) next, only if unique/no conflict.
3. Same-root (`GA_ROOT`) is eligibility only — never "choose first" among
   several tabs of one frame. Same-root decides only when exactly one
   candidate remains.
4. NEVER use `selection_count > 0` as tie-break: an inactive tab keeps a
   stale selection; the active tab may legitimately have none. Empty active
   selection must NOT fall back to an inactive tab.
5. Ambiguous = fail closed: log reason, show no-selection, preview nothing.
6. `IsWindowVisible` is not a reliable active-tab discriminator — do not
   use it to pick among tabs.
7. Focus corroboration: `GetGUIThreadInfo` on the Explorer thread
   (focus/caret HWNDs); a unique candidate containing the focus window may
   corroborate, below exact tab/frame matches.
8. `IWebBrowser2::HWND` is top-level only, not the tab — log it, never use
   it as tab identity.
9. Desktop: `SWC_DESKTOP` direct route, log HRESULTs.
10. Re-query the active view on every Space and every arrow navigation;
    no long-lived cached `IFolderView2`.
11. Stage logging `[SEL]`: fg/class/root, tab children + active tab,
    candidate count, per-candidate browser/root/class/exact flags/focus,
    HRESULTs, decision + reason, selection count. Paths minimal in log
    (filename only).

Candidate ranking implemented:
exact_active_tab > exact_frame (unique) > focus_inside (unique) >
same_root (exactly one candidate) > ambiguous/none (fail closed).
