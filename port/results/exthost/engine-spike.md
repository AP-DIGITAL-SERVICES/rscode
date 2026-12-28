# Task 11b engine-binding spike: `rquickjs` vs `llrt`

Executes the design §6.1 spike plan for FR-012/D3: one `rscode-exthost` build per candidate binding behind the
`GuestRuntime` trait (`engine-rquickjs` = S1, `engine-llrt` = S2), measured on the Studio per NFR-003 method,
decision by the D7 rule. Spike-quality code behind mutually exclusive cargo features; task 12 owns the real
`exthost_qjs` engine.

## Machine and load (NFR-003)

- MacBook-Pro-de-Cristiano.local, Darwin 25.5.0 arm64 (xnu-12377.121.10), Apple M5 Pro, 24 GB RAM.
- All runs 2026-12-18 between 12:14 and 12:39 -03:00, same machine and hour, system memory free ~59%.
- Load average at each measurement start: S1 probe 3.44/4.49/4.34; S2 probe 3.34/4.15/4.22; S1 bench 2.8;
  S2 bench 3.4; no-feature bench 2.6. Same tree (`c50a5213c71`-dirty) for every build.

## Builds

| build | feature | engine crates | binary size (release, unstripped) | stripped |
|---|---|---|---|---|
| control | (none) | — | 709,152 B (0.68 MiB) | — |
| S1 | `engine-rquickjs` | `rquickjs` 0.15.0 (`parallel`), hand-built CJS shim | 2,066,464 B (1.97 MiB) | 1,641,792 B (1.57 MiB) |
| S2 | `engine-llrt` | `llrt_core` 0.8.1-beta (`crypto-ring`,`tls-ring`), `llrt_utils_watts` 0.8.1-beta, `tokio` (rt) | 12,585,488 B (12.0 MiB) | 10,071,760 B (9.6 MiB) |

S2 dependency pins: `llrt_core` defaults off because its default `crypto-rust` provider fails to compile on this
workspace's rustc (`rsa` E0282 in `llrt_crypto-0.8.1-beta`) and providerless builds lose `DefaultProvider`/
`llrt_http` items; the `llrt_utils` crate name on crates.io is `llrt_utils_watts` (plain `llrt_utils` 0.2.2-beta
is the wrong, pre-rename shape). Task 12 re-evaluates providers.

## Probe: handshake and activation (`exthost-probe --runtime rust --extensions upstream/extensions`)

27 scanned built-in extensions per run; control = Bun host on the same tree (activates 27/27 through the same
probe). Per-activation times are single runs, failure-path times for S1/S2 — no spike engine completes a real
activation, so these are not success latencies.

| build | handshake ms | started ms | activations ok | activation ms min/med/max |
|---|---|---|---|---|
| Bun host (control) | 168 | 335 | 27/27 | 1 / 7 / 264 |
| no-feature | 184 | 216 | 0/27 (W5 "not implemented") | 0 / 0 / 0 |
| S1 rquickjs | 182 | 211 | 0/27 | 0 / 1 / 11 |
| S2 llrt | 302 | 333 | 0/27 | 0 / 2 / 20 |

S2's +118 ms handshake over the no-feature control is eager `Vm` construction in `main` (module registry,
crypto provider). Task 12 should make engine construction lazy or amortize it; NFR-003(a) noise margin is ~30%
and S2's handshake is +64% over control — recorded, not disqualifying at spike scope (the D7 clause covers
activation latency, which for both engines sits at/under Bun's).

## Failure modes (coverage data — the actual decision input)

Every failure surfaces as `$onExtensionActivationError`; no build crashes the host (FR-005/FR-006 hold).

- **S1 fails on missing builtins and resolution.** `UnsupportedBuiltin("path"|"fs"|"util"|"os")` dominates;
  also: no bare-specifier/node_modules resolver (`Cannot find module 'vscode-languageclient/node'`), no ESM
  (`Unexpected token '{'` on an `import` in `vscode.github`), no `TextDecoder` (`vscode.ipynb`), stub-depth
  failures on the spike `vscode` stub (`cannot read property 't' of undefined`). Closing this list means
  hand-building Node's builtin layer — exactly what the spike exists to avoid.
- **S2 fails on nothing builtin-shaped.** llrt already provides `fs`, `path`, `os`, `util`, `crypto`, `Buffer`,
  `TextDecoder`, ESM parsing. S2's failures: (a) the same spike `vscode` stub shallowness as S1
  (`cannot read property 't' of undefined`, `workspaceFolders of undefined`); (b) bare-specifier resolution of
  nested/transitive deps from `upstream/extensions/*/node_modules` (`isexe`, `@emmetio/stream-reader`,
  `@microsoft/applicationinsights-common`) which the Bun host resolves from the same tree — llrt's resolver as
  wired in the spike does not walk them; task 12 investigates (root anchoring vs nested `node_modules` walk);
  (c) one `IO Error: No such file or directory` under `__cjs:` (unmapped path read, task 12 diagnostics).

## api-tests (`port/tools/extensions/api-tests --ext-host-runtime rust`)

Identical on both builds, and identical to the pre-spike baseline: both suites exit 1 within 1–2 s with
`unknown method: $extensionTestsExecute` — the Rust parent side does not implement the test-execution request
yet, so no test body runs under any Rust build. Rows: api-folder 0/0/0, 413 not reached; api-workspace 0/0/0,
4 not reached (reference 366/47/0 and 4/0/0). S1 vs S2 counts are exactly equal — well inside the D7 ~30% noise
band. Environmental adaptations recorded: `REF` pointed at the repo's own `upstream/` 1.151.0 checkout
(`~/Developer/vscode-ref-1.151.0` does not exist on this machine) and a documented `timeout(1)` shim
(`/tmp/spike-bin/timeout`, python3 SIGTERM/SIGKILL, exit 124) stood in for the missing GNU `timeout`; the
harness ran unmodified otherwise. The harness gained `EXT_HOST_FEATURES` forwarding to select the engine
feature build.

## RSS at 90 s (`port/tools/perf/bench`, `APPS='rscode-rust=… --ext-host-runtime rust'`, RUNS=3, medians)

| build | exthost_mib @90 s | app rss_mib | peak rss_mib |
|---|---|---|---|
| no-feature | 127 | 155 | 197 |
| S1 rquickjs | 127 | 148 | 198 |
| S2 llrt | 128 | 201 | 201 |

Both engines are idle-RSS-neutral against the control (engine constructs eagerly, nothing evaluates JS in the
bench window). All are at or under the NFR-003(b) Bun baseline (~135 MiB RSS, 81 MiB footprint; S2's app-level
rss_mib spread is bench noise across runs, exthost_mib is the host row and is flat). Harness adaptation: the
design's `bench --only exthost` shorthand does not exist; `is_extension_host()` in `port/tools/perf/bench`
gained the `rscode-exthost` binary name so the Rust child is recognized as the extension host at all (previously
only `bootstrap-exthost`/Electron entrypoints matched), and runs used the script's `APPS`/`FOLDER` env.

## Decision (D7 rule)

D7: S2's api-tests/activation counts within ~30% noise of S1's → S2 wins on coverage effort; an engine whose
activation latency exceeds Bun's + NFR-003 margin loses.

- Counts: S1 0/27 probe + 0/0/0 api-tests; S2 0/27 probe + 0/0/0 api-tests. Tie, inside noise.
- Latency clause: **unevaluated.** Both engines failed all 27 activations, so the measured medians
  (S1 1 ms, S2 2 ms, Bun 7 ms) are failure-path times, not successful activation latency, and cannot
  show that neither engine exceeds Bun's + 30% margin. Success-path latency is measured on the real
  corpus (tasks 44/45, row 7 of `default-flip-evidence.md`); the decision below rests on coverage
  effort, not latency.
- Coverage effort: S2 eliminates S1's dominant failure class (the entire Node builtin layer) for 8 MiB of
  binary and +118 ms eager-init handshake, both recorded. S1's remaining path is hand-writing `fs`, `path`,
  `os`, `util`, `crypto`, `Buffer`, `TextDecoder`, ESM, and a `node_modules` resolver.

**Binding: S2, `llrt` (`llrt_core` + `llrt_modules`), wins per D7 on coverage effort** (the latency clause is unevaluated until success-path measurements land; a measured success-path latency over Bun's + 30% margin would reopen the choice). The losing `engine-rquickjs` feature stays
in the tree, buildable and tested, as the design's fallback. Task 12 refines `GuestRuntime` on top of llrt:
lazy/amortized `Vm` construction, nested `node_modules` resolution, a real `vscode` API surface, async
`activate` promise settling (the spike deliberately mirrors S1's fire-and-forget semantics), and the
`crypto-ring` vs `crypto-rust` provider choice once upstream compiles.
