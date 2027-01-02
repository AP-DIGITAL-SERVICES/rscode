//! QuickJS guest runtime: the engine embedder of design §3.2 — the D7-chosen binding (llrt by default,
//! rquickjs as the buildable fallback), one shared context for every JS extension (upstream's extension
//! host is one JS realm, §5.2), and the interrupt handle §5.4's cancellation drives. The CJS+ESM module
//! loader with `vscode` interception (tasks 18–19), the Node builtin tier (task 20), and the JS facade of
//! the ExtHost API (tasks 21–23) build on the `Engine` this crate exposes.
//!
//! **Unsafe policy (C9/NFR-001):** this crate is the workspace's designated engine-glue module and carries
//! no `unsafe` of its own — the QuickJS binding's unsafe lives in the vendored `llrt_core`/`rquickjs`/
//! `quickjs-ng` crates, whose maintenance signal the D3 spike weighed. Any glue block added here later
//! carries a `// SAFETY:` comment and a row in `docs/memory-safety.md`; the inventory row for this crate is
//! prepared in `port/notes.md` for task 46.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(feature = "engine-rquickjs", feature = "engine-llrt"))]
compile_error!("engine-rquickjs and engine-llrt are mutually exclusive spike builds (design §6.1)");

#[cfg(feature = "engine-llrt")]
mod builtins;
#[cfg(feature = "engine-llrt")]
mod guest_proposed_api;
#[cfg(feature = "engine-llrt")]
mod llrt_engine;
#[cfg(feature = "engine-llrt")]
mod loader;
pub mod native_load;
pub mod rpc;
#[cfg(feature = "engine-rquickjs")]
mod rquickjs_engine;
pub mod spawn;

pub use native_load::NativeLoad;
pub use rpc::GuestCall;

/// Tests create independent engines, while the production process deliberately owns one. The
/// process-wide RPC queues therefore need test-only exclusion; a plain `MutexGuard` cannot be used
/// because the interruption test moves its engine to a worker thread.
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::{Condvar, Mutex};

    static BUSY: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

    pub(crate) struct EngineGuard;

    impl Drop for EngineGuard {
        fn drop(&mut self) {
            *BUSY.0.lock().expect("engine test state locks") = false;
            BUSY.1.notify_one();
        }
    }

    pub(crate) fn lock() -> EngineGuard {
        let mut busy = BUSY.0.lock().expect("engine test state locks");
        while *busy {
            busy = BUSY.1.wait(busy).expect("engine test state waits");
        }
        *busy = true;
        EngineGuard
    }
}

/// The state of an in-flight extension-tests run (SC-002, rust-exthost task 41). The engine starts
/// the runner and reports `Settled` once the run's outcome lands, or `Pending` when the guest is
/// parked on facade→parent calls whose wire replies only the session can deliver — the session then
/// pumps the socket and calls `resume_extension_tests` until the run settles. Unconditional like
/// `GuestCall`: `exthost_rt`'s `GuestRuntime` names it in any build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestsRun {
    /// The run completed: 0 ok, 1 failures — the exit code the parent maps to its own.
    Settled(i32),
    /// The guest is parked; check the outgoing-call queue, pump the wire, and resume.
    Pending,
}

/// The native-addon loader seam (design §7, rust-exthost task 26): `exthost_rt` installs its
/// `exthost_napi::load_addon` closure here at engine construction. llrt-only — the rquickjs
/// fallback spike has no `.node` path, matching its `vscode` stub.
#[cfg(feature = "engine-llrt")]
pub use loader::set_native_loader;

/// The engine this build carries: llrt (the default, D7's winner) or the rquickjs fallback. Both expose
/// the same inherent surface — `new(host_version)`, `eval`, `activate_module`, `deactivate_module`,
/// `interrupt_handle`, and the §6.4 facade plumbing (`take_guest_calls`, `settle_guest_call`, `feed`,
/// `host_call`, `take_host_settlements`, task 22) — so `exthost_rt`'s `GuestRuntime` adapter compiles
/// unchanged against either. The fallback's facade plumbing is the honest no-op its `vscode` stub
/// implies.
#[cfg(feature = "engine-llrt")]
pub use llrt_engine::LlrtEngine as Engine;
#[cfg(feature = "engine-rquickjs")]
pub use rquickjs_engine::RquickjsEngine as Engine;

/// The `vscode.wit` contract version this runtime links against (design §8.1). Kept as a reference so the
/// version check (`vscode_wit::check_version`) and mismatch error travel with the runtime crate.
pub const VSCODE_WIT_VERSION: &str = vscode_wit::WIT_VERSION;

/// The cloneable, `Send`-safe handle to an engine's interrupt flag — §5.4's cancellation hook. Task 15's
/// cancellation registry drives it per pending guest-bound request id; `GuestRuntime::interrupt` and the
/// embedder's own tests drive it directly.
#[derive(Clone)]
pub struct InterruptHandle(Arc<AtomicBool>);

impl InterruptHandle {
    #[cfg(any(feature = "engine-llrt", feature = "engine-rquickjs"))]
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// Asks the engine to stop running JavaScript at its next interrupt check. QuickJS polls the flag from
    /// the interpreter loop, so a busy script dies without any cooperation from the script itself.
    pub fn interrupt(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Clears a spent flag. Every engine evaluation clears on entry, so a cancel that arrived aimed at
    /// already-finished work cannot kill the next activation's JavaScript.
    #[cfg(any(feature = "engine-llrt", feature = "engine-rquickjs"))]
    pub(crate) fn clear(&self) {
        self.0.store(false, Ordering::Relaxed);
    }

    /// What the engine's interrupt handler answers when QuickJS polls it.
    #[cfg(any(feature = "engine-llrt", feature = "engine-rquickjs"))]
    pub(crate) fn is_set(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[cfg(all(test, any(feature = "engine-llrt", feature = "engine-rquickjs")))]
mod tests {
    use super::Engine;

    /// The embedder evaluates JavaScript, and the one shared context keeps state between evals —
    /// upstream's one-realm semantics (design §5.2) that extensions rely on.
    #[test]
    fn evaluates_scripts_in_one_shared_context() {
        let engine = Engine::new("0.0.0-test");
        engine.eval("globalThis.__answer = 6 * 7;").unwrap();
        engine
            .eval("if (globalThis.__answer !== 42) throw new Error('eval lost state');")
            .unwrap();
    }

    /// A guest throw crosses the boundary as an error, never a crash, and the engine keeps serving
    /// afterwards (FR-005's JS half at embedder scale).
    #[test]
    fn throws_cross_the_boundary_and_the_engine_survives() {
        let engine = Engine::new("0.0.0-test");
        let error = engine
            .eval("throw new Error('boom from the guest');")
            .unwrap_err();
        assert!(
            error.to_string().contains("boom from the guest"),
            "the guest's own error text, got: {error:#}"
        );
        engine.eval("globalThis.__after_throw = 1;").unwrap();
    }

    /// §5.4's cancellation hook: a busy-looping script dies to the interrupt handle while another thread
    /// holds it, and a spent flag cannot kill the next eval.
    #[test]
    fn interrupts_a_looping_script() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let engine = Engine::new("0.0.0-test");
        let handle = engine.interrupt_handle();
        let done = Arc::new(AtomicBool::new(false));
        let finished = done.clone();
        let worker = std::thread::spawn(move || {
            let result = engine.eval("while (true) {}");
            finished.store(true, Ordering::Relaxed);
            (result, engine)
        });
        // Interrupt repeatedly until the loop dies: the first set may land before eval clears the flag on
        // entry, and a loaded machine may schedule the worker late. Five seconds is generous, not flaky.
        for _ in 0..200 {
            if done.load(Ordering::Relaxed) {
                break;
            }
            handle.interrupt();
            std::thread::sleep(Duration::from_millis(25));
        }
        let interrupted = done.load(Ordering::Relaxed);
        let (result, engine) = worker.join().expect("eval thread joins");
        assert!(interrupted, "the looping script never died to the interrupt");
        let error = result.unwrap_err();
        assert!(
            error.to_string().to_lowercase().contains("interrupt"),
            "the interrupt is named, got: {error:#}"
        );
        // The spent flag was cleared on entry, so the engine evaluates again immediately.
        engine.eval("globalThis.__after_interrupt = 1;").unwrap();
    }

    /// Activation loads a real CommonJS entry through the engine's loader and `deactivate` reaches the
    /// activated module's export by id — the embedder baseline tasks 18–19 deepen into §6.2's loader.
    #[test]
    fn activates_and_deactivates_a_cjs_entry() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = std::env::temp_dir().join(format!("qjs-embed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let entry = dir.join("entry.js");
        std::fs::write(
            &entry,
            "const vscode = require('vscode'); globalThis.__deactivated = 0; exports.activate = function (context) { if (!Array.isArray(context.subscriptions)) { throw new Error('context stub has no subscriptions'); } if (vscode.version !== '0.0.0-test') { throw new Error('vscode stub broke'); } }; exports.deactivate = function () { globalThis.__deactivated += 1; };",
        )
        .unwrap();
        engine.activate_module("acme.cjs", &entry, &entry.parent().unwrap(), &[]).unwrap();
        engine.deactivate_module("acme.cjs").unwrap();
        engine
            .eval("if (globalThis.__deactivated !== 1) throw new Error('deactivate never ran');")
            .unwrap();
        // An unknown id is a no-op, matching upstream's shutdown tolerance.
        engine.deactivate_module("acme.unknown").unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A missing entry is a named error, not a panic.
    #[test]
    fn missing_entry_is_an_error() {
        let mut engine = Engine::new("0.0.0-test");
        assert!(
            engine
                .activate_module(
                    "acme.missing",
                    std::path::Path::new("/nonexistent/embed/entry.js"),
                    std::path::Path::new("/nonexistent/embed"),
                    &[]
                )
                .is_err()
        );
    }

    /// `workspace.registerFileSystemProvider` round-trips: registering a provider through the real
    /// facade fires `$registerFileSystemProvider`, a main-thread `$stat` reaches the provider, and a
    /// provider error surfaces as the `{ name, message }` wire shape `Providers::remote` reads. This
    /// covers the host→provider direction the memfs api-tests exercise.
    #[test]
    fn file_system_provider_round_trips() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = std::env::temp_dir().join(format!("qjs-fs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let entry = dir.join("entry.js");
        std::fs::write(
            &entry,
            r#"const vscode = require('vscode');
exports.activate = function () {
    const provider = {
        onDidChangeFile: new vscode.EventEmitter().event,
        stat(uri) {
            if (uri.path === '/missing') { throw vscode.FileSystemError.FileNotFound(uri.toString()); }
            return { type: vscode.FileType.File, ctime: 1, mtime: 2, size: 3, permissions: 0 };
        },
        readDirectory() { return [['a.txt', vscode.FileType.File]]; },
        createDirectory() {}, readFile() { return new Uint8Array([104, 105]); }, writeFile() {},
        delete() {}, rename() {},
    };
    globalThis.__registered = vscode.workspace.registerFileSystemProvider('memfs', provider, { isCaseSensitive: true });
};"#,
        )
        .unwrap();
        engine.activate_module("acme.fs", &entry, &entry.parent().unwrap(), &[]).unwrap();

        // Registration forwarded `$registerFileSystemProvider` with the handle, scheme and capabilities
        // (FileReadWrite | PathCaseSensitive = 2 | 1<<10).
        let registered = engine.take_guest_calls().into_iter().any(|call| {
            if call.proxy != "MainThreadFileSystem" || call.method != "$registerFileSystemProvider" {
                return false;
            }
            let args: serde_json::Value = serde_json::from_str(&call.args).unwrap_or_default();
            args.get(1).and_then(|a| a.as_str()) == Some("memfs")
                && args.get(2).and_then(|a| a.as_u64()) == Some(2 | (1 << 10))
        });
        assert!(registered, "$registerFileSystemProvider was not forwarded");

        // A main-thread `$stat` for a present file resolves with the provider's stat object. The
        // provider returns synchronously, so the facade settles inside the eval (`settled:true`); an
        // async provider would instead park and settle through `take_host_settlements`.
        let stat = engine
            .host_call("ExtHostFileSystem", "$stat", r#"[1, {"$mid":1,"scheme":"memfs","authority":"","path":"/file.txt","query":""}]"#)
            .unwrap()
            .expect("facade serves $stat");
        let outcome: serde_json::Value = serde_json::from_str(&stat).expect("stat outcome is JSON");
        let value = if outcome["settled"] == true {
            assert_eq!(outcome["ok"], true, "stat failed: {stat}");
            outcome["value"].clone()
        } else {
            let (_, ok, payload) = engine
                .take_host_settlements()
                .into_iter()
                .next()
                .expect("stat settled");
            assert!(ok, "stat failed: {payload}");
            serde_json::from_str(&payload).unwrap()
        };
        assert_eq!((value["type"].as_u64(), value["size"].as_u64()), (Some(1), Some(3)), "stat body: {value}");

        // A missing file rejects with the wire error carrying the provider code (settled:true with
        // ok:false here because the provider throws synchronously). The name is upstream's
        // `markAsFileSystemProviderError`: `FileSystemProviderErrorCode.FileNotFound` is `EntryNotFound`,
        // so the wire name is `EntryNotFound (FileSystemError)`, not the API terminator `FileNotFound`.
        let err = engine
            .host_call("ExtHostFileSystem", "$stat", r#"[1, {"$mid":1,"scheme":"memfs","authority":"","path":"/missing","query":""}]"#)
            .unwrap()
            .expect("facade serves $stat");
        let outcome: serde_json::Value = serde_json::from_str(&err).expect("error outcome is JSON");
        let wire = if outcome["settled"] == true {
            assert_eq!(outcome["ok"], false, "a provider error rejects: {err}");
            outcome["value"].clone()
        } else {
            let (_, ok, payload) = engine
                .take_host_settlements()
                .into_iter()
                .next()
                .expect("error stat settled");
            assert!(!ok, "a provider error rejects: {payload}");
            serde_json::from_str(&payload).unwrap()
        };
        assert_eq!(wire["name"].as_str(), Some("EntryNotFound (FileSystemError)"), "wire error: {wire}");

        engine.deactivate_module("acme.fs").unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `workspace.registerTextDocumentContentProvider` forwards `$registerTextContentProvider` with a
    /// handle, and a main-thread `$provideTextDocumentContent` reaches the provider with a revived URI
    /// (the `UriComponents` object the parent sends, not a string) and answers with the provider's text.
    #[test]
    fn text_document_content_provider_round_trips() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = std::env::temp_dir().join(format!("qjs-content-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let entry = dir.join("entry.js");
        std::fs::write(
            &entry,
            r#"const vscode = require('vscode');
exports.activate = function () {
    globalThis.__reg = vscode.workspace.registerTextDocumentContentProvider('content', {
        provideTextDocumentContent(uri) { return 'text of ' + uri.path; },
    });
};"#,
        )
        .unwrap();
        engine.activate_module("acme.content", &entry, &entry.parent().unwrap(), &[]).unwrap();

        let registered = engine.take_guest_calls().into_iter().any(|call| {
            if call.proxy != "MainThreadDocumentContentProviders" || call.method != "$registerTextContentProvider" {
                return false;
            }
            let args: serde_json::Value = serde_json::from_str(&call.args).unwrap_or_default();
            args.get(0).and_then(|a| a.as_u64()) == Some(1)
                && args.get(1).and_then(|a| a.as_str()) == Some("content")
        });
        assert!(registered, "$registerTextContentProvider was not forwarded");

        let provided = engine
            .host_call("ExtHostDocumentContentProviders", "$provideTextDocumentContent", r#"[1, {"$mid":1,"scheme":"content","authority":"","path":"/doc","query":""}]"#)
            .unwrap()
            .expect("facade serves $provideTextDocumentContent");
        let outcome: serde_json::Value = serde_json::from_str(&provided).expect("outcome is JSON");
        let value = if outcome["settled"] == true {
            assert_eq!(outcome["ok"], true, "provide failed: {provided}");
            outcome["value"].clone()
        } else {
            let (_, ok, payload) = engine
                .take_host_settlements()
                .into_iter()
                .next()
                .expect("provide settled");
            assert!(ok, "provide failed: {payload}");
            serde_json::from_str(&payload).unwrap()
        };
        assert_eq!(value.as_str(), Some("text of /doc"), "provider body: {value}");

        engine.deactivate_module("acme.content").unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `ExtensionContext.withLock` (upstream `extHostExtensionLock`): `$acquireExtensionLock` carries a
    /// call id and the extension id, the task runs with a `CancellationToken`, and the lock is released
    /// through `$releaseExtensionLock` with the same call id. `environmentVariableCollection` pushes its
    /// diff through `$setEnvironmentVariableCollection` on every mutation.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn extension_context_lock_and_environment_variable_collection() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                "const ctx = globalThis.__rscodeMakeContext('acme.lock', '/tmp/acme.lock', {});\
                 globalThis.__locked = null;\
                 globalThis.__tokenSeen = false;\
                 ctx.withLock(function (token) { globalThis.__tokenSeen = token && typeof token.isCancellationRequested === 'boolean'; return 'ok'; })\
                    .then(function (v) { globalThis.__locked = v; }, function (e) { globalThis.__locked = 'err:' + e.message; });\
                 ctx.environmentVariableCollection.replace('RSC', '1');",
            )
            .unwrap();
        let calls = engine.take_guest_calls();
        let acquire = calls
            .iter()
            .find(|call| call.proxy == "MainThreadExtensionService" && call.method == "$acquireExtensionLock")
            .expect("$acquireExtensionLock is forwarded");
        let args: serde_json::Value = serde_json::from_str(&acquire.args).unwrap();
        assert!(args.get(0).and_then(|a| a.as_str()).is_some(), "acquire carries a call id: {}", acquire.args);
        assert_eq!(args.get(1).and_then(|a| a.as_str()), Some("acme.lock"));
        let call_id = args[0].clone();
        assert!(
            calls.iter().any(|call| call.proxy == "MainThreadTerminalService"
                && call.method == "$setEnvironmentVariableCollection"
                && call.args.contains("RSC")),
            "environmentVariableCollection pushes its diff"
        );
        engine.settle_guest_call(acquire.local_id, true, "null").unwrap();
        let released = engine
            .take_guest_calls()
            .into_iter()
            .find(|call| call.proxy == "MainThreadExtensionService" && call.method == "$releaseExtensionLock")
            .expect("$releaseExtensionLock is forwarded after the task");
        let released_args: serde_json::Value = serde_json::from_str(&released.args).unwrap();
        assert_eq!(released_args.get(0), Some(&call_id), "release carries the acquire call id");
        engine
            .eval("if (globalThis.__locked !== 'ok') throw new Error('withLock result: ' + globalThis.__locked); if (!globalThis.__tokenSeen) throw new Error('task saw no CancellationToken');")
            .unwrap();
    }

    /// ESM entries activate: a `.mjs` main with an ESM-only dependency resolves through llrt's loader,
    /// `import 'vscode'` lands the stub, exports are callable, and `deactivate` reaches the namespace —
    /// the FR-013 baseline that Bun's host cannot serve (P4 item 3).
    ///
    /// ESM is llrt-side (design §6.1/§6.2): the rquickjs fallback spike's prelude is CJS-only, so the ESM
    /// suite runs on the default engine only.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn activates_and_deactivates_an_esm_entry() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = std::env::temp_dir().join(format!("qjs-esm-{}", std::process::id()));
        let dep = dir.join("node_modules").join("esm-only-dep");
        std::fs::create_dir_all(&dep).unwrap();
        std::fs::write(
            dep.join("package.json"),
            r#"{"name":"esm-only-dep","version":"1.0.0","type":"module","main":"index.mjs","exports":{".":"./index.mjs"}}"#,
        )
        .unwrap();
        std::fs::write(dep.join("index.mjs"), "export const meaning = 42;").unwrap();
        let entry = dir.join("entry.mjs");
        std::fs::write(
            &entry,
            "import vscode from 'vscode'; import { meaning } from 'esm-only-dep'; export function activate(context) { if (!Array.isArray(context.subscriptions)) { throw new Error('context stub has no subscriptions'); } if (vscode.version !== '0.0.0-test') { throw new Error('vscode stub broke on import'); } if (meaning !== 42) { throw new Error('esm-only dep did not resolve'); } globalThis.__esm_activated = (globalThis.__esm_activated || 0) + 1; } export function deactivate() { globalThis.__esm_deactivated = (globalThis.__esm_deactivated || 0) + 1; }",
        )
        .unwrap();
        engine.activate_module("acme.esm", &entry, &entry.parent().unwrap(), &[]).unwrap();
        engine
            .eval("if (globalThis.__esm_activated !== 1) throw new Error('activate never ran');")
            .unwrap();
        engine.deactivate_module("acme.esm").unwrap();
        engine
            .eval(
                "if (globalThis.__esm_deactivated !== 1) throw new Error('deactivate never ran');",
            )
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A `"type": "module"` package with a `.js` main activates as ESM — the manifest rule decides, not
    /// the extension (Node's documented kind rules, §6.2). llrt-only: the fallback spike has no ESM path.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn activates_a_type_module_js_entry() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = std::env::temp_dir().join(format!("qjs-esmjs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"name":"acme-esmjs","version":"1.0.0","type":"module","main":"entry.js"}"#,
        )
        .unwrap();
        let entry = dir.join("entry.js");
        std::fs::write(
            &entry,
            "import { version } from 'vscode'; export function activate() { if (version !== '0.0.0-test') { throw new Error('named import broke'); } globalThis.__esmjs_activated = true; }",
        )
        .unwrap();
        engine.activate_module("acme.esmjs", &entry, &entry.parent().unwrap(), &[]).unwrap();
        engine
            .eval(
                "if (globalThis.__esmjs_activated !== true) throw new Error('activate never ran');",
            )
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Post-startup install (FR-013, the P4-item-3 trap test): the engine boots while the extension does
    /// not exist on disk, the extension is "installed" afterwards, and activation resolves it exactly as
    /// at startup — no restart, no stale resolver state. llrt-only: the fallback spike has no ESM path.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn activates_an_esm_extension_installed_after_startup() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = std::env::temp_dir().join(format!("qjs-esm-delta-{}", std::process::id()));
        let entry = dir.join("entry.mjs");
        // The engine is already running; nothing about it knows the extension is coming.
        engine.eval("globalThis.__pre_install = true;").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &entry,
            "export function activate() { globalThis.__delta_activated = (globalThis.__delta_activated || 0) + 1; }",
        )
        .unwrap();
        engine.activate_module("acme.delta", &entry, &entry.parent().unwrap(), &[]).unwrap();
        engine
            .eval("if (globalThis.__delta_activated !== 1) throw new Error('post-startup activate never ran');")
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Modify-reinstall: remove + re-add the same extension id at a bumped version (new on-disk path),
    /// and the new code executes — llrt's module cache is keyed by resolved URL, and the stashed
    /// namespace slot is overwritten on reactivation, so no stale code survives. llrt-only: the fallback
    /// spike has no ESM path.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn reactivation_after_reinstall_runs_the_new_code() {
        let mut engine = Engine::new("0.0.0-test");
        let root = std::env::temp_dir().join(format!("qjs-esm-reinstall-{}", std::process::id()));
        let v1 = root.join("acme.reinstall-1.0.0");
        let v2 = root.join("acme.reinstall-2.0.0");
        std::fs::create_dir_all(&v1).unwrap();
        std::fs::write(
            v1.join("entry.mjs"),
            "export function activate() { globalThis.__reinstall_versions = (globalThis.__reinstall_versions || '') + 'v1;'; }",
        )
        .unwrap();
        engine
            .activate_module("acme.reinstall", &v1.join("entry.mjs"), &v1.join("entry.mjs").parent().unwrap(), &[])
            .unwrap();
        // Simulate uninstall + reinstall at the new version: v1's directory disappears, v2 lands.
        std::fs::create_dir_all(&v2).unwrap();
        std::fs::write(
            v2.join("entry.mjs"),
            "export function activate() { globalThis.__reinstall_versions = (globalThis.__reinstall_versions || '') + 'v2;'; }",
        )
        .unwrap();
        std::fs::remove_dir_all(&v1).unwrap();
        engine
            .activate_module("acme.reinstall", &v2.join("entry.mjs"), &v2.join("entry.mjs").parent().unwrap(), &[])
            .unwrap();
        engine
            .eval("if (globalThis.__reinstall_versions !== 'v1;v2;') throw new Error('reinstall did not run new code: ' + globalThis.__reinstall_versions);")
            .unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// `module-sync` (P4 item 4, FR-007): a CommonJS entry synchronously `require()`s an ESM-only
    /// dependency — the `file-type` case — and llrt evaluates the await-less ESM graph inline, matching
    /// Node's documented `require(esm)` algorithm. The dependency resolves through its `package.json`
    /// `"main"` (llrt 0.8.1-beta's `exports`-field support is incomplete — the string form and the
    /// `require` conditional are named upstream gaps recorded in `port/notes.md`). llrt-only: the
    /// fallback spike's `require` shim compiles every file as CJS.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn cjs_entry_requires_an_esm_only_dep_synchronously() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = std::env::temp_dir().join(format!("qjs-cjs-esm-{}", std::process::id()));
        let dep = dir.join("node_modules").join("esm-only-tool");
        std::fs::create_dir_all(&dep).unwrap();
        std::fs::write(
            dep.join("package.json"),
            r#"{"name":"esm-only-tool","version":"1.0.0","type":"module","main":"main.mjs"}"#,
        )
        .unwrap();
        std::fs::write(
            dep.join("main.mjs"),
            "export default function tool() { return 'esm-result'; } export const named = 7;",
        )
        .unwrap();
        let entry = dir.join("entry.cjs");
        std::fs::write(
            &entry,
            "exports.activate = function () { const ns = require('esm-only-tool'); const tool = ns.default || ns; if (tool() !== 'esm-result') { throw new Error('require(esm) returned wrong value'); } globalThis.__cjs_esm_result = tool(); };",
        )
        .unwrap();
        engine.activate_module("acme.cjsesm", &entry, &entry.parent().unwrap(), &[]).unwrap();
        engine
            .eval("if (globalThis.__cjs_esm_result !== 'esm-result') throw new Error('require(esm) did not settle synchronously: ' + globalThis.__cjs_esm_result);")
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Task 22: the RPC bridge queues a facade→parent call and the Rust side settles it back into JS.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn rpc_round_trips_guest_call_settlement() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval("globalThis.__rpcResult = null; __rscodeRpc('MainThreadCommands', '$executeCommand', 'hello').then(v => globalThis.__rpcResult = v, e => globalThis.__rpcError = e.message);")
            .unwrap();
        // The guest-call queue is a process-global static (rpc.rs OUTGOING): sibling tests whose
        // guest code fires fire-and-forget registration RPCs (e.g. the webview-view provider
        // registration in loader tests) can land extra calls in the same drain window. Find this
        // test's own call rather than asserting on the drained vector's length.
        let calls = engine.take_guest_calls();
        let mine = calls
            .iter()
            .find(|call| call.proxy == "MainThreadCommands" && call.method == "$executeCommand" && call.args == "[\"hello\"]")
            .expect("this test's RPC call is in the drain");
        engine
            .settle_guest_call(mine.local_id, true, "42")
            .unwrap();
        engine
            .eval("if (globalThis.__rpcResult !== 42) throw new Error('RPC settlement mismatch: ' + globalThis.__rpcResult + ' / ' + globalThis.__rpcError);")
            .unwrap();
        assert!(
            engine.take_guest_calls().is_empty(),
            "drained guest-call queue stays drained"
        );
    }

    /// Task 22: a sync host-call handler serves the request inside the eval.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn host_call_sync_handler_returns_settled_json() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval("__rscodeRegisterHostHandler('MainThreadCommands', '$executeCommand', function (args) { return { command: args[0], ran: true }; });")
            .unwrap();
        let result = engine
            .host_call("MainThreadCommands", "$executeCommand", "[\"my.cmd\"]")
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(result.as_deref().unwrap()).unwrap();
        assert_eq!(parsed["settled"], serde_json::json!(true));
        assert_eq!(parsed["ok"], serde_json::json!(true));
        assert_eq!(parsed["value"]["command"], serde_json::json!("my.cmd"));
    }

    /// Task 22: a host-call handler that returns a real promise parks the request and queues a settlement.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn host_call_async_handler_queues_settlement_after_pump() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval("__rscodeRegisterHostHandler('MainThreadLanguages', '$provideHover', function (args) { return Promise.resolve({ contents: [args[0]] }); });")
            .unwrap();
        let result = engine
            .host_call("MainThreadLanguages", "$provideHover", "[\"hover-source\"]")
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(result.as_deref().unwrap()).unwrap();
        assert_eq!(parsed["settled"], serde_json::json!(false));
        let call_id = parsed["callId"].as_u64().unwrap() as u32;
        let settlements = engine.take_host_settlements();
        assert_eq!(settlements.len(), 1);
        assert_eq!(settlements[0].0, call_id);
        assert_eq!(settlements[0].1, true);
        serde_json::from_str::<serde_json::Value>(&settlements[0].2).unwrap();
    }

    /// Regression for port.anchor's module-scope `vscode.env.language` read: the facade's `env`
    /// namespace must be derived from the session init payload (upstream maps `appLanguage` →
    /// `env.language`, `appUriScheme` → `uriScheme`, telemetryInfo → the ids).
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn session_init_derives_env_namespace() {
        let engine = Engine::new("0.0.0-test");
        engine
            .feed(
                "session",
                "$init",
                r#"[{
                    "environment": {"appName": "rscode", "appRoot": "file:///app", "appLanguage": "pt-br", "appUriScheme": "rscode"},
                    "telemetryInfo": {"sessionId": "s1", "machineId": "m1"},
                    "remote": {"isRemote": false, "authority": null}
                }]"#,
            )
            .unwrap();
        engine
            .eval(
                "const env = require('vscode').env; \
                 if (env.language !== 'pt-br') throw new Error('env.language mismatch: ' + env.language); \
                 if (env.appName !== 'rscode') throw new Error('env.appName mismatch'); \
                 if (env.uriScheme !== 'rscode') throw new Error('env.uriScheme mismatch'); \
                 if (env.machineId !== 'm1' || env.sessionId !== 's1') throw new Error('env id mismatch'); \
                 if (env.remoteName !== undefined) throw new Error('env.remoteName should be undefined locally');"
            )
            .unwrap();
    }

    /// Task 22: feeds update the runtime stores the facade consumes.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn feed_updates_document_and_editor_stores() {
        let engine = Engine::new("0.0.0-test");
        engine
            .feed(
                "ExtHostDocumentsAndEditors",
                "$acceptDocumentsAndEditorsDelta",
                r#"[{
                    "addedDocuments": [{"uri": {"scheme": "file", "path": "/x.txt"}, "languageId": "plaintext", "versionId": 1, "lines": ["hi"], "eol": "\n", "isDirty": false}],
                    "addedEditors": [{"id": "ed1", "documentUri": {"scheme": "file", "path": "/x.txt"}, "selections": [{"startLineNumber": 1, "startColumn": 1, "endLineNumber": 1, "endColumn": 3}]}],
                    "newActiveEditor": "ed1"
                }]"#,
            )
            .unwrap();
        engine
            .eval(
                "const d = __rscodeState.documents.get('file:///x.txt'); \
                 const e = __rscodeState.editors.get('ed1'); \
                 if (!d || d.languageId !== 'plaintext' || d.lines[0] !== 'hi') throw new Error('document store mismatch'); \
                 if (!e || e.documentKey !== 'file:///x.txt' || e.selections.length !== 1) throw new Error('editor store mismatch'); \
                 if (__rscodeState.activeEditorId !== 'ed1') throw new Error('active editor mismatch');"
            )
            .unwrap();
    }

    /// `window.createQuickPick` (upstream `ExtHostQuickPick`): items cross as transfer DTOs, `show()`
    /// sends `$createOrUpdate({ visible: true, … })`, and the parent's `$onDidAccept` feed fires the
    /// session's `onDidAccept`.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn create_quick_pick_round_trips() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                "const vscode = require('vscode');\
                 const qp = vscode.window.createQuickPick();\
                 globalThis.__accepted = 0;\
                 qp.onDidAccept(() => { globalThis.__accepted++; });\
                 qp.items = [{ label: 'one' }, { label: 'two', description: 'd' }];\
                 qp.canSelectMany = true;\
                 qp.show();",
            )
            .unwrap();
        let calls = engine.take_guest_calls();
        let show = calls
            .iter()
            .find(|call| call.proxy == "MainThreadQuickOpen" && call.method == "$createOrUpdate" && call.args.contains("\"visible\":true"))
            .expect("show sends $createOrUpdate({visible:true})");
        assert!(show.args.contains("\"type\":\"quickPick\""), "show carries the type: {}", show.args);
        assert!(show.args.contains("\"label\":\"one\""), "items cross as DTOs: {}", show.args);
        assert!(show.args.contains("\"canSelectMany\":true"), "canSelectMany crosses: {}", show.args);
        let args: serde_json::Value = serde_json::from_str(&show.args).unwrap();
        let id = args[0]["id"].as_i64().expect("the session id");
        engine.feed("ExtHostQuickOpen", "$onDidAccept", &format!("[{id}]")).unwrap();
        engine
            .eval("if (globalThis.__accepted !== 1) throw new Error('onDidAccept did not fire: ' + globalThis.__accepted);")
            .unwrap();
    }
}
