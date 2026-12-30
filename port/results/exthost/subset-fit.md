# Extension corpus subset-fit: does QuickJS fit the extensions we must run?

Written by `bun port/tools/extensions/subset-scan` (rust-exthost wave W3, corpus-evidence gate) on 2026-12-18, macOS arm64 (Apple Silicon), bun 1.4.5, upstream at the 1.151.0 tag. Machine-readable report: `port/results/exthost/subset-scan.json`. The scanner walks each extension's runtime JS graph from `package.json` `main` through local requires/imports and node_modules with Bun's parser (`Transpiler.scanImports`/`scan`), classifying every specifier as Node builtin / `vscode` / local / npm package and probing for dynamic patterns, N-API, engine features, and JIT-sensitive signals. No code was executed; this is static evidence.

## 1. Corpora scanned

| corpus | extensions | JS files parsed | JS parsed | source |
|---|---|---|---|---|
| builtin | 35 (27 with runtime code per the task-9 probe + 8 more with `main`: GitHub.copilot-chat, github-authentication, microsoft-authentication, tunnel-forwarding, vscode-api-tests, vscode-colorize-tests ×2, vscode-test-resolver) | 1,943 | 30.4 MB | `upstream/extensions` |
| api-tests | 1 (suites walked via extra entries `out/singlefolder-tests` + `out/workspace-tests`, mocha 10.8.2 graph included) | 165 | 1.2 MB | `upstream/extensions/vscode-api-tests` |
| anchor | 1 (`port.anchor` 3.35.0, installed copy) | 1 (bundled `dist/extension.js`) | 7.8 MB | `~/.rscode/extensions/port.anchor-3.35.0` |

No corpus was truncated. One file exceeded the 8 MB per-file cap: `GitHub.copilot-chat`'s 31.2 MB `dist/extension.js` — see gaps in §6.

## 2. Node builtin histogram (probe-27 built-ins)

Extensions using each builtin / total require sites. Full 35-extension histogram is in the JSON; the probe-27 set is the SC-002 gate population.

| builtin | extensions | sites | | builtin | extensions | sites |
|---|---|---|---|---|---|---|
| path | 18 | 94 | | http | 4 | 4 |
| fs | 15 | 46 | | net | 4 | 4 |
| os | 9 | 21 | | crypto | 4 | 5 |
| https | 9 | 10 | | stream | 3 | 6 |
| child_process | 9 | 13 | | fs/promises | 4 | 11 |
| util | 7 | 22 | | worker_threads | 1 | 1 |
| url | 6 | 8 | | vm | 0 | 0 |

Also seen at low frequency: events 4, module 4, assert 2, string_decoder 2, tls 2, zlib 2, querystring/stream(web)/timers/constants/process 1 each.

Call-outs against the design's known risk lines:

- **`worker_threads` (FR-011 deferred):** exactly one probe-27 extension requires it — `vscode.ipynb`, 1 site. FR-011's named-error stance costs one built-in.
- **`vm` (FR-011 deferred):** zero users anywhere in the corpus.
- **`fs`, `net`, `http(s)`, `child_process`, `crypto`:** all in the design §6.3 v1 tier and all heavily used (fs 15/46+11 sites, child_process 9/13, https 9/10, crypto 4/5). The v1 tier list is well-aimed; nothing outside it is broadly needed.
- **`Intl`:** one probe-27 extension probes `Intl.*` (`vscode.terminal-suggest`); the anchor does not. Low risk for a small-ICU QuickJS build.
- **Subpath builtins** (`fs/promises`, `stream/web`, `stream/promises`): real and must resolve in the module loader (4 extensions on `fs/promises`).
- **Beyond-v1 builtins actually required:** `tls` and `zlib` (2 extensions each, both language-server deps), `string_decoder` (1), `constants` (1). Small, implementable list — not a tier explosion.

## 3. Per-corpus fit verdict

Verdict legend: (a) clean ES subset — no builtins/N-API/dynamic patterns; (b) needs builtin tier v1 only; (c) needs deferred builtins, builtins beyond v1, or has unanalyzable dynamic patterns; (d) needs N-API.

| corpus | (a) clean | (b) builtin v1 | (c) deferred/beyond | (d) N-API |
|---|---|---|---|---|
| probe-27 built-ins | 6 | 15 | 5 | 1 |
| all 35 built-ins | 10 | 18 | 5 | 2 |
| api-tests harness | — | — | — | 1 |
| anchor port.anchor | — | — | — | 1 |

Probe-27 detail: (a) git-base, markdown-math, mermaid-markdown-features, pdf-preview, references-view, simple-browser. (b) 15 extensions incl. typescript-language-features, emmet, html/css-language-features, github. (c) ipynb (worker_threads), json-language-features (tls, zlib, fs/promises), npm (tls, zlib, fs/promises, constants), php-language-features (string_decoder), terminal-suggest (fs/promises). (d) **vscode.git** — requires `@vscode/fs-copyfile`'s `vscode_fs.node` (N-API). Of the 8 non-probe built-ins: microsoft-authentication ships `@azure/msal-node-runtime` `.node` binaries (d); copilot-chat scans clean but is truncated (§6).

**Correction (review batch, tool fixed 2026-12-28):** the table and the verdicts above are the 2026-12-18 baseline. The scanner was corrected to (1) resolve a directory import through the directory's own `package.json` `main`/"."-export before the index fallback, (2) resolve a package subpath (`dep/client`) through the package's `exports` before treating it as a physical path, (3) check unanalyzable dynamic patterns *before* the builtin-only verdict (a file using `require('fs')` and `require(variable)` is no longer `b`), and (4) refuse a `a`/`b` verdict for a scan that skipped a file or hit the file cap. Consequence: `GitHub.copilot-chat` was `(a)` despite its skipped 31 MB bundle and now reports `(c)`, and the deeper resolver plus dynamic precedence move several `(b)` rows to `(c)`. The tables are not re-scanned here because the anchor corpus (`~/.rscode/extensions/port.anchor-3.35.0`) is absent on this machine; re-running `bun port/tools/extensions/subset-scan` with it present refreshes `subset-scan.json`.

**Anchor `port.anchor` 3.35.0 (SC-003 gate, highest weight):** verdict (d) — it ships `onnxruntime-node`'s `onnxruntime_binding.node` under `bin/onnx-native/` (plus a `libsqlite3.dylib` and a `sqlite-vector` binary in `bin/`). Its 7.8 MB bundled main needs 19 builtin families — path 46, fs 25+12, os 11, crypto 10, stream 6, process 5, util 5, http 4, url 4, child_process 4, events 3, buffer 2, tty 2, zlib, https, net, tls, stream/promises, diagnostics_channel — all inside or adjacent to the v1 tier except tls and diagnostics_channel. Engine features used: Proxy, Reflect, BigInt, async generators, WebAssembly. Dynamic patterns: 2 `eval` sites, 0 non-literal requires, 0 `new Function`, 0 `require.resolve`. JIT signals: 27 JSON.parse / 73 JSON.stringify / 52 `new RegExp` sites — modest; the heavy compute is offloaded to 37 tree-sitter `.wasm` grammars and the onnx native binding, not to JIT'd JS. Unresolved optional npm deps: `bufferutil`, `utf-8-validate` (ws fast-path optionals; the ws fallback is pure JS).

**api-tests harness (SC-002 gate):** verdict (d) as-scanned — the reference-folder suite runs under upstream's mocha, which pulls chokidar → fsevents → `fsevents.node`. The suites' own code is modest (path/fs/util/events/assert/tty/os/url/stream). The tests exercise the *shape* of Node semantics more than raw coverage: 7 non-literal requires, 8 `eval` sites, 2 `new Function`, 2 `require.resolve` (mocha/sinon loader machinery).

## 4. Four-way fork analysis (weighted anchor > built-ins > api-tests)

| option | evidence for | evidence against |
|---|---|---|
| **1. QuickJS as planned (FR-012)** | The plan's own architecture already absorbs every gap this scan found: D1 ships the N-API shim in v1 (covers git's fs-copyfile, anchor's onnxruntime, msal), §6.3's v1 tier covers 15/27 built-ins + all of the anchor's core needs, FR-011's named error covers ipynb's lone worker_threads. Beyond-v1 needs are tiny: tls, zlib, string_decoder, constants, fs/promises. Engine-feature needs (Proxy/Reflect/BigInt/async-gen/WASM) are standard QuickJS. No `vm` user exists. | Anchor verdict is (d): if the N-API shim (D1/W6) slips, SC-003 fails outright — the fork risk concentrates in one deliverable. tls/zlib/diagnostics_channel land on the beyond-v1 list until implemented. 31 MB copilot-chat bundle unscanned (gap). |
| **2. QuickJS-NG as the C library under rquickjs** | Same API surface; better maintained than bellard-quickjs; this is already the D3 S1 configuration, so the corpus evidence adds no blocker. | NG's deltas (bigger ICU/Unicode, more recent ES) don't change any verdict above; choice between NG and bellard remains the D3 measurement question, not a corpus question. |
| **3. Pivot to V8 (D5 fallback)** | Would make tls/zlib/fsevents/onnxruntime/worker_threads non-issues; kills the beyond-v1 list entirely; JIT erases the JSON/regex latency questions. | Evidence doesn't justify the cost: zero `vm` users, one worker_threads user, no JIT-heavy JS anywhere (anchor's hot paths are already wasm/native), and the pivot forfeits the design's size/RSS goals (P11: 84.6 MB Bun replacement budget) plus weeks of completed wire work. No measured failure exists to trigger D5. |
| **4. Renegotiate SC-002** | Only needed if option 1's residual list were large. It is not: the full residual is tls+zlib+string_decoder+constants+subpath-builtins+one worker_threads extension. | Renegotiating now would be evidence-free capitulation; keep SC-002 as-is and revisit only if W5 shows the residual list costs more than the FR-011 error path. |

## 5. Recommendation (human call, evidence in hand)

**Recommend option 1 — proceed with QuickJS as planned, binding question deferred to the D3 spike as written.** The corpus contains no engine-killer: no `vm`, one `worker_threads`, no JIT-hungry JS (anchor compute is wasm/native), and every N-API need was already scoped into D1 v1. The anchor's (d) verdict is a schedule dependency (SC-003 needs the W6 N-API shim, not just W5), not a fork.

Flip conditions that should reopen this fork:

1. W6 N-API shim fails to load `vscode_fs.node` or `onnxruntime_binding.node` with correct results (SC-010) → anchor and git both fail → re-open option 3.
2. api-tests on the Rust host fails dominantly on builtin *semantics* (tls/zlib/fs-promises behavior), not on missing API surface → the beyond-v1 list is bigger in practice than in this static count.
3. The D3 spike (task 11's engine measurement) shows activation latency or RSS beyond the decision-rule margins on the real corpus → engine loses per the rule.
4. copilot-chat's unscanned 31 MB bundle is later found to need `vm` or heavy worker_threads.

**Binding short-list evidence for the D3 spike:**

- **rquickjs over quickjs-ng (S1):** corpus needs nothing beyond standard ES2020+ + Proxy/Reflect/BigInt/async-gen/WASM-compile; hand-built builtins must cover the §6.3 list plus tls/zlib/subpaths. Builtin-coverage effort is the known cost — exactly what the D3 decision rule weights.
- **llrt crates (S2):** llrt's existing builtin layer (fs/path/os/crypto/http via fetch, child_process, process, buffer, util) maps well onto this histogram; llrt lacks `tls`, `zlib` parity depth, `worker_threads`, and `vm` — same residual as S1, so the corpus does not separate them; D3's measurements (RSS, startup, api-tests counts) remain the decider.
- **bellard quickjs vs quickjs-ng under rquickjs:** corpus-neutral; pick via D3 build/perf numbers.

## 6. Environmental gaps and caveats

- **`GitHub.copilot-chat` unscanned beyond inventory:** its `dist/extension.js` is 31.2 MB, over the scanner's 8 MB per-file cap. It is outside the probe-27 gate set and the port's AI-removal decision already ships it inert (notes "Copilot Chat"), so the gate does not depend on it; the cap is recorded here rather than silently raising it. Its shipped `.node` file (`@parcel/watcher`) and 37-file wasm inventory are recorded in the JSON.
- **Reference checkout absent:** `~/Developer/vscode-ref-1.151.0` does not exist on this machine (the api-tests tool's `REF` default). The api-tests corpus above is the in-repo `upstream/extensions/vscode-api-tests` copy at 1.151.0 (same suite sources), but the reference run's own machine (the Studio) was not used. Numbers here are static-analysis only; no suite was executed.
- **Anchor is the installed copy, not a `.vsix`:** scanned at `~/.rscode/extensions/port.anchor-3.35.0`; byte-identical layout to the marketplace `.vsix` contents.
- **Static analysis:** non-literal requires (7 in api-tests harness, 0 in anchor, low elsewhere) are counted but their targets can't be resolved; the (c-dynamic) verdict exists for that reason. Regex probes (eval/new Function/JSON/RegExp/features) can over-count in comments/strings; parser-verified specifiers cannot.
- **sqlite probe artifact:** `node:sqlite` appears in low single-digit sites from packages probing `process.features` guards; Bun's own `builtinModules` lists it. None of the gate extensions depend on it.
