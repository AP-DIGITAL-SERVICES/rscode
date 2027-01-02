//! The guest engine surface of design §5.2 (task 12): one `GuestRuntime` trait between the session's
//! activation orchestration and whichever JS engine runs extension code. The trait speaks in extension
//! descriptions, not file paths — the spike's `activate_extension(&Path)` belonged to the measurement, and
//! W5's loader needs the description (id, entry, name) to build the module environment.
//!
//! The engines themselves live in `exthost_qjs` (design §3.2's engine embedder): this crate's engine
//! features only forward to it, and the `QjsEngine` adapter below maps the trait onto the engine's
//! inherent surface. The handshake-only build (exthost_qjs compiled featureless) keeps task 5's honest
//! "not implemented yet" failure. What task 12 adds is the routing: `activate`/`deactivate` take the
//! extension's identity so one engine build can serve many extensions — the shared-context accommodation
//! of §5.2 — and so a `FakeGuest` can drive the orchestration tests without an engine at all.
//!
//! Crash isolation (FR-005): an extension throw comes back as an `Err`, never a panic across the trait —
//! the activator records it `Failed` and the host keeps serving. `deactivate` failures likewise return, so
//! shutdown logs and continues.

use std::path::PathBuf;

/// The registry's view of one extension, handed to the engine on activation: identity for the module
/// environment and the error surfaces, the resolved entry file for the loader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionDescription {
    /// The lowercased `publisher.name` (map keys, `$onExtensionActivationError` identity).
    pub id: String,
    /// The display name upstream's logs show (`acme.one` until the scanner's displayName lands in W5).
    pub name: String,
    /// The resolved entry file (`main` of package.json with Node's file-resolution completions applied).
    pub main: Option<PathBuf>,
    /// The extension root folder (`extensionDescription.extensionLocation.fsPath` upstream): the folder that
    /// holds `package.json`. The activation context's `extensionPath`/`extensionUri` and the
    /// `extension.packageJSON` manifest both come from here, not from the entry file's own directory (the
    /// entry may sit in `dist/`, as the anchor's `./dist/extension.js` does).
    pub location: PathBuf,
    /// The proposals this extension may use without a gating error (the parent's `enabledApiProposals`,
    /// computed by `exthost::proposed_api` from the manifest + environment). The guest's `vscode` facade
    /// mirrors upstream's `checkProposedApiEnabled` against it (task 18).
    pub enabled_api_proposals: Vec<String>,
}

/// The guest surface the session drives. `Send` because `Session` crosses to its socket thread in the wire
/// tests; both engines compile their runtime with the `parallel` feature so the bound is real, not asserted.
/// One engine instance serves every extension of the process: JS guests share the context (upstream's
/// extension host is one JS realm), and the description's id is what keeps extensions apart inside it.
pub trait GuestRuntime: Send {
    /// Evaluate the extension's entry file as CommonJS and call its `activate` export with the host's context
    /// stub; `event` is the activation reason (`onLanguage:rust`, `*`, `api`). An extension throw comes back
    /// as an error, never a crash (FR-005).
    fn activate(&mut self, extension: &ExtensionDescription, event: &str) -> anyhow::Result<()>;
    /// Call the extension's `deactivate` export, once, on shutdown (reverse activation order is the
    /// activator's). A throw returns as an error; shutdown logs it and continues with the rest.
    fn deactivate(&mut self, id: &str) -> anyhow::Result<()>;
    /// Request interruption of the running script — the cancellation hook §5.4's registry drives. The spike
    /// sets the engine's interrupt flag; nothing polls it yet beyond the engine's own checks.
    fn interrupt(&mut self);
    /// §5.4's cancellation hook, driven by the registry (`cancel::Cancels`) for a pending guest-bound
    /// request, routed per guest kind. The default is the JS route: the engine's interrupt handle. One
    /// shared JS context carries one flag, and W5's facade wiring maps request ids to the
    /// `CancellationToken`s it handed out. WASM guests override with an epoch bump on the guest's `Store`
    /// (W8, design §5.4); native guests override by setting the cooperative flag in the call context their
    /// W8 shim passes — cooperation is the native tier's documented contract (full-trust code, FR-005's
    /// exception).
    fn cancel(&mut self, _request_id: u32) {
        self.interrupt();
    }

    /// Drains facade→parent calls queued since the last drain (design §6.4, task 22). The session issues
    /// each on its `Client` and settles the JS promise from the wire reply.
    fn take_guest_calls(&mut self) -> Vec<exthost_qjs::GuestCall> {
        Vec::new()
    }
    /// Settles one facade→parent call from its wire reply: `payload` is the serialized reply value on
    /// the ok leg, the serialized error on the error leg.
    fn settle_guest_call(
        &mut self,
        _local_id: u32,
        _ok: bool,
        _payload: &str,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    /// Drains async host→guest call outcomes the facade queued since the last drain.
    fn take_host_settlements(&mut self) -> Vec<(u32, bool, String)> {
        Vec::new()
    }
    /// Drains the native-addon loads queued since the last drain (design §7, task 26, NFR-008).
    /// The session mirrors each into the Window log with the addon path and owning extension id.
    fn take_native_loads(&mut self) -> Vec<exthost_qjs::NativeLoad> {
        Vec::new()
    }
    /// Feeds one host→guest frame into the facade's stores and listeners.
    fn feed(&mut self, _target: &str, _method: &str, _args_json: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// Runs one parent→facade request. `None` means the facade serves no handler for this proxy:method;
    /// `Some` is the facade's JSON outcome string.
    fn host_call(
        &mut self,
        _proxy: &str,
        _method: &str,
        _args_json: &str,
    ) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// Upstream's `$extensionTestsExecute` (SC-002, task 41), start leg: load the test runner at
    /// `tests_path` in the guest and drive its `run` until it settles (`TestsRun::Settled` with the
    /// exit code) or parks on facade→parent calls (`TestsRun::Pending` — the session then pumps the
    /// wire and calls `resume_extension_tests`). Guests with no JavaScript engine report the runner
    /// unloadable, as upstream's missing-runner throw does.
    /// Stamps the facade's current-extension slot to the extension under development before the test runner
    /// loads: upstream's per-extension API factories carry the test extension's own proposed-API allowlist,
    /// while the shared-context facade otherwise keeps the last eager-activated built-in's. Guests with no
    /// JavaScript engine have no slot; the default is a no-op.
    fn stamp_current_extension_for_tests(&mut self, _id: &str, _enabled_api_proposals: &[String]) -> anyhow::Result<()> {
        Ok(())
    }
    fn start_extension_tests(&mut self, tests_path: &str) -> anyhow::Result<TestsRun> {
        anyhow::bail!("Path {tests_path} does not point to a valid extension test runner.")
    }
    /// The resume leg: the session has pumped the wire and settled the facade's parked calls; drive
    /// the run's unblocked continuations and report its new state.
    fn resume_extension_tests(&mut self) -> anyhow::Result<TestsRun> {
        anyhow::bail!("no extension-tests run in flight")
    }
}

/// The state of an in-flight extension-tests run, mirrored from `exthost_qjs::TestsRun` so the
/// trait stays nameable in engine-less builds: `Settled` carries the run's exit code (0 ok,
/// 1 failures); `Pending` means the guest is parked on facade→parent replies only the session's
/// wire pump can deliver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestsRun {
    Settled(i32),
    Pending,
}

/// The `GuestRuntime` over the engine `exthost_qjs` compiled in: the adapter owns the engine's interrupt
/// handle so `interrupt` (and §5.4's `cancel` route through it) reaches the flag without locking the
/// engine out of an in-flight `activate`.
#[cfg(any(feature = "engine-rquickjs", feature = "engine-llrt"))]
struct QjsEngine {
    engine: exthost_qjs::Engine,
    interrupted: exthost_qjs::InterruptHandle,
}

#[cfg(any(feature = "engine-rquickjs", feature = "engine-llrt"))]
impl QjsEngine {
    fn new() -> Self {
        // Install the attributed-spawn registry as the engine's spawn sink before any extension can
        // activate: the first global() call both creates the process-wide table and sets the sink,
        // so every guest child_process.spawn is attributed from the first activation on (§10.2).
        crate::spawn_registry::global();
        // Plug the N-API seam (design §7, task 26): the engine's `.node` require hook calls this
        // with the resolved addon path on the JS thread, and `exthost_napi` loads it against an env
        // borrowing the live guest context. llrt-only — the rquickjs fallback has no `.node` path.
        #[cfg(feature = "engine-llrt")]
        exthost_qjs::set_native_loader(load_native_addon);
        let engine = exthost_qjs::Engine::new(crate::session::HOST_VERSION);
        let interrupted = engine.interrupt_handle();
        QjsEngine {
            engine,
            interrupted,
        }
    }
}

/// The `exthost_qjs` native-loader sink (design §7, task 26): load the `.node` at `path` through
/// the shim and answer its exports object. Runs inside the engine's `with` on the JS thread — the
/// engine lock is held for the whole call, which is exactly `NapiEnv::new_borrowed`'s contract.
#[cfg(feature = "engine-llrt")]
fn load_native_addon<'js>(
    ctx: &rquickjs::Ctx<'js>,
    path: &str,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    fn throw(ctx: &rquickjs::Ctx<'_>, message: &str) -> rquickjs::Error {
        match rquickjs::Exception::from_message(ctx.clone(), message) {
            Ok(exception) => ctx.throw(exception.into_value()),
            Err(error) => error,
        }
    }
    // One env per addon, alive for the process: Node never frees an addon's env while the addon is
    // loaded, and the borrowed hold keeps no runtime of its own to tear down.
    // SAFETY: the bridge runs on the JS thread with the engine lock held, and the engine outlives
    // the env and every handle it creates (both are deliberately forgotten below) — the
    // `new_borrowed` contract.
    let env = Box::into_raw(Box::new(unsafe { exthost_napi::NapiEnv::new_borrowed(ctx) }))
        as exthost_napi::napi_env;
    // SAFETY: `path` names a guest-supplied `.node` bundle (full-trust native code, FR-005's
    // exception) and `env` is the live host env created above; register runs on this JS thread.
    let addon = match unsafe { exthost_napi::load_addon(std::path::Path::new(path), env) } {
        Ok(addon) => addon,
        // The addon's `napi_register_module_v1` threw: its exception is still pending on the context.
        // Rethrow that original exception so the extension sees the addon's own error, not a wrapper.
        Err(exthost_napi::LoadError::Registration) => return Err(ctx.throw(ctx.catch())),
        Err(error) => {
            return Err(throw(
                ctx,
                &format!("failed to load native addon {path}: {error}"),
            ))
        }
    };
    // SAFETY: `env` came from `Box::into_raw` above and has not been freed.
    let env_ptr = unsafe { exthost_napi::state::env_from_raw(env) }
        .map_err(|status| throw(ctx, &format!("native addon {path} lost its env (N-API status {status})")))?;
    // SAFETY: `env_ptr` is the unique live pointer `env_from_raw` just validated.
    let env_ref = unsafe { &*env_ptr };
    let exports = env_ref
        .restore(ctx, addon.exports)
        .map_err(|status| throw(ctx, &format!("native addon {path} exports did not restore (N-API status {status})")))?;
    // Forget the LoadedAddon: dropping it would `dlclose` the bundle while its exported functions
    // are still callable from JS. Addons stay mapped for the process, exactly Node's behavior.
    std::mem::forget(addon);
    Ok(exports)
}

#[cfg(any(feature = "engine-rquickjs", feature = "engine-llrt"))]
impl GuestRuntime for QjsEngine {
    fn activate(&mut self, extension: &ExtensionDescription, _event: &str) -> anyhow::Result<()> {
        let main = extension.main.as_deref().ok_or_else(|| {
            anyhow::anyhow!("extension {} has no main entry to activate", extension.id)
        })?;
        self.engine
            .activate_module(&extension.id, main, &extension.location, &extension.enabled_api_proposals)
    }

    fn deactivate(&mut self, id: &str) -> anyhow::Result<()> {
        self.engine.deactivate_module(id)
    }

    fn interrupt(&mut self) {
        self.interrupted.interrupt();
    }

    fn take_guest_calls(&mut self) -> Vec<exthost_qjs::GuestCall> {
        self.engine.take_guest_calls()
    }

    fn settle_guest_call(&mut self, local_id: u32, ok: bool, payload: &str) -> anyhow::Result<()> {
        self.engine.settle_guest_call(local_id, ok, payload)
    }

    fn take_host_settlements(&mut self) -> Vec<(u32, bool, String)> {
        self.engine.take_host_settlements()
    }

    fn take_native_loads(&mut self) -> Vec<exthost_qjs::NativeLoad> {
        // The queue is process-wide (the bridge is a plain `fn` and cannot capture the engine), so
        // this drains the module directly rather than an engine method; the rquickjs fallback's
        // queue simply never fills — the honest no-op its `vscode` stub implies.
        exthost_qjs::native_load::take_native_loads()
    }

    fn feed(&mut self, target: &str, method: &str, args_json: &str) -> anyhow::Result<()> {
        self.engine.feed(target, method, args_json)
    }

    fn host_call(
        &mut self,
        proxy: &str,
        method: &str,
        args_json: &str,
    ) -> anyhow::Result<Option<String>> {
        self.engine.host_call(proxy, method, args_json)
    }

    fn stamp_current_extension_for_tests(&mut self, id: &str, enabled_api_proposals: &[String]) -> anyhow::Result<()> {
        self.engine.stamp_current_extension_for_tests(id, enabled_api_proposals)
    }

    fn start_extension_tests(&mut self, tests_path: &str) -> anyhow::Result<TestsRun> {
        Ok(match self.engine.start_extension_tests(tests_path)? {
            exthost_qjs::TestsRun::Settled(code) => TestsRun::Settled(code),
            exthost_qjs::TestsRun::Pending => TestsRun::Pending,
        })
    }

    fn resume_extension_tests(&mut self) -> anyhow::Result<TestsRun> {
        Ok(match self.engine.resume_extension_tests()? {
            exthost_qjs::TestsRun::Settled(code) => TestsRun::Settled(code),
            exthost_qjs::TestsRun::Pending => TestsRun::Pending,
        })
    }
}

/// The engine this build carries, or `None` for the handshake-only host (exthost_qjs featureless), which
/// keeps task 5's honest `exthost_qjs is not implemented yet` activation failure.
pub fn engine() -> Option<Box<dyn GuestRuntime>> {
    #[cfg(any(feature = "engine-rquickjs", feature = "engine-llrt"))]
    return Some(Box::new(QjsEngine::new()));
    #[cfg(not(any(feature = "engine-rquickjs", feature = "engine-llrt")))]
    None
}

/// The handshake-only build's guest (no engine feature): every activation fails with task 5's honest
/// not-implemented error, and there is nothing to deactivate. The session drives the activator through this
/// the same way an engine build drives it through a real engine — one code path, no Option dance (C4).
pub struct NullGuest;

impl GuestRuntime for NullGuest {
    fn activate(&mut self, extension: &ExtensionDescription, _event: &str) -> anyhow::Result<()> {
        anyhow::bail!(
            "the QuickJS guest runtime (exthost_qjs) that would run {} is not implemented yet (W5)",
            extension.id
        )
    }

    fn deactivate(&mut self, _id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn interrupt(&mut self) {}

    fn take_guest_calls(&mut self) -> Vec<exthost_qjs::GuestCall> {
        Vec::new()
    }

    fn settle_guest_call(
        &mut self,
        _local_id: u32,
        _ok: bool,
        _payload: &str,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn take_host_settlements(&mut self) -> Vec<(u32, bool, String)> {
        Vec::new()
    }

    fn feed(&mut self, _target: &str, _method: &str, _args_json: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn host_call(
        &mut self,
        _proxy: &str,
        _method: &str,
        _args_json: &str,
    ) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
}

/// The name the activation-error surface and the spike report use for the compiled-in engine.
pub fn engine_name() -> &'static str {
    #[cfg(feature = "engine-rquickjs")]
    return "rquickjs";
    #[cfg(feature = "engine-llrt")]
    return "llrt";
    #[cfg(not(any(feature = "engine-rquickjs", feature = "engine-llrt")))]
    "none"
}

/// The orchestration tests' guest (the task's `FakeGuest`/`NullGuest` impl): records the activation and
/// deactivation calls it gets, fails the ids it was told to fail, and never touches JS — the proof that
/// registry + activator + session orchestrate without an engine.
#[cfg(test)]
#[derive(Default)]
pub struct FakeGuest {
    activated: Vec<String>,
    deactivated: Vec<String>,
    failures: std::collections::HashMap<String, String>,
    deactivate_failures: std::collections::HashMap<String, String>,
    interrupted: usize,
}

#[cfg(test)]
impl FakeGuest {
    /// The ids `activate` ran for, in call order.
    pub fn activated(&self) -> &[String] {
        &self.activated
    }

    /// The ids `deactivate` ran for, in call order.
    pub fn deactivated(&self) -> &[String] {
        &self.deactivated
    }

    /// Makes the next `activate` of `id` fail with `message` (the throw is permanent, as an extension whose
    /// activation throws fails its operation for good).
    pub fn fail(&mut self, id: &str, message: &str) {
        self.failures.insert(id.to_owned(), message.to_owned());
    }

    /// Makes `deactivate` of `id` fail with `message`.
    pub fn fail_deactivate(&mut self, id: &str, message: &str) {
        self.deactivate_failures
            .insert(id.to_owned(), message.to_owned());
    }

    /// How many `interrupt` calls the guest got (§5.4's cancellation route).
    pub fn interrupted(&self) -> usize {
        self.interrupted
    }
}

#[cfg(test)]
impl GuestRuntime for FakeGuest {
    fn activate(&mut self, extension: &ExtensionDescription, _event: &str) -> anyhow::Result<()> {
        self.activated.push(extension.id.clone());
        if let Some(message) = self.failures.get(&extension.id) {
            anyhow::bail!("{message}");
        }
        Ok(())
    }

    fn deactivate(&mut self, id: &str) -> anyhow::Result<()> {
        self.deactivated.push(id.to_owned());
        if let Some(message) = self.deactivate_failures.get(id) {
            anyhow::bail!("{message}");
        }
        Ok(())
    }

    fn interrupt(&mut self) {
        self.interrupted += 1;
    }

    fn take_guest_calls(&mut self) -> Vec<exthost_qjs::GuestCall> {
        Vec::new()
    }

    fn settle_guest_call(
        &mut self,
        _local_id: u32,
        _ok: bool,
        _payload: &str,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn take_host_settlements(&mut self) -> Vec<(u32, bool, String)> {
        Vec::new()
    }

    fn feed(&mut self, _target: &str, _method: &str, _args_json: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn host_call(
        &mut self,
        _proxy: &str,
        _method: &str,
        _args_json: &str,
    ) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every build answers its engine name; an engine build constructs its context (the create leg of the
    /// trait's surface).
    #[test]
    fn engine_matches_feature() {
        let engine = super::engine();
        match super::engine_name() {
            "none" => assert!(engine.is_none()),
            _ => assert!(engine.is_some()),
        }
    }

    /// An engine build activates a real CommonJS entry through the trait and reports a throwing entry as an
    /// error, never a crash (FR-005's JS half at spike scale).
    #[test]
    fn activates_a_cjs_entry_and_isolates_a_throw() {
        let Some(mut engine) = super::engine() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!(
            "guest-spike-{}-{}",
            super::engine_name(),
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let good = dir.join("good.js");
        std::fs::write(&good, "globalThis.__activated = (globalThis.__activated || 0) + 1; exports.activate = function (context) { if (!Array.isArray(context.subscriptions)) { throw new Error('context stub has no subscriptions'); } };").unwrap();
        let good_extension = ExtensionDescription {
            id: "acme.good".into(),
            name: "good".into(),
            main: Some(good.clone()),
            location: dir.clone(),
            enabled_api_proposals: Vec::new(),
        };
        engine.activate(&good_extension, "api").unwrap();
        // The same engine activates twice: the guest survives a successful activation.
        engine.activate(&good_extension, "api").unwrap();

        let bad = dir.join("bad.js");
        std::fs::write(
            &bad,
            "exports.activate = function () { throw new Error('spike failure'); };",
        )
        .unwrap();
        let bad_extension = ExtensionDescription {
            id: "acme.bad".into(),
            name: "bad".into(),
            main: Some(bad),
            location: dir.clone(),
            enabled_api_proposals: Vec::new(),
        };
        let error = engine.activate(&bad_extension, "api").unwrap_err();
        assert!(
            error.to_string().contains("spike failure"),
            "the extension's own error text, got: {error:#}"
        );

        // The engine is still usable after the isolated throw.
        engine.activate(&good_extension, "api").unwrap();
        engine.interrupt();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The task-26 vertical slice (SC-010, NFR-008): an extension whose entry `require`s a real
    /// napi-rs `.node` activates through the trait, the in-subset calls answer correctly, the
    /// out-of-subset probe surfaces the FR-006 named error, and the load lands in the native-load
    /// queue with the addon path and the activating extension's id.
    ///
    /// macOS and Linux exercise the direct dlopen path; Windows addons use R4's forwarding-DLL
    /// design (NFR-004), and other targets have no task-25 fixture contract yet.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn native_addon_activates_through_the_engine_and_logs() {
        if !matches!(std::env::consts::OS, "macos" | "linux") {
            eprintln!("skipping: the napi-rs fixture and dlopen path are not supported on this target");
            return;
        }
        let Some(mut engine) = super::engine() else {
            return;
        };

        // Build the real napi-rs 3.x artifact (detached workspace, own lockfile) into the shared
        // target dir; this is exthost_napi's fixture crate, reused so the two crates prove the
        // same addon through their own surfaces.
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let fixture = manifest_dir.join("../exthost_napi/tests/fixture-napi-rs");
        let target = manifest_dir
            .parent()
            .and_then(|p| p.parent())
            .expect("crate is two levels below native/")
            .join("target/fixture-napi-rs");
        let output = std::process::Command::new("cargo")
            .args(["build", "--release", "--locked"])
            .arg("--manifest-path")
            .arg(fixture.join("Cargo.toml"))
            .env("CARGO_TARGET_DIR", &target)
            .output()
            .expect("spawn cargo for the napi-rs fixture build");
        assert!(
            output.status.success(),
            "napi-rs fixture build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let artifact = target.join("release").join(format!("{}napi_rs_fixture{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX));
        assert!(artifact.is_file(), "fixture artifact at {artifact:?}");

        // The extension: a directory with the addon copied to a `.node` name and an entry that
        // requires it relative to itself — how addons actually ship inside a .vsix.
        let dir = std::env::temp_dir().join(format!(
            "guest-napi-{}-{}",
            super::engine_name(),
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let addon = dir.join("fixture.node");
        std::fs::copy(&artifact, &addon).unwrap();
        let entry = dir.join("entry.js");
        std::fs::write(
            &entry,
            concat!(
                "const addon = require('./fixture.node');\n",
                "exports.activate = function () {\n",
                "  if (addon.answer() !== 42) { throw new Error('answer() did not answer 42'); }\n",
                "  if (addon.add(19, 23) !== 42) { throw new Error('add(19, 23) did not answer 42'); }\n",
                "  // FR-006: the DEFERRED napi_run_script must answer napi_generic_failure (9),\n",
                "  // and the env's extended error names the symbol.\n",
                "  if (addon.probeOutOfSubset() !== 9) { throw new Error('out-of-subset probe did not answer napi_generic_failure'); }\n",
                "};\n",
            ),
        )
        .unwrap();
        let extension = ExtensionDescription {
            id: "acme.napi".into(),
            name: "napi".into(),
            main: Some(entry.clone()),
            location: entry.parent().unwrap().to_path_buf(),
            enabled_api_proposals: Vec::new(),
        };

        // SC-010: activation succeeds — the in-subset calls inside it already threw if wrong.
        engine.activate(&extension, "api").unwrap();

        // NFR-008: the load is queued with the addon path and the activating extension's id.
        let loads = engine.take_native_loads();
        let hit = loads
            .iter()
            .find(|load| load.extension_id == "acme.napi" && load.path.ends_with("fixture.node"));
        assert!(
            hit.is_some(),
            "the fixture load is recorded for acme.napi, got: {loads:?}"
        );

        // The engine is still usable after the native load.
        engine.interrupt();
        std::fs::remove_dir_all(&dir).unwrap();

        // The addon's exports stay rooted in the QuickJS context by design — `load_native_addon`
        // forgets the LoadedAddon so the mapped bundle keeps backing the live exports object.
        // Tearing the runtime down with those handles alive aborts in JS_FreeRuntime, exactly
        // the process-exit shape the production host has (the host exits with addons mapped),
        // so the test forgets the engine instead of dropping it.
        std::mem::forget(engine);
    }

    /// A missing entry is a named error, not a panic.
    #[test]
    fn missing_entry_is_an_error() {
        let Some(mut engine) = super::engine() else {
            return;
        };
        let extension = ExtensionDescription {
            id: "acme.missing".into(),
            name: "missing".into(),
            main: Some(std::path::PathBuf::from("/nonexistent/spike/entry.js")),
            location: std::path::PathBuf::from("/nonexistent/spike"),
            enabled_api_proposals: Vec::new(),
        };
        assert!(engine.activate(&extension, "api").is_err());
    }
}
