# Rollback drill — Rust ↔ Bun extension host (SC-006, FR-024/FR-025, task 43)

Script: `port/tools/perf/rollback-drill` (re-runnable; exits 1 on the first failed rollback
gate). Date line and activation rows below are the recorded run. Command:

```
VSCODE_SRC=<vscode 1.151.0> port/tools/perf/rollback-drill --extensions "$HOME/Developer/vscode-ref-1.151.0/extensions"
```

The `--extensions` folder is the reference checkout's built-ins (27 code extensions), the same
set the probe evidence uses: this machine's `~/.rscode/extensions` profile holds a chatty
third-party extension that prints on the host's stdout and breaks the probe's JSON, so the
drill runs against the untouched reference folder here.

```
# rollback drill — 2026-12-24 02:29 UTC, arm64 macOS 26.5.2

selection: flag > env > setting > bun, re-select bun       PASS (cargo test -p exthost --lib runtime_selection)
rust probe ran                                             PASS
bun probe ran                                              PASS
rollback: same extension set both ways, no reinstall       PASS (27 extensions: vscode.configuration-editing vscode.css-language-features vscode.debug-auto-launch vscode.debug-server-ready vscode.emmet vscode.extension-editing vscode.git vscode.git-base vscode.github vscode.grunt vscode.gulp vscode.html-language-features vscode.ipynb vscode.jake vscode.json-language-features vscode.markdown-language-features vscode.markdown-math vscode.merge-conflict vscode.mermaid-markdown-features vscode.npm vscode.pdf-preview vscode.php-language-features vscode.references-view vscode.search-result vscode.simple-browser vscode.terminal-suggest vscode.typescript-language-features)
rust outcomes                                              (13 of 27 ok; the 14 FAIL are the named FR-011 gaps reported below)
bun outcomes                                               (27 of 27 ok)
outcome parity                                             GAP (named Rust gaps, task 41/SC-002 — not a rollback failure):
  - vscode.configuration-editing: bun ok / rust FAIL
  - vscode.css-language-features: bun ok / rust FAIL
  - vscode.extension-editing: bun ok / rust FAIL
  - vscode.git: bun ok / rust FAIL
  - vscode.github: bun ok / rust FAIL
  - vscode.html-language-features: bun ok / rust FAIL
  - vscode.ipynb: bun ok / rust FAIL
  - vscode.json-language-features: bun ok / rust FAIL
  - vscode.markdown-language-features: bun ok / rust FAIL
  - vscode.merge-conflict: bun ok / rust FAIL
  - vscode.mermaid-markdown-features: bun ok / rust FAIL
  - vscode.pdf-preview: bun ok / rust FAIL
  - vscode.php-language-features: bun ok / rust FAIL
  - vscode.typescript-language-features: bun ok / rust FAIL
local release targets the packager ships                   PASS (native/target/release/{rscode,rscode-exthost}; re-run with --app for the bundle row)

drill                                                      PASS
```

## What each row proves

- **selection**: `Runtime::select` prefers flag > `RSCODE_EXTHOST_RUNTIME` > setting > Bun, and
  selecting Bun again is a plain value — no reinstall, no data migration (FR-024). Unit gate:
  `native/crates/exthost/src/lib.rs::runtime_selection_prefers_flag_then_env_then_setting_then_bun`.
- **rollback: same extension set**: the probe loads the extension folder in place on both
  runtimes back-to-back; switching hosts touches nothing under the extension folder. Set
  equality is the rollback gate.
- **outcome parity GAP**: 14 built-ins activate on Bun and fail on Rust — the FR-011 deferral
  (`readline`, `@vscode/internal-github`, the not-yet-ported facade surfaces). This is a named
  Rust gap (task 41/SC-002's gate), explicitly not a rollback failure: rolling back to Bun
  restores today's behavior exactly.
- **packaged app**: the packager (`port/tools/macos/package-app`) now copies `rscode-exthost`
  into `Contents/Resources` beside `rscode` and fails the build when the release target is
  missing; `Runtime::executable` resolves it next to the app binary first (FR-025: the packaged
  app keeps shipping Bun and the Node control unchanged). The row checks the local release
  targets the packager consumes; re-run with `--app path/to/RSCode.app` for the shipped-bundle
  row on the Studio's signing runner.
