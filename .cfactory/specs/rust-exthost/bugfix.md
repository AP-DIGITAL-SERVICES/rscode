# Task 41 landed — park-and-resume extension tests (rust-exthost task 41, code half)

The session-side `$extensionTestsExecute` support is complete and green; the api-tests Bun-vs-Rust comparison this task exists for is environment-blocked.

## What landed

- **Park-and-resume engine flow (SC-002):** `GuestRuntime::start_extension_tests` runs the runner until `__rscodeTestsOutcome` settles or the guest parks on facade→parent calls; `Session::drive_tests_run` then pumps inbound frames with the 50 ms timer-work tick and calls `resume_extension_tests` until settled. A session-ending frame mid-run consumes the outcome without a reply — upstream dies with the request in flight the same way.
- **Facade-helper restructure:** `__rscodeRunExtensionTests(testRunner, testsPath)` — the facade is an ES module with no `require`, so the engine eval loads the runner inline (same IIFE shape as `activate_cjs`) and passes the module in; the eval requires `'vscode'` first because the facade materializes lazily on its first require.
- **Outcome slot:** runner failures record `error.message` (rquickjs surfaces only the stack through its Rust `Error`).
- **Session-test fixes:** `Session::new` installs `NullGuest` — engine-requiring tests must `set_guest(crate::guest::engine())`; and a test must send `MESSAGE_TERMINATE` before joining (`Io::over` clones the writer, so drop never raises EOF).

## Gates

- `port/tools/checks/cargo-test -p exthost_rt -p exthost_qjs` green — lib suite 88, including C8: green runner → reply 0, red runner → 1, module without `run` → upstream's named "does not point to a valid extension test runner" reply error (no hang, no unknown-method).
- `cargo gc clippy -p exthost_rt -p exthost_qjs --all-targets --locked -- -D warnings` clean.
- `bun port/tools/ci/docs-check.ts` green.
- `port/notes.md` decision entry landed (park-and-resume design, facade-helper shape, lazy materialization, outcome slot, test traps, open half).

## Blocked

- **Task 41 acceptance (api-tests comparison):** needs the Studio (`port/tools/infra/studio` currently fails git access-rights) and the `~/Developer/vscode-ref-1.151.0` checkout (absent locally). `port/results/extensions/api-tests-rust.md` stays stale pre-W5 until that run.
- **Tasks 42–47:** cfly.cfactory smoke (needs built app + GUI lane), rollback drill (packaged app with both runtimes), Bun-vs-Rust measurement + budgets (explicitly "on the Studio"), heavy-CPU certification (depends 44), W9 ledger/docs rows (would falsify the ledger without 42/43/44 evidence), default-flip package (depends all).
- **Tasks 30–31:** Linux `setpriv --pdeathsig` / Windows job object — platform-blocked per NFR-004.

Bun remains the shipped default; no default-flip inputs exist yet.
