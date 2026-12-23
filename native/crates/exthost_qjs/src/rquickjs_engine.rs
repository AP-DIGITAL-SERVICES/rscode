//! The buildable fallback engine (S1 of the task-11b spike, design §6.1): `rquickjs` over quickjs-ng with
//! hand-built builtins. The shim is deliberately minimal — `console`, a `process` skeleton, and a CommonJS
//! `require` with Node-flavored resolution implemented in Rust (`__host_resolve`/`__host_read_file`) and the
//! wrapper scope in JS. Every other Node builtin throws the FR-006 named-gap error
//! `UnsupportedBuiltin("<name>")`; the coverage gap is itself the spike measurement (S1 ships none of
//! FR-009's list). It stays in the tree per D7 so the winner's size and start time remain reproducible —
//! do not invest here; task 20's builtin tier lands on the llrt engine only.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use rquickjs::{CatchResultExt, Ctx, Function, Object, Runtime, Value};

use crate::InterruptHandle;

/// JS heap cap for the spike host; the real memory budget is a later runtime task. Mirrors llrt's default
/// stack size below so neither engine build gets a quieter failure mode than the other.
const MEMORY_LIMIT: usize = 512 * 1024 * 1024;
/// The same 512 KiB llrt's `VmOptions` defaults to.
const STACK_SIZE: usize = 512 * 1024;

/// The Node builtins the hand-built layer answers; everything else in `NODE_BUILTINS` throws the named gap.
const STUBBED_BUILTINS: [&str; 2] = ["console", "process"];

/// FR-009's tier-v1 list plus the FR-011 deferrals, so a `require` names the gap instead of hitting the
/// filesystem walk. `module-sync`-era additions (`node:` prefixes) normalize to the same names.
const NODE_BUILTINS: [&str; 32] = [
    "assert",
    "buffer",
    "child_process",
    "console",
    "crypto",
    "dgram",
    "dns",
    "events",
    "fs",
    "http",
    "https",
    "intl",
    "module",
    "net",
    "os",
    "path",
    "perf_hooks",
    "process",
    "querystring",
    "readline",
    "stream",
    "string_decoder",
    "timers",
    "tls",
    "tty",
    "url",
    "util",
    "vm",
    "v8",
    "worker_threads",
    "zlib",
    "async_hooks",
];

/// The prelude installs the spike's console, the per-module `require` machinery, and the `__guest_activate`
/// entry the Rust side calls. The wrapper scope is the one Node gives every CommonJS module (design §6.2
/// refines it post-spike); `console.*` formatting stays in JS so objects print like Node's, and the single
/// Rust sink mirrors lines to stderr (faithful forwarding to the Window log is task 13).
const PRELUDE: &str = r#"
(function () {
  'use strict';
  const fmt = (value) => {
    if (typeof value === 'string') return value;
    try { return JSON.stringify(value) ?? String(value); } catch (_) { return String(value); }
  };
  const console = {};
  for (const level of ['log', 'info', 'debug', 'warn', 'error']) {
    console[level] = (...args) => globalThis.__host_console(args.map(fmt).join(' '));
  }
  globalThis.console = console;
  const STUBBED = { console: globalThis.console, process: globalThis.process };
  const cache = Object.create(null);
  function dirname(p) { const i = p.lastIndexOf('/'); return i <= 0 ? '/' : p.slice(0, i); }
  function makeRequire(parent) {
    return function require(spec) {
      if (spec === 'vscode') return globalThis.__vscode_stub;
      const resolved = globalThis.__host_resolve(parent, spec);
      if (resolved === null || resolved === undefined) {
        throw new Error("Cannot find module '" + spec + "' required from '" + parent + "'");
      }
      if (resolved.startsWith('unsupported:')) {
        const name = resolved.slice('unsupported:'.length);
        const gap = new Error('UnsupportedBuiltin("' + name + '")');
        gap.name = 'UnsupportedBuiltin';
        throw gap;
      }
      if (resolved.startsWith('builtin:')) return STUBBED[resolved.slice('builtin:'.length)];
      if (cache[resolved]) return cache[resolved].exports;
      if (resolved.endsWith('.json')) return JSON.parse(globalThis.__host_read_file(resolved));
      const source = globalThis.__host_read_file(resolved);
      if (source === null || source === undefined) throw new Error("Cannot read module '" + resolved + "'");
      const module = { exports: {}, filename: resolved };
      cache[resolved] = module;
      const wrapped = new Function('exports', 'require', 'module', '__filename', '__dirname',
        source + '\n//# sourceURL=' + resolved);
      wrapped.call(module.exports, module.exports, makeRequire(resolved), module, resolved, dirname(resolved));
      return module.exports;
    };
  }
  const modules = Object.create(null);
  globalThis.__guest_activate = function (id, path) {
    const exports = makeRequire(path)(path);
    if (!exports || typeof exports.activate !== 'function') {
      throw new Error('extension entry has no activate() export');
    }
    modules[id] = exports;
    exports.activate({ subscriptions: [], extensionPath: dirname(path) });
  };
  globalThis.__guest_deactivate = function (id) {
    const exports = modules[id];
    if (exports && typeof exports.deactivate === 'function') exports.deactivate();
  };
})();
"#;

/// The S1 fallback engine: one QuickJS runtime + context for every extension (upstream's shared-context
/// semantics, design §5.2).
pub struct RquickjsEngine {
    context: rquickjs::Context,
    interrupted: InterruptHandle,
    // Held so the runtime outlives the context; never touched otherwise.
    _runtime: Runtime,
}

impl RquickjsEngine {
    pub fn new(host_version: &str) -> Self {
        let runtime = Runtime::new().expect("quickjs runtime creates");
        runtime.set_memory_limit(MEMORY_LIMIT);
        runtime.set_max_stack_size(STACK_SIZE);
        let interrupted = InterruptHandle::new();
        {
            let flag = interrupted.clone();
            runtime.set_interrupt_handler(Some(Box::new(move || flag.is_set())));
        }
        let context = rquickjs::Context::full(&runtime).expect("quickjs context creates");
        context.with(|ctx| {
            install_globals(&ctx, host_version).expect("spike globals install");
            ctx.eval::<Value, _>(PRELUDE)
                .catch(&ctx)
                .expect("spike prelude evaluates");
        });
        RquickjsEngine {
            context,
            interrupted,
            _runtime: runtime,
        }
    }

    /// The cloneable interrupt handle §5.4's cancellation drives (task 15 maps request ids to it).
    pub fn interrupt_handle(&self) -> InterruptHandle {
        self.interrupted.clone()
    }

    /// Evaluates `source` on the one context; an extension throw comes back as the error, never a crash
    /// (FR-005). The interrupt flag clears on entry, so a cancel aimed at already-finished work cannot
    /// kill this eval.
    pub fn eval(&self, source: &str) -> anyhow::Result<()> {
        self.interrupted.clear();
        self.context
            .with(|ctx| match ctx.eval::<Value, _>(source).catch(&ctx) {
                Ok(_) => Ok(()),
                Err(error) => Err(anyhow::anyhow!("{error}")),
            })
    }

    /// Loads the extension's CommonJS entry and calls its `activate` export with the host's context stub.
    /// `enabled_api_proposals` is the parent-resolved allowlist the `vscode` facade gates proposed API
    /// against; the fallback stamps the same current-extension slot the llrt engine does so the two builds
    /// keep one surface (the fallback's facade interception is task 18's llrt-side work).
    pub fn activate_module(
        &mut self,
        id: &str,
        main: &Path,
        _location: &Path,
        enabled_api_proposals: &[String],
    ) -> anyhow::Result<()> {
        let path = main
            .canonicalize()
            .with_context(|| format!("extension entry {} does not exist", main.display()))?;
        let source = format!(
            "globalThis.__rscodeCurrentExtension = {{ id: {}, enabledApiProposals: {} }}; try {{ globalThis.__guest_activate({}, {}) }} finally {{ globalThis.__rscodeLastExtension = globalThis.__rscodeCurrentExtension; globalThis.__rscodeCurrentExtension = undefined; }}",
            serde_json::to_string(id)?,
            serde_json::to_string(enabled_api_proposals)?,
            serde_json::to_string(id)?,
            serde_json::to_string(&path.to_string_lossy().as_ref())?
        );
        self.eval(&source)
    }

    /// Stamps the runner's fallback slot to the extension under development: upstream's per-extension API
    /// factories mean the test runner's `vscode` calls carry the test extension's own allowlist, while this
    /// shared-context facade's current-activation slot is cleared after each activation.
    pub fn stamp_current_extension_for_tests(
        &mut self,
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

    /// Calls the activated module's `deactivate` export, once; an unknown id is a no-op, matching
    /// upstream's shutdown tolerance.
    pub fn deactivate_module(&mut self, id: &str) -> anyhow::Result<()> {
        let source = format!(
            "globalThis.__guest_deactivate({})",
            serde_json::to_string(id)?
        );
        self.eval(&source)
    }

    /// The facade RPC drain of design §6.4 (task 22). The fallback build serves the task-18 `vscode`
    /// stub only — its facade never issues RPCs, so the queue it shares with the llrt build is always
    /// empty here; the method exists so `exthost_rt`'s session compiles unchanged against either
    /// engine (one surface, two builds).
    pub fn take_guest_calls(&self) -> Vec<crate::rpc::GuestCall> {
        crate::rpc::take_guest_calls()
    }

    /// The async host→guest settlement drain; always empty on the fallback (see `take_guest_calls`).
    pub fn take_host_settlements(&self) -> Vec<(u32, bool, String)> {
        crate::rpc::take_host_settlements()
    }

    /// Settling a facade→parent call is a no-op on the fallback: its facade stub never queues one.
    pub fn settle_guest_call(
        &self,
        _local_id: u32,
        _ok: bool,
        _payload: &str,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    /// The facade feed is a no-op on the fallback: its stub keeps no stores.
    pub fn feed(&self, _target: &str, _method: &str, _args_json: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// The fallback's facade serves no parent→guest proxy methods: `None`, so the session falls
    /// through to its unknown-method error — the honest wire shape for an unserved call.
    pub fn host_call(
        &self,
        _proxy: &str,
        _method: &str,
        _args_json: &str,
    ) -> anyhow::Result<Option<String>> {
        Ok(None)
    }

    /// The rquickjs fallback build is the S1 comparison lane, not an api-tests runner: it reports the
    /// runner as unloadable, the same honest error shape its facade stub gives unserved calls. SC-002's
    /// measured lane is the default llrt engine, whose `start_extension_tests` does the real work.
    pub fn start_extension_tests(&self, tests_path: &str) -> anyhow::Result<crate::TestsRun> {
        anyhow::bail!("Path {tests_path} does not point to a valid extension test runner.")
    }

    /// Unreachable on the fallback — its `start_extension_tests` never reports `Pending` — but the
    /// surface stays identical across both builds so `exthost_rt` compiles unchanged against either.
    pub fn resume_extension_tests(&self) -> anyhow::Result<crate::TestsRun> {
        anyhow::bail!("no extension-tests run in flight")
    }
}

/// The spike's process skeleton plus the three host hooks the JS prelude resolves, reads and logs through.
fn install_globals(ctx: &Ctx<'_>, host_version: &str) -> rquickjs::Result<()> {
    let globals = ctx.globals();

    let process = Object::new(ctx.clone())?;
    process.set("env", Object::new(ctx.clone())?)?;
    process.set("platform", std::env::consts::OS)?;
    process.set("arch", std::env::consts::ARCH)?;
    process.set("argv", rquickjs::Array::new(ctx.clone())?)?;
    let versions = Object::new(ctx.clone())?;
    versions.set("node", "22.14.0")?;
    process.set("versions", versions)?;
    process.set("cwd", Function::new(ctx.clone(), || "/".to_owned())?)?;
    globals.set("process", process)?;

    // The `vscode` stub carries only the host version, like the llrt engine's stub module: an extension
    // touching a real API fails on use, honestly, until tasks 21–23 land the Tier-1 facade.
    let stub = Object::new(ctx.clone())?;
    stub.set("version", host_version)?;
    globals.set("__vscode_stub", stub)?;
    globals.set(
        "__host_console",
        Function::new(ctx.clone(), |line: String| {
            eprintln!("[extension console] {line}")
        })?,
    )?;
    globals.set(
        "__host_read_file",
        Function::new(ctx.clone(), |path: String| {
            std::fs::read_to_string(path).ok()
        }),
    )?;
    globals.set("__host_resolve", Function::new(ctx.clone(), resolve))?;
    Ok(())
}

/// Node-flavored CommonJS resolution, spike scope: `builtin:<name>` for the stubbed builtins,
/// `unsupported:<name>` for the named FR-006 gap, else relative/absolute paths and the `node_modules` walk
/// with `package.json` `main`. Answers `None` when nothing matches — the JS side raises Cannot-find-module.
fn resolve(parent: String, spec: String) -> Option<String> {
    let spec = spec.strip_prefix("node:").unwrap_or(&spec).to_owned();
    if NODE_BUILTINS.contains(&spec.as_str()) {
        return Some(if STUBBED_BUILTINS.contains(&spec.as_str()) {
            format!("builtin:{spec}")
        } else {
            format!("unsupported:{spec}")
        });
    }
    let from = Path::new(&parent);
    if spec.starts_with("./") || spec.starts_with("../") || spec.starts_with('/') {
        let base = if spec.starts_with('/') {
            PathBuf::from("/")
        } else {
            from.parent()
                .unwrap_or_else(|| Path::new("/"))
                .to_path_buf()
        };
        return resolve_as_file_or_directory(&base.join(&spec));
    }
    let mut dir = from.parent().map(Path::to_path_buf);
    while let Some(folder) = dir {
        if let Some(found) = resolve_as_file_or_directory(&folder.join("node_modules").join(&spec))
        {
            return Some(found);
        }
        dir = folder.parent().map(Path::to_path_buf);
    }
    None
}

/// `require`'s LOAD_AS_FILE/LOAD_AS_DIRECTORY pair: exact, `.js`, `.json`, then `package.json` `main` and
/// `index.js`. Every answer is an absolute, symlink-resolved path so the module cache keys canonically.
fn resolve_as_file_or_directory(candidate: &Path) -> Option<String> {
    for path in [
        candidate.to_path_buf(),
        candidate.with_extension("js"),
        candidate.with_extension("json"),
    ] {
        if path.is_file() {
            return path
                .canonicalize()
                .ok()
                .map(|path| path.to_string_lossy().into_owned());
        }
    }
    if candidate.is_dir() {
        let manifest = candidate.join("package.json");
        if let Ok(bytes) = std::fs::read(&manifest) {
            if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(main) = json["main"].as_str() {
                    if let Some(found) = resolve_as_file_or_directory(&candidate.join(main)) {
                        return Some(found);
                    }
                }
            }
        }
        let index = candidate.join("index.js");
        if index.is_file() {
            return index
                .canonicalize()
                .ok()
                .map(|path| path.to_string_lossy().into_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The resolution spike contract: builtins never touch the filesystem, relatives resolve, and the named
    /// gap is distinguishable from not-found.
    #[test]
    fn resolution_kinds() {
        assert_eq!(
            resolve("/x/extension.js".into(), "console".into()).as_deref(),
            Some("builtin:console")
        );
        assert_eq!(
            resolve("/x/extension.js".into(), "node:fs".into()).as_deref(),
            Some("unsupported:fs")
        );
        assert_eq!(resolve("/x/extension.js".into(), "left-pad".into()), None);

        let dir = std::env::temp_dir().join(format!("qjs-resolve-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(dir.join("lib/util.js"), "exports.x = 1;").unwrap();
        let resolved = resolve(
            dir.join("main.js").to_string_lossy().into_owned(),
            "./lib/util".into(),
        )
        .unwrap();
        assert!(resolved.ends_with("lib/util.js"), "got {resolved}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The require shim reaches a real relative dependency and the per-module cache dedupes it.
    #[test]
    fn require_loads_relative_and_caches() {
        let mut engine = RquickjsEngine::new("0.0.0-test");
        let dir = std::env::temp_dir().join(format!("qjs-require-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("dep.js"),
            "globalThis.__loads = (globalThis.__loads || 0) + 1; exports.value = 41;",
        )
        .unwrap();
        std::fs::write(
            dir.join("entry.js"),
            "const dep = require('./dep'); const again = require('./dep'); exports.activate = function () { if (dep.value !== 41 || dep !== again) { throw new Error('require shim broke'); } };",
        )
        .unwrap();
        engine
            .activate_module("acme.require", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[])
            .unwrap();
        engine
            .eval("if (globalThis.__loads !== 1) throw new Error('the dep loaded twice');")
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A module-scoped `require('vscode')` answers the structured stub with the host version (the FR-008
    /// interception point, stubbed until tasks 21–23).
    #[test]
    fn require_vscode_answers_the_stub() {
        let mut engine = RquickjsEngine::new("0.0.0-test");
        let dir = std::env::temp_dir().join(format!("qjs-vscode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("entry.js"),
            "const vscode = require('vscode'); exports.activate = function () { if (vscode.version !== '0.0.0-test') throw new Error('stub broke'); };",
        )
        .unwrap();
        engine
            .activate_module("acme.vscode", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[])
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
