# Default-flip evidence package — Rust extension host as the default (SC-009)

Assembled for rust-exthost task 47. One file collecting every evidence row the default-flip
decision (Bun → `rscode-exthost` as the default extension host) consumes, with each row's
source of truth pointed at, not copied. **Decision today: Bun stays the default** — the flip
conditions are not met; what remains is enumerated at the bottom.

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
| 3 | SC-002 api-tests parity, Rust vs Bun on one build | `port/results/extensions/api-tests-rust.md` vs `api-tests.md` (reference `api-tests-reference.md`) | **Open.** Local runs 2026-12-20 at c50a5213c71-dirty: Bun folder 324/47/42, workspace 4/0/0 (at the port's 322-passing target vs the 366/47/0 reference); Rust folder 1/15/62/335-not-reached, workspace 0/0/4. Gap analysis below. |
| 4 | Rollback drill Rust ↔ Bun, no reinstall (SC-006, FR-024/FR-025) | `port/results/exthost/rollback-drill.md` | Closed. Selection, in-place extension-set parity, and packaging gates PASS; `cfly.cfactory` outcome difference is a named Rust gap (row 5), not a rollback failure. |
| 5 | Anchor extension smoke path (`cfly.cfactory`) | notes.md, "cfly.cfactory smoke path" (task 42) | **Open, decision-triggering.** Activates on Bun; on Rust it reaches `require("http")` at module scope (a localhost HEAD probe against a discovered dev-server port) and hits FR-011's named `UnsupportedBuiltin("http")`. The narrow client shim (`http.request` over llrt `net`: HEAD+GET, `end()`, `timeout`/`error` events, `destroy()`, response `resume()`/`statusCode`) is scoped in the task-42 entry; un-deferring changes FR-011's contract and needs the spec owner's call. |
| 6 | Orphan bound (FR-021/FR-022, SC-003) | `native/crates/exthost_rt/tests/orphan.rs`; docs row in `docs/extension-host.md` | Closed. Real-chain SIGKILL variants of both app and host: nothing orphaned, nothing reparented to launchd; 5 s named bound, ~0.6 s measured. |
| 7 | Activation latency and RSS on the real corpus (NFR-003, tasks 44/45) | pending — macOS Studio lane | **Open.** The spike's idle-RSS rows are engine-neutral (127–128 MiB exthost_mib @90 s across control/S1/S2), but the decision-rule margins must be re-measured on the real extension corpus, which is a Studio-lane run. |

## SC-002 gap analysis (row 3)

The Rust lane's 335 not-reached is structural, not random failure: the suites' mocha files
`require('http')`/`require('https')` at top level (browser, proxy suites), so FR-011's named
error sinks the whole file during mocha's eager load phase before its tests register — the
Rust results file already drops those suites and still loses the rest to facade breadth.
The executed failures cluster on: proposed-API gating (`browser` proposal enforcement),
facade `not a function` residue, and the pre-existing native-addon absence
(`@vscode/fs-copyfile` `vscode_fs.node`, identical on the Node control). Importantly, flip
condition 2 below is **not** triggered: the failures are missing surface, not builtin
*semantics* diverging.

## Flip conditions scorecard (`subset-fit.md` §5)

| condition | status |
|---|---|
| 1. W6 N-API shim fails `vscode_fs.node`/`onnxruntime_binding.node` (SC-010) | Not triggered — the shim loads `vscode_fs.node` through activation (task 26). |
| 2. api-tests fails dominantly on builtin semantics | Not triggered — failures are missing surface (FR-011 `http`, facade breadth), not semantic divergence. |
| 3. D3 margins exceeded on the real corpus (latency/RSS) | Unevaluated — spike margins held; the real-corpus measurement is row 7 (Studio, tasks 44/45). |
| 4. copilot-chat's unscanned 31 MB bundle needs `vm`/heavy worker_threads | Not triggered — ships inert per the AI-removal decision, outside the gate set. |

## What remains before the flip

1. FR-011 `http` decision (row 5) implemented or explicitly accepted, closing the anchor gap.
2. SC-002 parity: Rust folder lane at the port's held target (322 passing) with every
   remaining delta a named, accepted gap.
3. Tasks 44/45's latency/RSS numbers on the Studio inside the D7 margins (row 7).

When 1–3 land, this package plus a one-line default change is the flip.
