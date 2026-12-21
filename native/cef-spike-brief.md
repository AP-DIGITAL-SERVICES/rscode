# WI0 — CEF spike: cef-rs in a GPUI window on macOS

Milestone M35 work item WI0. Decision record: `port/notes.md` section "Integrated browser reopened for cfly.cfactory (2026-12-21)", bullet "Engine decision". This spike de-risks the CEF↔GPUI integration before WI1 builds the browser editor on it.

## Rules (from AGENTS.md — read it, plus `docs/memory-safety.md` since CEF is unsafe FFI)

- Repo: `/Users/cristiano/repos/rscode`. Never edit `upstream/`. No git mutations (no commit/push/stash/checkout). The working tree is dirty with other work — touch only the files this brief names; leave everything else alone.
- Everything the spike creates lives in one new directory: `native/cef-spike/`. It is NOT a workspace member (`native/Cargo.toml` has `members = ["crates/*"]`, so a sibling directory is excluded by default — do not modify `native/Cargo.toml`).
- Markdown: one paragraph per source line, no hard wrapping.
- Name secrets by variable, never by value (none expected here).

## Goal

Prove, on this macOS machine (arm64):

1. A `gpui-fast` window hosts a CEF (Chromium Embedded Framework) browser view rendering a real web page, windowed (native NSView subview), not offscreen.
2. CEF's message pump coexists with GPUI's event loop without starving either (page animates/scrolls, window stays responsive).
3. CEF runs with `--remote-debugging-port=<port>` and `curl http://127.0.0.1:<port>/json/version` answers a `webSocketDebuggerUrl`, `/json/list` shows the page target. This is the socket WI2's CDP broker and Playwright's `connectOverCDP` will use.
4. Closing the window shuts CEF down cleanly (`cef_shutdown`, no leaked helper processes).

## Materials

- Binding: the `cef` crate, tauri-apps/cef-rs (current release, e.g. `cef = "158"`). Its `cef-dll-sys` build.rs downloads the prebuilt CEF binary (~several hundred MB) — set `CEF_PATH="$PWD/native/.cef"` (gitignored; add `native/.cef/` to the spike's own `.gitignore`, not the repo root's, unless the root one already covers it) so the download is shared and outside `target`.
- Reference implementations (read these; the notes.md decision bullet names them):
  - `cef-rs` repo `examples/cefsimple` — windowed browser creation, macOS bundle layout.
  - Tauri's `tauri-runtime-cef` — how CEF's loop is driven from a foreign event loop.
  - rerun-io/re_cef — production hardening notes.
  Fetch what you need from GitHub; do not vendor whole repos.
- GPUI: `native/vendor/gpui-fast/crates/gpui` (path dependency). Minimal window: crib from `native/vendor/gpui-fast/crates/gpui/examples/hello_world.rs` (or the closest minimal example).
- The port's own native-view compositing pattern to imitate for placing the CEF NSView: `native/crates/app/src/webview/macos.rs` (`NativeView::new`, `place`, the element attach/reattach pattern, `docs/memory-safety.md` for its unsafe rules).

## macOS specifics to solve and document

- CEF needs helper app bundles (`<App> Helper.app`, `(GPU)`, `(Renderer)`, `(Plugin)` variants) under `Contents/Frameworks`, and the main app as a proper `.app` bundle — subprocesses crash otherwise. The `cef` crate ships a `bundle-cef-app` helper binary (`cargo install cef` per its README, or use the library API / cefsimple's approach) — use it or reproduce its layout manually, and record the exact resulting bundle tree in the report (WI3's packaging work consumes this).
- `DYLD_FALLBACK_LIBRARY_PATH` (or rpath) so the binary finds the CEF framework at run time.
- Message pump: prefer `CefSettings.external_message_pump` if it can be driven from GPUI's loop; otherwise the documented alternative is a `cef_do_message_loop_work` timer at ~60 Hz. Record which you used, the cadence, and why.
- If macOS sandbox/hardened-runtime entitlements turn out to be required even for a dev build, record exactly which (WI3 consumes this too).

## Fallback

If windowed NSView embedding blocks hard after a genuine effort (≥ a few hours of focused attempts), fall back to offscreen rendering (OSR): CEF paints into a buffer/texture GPUI draws. OSR is acceptable for the spike's go/no-go but the report must say exactly what blocked windowed mode, because windowed stays the WI1 target.

## Deliverables (all under `native/cef-spike/`)

1. The crate: `Cargo.toml`, `src/main.rs`, plus whatever bundle script is needed (a `bundle.sh` or build.rs producing the `.app` + helpers). `unsafe` blocks carry `// SAFETY:` comments per `docs/memory-safety.md`.
2. `REPORT.md` (one paragraph per line): what was built; the exact commands to reproduce (`cargo run` or the bundle + open path); the four acceptance points above and how each was verified (include the actual `/json/version` response shape, redacting nothing — it has no secrets); message-pump mode and cadence; the full macOS bundle tree produced; every friction point found and its resolution; a clear GO / NO-GO for WI1 building the browser editor on windowed CEF.
3. Verification run on this machine: build and run the spike, curl the debugging endpoint, close the window, confirm no leftover helper processes (`pgrep -fl "cef-spike"` or the helper names).

Do not modify any file outside `native/cef-spike/` except possibly adding the `native/.cef/` ignore entry as described above. When done, return: GO/NO-GO, the message-pump choice, the bundle layout summary, and the list of files created.
