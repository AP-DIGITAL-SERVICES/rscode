# Rollback drill — Rust ↔ Bun extension host (SC-006, FR-024/FR-025, task 43)

Script: `port/tools/perf/rollback-drill` (re-runnable; exits 1 on the first failed rollback
gate). Date line and activation rows below are the recorded run.

```
# rollback drill — 2026-12-20 17:36 UTC, arm64 macOS 26.5.2

selection: flag > env > setting > bun, re-select bun       PASS (cargo test -p exthost --lib runtime_selection)
rust probe ran                                             PASS
bun probe ran                                              PASS
rollback: same extension set both ways, no reinstall       PASS (2 extensions: cfly-test.webview-hello cfly.cfactory)
rust outcomes                                              cfly-test.webview-hello:ok cfly.cfactory:FAIL
bun outcomes                                               cfly-test.webview-hello:ok cfly.cfactory:ok
outcome parity                                             GAP (named Rust gaps, task 41/SC-002 — not a rollback failure):
  - cfly.cfactory: bun ok / rust FAIL
local release targets the packager ships                   PASS (native/target/release/{rscode,rscode-exthost}; re-run with --app for the bundle row)

drill                                                      PASS
```

## What each row proves

- **selection**: `Runtime::select` prefers flag > `RSCODE_EXTHOST_RUNTIME` > setting > Bun, and
  selecting Bun again is a plain value — no reinstall, no data migration (FR-024). Unit gate:
  `native/crates/exthost/src/lib.rs::runtime_selection_prefers_flag_then_env_then_setting_then_bun`.
- **rollback: same extension set**: the probe loads `~/.rscode/extensions` in place on both
  runtimes back-to-back; switching hosts touches nothing under the extension folder. Set
  equality is the rollback gate.
- **outcome parity GAP**: `cfly.cfactory` activates on Bun, fails on Rust — the FR-011 `http`
  deferral the task-42 smoke path hit (`require("http")` at module scope, a localhost HEAD
  probe). This is a named Rust gap (task 41/SC-002's gate), explicitly not a rollback failure:
  rolling back to Bun restores today's behavior exactly.
- **packaged app**: the packager (`port/tools/macos/package-app`) now copies
  `rscode-exthost` into `Contents/Resources` beside `bun` (a Mach-O in `Contents/MacOS` gets
  its own LaunchServices registration and Dock icon) and fails the build when the
  release target is missing; `Runtime::executable` resolves it in `Contents/Resources` first
  (FR-025: the packaged app keeps shipping Bun and the Node control unchanged). The row checks
  the local release targets the packager consumes; re-run with `--app path/to/RSCode.app` for
  the shipped-bundle row on the Studio's signing runner.
