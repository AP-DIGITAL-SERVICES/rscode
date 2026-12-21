# Tasks: Rust-Native Extension Host (rust-exthost)

Implementation checklist for `spec-implement` wave workers, decomposed from `design.md` and traceable to `requirements.md`. Every task is one focused change with an observable acceptance signal in the repo's own harnesses (`port/tools/checks/cargo-test`, exthost-probe, api-tests, bench, ledger/docs gates).

## Milestone summary (waves and exit criteria)

| Wave | Name | Exit criteria (all must hold) |
|---|---|---|
| W0 | Foundations | New crates build in the workspace; duplicated protocol modules proven byte-identical by a test in `exthost`; one generator run updates both `proxy_ids.rs` copies. |
| W1 | Wire and handshake | `rscode-exthost` connects on `VSCODE_EXTHOST_IPC_HOOK`, completes Ready → init data → Initialized, honors `EagerManualStart`, and exits cleanly on Terminate in a headless test. |
| W2 | Runtime selection (C7) | `--ext-host-runtime rust` / env / setting spawn the Rust child per window with version lock; `exthost-probe --runtime rust` and api-tests Rust mode exist and run. |
| W3 | Engine spike (D3) | `port/results/exthost/engine-spike.md` records S1/S2 numbers; `port/notes.md` names the chosen JS binding per the D7 threshold. Sequential gate for `exthost_qjs`. |
| W4 | ExtHost core | Activation registry, console mirroring, UTF-16 mirror, cancellation, and `vscode_wit` exist with unit tests; single-queue ordering proven. |
| W5 | QuickJS guest runtime | Built-in extensions with code activate through the probe on the Rust host; api-tests reference-folder suite runs; post-startup ESM install works. |
| W6 | N-API tier (D1) | SC-010 fixture passes on macOS: in-subset calls correct, out-of-subset symbol → named error, load recorded in the Window log. |
| W7 | Process supervision | FR-021 orphan test green on macOS (verifiable now); Linux and Windows mechanisms + tests landed, each verifiable in its own environment (NFR-004). |
| W8 | Rust-native tiers (D2) | SC-004 fixtures pass (WASM capability denial + trust-gated cdylib); SDK scaffold produces a hybrid extension that activates; SC-005 hybrid `.vsix` proven in RSCode. |
| W9 | Gates, measurement, ledger | SC-002 api-tests comparison, SC-003 anchor smoke, SC-006 rollback, SC-007 perf numbers and budgets, SC-008 ledger/docs/memory-safety rows all green. |

**Platform verifiability (NFR-004):** unless a task carries a `Platform` note saying otherwise, it is macOS-arm64-verifiable now. Tasks marked **Linux env required** or **Windows env required** cannot be closed on the macOS Studio and land with their platform's evidence (Linux per milestone 23 order, Windows per milestone 24 with the `windows-build` gate); until they land, `port/notes.md` carries the gap as it does today.

```mermaid
flowchart TD
    W0[W0 Foundations] --> W1[W1 Wire and handshake]
    W1 --> W2[W2 Runtime selection]
    W2 --> W3[W3 Engine spike D3 - sequential]
    W3 --> W4[W4 ExtHost core]
    W3 --> W5[W5 QuickJS guest runtime]
    W4 --> W5
    W5 --> W6[W6 N-API tier]
    W5 --> W7[W7 Process supervision]
    W0 --> W8a[vscode_wit]
    W8a --> W8[W8 Rust-native tiers]
    W5 --> W8
    W6 --> W9[W9 Gates, measurement, ledger]
    W7 --> W9
    W8 --> W9
```

---

## W0 — Foundations

- [x] 1. Scaffold the seven new crates so every later wave has a home
  - What: create `native/crates/exthost_rt` (bin `rscode-exthost` + lib), `exthost_qjs`, `exthost_napi`, `exthost_wasm`, `exthost_native`, `vscode_wit`, `rscode_sdk` with `Cargo.toml` (`edition 2024`, `license = "Apache-2.0"`, workspace lints) and stub `lib.rs`; `vscode_wit` and `rscode_sdk` carry `#![forbid(unsafe_code)]`; no new third-party dependencies yet.
  - Why: design §3.2 fixes the crate map and dependency direction; scaffolding first unblocks every parallel wave (NFR-001 groundwork).
  - Acceptance: `cargo gc check --workspace` passes; `cargo gc clippy --workspace --all-targets --locked -- -D warnings` stays green; `bun port/tools/ci/check-licenses` passes unchanged.
  - _Requirements: NFR-001, NFR-006, C9_

- [x] 2. Duplicate the wire protocol into the child crate with a byte-parity guarantee
  - What: copy `native/crates/exthost/src/frame.rs`, `rpc.rs`, `proxy_ids.rs` into `exthost_rt/src/protocol/` (adjusted module paths only); add a test in the parent `exthost` crate asserting the child's copies are byte-identical to the parent's files.
  - Why: design §3.1 chooses duplication over extraction to keep the parent crate structurally unchanged (C2); the parity test makes drift impossible to ship silently (FR-001).
  - Acceptance: `port/tools/checks/cargo-test -p exthost protocol_parity` fails if either side drifts (delete a byte in the copy to confirm), passes clean.
  - _Depends: 2_
  - _Requirements: FR-001, C2_

- [x] 3. Emit both proxy-id copies from one generator run
  - What: extend `port/tools/generate/gen-proxy-ids.ts` to write both `native/crates/exthost/src/proxy_ids.rs` and `native/crates/exthost_rt/src/protocol/proxy_ids.rs`; regenerate.
  - Why: the 172-proxy creation-order table is the wire contract (P7); one generator run keeps both copies in lockstep (design §3.1).
  - Acceptance: running the generator produces two identical files; the task-2 parity test stays green; `git diff` shows only the generator and the regenerated copy.
  - _Depends: 2_
  - _Requirements: FR-001, C2_

## W1 — Wire and handshake

- [x] 4. Give the child a socket client with one ordered channel each way
  - What: in `exthost_rt`, implement the Unix-socket (named pipe on Windows) client over `VSCODE_EXTHOST_IPC_HOOK`: IO thread with reader + single write queue, 13-byte `PersistentProtocol` framing with ack/keepalive semantics using the duplicated `frame.rs`, and the `rpcProtocol` envelope layer with JSON + binary buffer arguments.
  - Why: the child must speak the parent's own protocol back at it byte-for-byte (FR-001), with exactly one ordered queue so workbench state can never be reordered against replies (C4).
  - Acceptance: new `exthost_rt` unit tests round-trip frames and envelopes against the parent `exthost` crate's loopback helpers; existing `port/tools/checks/cargo-test -p exthost` protocol tests pass against the Rust child as the peer, unmodified (FR-001 proof).
  - _Depends: 2_
  - _Requirements: FR-001, FR-004, C4, C5_

- [x] 5. Complete the extension-host handshake against a real parent session
  - What: handshake state machine in `exthost_rt` per design §4.2: send Ready, consume `IExtensionHostInitData` exactly as `exthost/src/session.rs::init_data` produces it (including `telemetryLevel` off, `autoStart: false`, `parentPid`, extension snapshot), commit-mismatch exit 81, send Initialized, answer `$initializeConfiguration` / `$initializeWorkspace` / `$initializeTelemetryLevel` / `$acceptEditorTabModel` in arrival order, wait for `$startExtensionHost`.
  - Why: handshake parity is the compatibility seam (FR-002, P7); telemetry is initialized nowhere (C6, NFR-002).
  - Acceptance: a headless test spawns the child against a real parent `Session` (the probe's setup) and asserts Initialized, the four pre-start calls answered in order, and star activation held until `$startExtensionHost`; commit-mismatch path exits 81.
  - _Depends: 4_
  - _Requirements: FR-002, C6, NFR-002_

- [x] 6. Preserve today's shutdown semantics so a blocked write can never postpone exit [P]
  - What: the child's Terminate path per design §4.2/§10.2: deactivate activated guests, honor the parent's six-second grace, and exit on a path that never waits on the write queue; EOF on the socket triggers the same path.
  - Why: FR-022 keeps `docs/extension-host.md` "The host process" semantics; a wedged Bun host today is force-terminated the same way.
  - Acceptance: a test blocks the child's write queue, sends Terminate, and asserts exit within the grace bound; `port/tools/checks/cargo-test -p exthost exit` (existing `exit_tests.rs`) still passes.
  - _Depends: 5_
  - _Requirements: FR-022, NFR-005_

## W2 — Runtime selection (parent side, C7)

- [x] 7. Let any window select the Rust host by flag, environment, or setting
  - What: `exthost/src/lib.rs::Runtime` gains `Rust` with spawn of the `rscode-exthost` binary beside the app binary; selection triple `--ext-host-runtime rust` / `RSCODE_EXTHOST_RUNTIME=rust` / setting `rscode.extensionHost.runtime` with precedence flag > env > setting > default `bun`; embedded build-id check at spawn mirroring today's Bun version gate (missing/mismatched binary → named error with remedy); the choice is logged in the Window log.
  - Why: FR-023/FR-024/FR-025 and the tolerated parent delta C7; the fallback pattern of `--node` generalizes (P3).
  - Acceptance: `port/tools/checks/cargo-test -p exthost runtime` covers variant parsing, precedence, and the build-id gate; Window log names the selected runtime; selecting Bun again needs no reinstall (FR-024).
  - _Depends: 5_
  - _Requirements: FR-023, FR-024, FR-025, NFR-008, C7_

- [x] 8. Read the optional `rscode` manifest section during extension scan [P]
  - What: `exthost/src/scan.rs::ScannedExtension` gains the parsed optional top-level `rscode` section (version, `native.tier`, `artifact` or per-target `targets`, `capabilities`); unknown fields ignored; schema documented in-repo and versioned (D5).
  - Why: hybrid routing (FR-019, §9) needs the section at scan time; this is the only tolerated scan change (C7b) — install/uninstall/store/signature stay untouched.
  - Acceptance: `port/tools/checks/cargo-test -p exthost scan` covers present/absent/unknown-field manifests; a manifest with `rscode` remains a valid VS Code extension manifest (validator unchanged and green).
  - _Depends: 1_
  - _Requirements: FR-019, FR-023, C7_

- [x] 9. Report the Rust host through the probe's JSON seam
  - What: `exthost/src/bin/exthost-probe.rs` accepts `--runtime rust` and produces the same JSON report as Bun/Node: handshake complete, both round trips true, per-extension activation, console lines, selected runtime; joins the `area:extensions` check list.
  - Why: FR-026 and SC-001 read this report; the D3 spike (task 11) drives its measurements through it.
  - Acceptance: `cargo run -p exthost --bin exthost-probe -- --runtime rust` prints handshake complete with zero activation errors for the built-in extensions that carry code (once W5 lands; until then the report exists and names unimplemented guests as such).
  - _Depends: 7_
  - _Requirements: FR-026, SC-001_

- [x] 10. Run the upstream api-tests suites against the Rust host [P]
  - What: `port/tools/extensions/api-tests` gains a Rust-host mode (`--ext-host-runtime rust`) writing `port/results/extensions/api-tests-rust.md` with per-suite passing/pending/failing counts, comparable to the Bun run on the same build; joins the `area:extensions` check list.
  - Why: FR-026; SC-002's counts comparison and the D3 spike both consume this mode.
  - Acceptance: the tool runs the reference-folder and workspace suites against the Rust host and writes its results file in the existing format (baseline counts may be red until W5; the harness itself must work).
  - _Depends: 7_
  - _Requirements: FR-026, SC-002_

## W3 — Engine spike (D3, sequential)

- [x] 11. Decide the QuickJS binding by measurement, not preference
  - What: build minimal `rscode-exthost` twice behind the `GuestRuntime` trait — S1 `rquickjs` over `quickjs-ng` with hand-built builtins, S2 AWS `llrt` crates for the builtin layer (`--features engine-rquickjs` / `engine-llrt`); on the Studio, same machine and hour, run per build: exthost-probe, api-tests Rust mode, and `port/tools/perf/bench --only exthost` (RSS at 90 s); record binary size, handshake-to-start wall time, per-extension activation, api-tests counts, RSS, and builtin-coverage effort in `port/results/exthost/engine-spike.md`; apply the decision rule (counts within the ~30% noise margin → coverage effort wins; activation latency beyond Bun + margin → engine loses) and land the decision with numbers in `port/notes.md` (D7).
  - Why: FR-012 and D3 make this the binding gate for all of `exthost_qjs`; it must run before the guest runtime's structure is committed, and it needs the real handshake (task 5) plus both harness modes (tasks 9, 10).
  - Acceptance: `port/results/exthost/engine-spike.md` contains both builds' full metric set with machine load; the `port/notes.md` entry names the winner, the numbers, and the rule applied; losing engine's feature flag remains buildable or is removed with a note.
  - _Depends: 5, 9, 10_
  - _Requirements: FR-012, NFR-003, D3, D7_
  - _Platform: macOS Studio (measurement convention of NFR-003)_

## W4 — ExtHost core (parallel after W3)

- [x] 12. Activate and de-activate extensions with upstream's lifecycle semantics
  - What: in `exthost_rt`: the `GuestRuntime` trait (post-spike shape), extension registry from the init-data snapshot (`activationEvents` reader + `allExtensions`), `$activateByEvent` / `$activate`, star + startup-eager activation on `$startExtensionHost`, activation error reporting through upstream's surface (rejected activation promise + Window-log line with extension id), and per-guest crash isolation routing.
  - Why: FR-003 and FR-005 port `extHostExtensionService`'s contract; one extension's failure must leave host and peers running.
  - Acceptance: unit tests activate a fake guest by event, assert ordering, and assert a failing activation is reported and isolated (FR-005 JS half); `port/tools/checks/cargo-test -p exthost_rt activation` green.
  - _Depends: 11_
  - _Requirements: FR-003, FR-005, C4_

- [x] 13. Restore faithful console mirroring and extension error attribution [P]
  - What: `ExtHostConsoleForwarder` equivalent in `exthost_rt`: `console.*` → `MainThreadConsole.$log` on the `Path::Observed` path plus stderr when `consoleForward.logNative`; `Error.prepareStackTrace` accessor semantics implemented in the engine facade so an extension's own handler composes with error attribution (retires Bun's P4 item 4).
  - Why: NFR-008 observability parity and the named P4 fix that goes into the FR-029 decision entry.
  - Acceptance: tests show console lines reaching the Window log with today's content, and an extension installing its own `prepareStackTrace` still gets errors attributed to its extension id — a case Bun fails today.
  - _Depends: 12_
  - _Requirements: FR-003, NFR-008_

- [x] 14. Mirror open documents once, in Rust, with UTF-16 wire positions [P]
  - What: the shared document mirror in `exthost_rt` fed by `$acceptModelChanged` / `$acceptEditorTabModel` (queue order guarantees feed-before-use), with UTF-16 ↔ char/byte conversion at the guest API surface only.
  - Why: FR-004 and C5 — one mirror serves JS, WASM, and native guests; nowhere else converts (§5.3).
  - Acceptance: property tests over astral-plane documents assert round-trip position conversion at the boundary; a test proves no conversion happens outside the mirror module.
  - _Depends: 12_
  - _Requirements: FR-004, C5_

- [x] 15. Cancel in-flight requests the way upstream's tokens do [P]
  - What: cancellation registry keyed by request id in `exthost_rt`: cancel frames → engine interrupt handle (JS), epoch bump (WASM), cooperative flag in the call context (native, documented).
  - Why: `rpcProtocol` cancel semantics (§5.4); keeps long guest calls from pinning the single queue.
  - Acceptance: tests cancel a pending request on each guest kind and observe upstream's cancellation shape; native-tier cooperation documented in the SDK docs.
  - _Depends: 12_
  - _Requirements: FR-003, FR-005, C4_

- [x] 16. Own the versioned `vscode.wit` contract in one crate [P]
  - What: `vscode_wit` crate: `vscode.wit` source (`package rscode:vscode@0.1.0`, worlds/interfaces mirroring FR-008 Tier 1 per design §8.1), a single version constant, codegen consumed by both host and SDK, and the governance doc: minor = additive, major = breaking with host refusal `WitVersionMismatch(expected, found)`, changes need a `port/notes.md` entry.
  - Why: FR-015/FR-017; one source of truth keeps host, WASM guests, and the native vtable from drifting (R7).
  - Acceptance: `port/tools/checks/cargo-test -p vscode_wit` round-trips codegen from the WIT source; a test asserts an incompatible-major artifact is refused with the named error; governance doc committed next to the WIT file.
  - _Depends: 1_
  - _Requirements: FR-015, FR-017, FR-006_

## W5 — QuickJS guest runtime

- [x] 17. Embed the chosen QuickJS engine behind the GuestRuntime trait
  - What: `exthost_qjs` engine embedder per the spike winner (task 11): context/value model, interrupt handle for cancellation, all-JS-extensions-share-one-context upstream semantics, `// SAFETY:`-commented glue confined to a designated module.
  - Why: the spike chose the binding (FR-012); this crate is the first unsafe-containing glue module and joins the inventory under C9/NFR-001.
  - Acceptance: `port/tools/checks/cargo-test -p exthost_qjs` evaluates scripts, throws/catches across the boundary, and interrupts a looping script; clippy gate green; inventory row prepared for task 46.
  - _Depends: 11_
  - _Requirements: FR-012, NFR-001, C9_

- [x] 18. Load unmodified CommonJS extensions with `vscode` interception
  - What: CJS loader in `exthost_qjs`: Node-compatible resolution (relative paths, `node_modules` walk, `package.json` `main`/`exports`, `browser` field), per-module wrapper scope, per-extension module cache, and resolver interception of the `vscode` specifier (and `__vscode_module__`) returning the host API facade with the parent's proposed-API gating from init data.
  - Why: FR-007 retires Bun's `require.cache` interception (P4 item 2) with the engine's native module hooks.
  - Acceptance: fixture CJS extensions resolve and activate; a fixture using a proposed API without the allowlist entry gets upstream's CANNOT-use-API-proposal error; loader fuzz fixtures don't panic (R5).
  - _Depends: 17_
  - _Requirements: FR-007, FR-008_

- [x] 19. Load ESM extensions — including ones installed after startup
  - What: ESM loader on the same resolver, `import 'vscode'` interception, synchronous `require()` of ESM-only packages when the graph has no top-level await (Node's documented `module-sync` algorithm, the `file-type` case), and data-driven resolution so extensions installed/enabled mid-session load exactly as at startup.
  - Why: FR-007 + FR-013; Bun's `data:`-URL rewriting and its added-after-startup blind spot (P4 item 3) are explicitly not inherited.
  - Acceptance: a regression test installs an ESM extension after startup and activates it (fails on Bun today); the `module-sync` fixture (ESM-only dep required from CJS) resolves; edge-case fixtures cover `exports` conditions and circular refs (R8).
  - _Depends: 18_
  - _Requirements: FR-007, FR-013_

- [x] 20. Provide the v1 Node builtin tier with named gaps for the deferred two
  - What: `process`, `events`, `buffer`, `util`, `path`, `fs`, `os`, `timers`, `url`, `stream`, `crypto`, `console`, and globals `fetch`, `AbortController`, `TextEncoder`, `TextDecoder` with Node-compatible semantics; environment hygiene by construction (no `.env` autoload, matching `--no-env-file`, P4 item 7); `require('worker_threads')` / `require('vm')` throw the named `UnsupportedBuiltin("<name>")` error at load/activation.
  - Why: FR-009's core plus FR-011's deferrals and FR-006's named-gap contract — never a crash or silent no-op. `Intl` follows D8: named-gap-or-fallback, Tier 1 does not block on parity.
  - Acceptance: a conformance fixture exercises each builtin against recorded Node behavior; the deferred builtins produce `UnsupportedBuiltin` and the host keeps running; `process.env` contains no project `.env` entries in the fixture workspace.
  - _Depends: 18_
  - _Requirements: FR-009, FR-011, FR-006, NFR-002, D8_

- [x] 21. Route extension networking and every child process through attributed spawn
  - What: `net`, `http`, `https`, `fetch` (extension-initiated, allowed per NFR-002), and `child_process` whose every spawn goes through the supervision integration point (§10.2 attributed spawn), carrying the owning extension id.
  - Why: FR-009 completes here; `child_process` is what makes FR-021 enforceable for extension-spawned trees (P6); host-initiated network stays forbidden.
  - Acceptance: fixture extension spawns a child that appears in the host's attributed-spawn registry with its extension id; `bun port/tools/privacy/network-capture` stays green with no extensions installed; HTTP fixture round-trips.
  - _Depends: 20_
  - _Requirements: FR-009, FR-021, NFR-002_

- [x] 22. Serve the Tier 1 `vscode` API surface to JavaScript guests
  - What: the JS facade of the ExtHost API over the proxies the parent's MainThread classes already serve: commands, window/webviews, workspace, documents and editors, languages, SCM, storage/secrets, configuration, output, env — the surface api-tests exercises plus everything `cfly.cfactory` touches.
  - Why: FR-008 Tier 1 is the SC-002/SC-003 gate; this is the bulk of the compatibility work.
  - Acceptance: api-tests reference-folder suite runs against the Rust host with counts recorded (goal: match Bun's 366/47/0); the probe reports zero activation errors across built-in extensions with code (SC-001's activation half).
  - _Depends: 12, 18_
  - _Requirements: FR-008, SC-001, SC-002_

- [x] 23. Serve Tier 2 on demand and keep the `not_ported` fallback honest [P]
  - What: the remaining API surface the parent's MainThread classes already route (`app/src/main_thread_commands.rs::route`), implemented mechanically over existing proxies; anything else returns `undefined` through the port's existing fallback with a ledger row — never a crash.
  - Why: FR-008 Tier 2 mirrors the parent's existing contract; FR-006 applies to API gaps too.
  - Acceptance: each added Tier-2 method names its MainThread route in a test; a fixture calling an unserved API observes `undefined` plus its ledger row, host unaffected.
  - _Depends: 22_
  - _Requirements: FR-008, FR-006_

## W6 — N-API tier (D1)

- [x] 24. Implement the v1 `napi_*` shim core over engine value handles
  - What: `exthost_napi`: `napi_env` as (engine, context) pair, value wrapping, handle scopes as engine root/unroot pairs, references as weak/strong refs, the module/env + scopes + value-creation/read + objects/properties + calls + wrap/refs categories of design §7.2; an authoritative `SUPPORTED` table with a conformance test.
  - Why: FR-010/D1 — the named stable subset napi-rs 2.x and node-addon-api 8 prebuilds use; the table is the contract the named error references.
  - Acceptance: conformance test walks the `SUPPORTED` table with call-result fixtures; an addon calling a deferred symbol (`node_api_*`, `napi_run_script`, `napi_get_uv_event_loop`, …) gets `NapiSymbolNotImplemented("<symbol>")` (FR-006); every FFI block carries `// SAFETY:` and the clippy gate stays green.
  - _Depends: 17_
  - _Requirements: FR-010, FR-006, NFR-001, C9, D1_

- [x] 25. Load `.node` addons on each OS and support async work (macOS fixture green; Linux/Windows halves env-gated per NFR-004)
  - What: async work on a host thread pool posting completions to the JS thread; threadsafe functions marshaling onto the JS-thread job queue; per-OS link strategy per design §7.3 — macOS: host exports shim symbols via an exported-symbols list, `dlopen(RTLD_NOW | RTLD_LOCAL)`; Linux: `-Wl,--export-dynamic` (verifiable in the Linux environment); Windows: forwarding `node.exe` DLL beside `rscode-exthost.exe` with the custom PE mapper documented as the R4 fallback (verifiable in the Windows environment).
  - Why: FR-010's load path and the async half of the subset; per-OS strategy is the proven Node mechanism on macOS/Linux.
  - Acceptance: macOS: fixture addon loads and its async/tsfn calls complete on the JS thread. Linux/Windows: same fixture green in its environment, or the gap recorded per NFR-004.
  - _Depends: 24_
  - _Requirements: FR-010, NFR-004_
  - _Platform: macOS-verifiable now; Linux env required and Windows env required for those halves_

- [x] 26. Prove the shim with a real napi-rs prebuild fixture (SC-010)
  - What: a fixture extension whose `.vsix` ships a `napi-rs`-built `.node` prebuild: activation loads the addon through the shim, in-subset calls return correct results, an out-of-subset symbol produces `NapiSymbolNotImplemented`, and the Window log records the load with addon path and owning extension id; joins the `area:extensions` checks.
  - Why: SC-010 and NFR-005 name this fixture as the N-API gate; the log line is NFR-008.
  - Acceptance: fixture test fails without the shim and passes with it, including the named-error and Window-log assertions; runtime under JS debugger-free host confirmed by the probe.
  - _Depends: 25_
  - _Requirements: SC-010, FR-010, FR-006, NFR-005, NFR-008_
  - _Platform: macOS-verifiable now; Windows run deferred per R4/NFR-004_

## W7 — Process supervision (FR-021)

- [x] 27. Make the macOS host die with its app, kernel-delivered
  - What: `exthost_rt` supervision glue: `kqueue` `EVFILT_PROC`/`NOTE_EXIT` watch on `parentPid` from init data on a dedicated thread (`parentPid: 0` disables), with the upstream 1-second `kill(pid, 0)` poll as a logged fallback if registration fails; exit runs the task-6 fast path.
  - Why: closes the P5 macOS gap with immediate kernel delivery, retiring Bun's poll (P4); documented worst-case orphan lifetime: kernel delivery latency.
  - Acceptance: test SIGKILLs the parent process and asserts host exit; fallback path tested by forcing registration failure; `// SAFETY:` comments and clippy gate green.
  - _Depends: 5_
  - _Requirements: FR-021, NFR-001, C9_
  - _Platform: macOS-verifiable now_

- [x] 28. Reap extension-spawned process trees on macOS, even through SIGKILL (D6)
  - What: attributed spawns placed in a dedicated per-host process group (`posix_spawnattr_setpgroup`); graceful exit kills the group; the reaper sidecar — the same signed `rscode-exthost` binary re-exec'd with a hidden flag, argv-named `rscode-exthost-reaper`, double-forked and `setsid`'d — registers `NOTE_EXIT` on the host pid and `kill(-pgid, SIGKILL)`s the group when the host dies by any means.
  - Why: D6 approves the sidecar precisely because macOS has no `PR_SET_PDEATHSIG`; P6's `cfly.cfactory` orphans are the named motivation; no second shipped artifact keeps codesign/notarization coverage (R6).
  - Acceptance: unit/integration tests: graceful quit kills the group; SIGKILL of the host leaves the sidecar to reap within the documented bound; the sidecar is the same binary (build proves no extra artifact).
  - _Depends: 21, 27_
  - _Requirements: FR-021, D6, NFR-001, C9_
  - _Platform: macOS-verifiable now_

- [x] 29. Automate the macOS orphan test the d2-runtime-probes way
  - What: an automated test (and GUI-lane script where needed) that has an extension spawn child processes, then SIGKILLs the app — and separately the host — and asserts via the process table that no extension-spawned process survives and none is reparented to PPID 1, within the documented bound.
  - Why: NFR-005 names a per-OS orphan test as the reaping proof; SC-003's process-table assertion reuses this method.
  - Acceptance: test fails on today's Bun host mechanism (macOS gap) and passes on the Rust host; the bound is named in the test and in `docs/extension-host.md` (task 46).
  - _Depends: 28_
  - _Requirements: FR-021, NFR-005, SC-003_
  - _Platform: macOS-verifiable now_

- [ ] 30. Verify Linux reaping inheritance and add its orphan test [P]
  - What: confirm the Rust host inherits the parent's `setpriv --pdeathsig KILL` spawn (`exthost/src/lib.rs::background_command`) so the host dies with the app; wrap attributed extension spawns with the same `setpriv` mechanism the port chose (notes record why `pre_exec` was rejected); process-group kill on graceful exit; automated orphan test.
  - Why: FR-021 on Linux is inheritance plus attributed-spawn wrapping — design §10 deliberately reuses the proven mechanism.
  - Acceptance: orphan test green on Linux: SIGKILL of app and of host both reap the extension tree; numbers recorded next to the port's existing spawn-cost notes.
  - _Depends: 21_
  - _Requirements: FR-021, NFR-004, NFR-005_
  - _Platform: Linux env required_

- [ ] 31. Bind the Windows host and its extension trees to a job object [P]
  - What: the host creates a `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` job object, assigns itself and every attributed child (spawn suspended → assign → resume), retains the handle for its lifetime; automated orphan test; interacts correctly with the parent's existing `exthost/src/job.rs` job at spawn.
  - Why: FR-021 on Windows per design §10.2; any death of the host closes the handle and the kernel kills the tree.
  - Acceptance: orphan test green on Windows for app-SIGKILL and host-kill; `windows-build` gate passes.
  - _Depends: 21_
  - _Requirements: FR-021, NFR-004, NFR-005_
  - _Platform: Windows env required_

## W8 — Rust-native tiers (D2)

- [x] 32. Execute WASI Preview 2 components in isolated per-guest stores
  - What: `exthost_wasm` embeds wasmtime 48.0.11 (the tree-wide pin, P9 — first verify the component-model feature set available at 48 against this design's imports and record the finding per R1); one `Store` + instance per activated extension on a dedicated thread with epoch-based interruption (deadlines + cancellation) and store memory limits.
  - Why: FR-014 and NFR-007; the R1 pin constraint must be verified, and if the 48 envelope is insufficient the tier goes behind a cargo feature with the gap recorded — never a silent tree-sitter fork (C1).
  - Acceptance: fixture component instantiates, runs, is interrupted on deadline; a trapping guest is contained to its activation and reported as an activation error (FR-005 WASM half); feature-set finding recorded in the task report or `port/notes.md`.
  - _Depends: 16_
  - _Requirements: FR-014, FR-005, NFR-007, C9_

- [x] 33. Grant WASI capabilities strictly from the manifest, default-deny
  - What: the capability layer of design §8.2: `workspace.fs.read`/`write` → preopens scoped to workspace folders; `process.spawn` → host import enabled, routed through attributed spawn (task 21); `network` → `wasi:sockets` wired; `webview` → host webview import; anything undeclared is structurally absent and fails with the named `CapabilityDenied("<capability>")`, surfaced like a JS extension failure.
  - Why: FR-018 and FR-006; the sandbox boundary is wasmtime plus this wiring (NFR-007), with `// SAFETY:` facts at every glue crossing.
  - Acceptance: per-capability tests show grant and denial paths; a denial never traps the host or another guest and names the missing capability in the error surface.
  - _Depends: 32, 21_
  - _Requirements: FR-018, FR-006, NFR-007, C9_

- [x] 34. Prove the sandbox with the capability roundtrip fixture (SC-004, WASM half)
  - What: a fixture extension built to a WASI P2 component declaring only `workspace.fs.read`: activation reads a workspace file successfully; its undeclared spawn attempt is denied with `CapabilityDenied("process.spawn")` through the standard error surface while the host and other extensions keep running.
  - Why: SC-004's sandbox roundtrip and NFR-005's capability-denial test.
  - Acceptance: fixture test asserts all three outcomes (read ok, denial named, host alive) and fails if the capability layer is bypassed.
  - _Depends: 33_
  - _Requirements: SC-004, FR-018, NFR-005_

- [x] 35. Load trust-gated native `cdylib` extensions over the versioned C-ABI
  - What: `exthost_native`: hand-maintained `HostVTable` rendering of `vscode.wit`, loader for the `rscode_extension_v1` descriptor (`abi_version`, `build_id`, `activate`/`deactivate`), build lock refusing mismatched artifacts with `NativeBuildMismatch` (FR-025), and the D4 trust gate checked before `dlopen`: `trustedNativeExtensionPublishers` in `port/product.json` plus the `rscode.trustedNativeExtensions` per-id user setting (requires host restart); refusal is `NativeTierNotTrusted("<extension-id>")`; every load and refusal recorded in the Window log.
  - Why: FR-016/D2 with the D4-approved trust mechanism; build lock turns vtable drift into a loud refusal (R7); native guests are the documented FR-005/NFR-007 exception.
  - Acceptance: `port/tools/checks/cargo-test -p exthost_native` covers load, build-id refusal, publisher-allowlist grant, user-setting grant, and untrusted refusal — each with its Window-log line; clippy gate green.
  - _Depends: 16, 8_
  - _Requirements: FR-016, FR-025, FR-006, NFR-008, D4, C9_

- [x] 36. Prove the trust gate with a two-sided native fixture (SC-004, native half)
  - What: a first-party-style fixture compiled to a platform dynamic library: with the trust grant it activates and its calls reach the `vscode` API; without the grant it is refused with `NativeTierNotTrusted` and routing follows §9.2 (fall back to JS `main` when present, else activation error).
  - Why: SC-004's trusted-tier half and NFR-005's trust-gate test.
  - Acceptance: fixture test asserts grant-loads / no-grant-refuses / fallback-routes; the crash-exception documentation (FR-005) is stated in the SDK docs.
  - _Depends: 35_
  - _Requirements: SC-004, FR-016, NFR-005_

- [x] 37. Ship the author-facing SDK crate building one source to both tiers [P]
  - What: `rscode_sdk`: WIT bindings, `vscode` API client, and test helpers; compiles to `wasm32-wasip2` (component bindings) and to native (C-ABI descriptor export) from one source; `#![forbid(unsafe_code)]`; Apache-2.0; docs and an example that compiles. Publishing to any registry is out of scope.
  - Why: FR-020; one SDK source for both tiers is the D2 developer story and the P3 scaffolding scenario's base.
  - Acceptance: an example extension builds for both targets from one `cargo` invocation set; `bun port/tools/ci/check-licenses` covers the SDK; doc example compiles in CI.
  - _Depends: 16_
  - _Requirements: FR-020, NFR-006_

- [x] 38. Scaffold a working hybrid extension in one sitting (P3 scenario)
  - What: a scaffolding tool (in-repo, e.g. `port/tools/extensions/scaffold-rust-ext` or an SDK subcommand) generating a buildable hybrid extension: JS `main` plus `rscode` manifest section, minimal declared capabilities, one contributed command; the generated package builds and its WASM artifact activates in RSCode and runs the command.
  - Why: FR-020's scaffolding half and user scenario P3 — first Rust-native extension activating within one sitting.
  - Acceptance: from a clean directory: scaffold → build → install → activate → command runs, exercised as a test/script; the generated manifest declares exactly the capabilities the sample uses.
  - _Depends: 37, 34_
  - _Requirements: FR-020, SC-004_

- [x] 39. Route every manifest shape to the right runtime and artifact
  - What: implement design §9.2's routing table in `exthost_rt` using the scan data (task 8): Bun/Node → JS `main`; Rust without `rscode.native` → QuickJS; `tier = wasm` → component with capabilities; `tier = native` trusted → target-matched cdylib (store `targetPlatform` mechanics); untrusted/missing/incompatible artifacts → named error logged, fall back to JS `main` when present, else activation error.
  - Why: FR-019 and FR-023's dispatch contract; hybrid-on-Bun must fall back cleanly so one `.vsix` serves both editors.
  - Acceptance: a routing test matrix covers every table row, asserting chosen runtime/artifact and each named error path.
  - _Depends: 8, 22, 33, 35_
  - _Requirements: FR-019, FR-023, FR-006_

- [x] 40. Prove one hybrid `.vsix` serves both VS Code and RSCode (SC-005)
  - What: a fixture `.vsix` with a JS `main` and an `rscode` section pointing at an in-package `.wasm` component: installed in RSCode with the Rust host selected, the native artifact activates and exposes the same contributed command as the JS main; installed in Microsoft VS Code, the JS main activates as a plain extension (VS Code side may be a manual checklist item per NFR-005); install path untouched (`extension_management.rs` unchanged).
  - Why: SC-005 is the publisher scenario; unknown manifest fields keep the package a valid VS Code extension (D5).
  - Acceptance: automated RSCode-side install/activate test; a documented manual checklist for the VS Code side recorded with the fixture; both sides expose the same command.
  - _Depends: 39, 38_
  - _Requirements: SC-005, FR-019, NFR-005_

## W9 — Gates, measurement, ledger

- [ ] 41. Match or beat the Bun host's api-tests counts before calling it compatible
  - What: run `port/tools/extensions/api-tests` in Bun and Rust modes on the same build and checkout; record per-suite counts in `port/results/extensions/api-tests-rust.md`; the Rust host's passing/pending/failing must match or beat Bun's per suite.
  - Why: FR-027 / SC-002 is the compatibility gate that must pass before any default-flip discussion (SC-009).
  - Acceptance: the results file shows the comparison on one build; any count the Rust host loses is either fixed or a named, operator-visible gap — the gate fails otherwise.
  - _Depends: 23, 26, 10_
  - _Requirements: FR-027, SC-002_

- [ ] 42. Run the full `cfly.cfactory` smoke path, processes and all
  - What: sideload `cfly.cfactory` 3.35.0 unmodified on the Rust host: activation, chat webview render, postMessage both ways, prompt-to-diff roundtrip, Agent Manager, SCM input-box button, proposed APIs `browser` and `contribSourceControlInputBoxMenu` without CANNOT-use-API-proposal errors; then quit — and separately SIGKILL the app — and assert via the process table (d2-runtime-probes method) that zero `cfactory serve` processes remain within 15 seconds and none is reparented to PPID 1.
  - Why: SC-003 is the anchor-extension gate and the P6 evidence closed end to end.
  - Acceptance: smoke checklist recorded with results; the post-quit and post-SIGKILL process assertions pass on the Rust host (and are known-fail documentation for the Bun host's macOS gap until the flip).
  - _Depends: 41, 29_
  - _Requirements: SC-003, FR-027, FR-021_
  - _Platform: macOS-verifiable now_

- [x] 43. Drill the rollback path: Rust → Bun → Rust with no reinstall
  - What: scripted drill: select Bun by flag, env, and setting after running Rust; confirm the same extensions activate as today with no reinstall or data migration; confirm the packaged app still ships the Bun runtime and the Node control still works unchanged.
  - Why: SC-006 and FR-024 keep the migration reversible at every step.
  - Acceptance: drill script output recorded; packaged-app contents include both `bun` and `rscode-exthost` beside `rscode`.
  - _Depends: 7, 41_
  - _Requirements: SC-006, FR-024, FR-025_

- [ ] 44. Measure Bun vs Rust and enter the Rust host's budgets
  - What: on the Studio, same machine and hour, medians of five via `port/tools/perf/bench`: `code/didLoadExtensions` and host RSS/footprint at 90 s for Bun vs Rust, recorded with machine load in `port/results/project/benchmark.md`; new Rust-host budget rows in `port/budgets.json` (target: at or below the Bun baseline of 81 MiB footprint / ~135 MiB RSS, NFR-003); `bench-check.ts` green; any regressed number named with its reason.
  - Why: FR-028 and NFR-003; SC-007's measurement half. Exact default-flip gate numbers are the operator's call once these land.
  - Acceptance: benchmark rows for both runtimes exist with medians of five; `bun port/tools/perf/bench-check.ts` passes with the new rows.
  - _Depends: 41_
  - _Requirements: FR-028, NFR-003, SC-007_
  - _Platform: macOS Studio_

- [ ] 45. Benchmark a heavy-CPU extension and certify what QuickJS may serve
  - What: a fixture extension doing sustained in-host computation, benchmarked on Bun and on the no-JIT QuickJS host (wall time + host RSS, medians of five, machine load recorded); a `port/notes.md` decision entry names the workload, the numbers, and which extension classes the QuickJS runtime is certified for — and, if the regression exceeds the agreed threshold, the runtime-selection routing that sends those classes to the fallback until the gap closes.
  - Why: P2 scenario 8 and FR-028; this is the JIT-question gate (R2) that must be answered on numbers before SC-009.
  - Acceptance: the decision entry exists with both runtimes' numbers and the certification/routing conclusion; fixture retained for re-runs.
  - _Depends: 44_
  - _Requirements: FR-028, NFR-003, SC-007_

- [ ] 46. Land the ledger, decision, and documentation rows the port's rules demand
  - What: `port/notes.md` decision entry naming the Rust host as the port's largest deliberate difference — engine choice (D3 numbers), deferred builtins, N-API subset, trust mechanism (D4), per-OS reaping mechanism (D6), `prepareStackTrace` restoration, retired Bun traps (P4); ledger rows for the new units; `docs/extension-host.md` Rust-host section (wire parity claim, runtimes, N-API shim, native tier, reaping, selection); `docs/memory-safety.md` inventory rows for `exthost_rt` (supervision), `exthost_qjs`, `exthost_napi`, `exthost_wasm`, `exthost_native`; ARCHITECTURE.md's process model names `rscode-exthost`.
  - Why: FR-029, FR-030, C1, C9; per-OS reaping rows land as tasks 30/31 complete, with gaps recorded per NFR-004 until then.
  - Acceptance: `bun port/tools/ledger/ledger-check.ts`, `bun port/tools/ci/docs-check.ts`, and the clippy gate all pass; every new unsafe file appears in the inventory with its `// SAFETY:` basis.
  - _Depends: 44, 40, 29_
  - _Requirements: FR-029, FR-030, SC-008, NFR-001, C1_

- [ ] 47. Assemble the default-flip evidence package for the operator
  - What: a single report (in `port/results/exthost/`) assembling SC-001 through SC-007 evidence — probe report, api-tests comparison, anchor smoke, tier fixtures, rollback drill, benchmark numbers — for the operator's default-flip decision, which itself lands as a separate `port/notes.md` entry when approved.
  - Why: SC-009: Bun stays the shipped default until the operator approves the flip; this task produces the decision input, not the decision.
  - Acceptance: the report exists and each SC gate it cites links its artifact; Bun remains the default in `Runtime` selection until the operator's entry lands.
  - _Depends: 41, 42, 43, 44, 45, 46_
  - _Requirements: SC-009, FR-023_
  - _Optional_

---

## Traceability checklist

### Functional requirements

| Req | Tasks |
|---|---|
| FR-001 wire parity | 2, 3, 4 |
| FR-002 handshake parity | 5 |
| FR-003 activation/lifecycle | 12, 13, 15 |
| FR-004 ordering + UTF-16 | 4, 14 |
| FR-005 crash isolation | 12, 15, 32 (native exception documented in 35, 36) |
| FR-006 named capability gaps | 16, 20, 24, 26, 33, 35, 39 |
| FR-007 module systems | 18, 19 |
| FR-008 API tiers | 18, 22, 23 |
| FR-009 Node builtins v1 | 20, 21 |
| FR-010 N-API shim (D1) | 24, 25, 26 |
| FR-011 deferred builtins | 20 |
| FR-012 engine spike (D3) | 11, 17 |
| FR-013 no ESM gap | 19 |
| FR-014 component execution | 32 |
| FR-015 WIT API | 16 |
| FR-016 native cdylib tier (D2) | 35, 36 |
| FR-017 WIT versioning | 16 |
| FR-018 WASM capabilities | 33, 34 |
| FR-019 hybrid packaging | 8, 39, 40 |
| FR-020 SDK + scaffolding | 37, 38 |
| FR-021 guaranteed reaping | 21, 27, 28, 29, 30, 31, 42 |
| FR-022 lifecycle parity | 6 |
| FR-023 selection + dispatch | 7, 8, 39, 47 |
| FR-024 rollback | 7, 43 |
| FR-025 version lock | 7, 35, 43 |
| FR-026 harness adaptation | 9, 10 |
| FR-027 compatibility gate | 41, 42 |
| FR-028 performance | 44, 45 |
| FR-029 ledger/decisions | 11, 45, 46 |
| FR-030 documentation | 46 |

### Non-functional requirements

| Req | Tasks |
|---|---|
| NFR-001 unsafe containment | 1, 17, 24, 27, 28, 32, 33, 35, 46 |
| NFR-002 no telemetry/network | 5, 20, 21 |
| NFR-003 perf gates | 11, 44, 45 |
| NFR-004 platforms | 25, 30, 31 (plus Platform notes on 27–29, 42, 44) |
| NFR-005 test policy | 6, 26, 29, 30, 31, 34, 36, 40 |
| NFR-006 license | 1, 37 (gate: `check-licenses` in every dependency-adding task) |
| NFR-007 sandbox integrity | 32, 33 |
| NFR-008 observability parity | 7, 13, 26, 35 |

### Success criteria

| SC | Tasks |
|---|---|
| SC-001 protocol/handshake | 2, 4, 5, 9, 22 |
| SC-002 api-tests gate | 10, 22, 41 |
| SC-003 anchor extension | 29, 42 |
| SC-004 Rust-native roundtrip | 34, 36, 38 |
| SC-005 hybrid artifact | 40 |
| SC-006 staging/rollback | 7, 43 |
| SC-007 performance | 44, 45 |
| SC-008 repo hygiene | 46 |
| SC-009 default-flip gate | 47 (operator decision; Bun default until then) |
| SC-010 N-API gate | 24, 25, 26 |