//! The default engine (the D7 spike winner, design §6.1): AWS llrt's crates for the Node builtin layer,
//! embedded through `llrt_core`'s `Vm` — the same wiring the `llrt` binary uses (llrt_modules base +
//! console, its resolver and CommonJS loader), plus the host's `vscode` stub module registered through
//! llrt's own `ModuleBuilder`.
//!
//! The Vm is async; the engine drives it on a current-thread tokio runtime owned here, and activation runs
//! a synchronous `require()` of the extension entry so a rejection comes back as the eval error — never
//! through llrt's CLI error path, which would exit the host process. One Vm serves every extension of the
//! process (upstream's shared-context semantics, §5.2); the CJS+ESM loader work of §6.2 lands in tasks
//! 18–19 on top of this embedder.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::Context as _;
use llrt_core::vm::{Vm, VmOptions};
use llrt_core::{CatchResultExt, Module, Value};

use crate::InterruptHandle;

/// Node's module-kind rules, reduced to what the host needs at the entry: `.mjs` is always ESM; a `.js`
/// entry is ESM only when the nearest `package.json` declares `"type": "module"` (upstream's
/// `ExtensionDescriptionMain` carries the manifest main, so the extension root is the manifest's own
/// directory — no deeper walk is needed); everything else stays CommonJS.
fn is_esm_entry(path: &str) -> bool {
    let path = Path::new(path);
    match path.extension().and_then(|e| e.to_str()) {
        Some("mjs") => true,
        Some("js") => path
            .parent()
            .map(|dir| {
                std::fs::read_to_string(dir.join("package.json"))
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(str::to_owned))
                    .as_deref()
                    == Some("module")
            })
            .unwrap_or(false),
        _ => false,
    }
}
/// The facade runtime evaluated once at boot (design §6.4, task 22): transport + raw stores the
/// `vscode` facade module consumes at require time.
const VSCODE_RUNTIME_SOURCE: &str = include_str!("polyfills/vscode_runtime.js");

/// The llrt engine: one Vm (runtime + context) for every extension, matching upstream's shared-context
/// semantics and llrt's own embedding.
pub struct LlrtEngine {
    tokio: tokio::runtime::Runtime,
    vm: Vm,
    interrupted: InterruptHandle,
    #[cfg(test)]
    _test_guard: crate::test_support::EngineGuard,
}

impl LlrtEngine {
    pub fn new(host_version: &str) -> Self {
        #[cfg(test)]
        let test_guard = crate::test_support::lock();
        // llrt's Vm init installs a spawn error handler that prints and exits the process — a timer
        // callback throwing would kill the host (FR-005). The handler slot is a first-write-wins
        // OnceLock, so installing a non-exiting handler before the Vm exists neutralizes llrt's.
        llrt_core::libs::context::set_spawn_error_handler(|_ctx, error| {
            eprintln!("rscode exthost: uncaught async guest error (host kept alive): {error}");
        });
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime builds");
        let vm = tokio.block_on(async {
            let mut options = VmOptions::default();
            // The builtin tier v1 (design §6.3, FR-009): shims beside llrt's natives, named
            // UnsupportedBuiltin errors for the rest (FR-011).
            options.module_builder =
                crate::builtins::register(std::mem::take(&mut options.module_builder));
            // Task 18: intercept `vscode` at the resolver and serve the gated facade. Registered after the
            // builtin hooks so those still resolve deferred builtins and the `module` shim first.
            options.module_builder =
                std::mem::take(&mut options.module_builder).with_global(crate::loader::install);
            Vm::from_options(options).await.expect("llrt vm creates")
        });
        let interrupted = InterruptHandle::new();
        {
            let flag = interrupted.clone();
            let runtime = vm.runtime.clone();
            tokio.block_on(async move {
                runtime
                    .set_interrupt_handler(Some(Box::new(move || flag.is_set())))
                    .await;
            });
        }
        let engine = LlrtEngine {
            tokio,
            vm,
            interrupted,
            #[cfg(test)]
            _test_guard: test_guard,
        };
        let stamp = format!(
            "globalThis.__hostVersion = {}; globalThis.__nodeCompatVersion = {};",
            serde_json::to_string(host_version).expect("host version serializes"),
            serde_json::to_string(crate::builtins::NODE_COMPAT_VERSION)
                .expect("node compat version serializes"),
        );
        engine.eval(&stamp).expect("version stamp evaluates");
        // Augment llrt's native surfaces (util/fs/process/module) for the v1 tier and repair
        // `module.createRequire`; runs once so every later require sees the merged objects.
        engine
            .eval(crate::builtins::BOOTSTRAP_SOURCE)
            .expect("builtin bootstrap evaluates");
        // The facade's runtime half (design §6.4, task 22): RPC transport, host-call registry and the
        // feed stores. Boot-time so pre-start frames (configuration, the start delta's documents)
        // land in stores before any extension requires `vscode`.
        engine
            .eval(VSCODE_RUNTIME_SOURCE)
            .expect("vscode runtime evaluates");
        engine
    }

    /// The cloneable interrupt handle §5.4's cancellation drives (task 15 maps request ids to it).
    pub fn interrupt_handle(&self) -> InterruptHandle {
        self.interrupted.clone()
    }

    /// Evaluates `source` on the Vm, smuggling the extension's error out of llrt's CLI error path:
    /// `run_with` reports a failing closure through print + process exit, so the closure always answers Ok
    /// and the eval result crosses through the slot — an extension throw must surface as
    /// `$onExtensionActivationError`, never kill the host (FR-005). The interrupt flag clears on entry, so
    /// a cancel aimed at already-finished work cannot kill this eval.
    pub fn eval(&self, source: &str) -> anyhow::Result<()> {
        self.interrupted.clear();
        let slot: Arc<Mutex<Option<anyhow::Result<()>>>> = Arc::new(Mutex::new(None));
        let smuggled = slot.clone();
        let source = source.to_owned();
        self.tokio.block_on(self.vm.run_with(move |ctx| {
            let result = match ctx.eval::<Value, _>(source).catch(&ctx) {
                Ok(_) => Ok(()),
                Err(error) => Err(anyhow::anyhow!("{error}")),
            };
            // Drain the QuickJS job queue so dynamic-`import()` continuations (a CJS entry reaching an
            // ESM-only dependency, P4 item 4) settle inside this call instead of leaking into whatever
            // the host evaluates next. Purely microtask work, so it always terminates.
            while ctx.execute_pending_job() {}
            // A failed deferred-builtin require leaks its in-flight marker in llrt's RequireState;
            // drop it so the next require of the same name throws the named error again (FR-011).
            crate::builtins::sweep_deferred_require_progress(&ctx);
            *smuggled.lock().expect("result slot locks") = Some(result);
            Ok(())
        }));
        // Drive spawned async work — llrt's timers live on the runtime's spawn loop, which only
        // advances while the runtime is polled. The pump is bounded so a long-pending or repeating
        // timer (setInterval) cannot wedge the synchronous engine: whatever is due runs, the rest
        // fires on the next eval's pump.
        self.tokio.block_on(async {
            let _ =
                tokio::time::timeout(std::time::Duration::from_millis(50), self.vm.runtime.idle())
                    .await;
        });
        slot.lock()
            .expect("result slot locks")
            .take()
            .unwrap_or_else(|| Err(anyhow::anyhow!("llrt eval closure never ran")))
    }

    /// Loads the extension's entry — CommonJS or ESM — and calls its `activate` export with the host's
    /// context stub. An extension throw comes back as an error, never a crash (FR-005).
    ///
    /// The module kind is decided by Node's own rules: `.mjs` is always ESM, `.js` follows the nearest
    /// `package.json` `"type"` field, and everything else (`.cjs` included) stays CommonJS. CJS takes the
    /// synchronous `require()` path; ESM goes through `Module::import` — llrt's resolver+loader, which
    /// handles `node_modules` walks, `exports` conditions, circular refs, and `import 'vscode'` through
    /// the same stub — and the returned promise is driven to completion by draining the QuickJS job queue
    /// (`Promise::finish`), so a per-activation call settles without `runtime.idle()`. Resolution is
    /// data-driven from the files on disk at call time, so an extension installed after startup loads
    /// identically to one present at boot (FR-013). The module kind is stamped beside the stashed
    /// namespace so `deactivate_module` reads the right slot.
    ///
    /// `enabled_api_proposals` is the parent-resolved allowlist (`proposed_api::update`). Activation stamps
    /// it into the runtime's current-extension slot before the synchronous `require()`/`import` runs, so the
    /// `vscode` facade — which never sees the requiring file (llrt's resolve hook reports `eval_script`) —
    /// can gate proposed API for the extension that owns this activation (task 18).
    pub fn activate_module(
        &mut self,
        id: &str,
        main: &Path,
        location: &Path,
        enabled_api_proposals: &[String],
    ) -> anyhow::Result<()> {
        let path = main
            .canonicalize()
            .with_context(|| format!("extension entry {} does not exist", main.display()))?;
        let path = path.to_string_lossy().replace('\\', "/");
        // The extension root, `/`-separated and canonical when it exists: the activation context's
        // `extensionPath`/`extensionUri` and the manifest both come from here, not from the entry's own
        // directory (the entry may sit in `dist/`). A root that does not resolve keeps its given form.
        let dir = location
            .canonicalize()
            .unwrap_or_else(|_| location.to_path_buf())
            .to_string_lossy()
            .replace('\\', "/");
        self.stamp_current_extension(id, enabled_api_proposals)?;
        // The manifest at the root feeds the ExtensionContext's `extension.packageJSON` (task 22); a missing
        // or unparsable manifest degrades to an empty object, never an activation failure.
        let manifest = std::fs::read_to_string(location.join("package.json"))
            .ok()
            .and_then(|source| serde_json::from_str::<serde_json::Value>(&source).ok())
            .unwrap_or(serde_json::Value::Object(serde_json::Map::new()));
        if is_esm_entry(&path) {
            self.activate_esm(id, &path, &dir, &manifest)
        } else {
            self.activate_cjs(id, &path, &dir, &manifest)
        }
    }

    /// Stamps the runner's fallback slot to the extension under development: upstream's per-extension API
    /// factories mean the test runner's `vscode` calls carry the test extension's own allowlist, while this
    /// shared-context facade's current-activation slot is cleared after each activation.
    pub fn stamp_current_extension_for_tests(
        &self,
        id: &str,
        enabled_api_proposals: &[String],
    ) -> anyhow::Result<()> {
        let source = format!(
            "globalThis.__rscodeTestExtension = {{ id: {}, enabledApiProposals: {} }};",
            serde_json::to_string(id)?,
            serde_json::to_string(enabled_api_proposals)?,
        );
        self.eval(&source)
    }

    /// Sets the `__rscodeCurrentExtension` slot the `vscode` facade reads at call time (lazy per-extension
    /// gating, the probe-validated mechanism in `port/notes.md`). Both activation paths stamp it first so the
    /// facade's `checkProposedApiEnabled` always sees the activating extension's own allowlist.
    fn stamp_current_extension(
        &self,
        id: &str,
        enabled_api_proposals: &[String],
    ) -> anyhow::Result<()> {
        let source = format!(
            "globalThis.__rscodeCurrentExtension = {{ id: {}, enabledApiProposals: {} }};",
            serde_json::to_string(id)?,
            serde_json::to_string(enabled_api_proposals)?,
        );
        self.eval(&source)
    }

    /// CommonJS activation: llrt's `require` machinery loads the file (and binds its module-scoped
    /// require for relative imports), and an `activate` throw propagates through the eval directly. The
    /// returned promise of an async `activate` is ignored for now; the activation registry owns the real
    /// async activation semantics. `require()` of an ESM-only package resolves through llrt's
    /// `module-sync` behavior natively — llrt evaluates the ESM graph synchronously when it contains no
    /// top-level await, exactly Node's documented algorithm (the `file-type` case, P4 item 4).
    fn activate_cjs(
        &mut self,
        id: &str,
        path: &str,
        dir: &str,
        manifest: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let source = format!(
            "(function () {{ try {{ globalThis.__guest_modules = globalThis.__guest_modules || Object.create(null); const x = require({path}); if (!x || typeof x.activate !== 'function') {{ throw new Error('extension entry has no activate() export'); }} globalThis.__guest_modules[{id}] = x; x.activate(globalThis.__rscodeMakeContext({id}, {dir}, {manifest})); }} finally {{ globalThis.__rscodeLastExtension = globalThis.__rscodeCurrentExtension; globalThis.__rscodeCurrentExtension = undefined; }} }})()",
            path = serde_json::to_string(path)?,
            id = serde_json::to_string(id)?,
            dir = serde_json::to_string(dir)?,
            manifest = serde_json::to_string(manifest)?,
        );
        self.eval(&source)
    }

    /// ESM activation: `Module::import` runs llrt's ESM resolver/loader chain and returns a promise; the
    /// QuickJS job queue is drained inline so the promise settles inside this call — the synchronous
    /// activator never hands control to a background reactor. A module whose graph awaits top-level work
    /// that never becomes a job reports as the named TLA gap rather than hanging the host. The activated
    /// namespace is stashed by id (as `{esm: true, exports}`) so `deactivate_module` reaches its
    /// `deactivate` export; a same-id reactivation overwrites the slot, and llrt's module cache is keyed
    /// by resolved URL so a bumped version installing to a new path executes its new code.
    fn activate_esm(
        &mut self,
        id: &str,
        path: &str,
        dir: &str,
        manifest: &serde_json::Value,
    ) -> anyhow::Result<()> {
        self.interrupted.clear();
        let slot: Arc<Mutex<Option<anyhow::Result<()>>>> = Arc::new(Mutex::new(None));
        let smuggled = slot.clone();
        let path_owned = path.to_owned();
        let id_owned = id.to_owned();
        let dir_owned = dir.to_owned();
        let manifest_owned = manifest.to_string();
        self.tokio.block_on(self.vm.run_with(move |ctx| {
            let result = (|| {
                let promise = Module::import(&ctx, path_owned.as_bytes().to_vec())
                    .context("ESM import did not start")?;
                // `.catch` keeps the guest's own error text (a deferred builtin's named
                // UnsupportedBuiltin, a missing export, ...) — a bare rquickjs error Display would
                // flatten it to "Exception generated by QuickJS".
                let namespace: Value = promise.finish().catch(&ctx).map_err(|error| {
                    anyhow::anyhow!(
                        "ESM module graph failed to evaluate (a top-level await that never settles is the named TLA gap): {error}"
                    )
                })?;
                let has_activate = namespace
                    .as_object()
                    .map(|ns| {
                        ns.get::<_, Value>("activate")
                            .map(|f| f.is_function())
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !has_activate {
                    return Err(anyhow::anyhow!(
                        "extension entry has no activate() export"
                    ));
                }
                let stash = format!(
                    "(function () {{ try {{ globalThis.__guest_modules = globalThis.__guest_modules || Object.create(null); const ns = globalThis.__pending_esm_namespace; delete globalThis.__pending_esm_namespace; globalThis.__guest_modules[{id}] = {{ esm: true, exports: ns }}; ns.activate(globalThis.__rscodeMakeContext({id}, {dir}, {manifest})); }} finally {{ globalThis.__rscodeLastExtension = globalThis.__rscodeCurrentExtension; globalThis.__rscodeCurrentExtension = undefined; }} }})()",
                    id = serde_json::to_string(id_owned.as_str())
                        .map_err(|e| anyhow::anyhow!("{e}"))?,
                    dir = serde_json::to_string(dir_owned.as_str())
                        .map_err(|e| anyhow::anyhow!("{e}"))?,
                    manifest = manifest_owned,
                );
                ctx.globals().set("__pending_esm_namespace", namespace)?;
                match ctx.eval::<Value, _>(stash).catch(&ctx) {
                    Ok(_) => Ok(()),
                    Err(error) => Err(anyhow::anyhow!("{error}")),
                }
            })();
            *smuggled.lock().expect("result slot locks") = Some(result);
            Ok(())
        }));
        slot.lock()
            .expect("result slot locks")
            .take()
            .unwrap_or_else(|| Err(anyhow::anyhow!("llrt esm activation closure never ran")))
    }

    /// Drains the facade→parent calls queued since the last drain (design §6.4, task 22). The session
    /// issues each on its `Client` and settles the JS promise from the wire reply through
    /// `settle_guest_call`. Call after every guest eval; calls queued between drains never reorder
    /// against each other (C4's wire-order rule at the facade boundary).
    pub fn take_guest_calls(&self) -> Vec<crate::rpc::GuestCall> {
        crate::rpc::take_guest_calls()
    }

    /// Drains the async host→guest call outcomes the facade queued since the last drain. The session
    /// answers the wire requests it parked for them.
    pub fn take_host_settlements(&self) -> Vec<(u32, bool, String)> {
        crate::rpc::take_host_settlements()
    }

    /// Settles one facade→parent call from its wire reply: `payload` is the serialized reply value on
    /// the ok leg (the session's buffer envelope for a buffer reply), the serialized error on the
    /// error leg. A facade that never installed its settle hook (a build whose runtime failed to
    /// evaluate) drops the settlement — the pending promise leaks exactly as upstream's does when a
    /// reply arrives for an abandoned call.
    pub fn settle_guest_call(&self, local_id: u32, ok: bool, payload: &str) -> anyhow::Result<()> {
        let source = format!(
            "globalThis.__rscodeRpcSettle && globalThis.__rscodeRpcSettle({local_id}, {ok}, {payload})",
            payload = serde_json::to_string(payload)?,
        );
        self.eval(&source)
    }

    /// Feeds one host→guest frame into the facade's stores and listeners (task 22): configuration,
    /// document deltas, workspace data, the session init payload. Feeds are fire-and-forget at the
    /// wire level, so a guest-side feed error logs and never fails the session's dispatch (FR-005).
    pub fn feed(&self, target: &str, method: &str, args_json: &str) -> anyhow::Result<()> {
        let source = format!(
            "globalThis.__rscodeFeed && globalThis.__rscodeFeed({target}, {method}, {args})",
            target = serde_json::to_string(target)?,
            method = serde_json::to_string(method)?,
            args = serde_json::to_string(args_json)?,
        );
        self.eval(&source)
    }

    /// Runs one parent→facade request (`$executeContributedCommand`, `$provideHover`, ...). Answers
    /// `None` when the facade serves no handler for the proxy:method (the session falls through to
    /// its unknown-method error, so a facade gap is the honest wire shape); `Some` of the facade's
    /// JSON outcome otherwise — `{"settled":true,"ok":...,"value":...}` for a result known inside
    /// this eval, `{"settled":false,"callId":...}` when the facade's handler returned a real promise
    /// and the session must park the wire request until the settlement drains.
    pub fn host_call(
        &self,
        proxy: &str,
        method: &str,
        args_json: &str,
    ) -> anyhow::Result<Option<String>> {
        self.interrupted.clear();
        let slot: Arc<Mutex<Option<anyhow::Result<Option<String>>>>> = Arc::new(Mutex::new(None));
        let smuggled = slot.clone();
        let source = format!(
            "globalThis.__rscodeHostCall ? globalThis.__rscodeHostCall({proxy}, {method}, {args}) : undefined",
            proxy = serde_json::to_string(proxy)?,
            method = serde_json::to_string(method)?,
            args = serde_json::to_string(args_json)?,
        );
        self.tokio.block_on(self.vm.run_with(move |ctx| {
            // `Option<String>` converts undefined/null to None (no handler) and the facade's JSON
            // outcome string to Some; anything else is the facade's own error surfaced by catch.
            let result = match ctx.eval::<Option<String>, _>(source).catch(&ctx) {
                Ok(value) => Ok(value),
                Err(error) => Err(anyhow::anyhow!("{error}")),
            };
            while ctx.execute_pending_job() {}
            *smuggled.lock().expect("result slot locks") = Some(result);
            Ok(())
        }));
        // The same bounded pump `eval` runs: a handler that awaits only timer-driven work settles its
        // promise here, and its `__rscodeHostCallSettled` bridge call queues for the next drain.
        self.tokio.block_on(async {
            let _ =
                tokio::time::timeout(std::time::Duration::from_millis(50), self.vm.runtime.idle())
                    .await;
        });
        slot.lock()
            .expect("result slot locks")
            .take()
            .unwrap_or_else(|| Err(anyhow::anyhow!("llrt host-call closure never ran")))
    }

    /// Calls the activated module's `deactivate` export, once; an unknown id is a no-op, matching
    /// upstream's shutdown tolerance. ESM entries stash `{esm, exports}` beside the id, so the export is
    /// read off the namespace for them and off the CJS module object otherwise.
    pub fn deactivate_module(&mut self, id: &str) -> anyhow::Result<()> {
        let source = format!(
            "(function () {{ const slot = globalThis.__guest_modules && globalThis.__guest_modules[{id}]; const m = slot && slot.esm ? slot.exports : slot; if (m && typeof m.deactivate === 'function') m.deactivate(); }})()",
            id = serde_json::to_string(id)?,
        );
        self.eval(&source)
    }

    /// The guest half of `$extensionTestsExecute` (SC-002, task 41), start leg: kick the runner load
    /// on the tests path and drive the job queue until the run settles or parks on a facade→parent
    /// call. Parking is the common case — every `await vscode.*` a test makes suspends the run on a
    /// wire reply only the session can deliver — so the outcome travels through the
    /// `__rscodeTestsOutcome` global the session-visible `resume_extension_tests` polls after each
    /// pump. The load first requires `'vscode'`: the facade is an ES module evaluated lazily on its
    /// first require, and only that evaluation defines the `__rscodeRunExtensionTests` helper — in a
    /// fresh engine with no activation yet, the helper does not exist until something requires the
    /// facade. The runner itself loads inline in the same IIFE shape `activate_cjs` uses, so its own
    /// `require('vscode')` binds to the same facade instance and its relative imports (the compiled
    /// mocha tree under the tests folder) resolve exactly as an extension's would. The runner's own
    /// failure (missing module, no `run` export, a rejected `run`) lands in the slot as the error
    /// upstream's rethrow produces.
    pub fn start_extension_tests(&self, tests_path: &str) -> anyhow::Result<crate::TestsRun> {
        let source = format!(
            "globalThis.__rscodeTestsOutcome = null; \
             Promise.resolve() \
                 .then(function () {{ \
                     (function () {{ require('vscode'); }})(); \
                     var testRunner = (function () {{ return require({path}); }})(); \
                     return globalThis.__rscodeRunExtensionTests(testRunner, {path}); \
                 }}) \
                 .then(function (code) {{ globalThis.__rscodeTestsOutcome = {{ ok: true, code: code | 0 }}; }}, \
                       function (error) {{ globalThis.__rscodeTestsOutcome = {{ ok: false, message: String(error && error.message || error), stack: String(error && error.stack || '') }}; }}); \
             undefined",
            path = serde_json::to_string(tests_path)?,
        );
        self.run_tests_leg(&source)
    }

    /// The resume leg: the session has pumped the wire and settled the facade's parked calls; drain
    /// whatever continuations that unblocked and poll the outcome slot again. The bounded timer pump
    /// `host_call` runs covers tests awaiting `setTimeout`-driven work between wire round trips.
    pub fn resume_extension_tests(&self) -> anyhow::Result<crate::TestsRun> {
        self.run_tests_leg("undefined")
    }

    /// One tests leg: eval `source`, drain the QuickJS job queue, then read the outcome slot. A run
    /// parked on facade calls reports `Pending` with its calls queued for the session's drain; a run
    /// whose timer-driven work remains outstanding also reports `Pending`, and the session's periodic
    /// resume advances it.
    fn run_tests_leg(&self, source: &str) -> anyhow::Result<crate::TestsRun> {
        self.interrupted.clear();
        let slot: Arc<Mutex<Option<anyhow::Result<crate::TestsRun>>>> = Arc::new(Mutex::new(None));
        let smuggled = slot.clone();
        let source = source.to_owned();
        self.tokio.block_on(self.vm.run_with(move |ctx| {
            let result = (|| {
                ctx.eval::<(), _>(source)
                    .catch(&ctx)
                    .map_err(|error| anyhow::anyhow!("{error}"))?;
                Self::drain_tests_jobs(&ctx)
            })();
            *smuggled.lock().expect("result slot locks") = Some(result);
            Ok(())
        }));
        let run = slot
            .lock()
            .expect("result slot locks")
            .take()
            .unwrap_or_else(|| Err(anyhow::anyhow!("llrt extension-tests closure never ran")))?;
        match run {
            // Still parked: give timer-driven work the same bounded pump `host_call` gets, then
            // re-poll — a short `setTimeout` the tests awaited settles without another wire leg.
            crate::TestsRun::Pending => {
                self.tokio.block_on(async {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_millis(50),
                        self.vm.runtime.idle(),
                    )
                    .await;
                });
                let slot: Arc<Mutex<Option<anyhow::Result<crate::TestsRun>>>> =
                    Arc::new(Mutex::new(None));
                let smuggled = slot.clone();
                self.tokio.block_on(self.vm.run_with(move |ctx| {
                    let result = Self::drain_tests_jobs(&ctx);
                    *smuggled.lock().expect("result slot locks") = Some(result);
                    Ok(())
                }));
                slot.lock()
                    .expect("result slot locks")
                    .take()
                    .unwrap_or_else(|| {
                        Err(anyhow::anyhow!("llrt extension-tests closure never ran"))
                    })
            }
            settled => Ok(settled),
        }
    }

    /// Drain the job queue and read `__rscodeTestsOutcome`: `Settled` with the exit code, the
    /// runner's error as this leg's error, or `Pending` when the run is parked.
    fn drain_tests_jobs(ctx: &llrt_core::Ctx<'_>) -> anyhow::Result<crate::TestsRun> {
        while ctx.execute_pending_job() {}
        let outcome: Option<String> = ctx
            .eval(
                "globalThis.__rscodeTestsOutcome ? JSON.stringify(globalThis.__rscodeTestsOutcome) : undefined",
            )
            .catch(ctx)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let Some(outcome) = outcome else {
            return Ok(crate::TestsRun::Pending);
        };
        let outcome: serde_json::Value = serde_json::from_str(&outcome)?;
        if outcome["ok"].as_bool() == Some(true) {
            return Ok(crate::TestsRun::Settled(
                outcome["code"].as_i64().unwrap_or(1) as i32
            ));
        }
        let message = outcome["message"]
            .as_str()
            .unwrap_or("extension tests failed");
        let stack = outcome["stack"].as_str().unwrap_or_default();
        Err(anyhow::anyhow!(
            "{}{}",
            message,
            if stack.is_empty() || stack == message {
                String::new()
            } else {
                format!("\n{stack}")
            }
        ))
    }
}
