# Default-flip evidence package — Rust extension host as the default (SC-009)

Assembled for rust-exthost task 47. One file collecting every evidence row the default-flip
decision (Bun → `rscode-exthost` as the default extension host) consumes, with each row's
source of truth pointed at, not copied. **Decision (2026-12-28): Bun stays the default.** A
trial flip exposed two blockers that the flip conditions did not yet clear: the Rust host's
module resolution does not follow the pnpm symlinks of the bundled extensions (so `vscode.git`,
`vscode.github`, `vscode.typescript-language-features`, `emmet` and others fail to resolve
their dependencies), and several builtins remain deferred (FR-011, `readline`/`http2`). The
Rust host is opt-in (`--ext-host-runtime rust`, the setting) until both close; `port/notes.md`
"SC-009 default flip reverted" records the trial. The parity and FR-011 conditions remain the
honest named gaps below.

## Decision mechanism (already shipped, not part of the decision)

Selection is flag > environment > setting > default (`native/crates/exthost/src/lib.rs::Runtime::select`,
unit gate `runtime_selection_prefers_flag_then_env_then_setting_then_bun`): `--ext-host-runtime rust`,
`RSCODE_EXTHOST_RUNTIME=rust`, `rscode.extensionHost.runtime`. The packaged app ships
`rscode-exthost` in `Contents/MacOS` beside `rscode` and `bun` (`port/tools/macos/package-app`),
so flipping the default is a one-line value change and rolling back is a flag/setting change
with no reinstall. Evidence: `port/results/exthost/rollback-drill.md` (all gates PASS, 2026-12-20).

## Evidence rows

| # | evidence | source | verdict |
|---|---|---|---|
| 1 | Engine-binding spike (D3/D7): S2 llrt over S1 rquickjs | `port/results/exthost/engine-spike.md` | Closed. Counts tie inside the ~30% noise band, both engines' activation latency at/under Bun's; llrt wins on builtin coverage. S2's +118 ms eager-`Vm` handshake recorded and amortized by task 12's lazy construction. |
| 2 | Corpus subset scan and four-way fork (FR-012) | `port/results/exthost/subset-fit.md`, `subset-scan.json` | Closed. Option 1 (QuickJS as planned) recommended; no engine-killer in the corpus (no `vm`, one `worker_threads`, no JIT-hungry JS). |
| 3 | SC-002 api-tests parity, Rust vs Bun on one build | `port/results/extensions/api-tests-rust.md` vs `api-tests.md` (reference `api-tests-reference.md`) | **Open.** Plain build, 2026-12-28: Bun folder 323/46/44/0, workspace 4/0/0; Rust folder 260/22/38/93, workspace 4/0/0. (The 2026-12-23 packaged-bundle row read Rust 38/22/260/93; the terminal service with shell integration, the environment-variable collections, the `vscode.execute*Provider` commands with the language-client base classes, `workspace.save`, the configuration/commands in-process fixes and `workspace.workspaceFile` closed the bulk of that gap.) Gap analysis below. |
| 4 | Rollback drill Rust ↔ Bun, no reinstall (SC-006, FR-024/FR-025) | `port/results/exthost/rollback-drill.md` | Closed. Selection, in-place extension-set parity, and packaging gates PASS; `port.anchor` outcome difference is a named Rust gap (row 5), not a rollback failure. |
| 5 | Anchor extension smoke path (`port.anchor`) | notes.md, "the anchor activates, and the four gaps that kept it dark" (2026-12-23) | **Partially closed.** In the packaged app on the Rust host the anchor now activates, resolves its CLI path, spawns `anchor serve`, and the server listens (`Server started successfully`). The remaining failure is architectural: llrt's `fetch` Response has no readable `body` stream, so the SSE channel throws `No body in SSE response` (FR-011's streaming half). Chat/Agent Manager stay dark until that lands. |
| 6 | Orphan bound (FR-021/FR-022, SC-003) | `native/crates/exthost_rt/tests/orphan.rs`; docs row in `docs/extension-host.md` | Closed. Real-chain SIGKILL variants of both app and host: nothing orphaned, nothing reparented to launchd; 5 s named bound, ~0.6 s measured. The Rust host also reaps the anchor's `anchor serve`/`indexing-daemon` on graceful quit, where the Bun host leaves them reparented to PPID 1 (measured 2026-12-23). |
| 7 | Activation latency and RSS on the real corpus (NFR-003, tasks 44/45) | pending — macOS Studio lane | **Open.** The spike's idle-RSS rows are engine-neutral (127–128 MiB exthost_mib @90 s across control/S1/S2), but the decision-rule margins must be re-measured on the real extension corpus, which is a Studio-lane run. A local `port/tools/perf/bench` sample of the packaged build on the Rust host gives exthost 52 MiB footprint / 538 MiB RSS at 90 s and quit 0.11 s, below the 78 MiB `exthost_mib` budget, but the five-run Studio medians are the gate. |

## SC-002 gap analysis (row 3)

The Rust lane's 93 not-reached splits in two: the 37 tests of the dropped suites (`browser`,
`browser.tools`, `proxy`), whose mocha files `require('http')`/`require('https')` at top level so
FR-011's named error sinks the whole file during mocha's eager load phase before its tests register
(the Rust results file already drops those suites); and the remaining 56 the run did not reach
before the suite budget ended, a mix of tests after a slow suite and the tail of the not-reached
list, not all attributable to the dropped suites. The 38 executed failures: the tasks group (11, a
full `extHostTask.ts` port not yet started), the tree group (4, host tree-refresh handling), the
notebook API (6), the webview and workspace-watcher hosting timeouts, the `fake-fs` WorkspaceEdit
order straggler, `folding command` (the json extension activates to the FR-011 `readline` gap), and
the removed-feature suites (chat, lm, browser CDP — the last a plain-binary artifact, green on the
CEF bundle). Flip condition 2 below is **not** triggered: the failures are missing surface, not
builtin *semantics* diverging.

## Flip conditions scorecard (`subset-fit.md` §5)

| condition | status |
|---|---|
| 1. W6 N-API shim fails `vscode_fs.node`/`onnxruntime_binding.node` (SC-010) | **Open.** Task 26 loads a synthetic `fixture.node` through activation, which does not establish that either named addon works. Keep open until both `vscode_fs.node` and `onnxruntime_binding.node` load with correct results; cite the fixture result separately. |
| 2. api-tests fails dominantly on builtin semantics | Not triggered — failures are missing surface (FR-011 `http`, facade breadth), not semantic divergence. |
| 3. D3 margins exceeded on the real corpus (latency/RSS) | Unevaluated — spike margins held; the real-corpus measurement is row 7 (Studio, tasks 44/45). |
| 4. copilot-chat's unscanned 31 MB bundle needs `vm`/heavy worker_threads | Not triggered — ships inert per the AI-removal decision, outside the gate set. |

## What remains before the flip

1. FR-011's streaming half: a `ReadableStream`-backed response body over the host's `http`/`https`
   client, so the anchor's SSE channel and the `browser`/`proxy` suites load (row 5).
2. SC-002 parity: Rust folder lane at the Bun target (323 passing — Rust is at 260 today) with
   every remaining delta a named, accepted gap (row 3).
3. Tasks 44/45's latency/RSS numbers on the Studio inside the D7 margins (row 7).

When 1–3 land, this package plus a one-line default change is the flip.
