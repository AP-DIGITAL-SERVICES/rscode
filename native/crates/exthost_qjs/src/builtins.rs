//! The Node builtin tier v1 on top of llrt's module machinery (design §6.3, FR-009/FR-011).
//!
//! Three kinds of builtins live here:
//!
//! - **llrt-native** (os, util, crypto, buffer, timers, url, zlib,
//!   string_decoder, console, net, child_process, dgram, dns, async_hooks, perf_hooks,
//!   tty, stream/web): registered by llrt's own `ModuleBuilder`, no code here. Their per-member
//!   gaps against Node are recorded in `port/notes.md`; the bootstrap augments the v1-listed ones
//!   (`util`, `process`, `console`, `os`) where llrt is shallow.
//! - **`process`**: llrt's native def is replaced by `ProcessBuiltin` — the native evaluate
//!   exports every enumerable key of the (bootstrap-augmented) global process object against a
//!   fixed declare list, so the first `require('process')` threw `InvalidExport`. The replacement
//!   exports the global object itself as `default` (Node's `require('process') === process`) plus
//!   a static named-export list.
//! - **JS shims** (`querystring`, `path`, `fs`, `events`, `assert`, `constants`, `stream`,
//!   `stream/promises`, `http`, `https`, `path/posix`, `assert/strict`, `util/types`): a
//!   `ModuleDef` whose evaluate runs an embedded JS
//!   snapshot through the same resolver/loader/require-cache path llrt uses, so `require` and
//!   `import` see one object and the names list in `module.builtinModules`. `path`, `fs`, `events`
//!   and `assert` deliberately shadow llrt's native modules — the native `path` has no
//!   `posix`/`win32`, the native `fs` has no callback-shaped API, the native EventEmitter cannot be
//!   subclassed from JS, and the native `assert` ships `ok` alone (see the polyfills' headers).
//!   `https` is shadowed too: llrt's native module exports `Agent` alone, so the fetch-backed
//!   client shim serves both `http` and `https` (FR-011's `http` decision, revisited at task 42).
//!   The plain-HTTP server half (`http.createServer`/`Server`/`ServerResponse`) landed at task
//!   42's second pass over llrt's native `net.Server`; the `https` server half needs TLS and
//!   stays a named deferred gap.
//!   Sources live in `polyfills/` with their semantics deltas in each header.
//! - **`module`**: llrt's native module stays registered (so the name resolves), but every load is
//!   substituted by the load hook (`polyfills/register_hooks.js`) with the shim in
//!   `polyfills/module_shim.js` — llrt's native `createRequire` is the bare require function and
//!   ESM namespace bindings are frozen, so no after-the-fact patch could repair it for ESM.
//! - **`child_process`**: the same load-hook substitution (design §10.2, FR-021, task 21) serves
//!   `polyfills/child_process_shim.js`, which wraps the native `spawn` so every guest child process
//!   is registered against its owning extension at spawn time and unregistered at exit. The native
//!   namespace reaches the shim through a global stashed at attach time (the shim IS
//!   `child_process`, so it cannot require the native module by name without re-entering itself).
//! - **Deferred** (`worker_threads`, `vm` per FR-011, plus every other Node builtin outside the v1
//!   tier): the resolve/load hooks throw the named FR-006 capability-gap error `UnsupportedBuiltin`
//!   (`code` `ERR_UNSUPPORTED_BUILTIN`) at load time — never a generic MODULE_NOT_FOUND, never a
//!   crash, and the engine keeps serving afterwards. The registered `deferred_builtin!` modules are
//!   the safety net: their evaluate throws the same named error should a load path ever bypass the
//!   hooks.
//!
//! The `node:` prefix needs no code: llrt's resolver strips it for both `require` and `import`, so
//! `node:fs` and `fs` resolve to the same module (a conformance test pins this).

use llrt_core::module::{Declarations, Exports, ModuleDef};
use llrt_core::modules::module_builder::ModuleBuilder;
use llrt_core::prelude::Func;
use llrt_core::{Array, Ctx, Exception, Object, Result};
use llrt_utils::module::ModuleInfo;

/// The Node version the host claims to extensions (design §6.3): the upstream tree's own Node
/// (upstream/.nvmrc, 24.22.3). llrt's own version stays visible under `process.versions.llrt`.
pub const NODE_COMPAT_VERSION: &str = "24.22.3";

/// The bootstrap evaluated once at engine boot: augments llrt's shallow native surfaces
/// (util/fs/process/console/os) with the v1 members. See the file header for the full rationale.
pub const BOOTSTRAP_SOURCE: &str = include_str!("polyfills/bootstrap.js");

/// The hook installer evaluated at global-attach time (before the bootstrap): registers the
/// deferred-builtin guards and the `module`-shim substitution with llrt's native hook machinery.
const REGISTER_HOOKS_SOURCE: &str = include_str!("polyfills/register_hooks.js");

/// The `module` builtin shim the load hook substitutes for llrt's native module.
const MODULE_SHIM_SOURCE: &str = include_str!("polyfills/module_shim.js");

/// The `child_process` builtin shim the load hook substitutes for llrt's native module (design
/// §10.2, task 21): wraps `spawn` with attributed-spawn registry notifications.
const CHILD_PROCESS_SHIM_SOURCE: &str = include_str!("polyfills/child_process_shim.js");

/// The deferred builtin names: the FR-011 pair plus every other out-of-tier builtin with real
/// corpus presence. Single source of truth for the hook guard (injected as
/// `__rscodeDeferredBuiltinNames`), the post-eval `RequireState.progress` sweep, and the
/// `deferred_builtin!` safety-net registrations below — keep all three in sync.
pub const DEFERRED_BUILTINS: &[&str] = &[
    "worker_threads",
    "vm",
    "http2",
    "cluster",
    "domain",
    "inspector",
    "punycode",
    "readline",
    "readline/promises",
    "repl",
    "sys",
    "trace_events",
    "v8",
    "wasi",
    "path/win32",
    "stream/consumers",
    "timers/promises",
    "dns/promises",
];

/// A builtin implemented as an embedded JS snapshot. The snapshot is a plain script whose completion
/// value is the exports object; it may `require` other builtins (llrt-native ones included) because
/// evaluate runs after the Vm's module machinery exists. Named exports beyond `default` are declared
/// statically so ESM named imports link.
macro_rules! js_builtin {
    ($ty:ident, $name:literal, $source:expr, [$($export:literal),*]) => {
        struct $ty;

        impl ModuleDef for $ty {
            fn declare(declare: &Declarations) -> Result<()> {
                $(declare.declare($export)?;)*
                declare.declare("default")?;
                Ok(())
            }

            fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
                let object = ctx.eval::<Object, _>($source)?;
                $(exports.export($export, object.get::<_, llrt_core::Value>($export)?)?;)*
                exports.export("default", object)?;
                Ok(())
            }
        }

        impl From<$ty> for ModuleInfo<$ty> {
            fn from(module: $ty) -> Self {
                ModuleInfo {
                    name: $name,
                    module,
                }
            }
        }
    };
}

/// A builtin deferred per FR-011: loading it throws the named FR-006 capability-gap error. The
/// module registers through llrt's normal machinery, so the error surfaces identically from
/// `require`, dynamic `import()`, and static `import`, and the name appears in
/// `module.builtinModules` (Node lists them too).
macro_rules! deferred_builtin {
    ($ty:ident, $name:literal) => {
        struct $ty;

        impl ModuleDef for $ty {
            fn declare(declare: &Declarations) -> Result<()> {
                declare.declare("default")?;
                Ok(())
            }

            fn evaluate<'js>(ctx: &Ctx<'js>, _exports: &Exports<'js>) -> Result<()> {
                let message = concat!(
                    "module '",
                    $name,
                    "' is not available in the Rust extension host (deferred per FR-011)"
                );
                let exception = Exception::from_message(ctx.clone(), message)?;
                exception.set("name", "UnsupportedBuiltin")?;
                exception.set("code", "ERR_UNSUPPORTED_BUILTIN")?;
                Err(ctx.throw(exception.into_value()))
            }
        }
        impl From<$ty> for ModuleInfo<$ty> {
            fn from(module: $ty) -> Self {
                ModuleInfo {
                    name: $name,
                    module,
                }
            }
        }
    };
}

/// Replacement for llrt's native `process` module. llrt's `ProcessModule::evaluate` runs
/// `llrt_utils::export_default` over the global process object, exporting every enumerable own key
/// as a named export — while its `declare` list is fixed. Our bootstrap augments that same global
/// (`nextTick`, the EventEmitter surface, `stdout`/`stderr`), so the first bare
/// `require('process')` after boot threw rquickjs's `InvalidExport` ("Tried to export a value
/// which was not previously declared") — port.anchor's bundle was the first guest to require it
/// by name. Node's own contract is that `require('process')` returns the global process object,
/// so this def exports exactly that object as `default` (llrt's CJS require hands the default
/// export to the consumer when it is an object, identity included) plus the union of llrt's and
/// the bootstrap's names as named exports for ESM parity.
const PROCESS_NAMED_EXPORTS: &[&str] = &[
    // llrt's own declared surface (llrt_process::ProcessModule::declare).
    "env", "cwd", "argv0", "id", "argv", "platform", "arch", "hrtime", "release", "version",
    "versions", "exitCode", "exit", "kill",
    // The bootstrap's augmentation (polyfills/bootstrap.js): nextTick, stdio, EventEmitter.
    "nextTick", "stdout", "stderr", "on", "addListener", "once", "off", "removeListener",
    "removeAllListeners", "emit", "listenerCount", "listeners", "rawListeners", "eventNames",
    "setMaxListeners", "getMaxListeners", "prependListener", "prependOnceListener",
];

/// llrt declares these only on unix; mirrored so the ESM namespace matches llrt's per-platform
/// shape instead of exporting `undefined` bindings where llrt declares nothing.
#[cfg(unix)]
const PROCESS_NAMED_EXPORTS_UNIX: &[&str] = &[
    "getuid", "getgid", "geteuid", "getegid", "setuid", "setgid", "seteuid", "setegid",
];

struct ProcessBuiltin;

impl ModuleDef for ProcessBuiltin {
    fn declare(declare: &Declarations) -> Result<()> {
        for &name in PROCESS_NAMED_EXPORTS {
            declare.declare(name)?;
        }
        #[cfg(unix)]
        for &name in PROCESS_NAMED_EXPORTS_UNIX {
            declare.declare(name)?;
        }
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let process: Object = ctx.globals().get("process")?;
        for &name in PROCESS_NAMED_EXPORTS {
            exports.export(name, process.get::<_, llrt_core::Value>(name)?)?;
        }
        #[cfg(unix)]
        for &name in PROCESS_NAMED_EXPORTS_UNIX {
            exports.export(name, process.get::<_, llrt_core::Value>(name)?)?;
        }
        exports.export("default", process)?;
        Ok(())
    }
}

impl From<ProcessBuiltin> for ModuleInfo<ProcessBuiltin> {
    fn from(module: ProcessBuiltin) -> Self {
        ModuleInfo {
            name: "process",
            module,
        }
    }
}

js_builtin!(
    QuerystringBuiltin,
    "querystring",
    include_str!("polyfills/querystring.js"),
    ["parse", "stringify", "escape", "unescape"]
);
// `path` shadows llrt's native module on purpose: the native module has the core functions but no
// `posix`/`win32` objects, and `which` (a vscode.git dependency) reads `path.posix.sep` at module
// scope. The shim is a port of Node's posix lib/path.js; see polyfills/path.js's header.
js_builtin!(
    PathBuiltin,
    "path",
    include_str!("polyfills/path.js"),
    [
        "basename",
        "delimiter",
        "dirname",
        "extname",
        "format",
        "isAbsolute",
        "join",
        "normalize",
        "parse",
        "posix",
        "relative",
        "resolve",
        "sep",
        "toNamespacedPath",
        "win32"
    ]
);
// `fs` shadows llrt's native module on purpose: the native module ships only promise-returning
// functions and *Sync variants — no (error, result) callbacks — and glob 7 drives
// fs.readdir/stat/lstat/realpath with callbacks (a callback silently becomes the options object and
// glob crashes on the returned promise). The shim's callback half delegates to the native
// `fs/promises` module (still resolved natively — llrt registers it as a separate def) and its sync
// half re-exports the native *Sync functions from a namespace stashed at attach time. See
// polyfills/fs.js's header.
js_builtin!(
    FsBuiltin,
    "fs",
    include_str!("polyfills/fs.js"),
    [
        "access",
        "accessSync",
        "chmod",
        "chmodSync",
        "constants",
        "copyFile",
        "copyFileSync",
        "lstat",
        "lstatSync",
        "mkdir",
        "mkdirSync",
        "mkdtemp",
        "mkdtempSync",
        "promises",
        "readFile",
        "readFileSync",
        "readdir",
        "readdirSync",
        "realpath",
        "realpathSync",
        "rename",
        "renameSync",
        "rm",
        "rmSync",
        "rmdir",
        "rmdirSync",
        "stat",
        "statSync",
        "symlink",
        "symlinkSync",
        "unlink",
        "unlinkSync",
        "writeFile",
        "writeFileSync"
    ]
);
// `events` shadows llrt's native module on purpose: the native EventEmitter rejects subclassed
// `this` ("cannot convert from js 'object' into type 'EventEmitter'"), and the ecosystem builds
// emitters by subclassing (mocha's Suite/Runnable/Runner). See polyfills/events.js's header.
js_builtin!(
    EventsBuiltin,
    "events",
    include_str!("polyfills/events.js"),
    ["EventEmitter", "once", "defaultMaxListeners"]
);
// `assert` shadows llrt's native module on purpose: the native module ships `ok` alone, and the
// API test suite needs the strictEqual/deepStrictEqual/throws/rejects family plus a CALLABLE
// module export (glob's `assert(this instanceof Glob)`). See polyfills/assert.js's header.
js_builtin!(
    AssertBuiltin,
    "assert",
    include_str!("polyfills/assert.js"),
    [
        "AssertionError",
        "ok",
        "strictEqual",
        "notStrictEqual",
        "equal",
        "notEqual",
        "deepStrictEqual",
        "notDeepStrictEqual",
        "deepEqual",
        "notDeepEqual",
        "throws",
        "doesNotThrow",
        "rejects",
        "doesNotReject",
        "ifError",
        "match",
        "doesNotMatch",
        "fail",
        "strict"
    ]
);
js_builtin!(
    ConstantsBuiltin,
    "constants",
    include_str!("polyfills/constants.js"),
    []
);
js_builtin!(
    StreamBuiltin,
    "stream",
    include_str!("polyfills/stream.js"),
    [
        "Stream",
        "Readable",
        "Writable",
        "Duplex",
        "Transform",
        "PassThrough",
        "pipeline",
        "finished"
    ]
);
js_builtin!(
    StreamPromisesBuiltin,
    "stream/promises",
    include_str!("polyfills/stream_promises.js"),
    ["pipeline", "finished"]
);
// Subpath shims that are exact aliases of an already-provided surface on this platform: llrt's
// `path` is posix-only, and the `assert` shim's whole family is strict-mode semantics.
js_builtin!(
    PathPosixBuiltin,
    "path/posix",
    "(function () { return require('path'); })()",
    []
);
js_builtin!(
    AssertStrictBuiltin,
    "assert/strict",
    "(function () { return require('assert').strict; })()",
    []
);
js_builtin!(
    UtilTypesBuiltin,
    "util/types",
    "(function () { return require('util').types; })()",
    []
);
// FR-011's `http` decision, revisited at the port.anchor smoke path (task 42): the CLIENT half
// of `http`/`https` ships as a fetch-backed shim (see polyfills/http.js's header for the semantics
// deltas); the SERVER half (`createServer`/`Server`/`ServerResponse`) throws the same named
// UnsupportedBuiltin error the deferred registrations keep. `https` deliberately shadows llrt's
// native module, which exports `Agent` alone — no `request`/`get`.
js_builtin!(
    HttpBuiltin,
    "http",
    include_str!("polyfills/http.js"),
    [
        "Agent",
        "ClientRequest",
        "IncomingMessage",
        "OutgoingMessage",
        "Server",
        "ServerResponse",
        "globalAgent",
        "METHODS",
        "STATUS_CODES",
        "maxHeaderSize",
        "request",
        "get",
        "createServer",
        "validateHeaderName",
        "validateHeaderValue",
        "setMaxIdleHTTPParsers",
        "closeAllConnections",
        "closeIdleConnections",
        "__make"
    ]
);
// `diagnostics_channel` (task 42's smoke path): pure in-process pub/sub plus TracingChannel over
// the guest's own AsyncLocalStorage — no host capability, so it joins the tier as a shim rather
// than staying a named gap.
js_builtin!(
    DiagnosticsChannelBuiltin,
    "diagnostics_channel",
    include_str!("polyfills/diagnostics_channel.js"),
    [
        "channel",
        "hasSubscribers",
        "subscribe",
        "unsubscribe",
        "Channel",
        "TracingChannel",
        "tracingChannel"
    ]
);
// `tls` (task 42's smoke path): load-time surface only — honest DEFAULT_* constants, and every
// socket/context factory throws the named FR-011 deferred error at CALL time (the `http` shim's
// server-half contract applied to the whole module). The bundled `ws` dependency requires `tls`
// at module scope but only calls `connect` on the wss:// dial path. See polyfills/tls.js's header.
js_builtin!(
    TlsBuiltin,
    "tls",
    include_str!("polyfills/tls.js"),
    [
        "connect",
        "createServer",
        "createSecureContext",
        "checkServerIdentity",
        "convertALPNProtocols",
        "parseCertString",
        "getCiphers",
        "TLSSocket",
        "Server",
        "SecureContext",
        "DEFAULT_CIPHERS",
        "DEFAULT_ECDH_CURVE",
        "DEFAULT_MAX_VERSION",
        "DEFAULT_MIN_VERSION"
    ]
);
js_builtin!(
    HttpsBuiltin,
    "https",
    include_str!("polyfills/https.js"),
    [
        "Agent",
        "ClientRequest",
        "IncomingMessage",
        "OutgoingMessage",
        "Server",
        "ServerResponse",
        "globalAgent",
        "METHODS",
        "STATUS_CODES",
        "maxHeaderSize",
        "request",
        "get",
        "createServer",
        "validateHeaderName",
        "validateHeaderValue",
        "setMaxIdleHTTPParsers",
        "closeAllConnections",
        "closeIdleConnections"
    ]
);

// The FR-011 deferrals: `worker_threads` and `vm` are the spec's named two (design §6.3); the rest
// are Node builtins outside the v1 tier with real corpus presence or well-known names, so they get
// the same named error instead of a generic resolution failure. Task 21's `http` decision was
// revisited at task 42: the client half now ships as the fetch-backed `http`/`https` shims above;
// only the server half stays deferred, surfaced by the shims themselves. `path/win32` is
// meaningless on this host; the remainder are legacy or editor-irrelevant surfaces (subset-fit.md
// §2 shows no probe-27 consumers).
deferred_builtin!(WorkerThreadsBuiltin, "worker_threads");
deferred_builtin!(VmBuiltin, "vm");
deferred_builtin!(Http2Builtin, "http2");
deferred_builtin!(ClusterBuiltin, "cluster");
deferred_builtin!(DomainBuiltin, "domain");
deferred_builtin!(InspectorBuiltin, "inspector");
deferred_builtin!(PunycodeBuiltin, "punycode");
deferred_builtin!(ReadlineBuiltin, "readline");
deferred_builtin!(ReadlinePromisesBuiltin, "readline/promises");
deferred_builtin!(ReplBuiltin, "repl");
deferred_builtin!(SysBuiltin, "sys");
deferred_builtin!(TraceEventsBuiltin, "trace_events");
deferred_builtin!(V8Builtin, "v8");
deferred_builtin!(WasiBuiltin, "wasi");
deferred_builtin!(PathWin32Builtin, "path/win32");
deferred_builtin!(StreamConsumersBuiltin, "stream/consumers");
deferred_builtin!(TimersPromisesBuiltin, "timers/promises");
deferred_builtin!(DnsPromisesBuiltin, "dns/promises");

/// Registers the tier's shim and deferred modules onto llrt's `ModuleBuilder` (which already carries
/// the llrt-native set), plus the attach-time module-hook install. Called once from
/// `LlrtEngine::new`.
pub fn register(builder: ModuleBuilder) -> ModuleBuilder {
    builder
        .with_global(install_module_hooks)
        .with_module(ProcessBuiltin)
        .with_module(QuerystringBuiltin)
        .with_module(PathBuiltin)
        .with_module(FsBuiltin)
        .with_module(EventsBuiltin)
        .with_module(AssertBuiltin)
        .with_module(ConstantsBuiltin)
        .with_module(StreamBuiltin)
        .with_module(StreamPromisesBuiltin)
        .with_module(PathPosixBuiltin)
        .with_module(AssertStrictBuiltin)
        .with_module(UtilTypesBuiltin)
        .with_module(HttpBuiltin)
        .with_module(HttpsBuiltin)
        .with_module(DiagnosticsChannelBuiltin)
        .with_module(WorkerThreadsBuiltin)
        .with_module(VmBuiltin)
        .with_module(TlsBuiltin)
        .with_module(Http2Builtin)
        .with_module(ClusterBuiltin)
        .with_module(DomainBuiltin)
        .with_module(InspectorBuiltin)
        .with_module(PunycodeBuiltin)
        .with_module(ReadlineBuiltin)
        .with_module(ReadlinePromisesBuiltin)
        .with_module(ReplBuiltin)
        .with_module(SysBuiltin)
        .with_module(TraceEventsBuiltin)
        .with_module(V8Builtin)
        .with_module(WasiBuiltin)
        .with_module(PathWin32Builtin)
        .with_module(StreamConsumersBuiltin)
        .with_module(TimersPromisesBuiltin)
        .with_module(DnsPromisesBuiltin)
}

/// Global-attach init (runs inside `Vm::new`, after llrt's own module init — so the hook-state
/// userdata already exists — and before the bootstrap or any guest code). Publishes the three
/// values the hook installer needs, then evaluates it. Installing hooks this early is what keeps
/// QuickJS's per-name module cache clean: the first `require('module')` already loads the shim.
fn install_module_hooks(ctx: &Ctx<'_>) -> Result<()> {
    let globals = ctx.globals();

    let deferred = Array::new(ctx.clone())?;
    for (index, name) in DEFERRED_BUILTINS.iter().enumerate() {
        deferred.set(index, *name)?;
    }
    globals.set("__rscodeDeferredBuiltinNames", deferred)?;

    // The `module.builtinModules` parity list: llrt's ModuleNames userdata holds every name
    // registered on the builder (llrt-native, JS shims, deferred safety nets) — exactly the set
    // Node's builtinModules/isBuiltin should agree on.
    let mut names: Vec<String> = ctx
        .userdata::<llrt_core::modules::module::ModuleNames>()
        .map(|names| names.get_list().into_iter().collect())
        .unwrap_or_default();
    names.sort_unstable();
    let builtin_modules = Array::new(ctx.clone())?;
    for (index, name) in names.iter().enumerate() {
        builtin_modules.set(index, name.as_str())?;
    }
    globals.set("__rscodeBuiltinModules", builtin_modules)?;

    globals.set("__rscodeModuleShimSource", MODULE_SHIM_SOURCE)?;
    globals.set("__rscodeChildProcessShimSource", CHILD_PROCESS_SHIM_SOURCE)?;
    globals.set(
        "__rscodeNativeChildProcess",
        instantiate_native_child_process(ctx.clone())?,
    )?;
    globals.set(
        "__rscodeNativeFs",
        instantiate_native_fs(ctx.clone())?,
    )?;
    globals.set("__rscodeSpawnRegister", Func::from(spawn_register))?;
    globals.set("__rscodeSpawnUnregister", Func::from(spawn_unregister))?;
    globals.set(
        "__rscodeNativeRegisterHooks",
        Func::from(llrt_core::modules::module::register_hooks),
    )?;

    ctx.eval::<(), _>(REGISTER_HOOKS_SOURCE)?;
    Ok(())
}

/// The private module name the native `child_process` def is instantiated under. Never registered
/// on the resolver, so no specifier resolves to it — guests cannot reach the unmediated module.
/// Distinct from `child_process` so the shim (served under that name by the load hook) never
/// collides with it in QuickJS's per-name module cache.
const NATIVE_CHILD_PROCESS_MODULE_NAME: &str = "rscode:child_process-native";

/// Instantiates llrt's native `child_process` module def outside the loader and returns its
/// namespace, so the shim can wrap the real `spawn` without requiring `child_process` (which would
/// re-enter the shim itself). Evaluating here — at attach time, after llrt's module init — runs the
/// def's evaluate exactly once; the loader's own registration stays registered-but-shadowed and
/// never evaluates.
///
/// Takes the context by value (`Ctx<'js>` is a cheap cloneable handle): this helper is invoked from
/// `install_module_hooks`, a `with_global` attachment whose signature is fixed to `fn(&Ctx)`, so a
/// named lifetime cannot be threaded in through a reference — but rquickjs ties the returned
/// `Object<'js>` to the context's own `'js`, which the by-value parameter exposes.
fn instantiate_native_child_process(ctx: Ctx<'_>) -> Result<Object<'_>> {
    let module = llrt_core::Module::declare_def::<
        llrt_core::modules::child_process::ChildProcessModule,
        _,
    >(ctx.clone(), NATIVE_CHILD_PROCESS_MODULE_NAME)?;
    let (module, promise) = module.eval()?;
    // The def is synchronous (no top-level await), so the evaluation promise is already settled;
    // finish() just collects it.
    promise.finish::<llrt_core::Value>()?;
    module.namespace()
}

/// The private module name the native `fs` def is instantiated under, for the same reason as
/// `NATIVE_CHILD_PROCESS_MODULE_NAME` — the `fs` JS shim's sync half re-exports the native *Sync
/// functions, and requiring `fs` from inside the shim would re-enter the shim itself.
const NATIVE_FS_MODULE_NAME: &str = "rscode:fs-native";

/// Instantiates llrt's native `fs` module def outside the loader, mirroring
/// `instantiate_native_child_process`: the `fs` JS shim (a shadowing JsBuiltin) reads the native
/// *Sync functions and constants from this stashed namespace, and its callback half delegates to
/// the native `fs/promises` module, which the resolver still satisfies natively (llrt registers
/// `fs` and `fs/promises` as separate defs; the shim shadows only `fs`).
fn instantiate_native_fs(ctx: Ctx<'_>) -> Result<Object<'_>> {
    let module =
        llrt_core::Module::declare_def::<llrt_core::modules::fs::FsModule, _>(ctx.clone(), NATIVE_FS_MODULE_NAME)?;
    let (module, promise) = module.eval()?;
    promise.finish::<llrt_core::Value>()?;
    module.namespace()
}

/// The `__rscodeSpawnRegister(pid, extensionId, command)` bridge the shim calls from its wrapped
/// `spawn`. Forwards to the process-wide attributed-spawn sink (`crate::spawn`); a missing sink
/// (a build without the registry) is a no-op, so the guest's spawn behavior never depends on the
/// host's wiring.
fn spawn_register(pid: u32, extension_id: String, command: String) {
    crate::spawn::notify_spawned(pid, &extension_id, &command);
}

/// The `__rscodeSpawnUnregister(pid)` bridge the shim's `exit` listener calls.
fn spawn_unregister(pid: u32) {
    crate::spawn::notify_exited(pid);
}

/// Drops the `RequireState.progress` entries a failed deferred-builtin require leaves behind. llrt
/// inserts the in-flight marker before `Module::import` and only removes it on success, so after
/// the hook's named throw a second require of the same name would return the stale empty object
/// instead of throwing again. The engine sweeps after every eval; a guest that requires the same
/// deferred name twice inside a single eval still sees the stale object on the second call — the
/// residual gap is recorded in `port/notes.md`.
pub fn sweep_deferred_require_progress(ctx: &Ctx<'_>) {
    let Some(state) =
        ctx.userdata::<std::cell::RefCell<llrt_core::modules::module::RequireState>>()
    else {
        return;
    };
    let mut state = state.borrow_mut();
    for name in DEFERRED_BUILTINS {
        state.progress.remove(*name);
    }
}

#[cfg(test)]
mod tests {
    use crate::Engine;

    /// Writes `files` (relative path → contents) under a fresh temp dir and returns the dir.
    fn fixture_dir(tag: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("qjs-builtins-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (rel, contents) in files {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, contents).unwrap();
        }
        dir
    }

    /// Evaluates `script` until it stops throwing or the attempts run out — the pattern the engine's
    /// own import() test uses, since timer continuations only run when an eval drives the runtime.
    fn assert_eventually(engine: &Engine, script: &str) {
        let mut last_error = None;
        for _ in 0..100 {
            match engine.eval(script) {
                Ok(()) => return,
                Err(error) => {
                    last_error = Some(error);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
        panic!("script never settled: {:#}", last_error.unwrap());
    }

    /// vscode.git's repository.js imports `copyFile` from `fs/promises` directly — which resolves to
    /// llrt's native promise module, not the fs shim — so the shim's `copyFile` must be reachable on
    /// all three surfaces: the callback `fs.copyFile`, `fs.promises.copyFile`, and a bare
    /// `require('fs/promises').copyFile`. The regression was `Could not find export 'copyFile'`.
    #[test]
    fn fs_copy_file_on_every_surface() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const fs = require('fs');
    const fsp = require('fs/promises');
    if (typeof fs.copyFile !== 'function') throw new Error('fs.copyFile: ' + typeof fs.copyFile);
    if (typeof fs.copyFileSync !== 'function') throw new Error('fs.copyFileSync: ' + typeof fs.copyFileSync);
    if (typeof fs.promises.copyFile !== 'function') throw new Error('fs.promises.copyFile: ' + typeof fs.promises.copyFile);
    if (typeof fsp.copyFile !== 'function') throw new Error('require("fs/promises").copyFile: ' + typeof fsp.copyFile);
    // The eager-activation path enumerates the namespace (TS __importStar) — the key must be
    // visible to Object.keys, and the namespace must accept the assignment that got it there.
    const keys = Object.keys(fsp);
    if (!keys.includes('copyFile')) throw new Error('fs/promises keys lack copyFile: ' + keys.join(','));
    const desc = Object.getOwnPropertyDescriptor(fsp, 'copyFile');
    if (!desc) throw new Error('no own descriptor for copyFile');
    // Reproduce the eager-path call exactly as repository.js does it: the specifier from a base
    // inside the extension tree, run through TS's __importStar key enumeration.
    const req = require('module').createRequire('<vscode-ref>/extensions/git/out/repository.js');
    const viaStar = (function () {
        const mod = req('fs/promises');
        const result = {};
        for (const k of Object.keys(mod)) result[k] = mod[k];
        return result;
    })();
    if (typeof viaStar.copyFile !== 'function') throw new Error('importStar copyFile: ' + typeof viaStar.copyFile);
})()
"#,
            )
            .unwrap();
        // The eager-path failure is a QuickJS ESM-link error (`Could not find export`), which only an
        // `import … from 'fs/promises'` reproduces — require() returns the runtime namespace, but ESM
        // links against the declaration-time export list. Pin that channel.
        engine
            .eval(
                r#"
import('fs/promises').then(function (m) {
    const want = ['copyFile', 'cp', 'opendir', 'realpath', 'readlink', 'unlink', 'utimes'];
    const missing = want.filter(function (k) { return typeof m[k] !== 'function'; });
    globalThis.__fsp_esm_copyfile = missing.length ? 'missing: ' + missing.join(',') + ' of ' + Object.keys(m).join(',') : 'ok';
}).catch(function (e) {
    globalThis.__fsp_esm_copyfile = 'threw: ' + e;
});
"#,
            )
            .unwrap();
        engine
            .eval("if (globalThis.__fsp_esm_copyfile !== 'ok') throw new Error('ESM fs/promises.copyFile: ' + globalThis.__fsp_esm_copyfile);")
            .unwrap();
    }

    /// `@vscode/fs-copyfile`'s cp.js drives `opendir` with `for await (const entry of dir)` over
    /// `entry.name`/`entry.isDirectory()`. Exercise the async-iterator protocol, the Dirent
    /// surface, `dir.path`, and Node's exhaustion-closes-the-handle. The static import in cp.js
    /// also pins `opendir` as a declaration-time export (the ESM-surface list above).
    #[test]
    fn fs_opendir_iterates_like_node() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(async function () {
    const fsp = require('fs/promises');
    const tmp = process.env.TMPDIR || '/tmp';
    const dir = await fsp.mkdtemp(tmp + '/rscode-opendir-');
    await fsp.writeFile(dir + '/a.txt', 'a');
    await fsp.mkdir(dir + '/sub');
    const handle = await fsp.opendir(dir);
    if (handle.path !== dir) throw new Error('dir.path: ' + handle.path);
    const seen = [];
    for await (const entry of handle) {
        seen.push(entry.name + ':' + entry.isFile() + ':' + entry.isDirectory() + ':' + (entry.parentPath === dir));
    }
    // Node closes the handle when the iterator exhausts it; a later read reports it.
    let closed = false;
    try { await handle.read(); } catch (error) { closed = String(error).includes('ERR_DIR_CLOSED'); }
    await fsp.rm(dir, { recursive: true, force: true });
    globalThis.__fsp_opendir = seen.sort().join(',') + '|closed:' + closed;
})().catch(function (e) {
    globalThis.__fsp_opendir = 'threw: ' + (e && e.stack || e);
});
"#,
            )
            .unwrap();
        engine
            .eval("if (globalThis.__fsp_opendir !== 'a.txt:true:false:true,sub:false:true:true|closed:true') throw new Error('opendir: ' + globalThis.__fsp_opendir);")
            .unwrap();
    }

    /// Every v1 builtin loads through `require` and answers a representative Node behavior. The
    /// fixture asserts inside JS so the failure text names the broken member.
    #[test]
    fn v1_builtins_answer_node_behavior() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const assert = require('assert');

    const path = require('path');
    assert.ok(path.join('/a', 'b', '..', 'c') === '/a/c', 'path.join');
    assert.ok(path.parse('/a/b.txt').ext === '.txt', 'path.parse');

    const os = require('os');
    assert.ok(typeof os.platform() === 'string' && os.platform().length > 0, 'os.platform');
    assert.ok(typeof os.homedir() === 'string', 'os.homedir');
    assert.ok(os.constants && typeof os.constants === 'object', 'os.constants');

    const util = require('util');
    assert.ok(util.format('%s-%d', 'a', 3) === 'a-3', 'util.format');
    assert.ok(typeof util.promisify === 'function', 'util.promisify augmented');
    assert.ok(typeof util.inspect === 'function', 'util.inspect augmented');
    assert.ok(util.inspect({ a: [1, 2] }) === '{ a: [ 1, 2 ] }', 'util.inspect shape: ' + util.inspect({ a: [1, 2] }));
    assert.ok(util.types.isPromise(Promise.resolve()), 'util.types.isPromise');
    assert.ok(util.types.isDate(new Date()), 'util.types.isDate');

    const crypto = require('crypto');
    const digest = crypto.createHash('sha256').update('abc').digest('hex');
    assert.ok(digest === 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad', 'crypto sha256 vector');
    assert.ok(crypto.randomBytes(16).length === 16, 'crypto.randomBytes');

    const events = require('events');
    const emitter = new events.EventEmitter();
    let heard = 0;
    emitter.on('ping', function (n) { heard += n; });
    emitter.emit('ping', 2);
    emitter.emit('ping', 3);
    assert.ok(heard === 5, 'EventEmitter on/emit');

    const buffer = require('buffer');
    assert.ok(buffer.Buffer.from('aGk=', 'base64').toString() === 'hi', 'Buffer base64');
    assert.ok(buffer.Buffer.concat([buffer.Buffer.from('a'), buffer.Buffer.from('b')]).toString() === 'ab', 'Buffer.concat');

    assert.ok(process.version === 'v24.22.3', 'process.version identity: ' + process.version);
    assert.ok(process.versions.node === '24.22.3', 'process.versions.node');
    assert.ok(typeof process.versions.llrt === 'string', 'process.versions.llrt kept for honesty');
    assert.ok(process.release.name === 'node', 'process.release.name');
    assert.ok(typeof process.cwd === 'function', 'process.cwd');
    assert.ok(typeof process.hrtime.bigint === 'function', 'process.hrtime.bigint');

    // The piped-stdio stub: no isTTY (an upstream host's pipe has none), writes flushing complete
    // lines through the global console — the same channel a reporter's own console.* takes.
    assert.ok(process.stdout !== undefined && process.stderr !== undefined, 'process stdio stubs');
    assert.ok(process.stdout.isTTY === undefined && process.stderr.isTTY === undefined, 'no isTTY on a pipe');
    assert.ok(process.stdout.fd === 1 && process.stderr.fd === 2, 'stdio fds');
    const seen = [];
    const realLog = console.log;
    const realError = console.error;
    console.log = function (line) { seen.push('o:' + line); };
    console.error = function (line) { seen.push('e:' + line); };
    try {
        assert.ok(process.stdout.write('par') === true, 'write returns true');
        assert.ok(seen.length === 0, 'partial line buffers');
        process.stdout.write('tial\ndone\n');
        process.stderr.write('err-line\n');
        process.stdout.end('tail');
        assert.ok(seen.join('|') === 'o:partial|o:done|e:err-line|o:tail', 'stdio line flushing: ' + seen.join('|'));
    } finally {
        console.log = realLog;
        console.error = realError;
    }

    const url = require('url');
    const parsed = new url.URL('https://example.com:8443/p?q=1');
    assert.ok(parsed.hostname === 'example.com' && parsed.port === '8443', 'URL parse');
    const params = new url.URLSearchParams('a=1&a=2');
    assert.ok(params.getAll('a').length === 2, 'URLSearchParams');

    const qs = require('querystring');
    const deep = qs.parse('a=1&a=2&b=hello+world&c=%26');
    assert.ok(Array.isArray(deep.a) && deep.a.length === 2, 'querystring repeated keys');
    assert.ok(deep.b === 'hello world', 'querystring + as space');
    assert.ok(deep.c === '&', 'querystring percent decode');
    assert.ok(qs.stringify({ a: 1, b: 'x y' }) === 'a=1&b=x%20y', 'querystring.stringify: ' + qs.stringify({ a: 1, b: 'x y' }));
    // A leading U+FEFF survives decoding (Node keeps it; a BOM-stripping decoder drops it).
    assert.ok(qs.parse('x=%EF%BB%BFa').x === '\uFEFFa', 'querystring parse BOM: ' + JSON.stringify(qs.parse('x=%EF%BB%BFa').x));
    assert.ok(qs.unescape('left%EF%BB%BFright') === 'left\uFEFFright', 'querystring unescape BOM: ' + JSON.stringify(qs.unescape('left%EF%BB%BFright')));

    const timers = require('timers');
    assert.ok(typeof timers.setTimeout === 'function' && typeof timers.setImmediate === 'function', 'timers surface');

    const fs = require('fs');
    assert.ok(fs.promises && typeof fs.promises.readFile === 'function', 'fs.promises augmented');
    assert.ok(fs.constants && fs.constants.R_OK === 4, 'fs.constants augmented');

    const stream = require('stream');
    const readable = new stream.PassThrough();
    let collected = '';
    readable.on('data', function (chunk) { collected += chunk; });
    readable.on('end', function () { globalThis.__stream_collected = collected; });
    readable.write('hel');
    readable.end('lo');

    const zlib = require('zlib');
    const zipped = zlib.gzipSync(buffer.Buffer.from('rscode'));
    assert.ok(zlib.gunzipSync(zipped).toString() === 'rscode', 'zlib round trip');

    const decoder = require('string_decoder');
    assert.ok(new decoder.StringDecoder('utf8').write(buffer.Buffer.from('ok')) === 'ok', 'StringDecoder');

    const consoleModule = require('console');
    assert.ok(typeof consoleModule.log === 'function', 'console module');

    assert.ok(typeof fetch === 'function', 'fetch global');
    assert.ok(typeof AbortController === 'function', 'AbortController global');
    assert.ok(typeof TextEncoder === 'function' && typeof TextDecoder === 'function', 'Text codecs global');
    assert.ok(new TextDecoder().decode(new TextEncoder().encode('héllo')) === 'héllo', 'Text codec round trip');

    globalThis.__v1_builtins_ok = true;
})()
"#,
            )
            .unwrap();
        assert_eventually(
            &engine,
            "if (globalThis.__stream_collected !== 'hello') throw new Error('stream PassThrough did not deliver: ' + globalThis.__stream_collected);",
        );
        engine
            .eval("if (globalThis.__v1_builtins_ok !== true) throw new Error('v1 fixture incomplete');")
            .unwrap();
    }

    /// Timers actually fire when an eval drives the runtime (design §6.3 lists `timers` in v1).
    #[test]
    fn timers_fire_when_the_runtime_is_driven() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                "globalThis.__timer_log = []; setTimeout(function () { globalThis.__timer_log.push('timeout'); }, 1); setImmediate(function () { globalThis.__timer_log.push('immediate'); });",
            )
            .unwrap();
        assert_eventually(
            &engine,
            "if (globalThis.__timer_log.indexOf('timeout') === -1 || globalThis.__timer_log.indexOf('immediate') === -1) throw new Error('timers pending: ' + globalThis.__timer_log);",
        );
    }

    /// The `path` shim: Node's posix semantics on the cases the test tree and its dependencies
    /// exercise — normalization with dot segments, resolve/join/relative, basename with a suffix,
    /// extname's dotfile rules, parse/format, and the `posix` self-reference `which` reads.
    #[test]
    fn path_shim_answers_node_behavior() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const assert = require('assert');
    const path = require('path');

    assert.strictEqual(path.posix, path, 'posix self-reference');
    assert.strictEqual(path.sep, '/');
    assert.strictEqual(path.delimiter, ':');
    assert.strictEqual(path.win32.sep, '\\');

    assert.strictEqual(path.normalize('/foo/bar//baz/asdf/quux/..'), '/foo/bar/baz/asdf');
    assert.strictEqual(path.normalize('foo//bar/../baz'), 'foo/baz');
    assert.strictEqual(path.normalize(''), '.');
    assert.strictEqual(path.normalize('./foo/./bar'), 'foo/bar');
    assert.strictEqual(path.normalize('/../../etc'), '/etc');
    assert.strictEqual(path.normalize('../../etc'), '../../etc');

    assert.strictEqual(path.join('/foo', 'bar', 'baz/asdf', 'quux', '..'), '/foo/bar/baz/asdf');
    assert.strictEqual(path.join(), '.');
    let threw = null;
    try { path.join('foo', {}, 'bar'); } catch (error) { threw = error; }
    assert.ok(threw instanceof TypeError, 'join rejects non-strings');

    assert.strictEqual(path.resolve('/foo/bar', './baz'), '/foo/bar/baz');
    assert.strictEqual(path.resolve('/foo/bar', '/tmp/file/'), '/tmp/file');
    assert.strictEqual(path.resolve('wwwroot', 'static_files/png/', '../gif/image.gif'),
        process.cwd() + '/wwwroot/static_files/gif/image.gif');

    assert.strictEqual(path.relative('/data/orandea/test/aaa', '/data/orandea/impl/bbb'), '../../impl/bbb');
    assert.strictEqual(path.relative('/', '/foo'), 'foo');
    assert.strictEqual(path.relative('/foo', '/foo'), '');

    assert.strictEqual(path.dirname('/foo/bar/baz/asdf/quux'), '/foo/bar/baz/asdf');
    assert.strictEqual(path.dirname('/foo/bar/'), '/foo');
    assert.strictEqual(path.dirname('foo'), '.');
    assert.strictEqual(path.dirname('/'), '/');

    assert.strictEqual(path.basename('/foo/bar/baz/asdf/quux.html'), 'quux.html');
    assert.strictEqual(path.basename('/foo/bar/baz/asdf/quux.html', '.html'), 'quux');
    assert.strictEqual(path.basename('/foo/bar/'), 'bar');

    assert.strictEqual(path.extname('index.html'), '.html');
    assert.strictEqual(path.extname('index.coffee.md'), '.md');
    assert.strictEqual(path.extname('.profile'), '');
    assert.strictEqual(path.extname('index.'), '.');
    assert.strictEqual(path.extname('foo/bar/baz/noext'), '');

    assert.deepStrictEqual(path.parse('/home/user/dir/file.txt'), {
        root: '/', dir: '/home/user/dir', base: 'file.txt', ext: '.txt', name: 'file',
    });
    assert.strictEqual(path.format({ dir: '/home/user/dir', base: 'file.txt' }), '/home/user/dir/file.txt');
    assert.strictEqual(path.format({ root: '/', base: 'file.txt' }), '/file.txt');
    assert.strictEqual(path.format({ name: 'file', ext: '.txt' }), 'file.txt');

    assert.ok(path.isAbsolute('/foo/bar'));
    assert.ok(!path.isAbsolute('foo/bar'));
    assert.strictEqual(path.toNamespacedPath('/foo/bar'), '/foo/bar');
})()
"#,
            )
            .unwrap();
    }

    /// The real glob 7 the testrunner drives: `glob('**​/**.test.js', { cwd }, cb)` must settle
    /// through the fs shim's callbacks, returning a names array — the regression the fs shim fixes
    /// is glob silently treating the returned promise as its result and never calling back.
    #[test]
    fn glob_settles_through_fs_callbacks() {
        let engine = Engine::new("0.0.0-test");
        let tree = std::env::temp_dir().join(format!("rscode-glob-{}", std::process::id()));
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(tree.join("a.test.js"), "").unwrap();
        std::fs::write(tree.join("sub").join("b.test.js"), "").unwrap();
        std::fs::write(tree.join("other.js"), "").unwrap();
        let source = format!(
            r#"
(function () {{
    const glob = require({glob_path});
    glob('**/**.test.js', {{ cwd: {cwd} }}, function (error, files) {{
        globalThis.__glob_result = {{ error: error && String(error), files: files }};
    }});
}})()
"#,
            glob_path = serde_json::to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../upstream/node_modules/.pnpm/glob@7.2.3/node_modules/glob/glob.js"
            ))
            .unwrap(),
            cwd = serde_json::to_string(&tree.to_string_lossy().into_owned()).unwrap(),
        );
        engine.eval(&source).unwrap();
        assert_eventually(&engine, "globalThis.__glob_result !== undefined");
        engine
            .eval(
                r#"
(function () {
    const result = globalThis.__glob_result;
    if (result.error) throw new Error('glob errored: ' + result.error);
    if (!Array.isArray(result.files)) throw new Error('glob did not return an array: ' + typeof result.files);
    const names = result.files.slice().sort();
    if (names.length !== 2 || names[0] !== 'a.test.js' || names[1] !== 'sub/b.test.js') {
        throw new Error('glob files: ' + JSON.stringify(result.files));
    }
})()
"#,
            )
            .unwrap();
        let _ = std::fs::remove_dir_all(&tree);
    }

    /// The `fs` shim: the callback shape glob 7 drives (readdir/stat/lstat with (error, result)
    /// callbacks), the sync half re-exported from the native module, and `promises` reaching the
    /// native promise module even though the shim shadows `fs`.
    #[test]
    fn fs_shim_answers_node_callbacks() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const assert = require('assert');
    const fs = require('fs');

    // Sync half: the native functions, unchanged.
    const tmp = process.env.TMPDIR || '/tmp';
    const dir = fs.mkdtempSync(tmp + '/rscode-fs-shim-');
    fs.writeFileSync(dir + '/a.txt', 'one');
    fs.writeFileSync(dir + '/b.txt', 'two');
    assert.deepStrictEqual(fs.readdirSync(dir).sort(), ['a.txt', 'b.txt'], 'readdirSync');
    assert.strictEqual(fs.readFileSync(dir + '/a.txt', 'utf8'), 'one', 'readFileSync utf8');
    assert.ok(fs.statSync(dir).isDirectory(), 'statSync isDirectory');
    assert.ok(fs.statSync(dir + '/a.txt').isFile(), 'statSync isFile');
    // realpath resolves through path semantics (no symlink-target normalization — port/notes.md);
    // /tmp is a symlink on macOS, so the contract asserted here is reachability, not identity.
    assert.ok(fs.statSync(fs.realpathSync(dir + '/a.txt')).isFile(), 'realpathSync reachable');

    // Callback half: (error, result) shape, never a returned promise mistaken for the result.
    const seen = [];
    fs.readdir(dir, function (error, entries) {
        seen.push(['readdir', error, Array.isArray(entries) && entries.slice().sort().join(',')]);
    });
    fs.stat(dir + '/a.txt', function (error, stats) {
        seen.push(['stat', error, stats && stats.isFile()]);
    });
    fs.lstat(dir, function (error, stats) {
        seen.push(['lstat', error, stats && stats.isDirectory()]);
    });
    fs.readFile(dir + '/b.txt', 'utf8', function (error, text) {
        seen.push(['readFile', error, text]);
    });
    fs.realpath(dir + '/a.txt', function (error, resolved) {
        seen.push(['realpath', error, typeof resolved === 'string' && fs.statSync(resolved).isFile()]);
    });
    // ENOENT surfaces as the callback's error, not a throw.
    fs.stat(dir + '/missing', function (error, stats) {
        seen.push(['missing', error && error.code, stats === undefined]);
    });
    globalThis.__fs_shim_seen = seen;
    globalThis.__fs_shim_dir = dir;

    // promises is the native module: readdir returns a real promise of entries.
    fs.promises.readdir(dir).then(function (entries) {
        globalThis.__fs_shim_promises = Array.isArray(entries) && entries.length === 2;
        // Cleanup after every async reader has settled (rmSync here would race the callbacks).
        fs.rm(dir, { recursive: true, force: true }, function () {});
    });

    globalThis.__fs_shim_ok = true;
})()
"#,
            )
            .unwrap();
        assert_eventually(&engine, "globalThis.__fs_shim_ok === true");
        assert_eventually(
            &engine,
            "globalThis.__fs_shim_seen && globalThis.__fs_shim_seen.length === 6",
        );
        assert_eventually(&engine, "globalThis.__fs_shim_promises === true");
        engine
            .eval(
                r#"
(function () {
    const seen = globalThis.__fs_shim_seen;
    const byKind = {};
    for (const entry of seen) { byKind[entry[0]] = entry; }
    if (byKind.readdir[1] !== null || byKind.readdir[2] !== 'a.txt,b.txt') throw new Error('readdir cb: ' + JSON.stringify(byKind.readdir));
    if (byKind.stat[1] !== null || byKind.stat[2] !== true) throw new Error('stat cb: ' + JSON.stringify(byKind.stat));
    if (byKind.lstat[1] !== null || byKind.lstat[2] !== true) throw new Error('lstat cb: ' + JSON.stringify(byKind.lstat));
    if (byKind.readFile[1] !== null || byKind.readFile[2] !== 'two') throw new Error('readFile cb: ' + JSON.stringify(byKind.readFile));
    if (byKind.realpath[1] !== null || byKind.realpath[2] !== true) throw new Error('realpath cb: ' + JSON.stringify(byKind.realpath));
    if (byKind.missing[1] !== 'ENOENT' || byKind.missing[2] !== true) throw new Error('missing cb: ' + JSON.stringify(byKind.missing));
})()
"#,
            )
            .unwrap();
    }

    /// The `assert` shim: callable exports (glob's constructor guard), the strictEqual family the
    /// API test suite runs on, deepStrictEqual with prototype and cycle handling, and the
    /// throws/rejects validator forms.
    #[test]
    fn assert_shim_answers_node_behavior() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const assert = require('assert');

    // Bare call: glob does `assert(this instanceof Glob)`.
    assert(true);
    let failed = null;
    try { assert(false); } catch (error) { failed = error; }
    if (!failed || failed.code !== 'ERR_ASSERTION' || failed.name !== 'AssertionError') {
        throw new Error('bare assert did not raise AssertionError: ' + failed);
    }

    assert.strictEqual(1, 1);
    assert.strictEqual(NaN, NaN);
    try { assert.strictEqual(1, '1'); throw new Error('unreachable'); } catch (error) {
        if (error.code !== 'ERR_ASSERTION') throw error;
    }
    assert.notStrictEqual(1, '1');
    assert.equal(1, '1');
    assert.notEqual(1, 2);
    assert.ifError(null);
    assert.ifError(undefined);

    // Deep equality: prototypes, cycles, typed arrays, Map/Set.
    assert.deepStrictEqual({ a: [1, 2], b: new Date(5) }, { a: [1, 2], b: new Date(5) });
    function Klass(v) { this.v = v; }
    try { assert.deepStrictEqual(new Klass(1), { v: 1 }); throw new Error('unreachable'); } catch (error) {
        if (error.code !== 'ERR_ASSERTION') throw error;
    }
    const cycle = { self: null };
    cycle.self = cycle;
    const cycle2 = { self: null };
    cycle2.self = cycle2;
    assert.deepStrictEqual(cycle, cycle2);
    assert.deepStrictEqual(new Map([['k', { n: 1 }]]), new Map([['k', { n: 1 }]]));
    assert.deepStrictEqual(new Set([1, { n: 2 }]), new Set([{ n: 2 }, 1]));
    assert.deepStrictEqual(new Uint8Array([1, 2]), new Uint8Array([1, 2]));
    assert.notDeepStrictEqual({ a: 1 }, { a: 2 });
    assert.deepEqual({ a: 1 }, { a: '1' });
    try { assert.deepStrictEqual({ a: 1 }, { a: '1' }); throw new Error('unreachable'); } catch (error) {
        if (error.code !== 'ERR_ASSERTION') throw error;
    }

    // throws validators: constructor, RegExp, object properties, validation function.
    assert.throws(function () { throw new TypeError('bad type'); }, TypeError);
    assert.throws(function () { throw new Error('specific message'); }, /specific/);
    assert.throws(function () { const e = new Error('x'); e.code = 'ENOENT'; throw e; }, { code: 'ENOENT' });
    assert.throws(function () { throw { n: 4 }; }, function (error) { return error.n === 4; });
    try { assert.throws(function () {}, /x/); throw new Error('unreachable'); } catch (error) {
        if (error.code !== 'ERR_ASSERTION') throw error;
    }
    try { assert.throws(function () { throw new Error('other'); }, /specific/); throw new Error('unreachable'); } catch (error) {
        if (error.code !== 'ERR_ASSERTION' || error.operator !== 'throws') throw error;
    }
    assert.doesNotThrow(function () { return 1; });

    // match / fail / rejects / doesNotReject.
    assert.match('hello world', /wor/);
    try { assert.match('hello', /wor/); throw new Error('unreachable'); } catch (error) {
        if (error.code !== 'ERR_ASSERTION') throw error;
    }
    try { assert.fail('boom'); throw new Error('unreachable'); } catch (error) {
        if (error.message !== 'boom') throw error;
    }
    globalThis.__assert_async = [];
    assert.rejects(Promise.reject(new TypeError('async bad')), TypeError).then(function () {
        globalThis.__assert_async.push('rejects-ok');
    });
    assert.doesNotReject(Promise.resolve(3)).then(function () {
        globalThis.__assert_async.push('doesNotReject-ok');
    });
    assert.rejects(Promise.resolve(1)).then(
        function () { globalThis.__assert_async.push('rejects-missed'); },
        function (error) { if (error.code === 'ERR_ASSERTION') globalThis.__assert_async.push('rejects-caught'); }
    );

    if (require('assert/strict') !== assert.strict) throw new Error('assert/strict alias mismatch');
    if (assert.strict === assert) throw new Error('assert.strict mismatch');
    // `assert.strict` uses the strict implementations under the loose names (Node 24); plain
    // `assert.equal` stays loose.
    var strictThrew = false;
    try { assert.strict.equal(1, '1'); } catch (e) { strictThrew = true; }
    if (!strictThrew) throw new Error('assert.strict.equal is not strict');
    assert.equal(1, '1');

    // `assert.strict` is itself callable (Node's `assert.strict(value)` === `assert.strict.ok`); a
    // plain object would make `assert.strict(true)` throw a TypeError.
    if (typeof assert.strict !== 'function') throw new Error('assert.strict is not callable');
    assert.strict(true);
    var strictCallThrew = false;
    try { assert.strict(false); } catch (e) { strictCallThrew = e.code === 'ERR_ASSERTION'; }
    if (!strictCallThrew) throw new Error('assert.strict(false) did not raise AssertionError');

    globalThis.__assert_shim_ok = true;
})()
"#,
            )
            .unwrap();
        assert_eventually(
            &engine,
            "if (JSON.stringify(globalThis.__assert_async) !== JSON.stringify(['rejects-ok', 'doesNotReject-ok', 'rejects-caught'])) throw new Error('assert async: ' + JSON.stringify(globalThis.__assert_async));",
        );
        engine
            .eval("if (globalThis.__assert_shim_ok !== true) throw new Error('assert fixture incomplete');")
            .unwrap();
    }

    /// `node:`-prefixed specifiers resolve identically to bare ones, for both require and import.
        /// Regression for port.anchor's `InvalidExport` activation failure: llrt's native `process`
    /// module exported every enumerable key of the bootstrap-augmented global process object
    /// against a fixed declare list, so the first bare `require('process')` threw "Tried to
    /// export a value which was not previously declared". The replacement `ProcessBuiltin` must
    /// keep Node's contract — `require('process')` returns the global process object — with the
    /// augmented surface (`nextTick`, EventEmitter methods, stdio) reachable through it, and the
    /// `node:` prefix resolving identically.
    #[test]
    fn process_require_returns_global_with_augmented_surface() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const assert = require('assert');
    const proc = require('process');
    assert.strictEqual(proc, globalThis.process, 'require("process") returns the global object');
    assert.ok(typeof proc.nextTick === 'function', 'nextTick through require');
    assert.ok(typeof proc.on === 'function' && typeof proc.emit === 'function', 'EventEmitter surface');
    assert.ok(proc.stdout && typeof proc.stdout.write === 'function', 'stdout surface');
    assert.strictEqual(proc.release.name, 'node', 'bootstrap release identity');
    assert.strictEqual(require('node:process'), proc, 'node: prefix resolves identically');
    let ticked = false;
    proc.nextTick(function () { ticked = true; });
    if (ticked) throw new Error('nextTick ran synchronously');
})()
"#,
            )
            .unwrap();
    }

    /// `stream/promises` (task 42): the promisified forms of the shim's `pipeline`/`finished`,
    /// required by port.anchor's activation path. Both surfaces must be functions and the
    /// promise form of `pipeline` must resolve on clean completion.
    #[test]
    fn stream_promises_resolves_pipeline_and_finished() {        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const assert = require('assert');
    const promises = require('stream/promises');
    assert.ok(typeof promises.pipeline === 'function', 'pipeline: ' + typeof promises.pipeline);
    assert.ok(typeof promises.finished === 'function', 'finished: ' + typeof promises.finished);
    if (require('node:stream/promises') !== promises) throw new Error('node:stream/promises shim mismatch');
    const { PassThrough } = require('stream');
    const source = new PassThrough();
    const sink = new PassThrough();
    let collected = '';
    sink.on('data', function (chunk) { collected += chunk; });
    promises.pipeline(source, sink).then(
        function () { globalThis.__stream_promises_result = 'ok:' + collected; },
        function (err) { globalThis.__stream_promises_result = 'err:' + err; }
    );
    source.end('piped');
})()
"#,
            )
            .unwrap();
        assert_eventually(
            &engine,
            "if (globalThis.__stream_promises_result !== 'ok:piped') throw new Error('stream/promises pipeline did not resolve: ' + globalThis.__stream_promises_result);",
        );
    }

    /// The `http` shim (FR-011's decision, revisited at task 42): `request`/`get` and the
    /// class surface exist, `node:` resolves identically, `https` is the same client core,
    /// `http.createServer` serves the plain-HTTP server half over `net.Server`, and the
    /// `https` server half keeps the named deferred gap.
    #[test]
    fn http_shim_exposes_client_tier_and_named_server_gap() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const assert = require('assert');
    const http = require('http');
    for (const name of ['request', 'get', 'validateHeaderName', 'validateHeaderValue', 'closeAllConnections', 'closeIdleConnections']) {
        assert.strictEqual(typeof http[name], 'function', 'http.' + name);
    }
    for (const name of ['Agent', 'ClientRequest', 'OutgoingMessage', 'IncomingMessage']) {
        assert.strictEqual(typeof http[name], 'function', 'http.' + name);
    }
    assert.ok(http.globalAgent instanceof http.Agent, 'globalAgent is an Agent');
    assert.ok(Array.isArray(http.METHODS) && http.METHODS.indexOf('GET') !== -1, 'METHODS');
    assert.strictEqual(http.STATUS_CODES[200], 'OK', 'STATUS_CODES');
    assert.strictEqual(http.maxHeaderSize, 16384, 'maxHeaderSize');
    if (require('node:http') !== http) throw new Error('node:http !== http');

    const https = require('https');
    assert.strictEqual(typeof https.request, 'function', 'https.request');
    assert.strictEqual(typeof https.get, 'function', 'https.get');
    assert.ok(https.globalAgent instanceof https.Agent, 'https.globalAgent');
    if (require('node:https') !== https) throw new Error('node:https !== https');
    if (https.request === http.request) throw new Error('https must be its own client core (port 443)');

    // http's server half landed at task 42's second pass: createServer returns an
    // EventEmitter-typed Server with the request listener registered.
    const server = http.createServer(function (req, res) { res.end('ok'); });
    assert.ok(server instanceof http.Server, 'createServer returns an http.Server');
    assert.strictEqual(typeof server.listen, 'function', 'server.listen');
    assert.strictEqual(typeof server.close, 'function', 'server.close');
    assert.strictEqual(typeof server.address, 'function', 'server.address');
    assert.strictEqual(server.listening, false, 'not listening before listen()');

    // The https server half stays the FR-011 named gap.
    for (const fn of [function () { https.createServer(); }, function () { new https.Server(); }, function () { new https.ServerResponse(); }]) {
        let caught = null;
        try {
            fn();
        } catch (error) {
            caught = error;
        }
        if (!caught) throw new Error('https server half did not throw');
        if (caught.name !== 'UnsupportedBuiltin') throw new Error('https server half threw ' + caught.name);
        if (caught.code !== 'ERR_UNSUPPORTED_BUILTIN') throw new Error('https server half missing code');
    }

    // A non-`https:` effective URL is rejected with ERR_INVALID_PROTOCOL before any I/O — including
    // when the plaintext URL arrives through `options.href`, which the input-only guard misses.
    for (const attempt of [
        function () { https.get('http://127.0.0.1/x'); },
        function () { https.request('http://127.0.0.1/x'); },
        function () { https.get('https://127.0.0.1/base', { href: 'http://127.0.0.1/next' }); },
        function () { https.request({ protocol: 'http:', hostname: '127.0.0.1' }); },
    ]) {
        let caught = null;
        try { attempt(); } catch (error) { caught = error; }
        if (!caught) throw new Error('https accepted a plaintext effective URL');
        if (caught.code !== 'ERR_INVALID_PROTOCOL') throw new Error('https plaintext rejection code: ' + caught.code);
    }
})()
"#,
            )
            .unwrap();
    }

    /// The server half end-to-end (task 42's second pass): `http.createServer` over llrt's
    /// `net.Server` parses the request head and Content-Length body, emits `connection` and
    /// `request`, and the shim's own `http.request` client reads the `writeHead`/`end` response —
    /// the shape of an extension's loopback callback receiver (port.anchor's localhost server).
    #[test]
    fn http_server_round_trips_against_shim_client() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const http = require('http');
    globalThis.__http_srv = { stage: 'starting' };
    const server = http.createServer(function (req, res) {
        let body = '';
        req.on('data', function (chunk) { body += chunk; });
        req.on('end', function () {
            globalThis.__http_srv.method = req.method;
            globalThis.__http_srv.url = req.url;
            globalThis.__http_srv.body = body;
            globalThis.__http_srv.probe = req.headers['x-probe'];
            res.writeHead(201, { 'Content-Type': 'text/plain', 'X-Reply': 'yes' });
            res.end('pong');
        });
    });
    server.on('connection', function () { globalThis.__http_srv.connected = true; });
    server.on('error', function (error) { globalThis.__http_srv.stage = 'server-error:' + error; });
    server.listen(0, '127.0.0.1', function () {
        const address = server.address();
        globalThis.__http_srv.port = address && address.port;
        const req = http.request(
            { host: '127.0.0.1', port: address.port, path: '/probe?q=1', method: 'POST', headers: { 'X-Probe': 'yes' } },
            function (res) {
                let collected = '';
                res.setEncoding('utf8');
                res.on('data', function (chunk) { collected += chunk; });
                res.on('end', function () {
                    globalThis.__http_srv.stage = 'done';
                    globalThis.__http_srv.status = res.statusCode;
                    globalThis.__http_srv.reply = res.headers['x-reply'];
                    globalThis.__http_srv.collected = collected;
                    server.closeAllConnections();
                    server.close();
                });
            },
        );
        req.on('error', function (error) { globalThis.__http_srv.stage = 'client-error:' + error; });
        req.end('ping');
    });
})()
"#,
            )
            .unwrap();
        assert_eventually(
            &engine,
            "if (!globalThis.__http_srv || globalThis.__http_srv.stage !== 'done') throw new Error('round trip pending: ' + JSON.stringify(globalThis.__http_srv));",
        );
        engine
            .eval(
                r#"
if (globalThis.__http_srv.method !== 'POST'
    || globalThis.__http_srv.url !== '/probe?q=1'
    || globalThis.__http_srv.body !== 'ping'
    || globalThis.__http_srv.probe !== 'yes'
    || globalThis.__http_srv.status !== 201
    || globalThis.__http_srv.reply !== 'yes'
    || globalThis.__http_srv.collected !== 'pong'
    || globalThis.__http_srv.connected !== true
    || typeof globalThis.__http_srv.port !== 'number') {
    throw new Error('round trip mismatch: ' + JSON.stringify(globalThis.__http_srv));
}
"#,
            )
            .unwrap();
    }

    /// The shim's request path end-to-end: `http.get` against a loopback server (a canned
    /// HTTP/1.1 response over a raw TcpListener — the shape of port.anchor's localhost HEAD
    /// probe) delivers status, headers, and the body through the IncomingMessage stream, and
    /// `res.setEncoding('utf8')` yields string chunks.
    #[test]
    fn http_get_round_trips_against_loopback_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            use std::io::{Read, Write};
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            // Read until the request head is complete (the probe sends no body).
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello")
                .unwrap();
            request
        });

        let engine = Engine::new("0.0.0-test");
        engine
            .eval(&format!(
                r#"
(function () {{
    const http = require('http');
    http.get('http://127.0.0.1:{port}/probe?q=1', function (res) {{
        let body = '';
        res.setEncoding('utf8');
        res.on('data', function (chunk) {{ body += chunk; }});
        res.on('end', function () {{
            globalThis.__http_get_result = res.statusCode + '|' + res.headers['content-type'] + '|' + body + '|' + res.complete;
        }});
    }}).on('error', function (err) {{
        globalThis.__http_get_result = 'err:' + err;
    }});
}})()
"#
            ))
            .unwrap();
        assert_eventually(
            &engine,
            "if (globalThis.__http_get_result !== '200|text/plain|hello|true') throw new Error('http.get did not round-trip: ' + globalThis.__http_get_result);",
        );
        let request = server.join().unwrap();
        let request = String::from_utf8_lossy(&request);
        assert!(
            request.starts_with("GET /probe?q=1 HTTP/1.1"),
            "request line: {request}"
        );
    }

    /// `http.request` with the options-object form and a written body: the request line, method,
    /// header, and buffered body reach the server; `req.end(cb)`'s finish path runs.
    #[test]
    fn http_request_posts_buffered_body() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            use std::io::{Read, Write};
            let mut received = Vec::new();
            let mut buf = [0u8; 1024];
            // Content-Length: 4 — read until head + 4 body bytes arrived.
            loop {
                let n = socket.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&buf[..n]);
                if let Some(pos) = received.windows(4).position(|w| w == b"\r\n\r\n") {
                    if received.len() >= pos + 8 {
                        break;
                    }
                }
            }
            socket
                .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            received
        });

        let engine = Engine::new("0.0.0-test");
        engine
            .eval(&format!(
                r#"
(function () {{
    const http = require('http');
    const req = http.request({{ hostname: '127.0.0.1', port: {port}, path: '/submit', method: 'POST', headers: {{ 'X-Probe': 'yes' }} }}, function (res) {{
        res.resume();
        res.on('end', function () {{
            globalThis.__http_post_result = 'status:' + res.statusCode;
        }});
    }});
    req.on('error', function (err) {{ globalThis.__http_post_result = 'err:' + err; }});
    req.write('po');
    req.end('st', function () {{ globalThis.__http_post_finished = true; }});
}})()
"#
            ))
            .unwrap();
        assert_eventually(
            &engine,
            "if (globalThis.__http_post_result !== 'status:201') throw new Error('http.request did not round-trip: ' + globalThis.__http_post_result);",
        );
        assert_eventually(
            &engine,
            "if (globalThis.__http_post_finished !== true) throw new Error('req.end callback did not run');",
        );
        let received = server.join().unwrap();
        let received = String::from_utf8_lossy(&received);
        assert!(
            received.starts_with("POST /submit HTTP/1.1"),
            "request line: {received}"
        );
        assert!(received.contains("x-probe: yes"), "header: {received}");
        assert!(received.ends_with("post"), "body: {received}");
    }

    /// `class X extends require('events')` must work — the port.anchor bundle subclasses
    /// EventEmitter directly, and a CJS bridge that drops the function nature of the exports
    /// object surfaces here as QuickJS's "parent class must be constructor".
    #[test]
    fn class_extends_events_constructor() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const events = require('events');
    if (typeof events !== 'function') throw new Error('events typeof ' + typeof events);
    if (events !== events.EventEmitter) throw new Error('events !== events.EventEmitter');
    if (typeof events.prototype.on !== 'function') throw new Error('events.prototype.on missing');
    class Probe extends events {
        constructor() { super(); this.made = true; }
    }
    const p = new Probe();
    if (!p.made) throw new Error('extends events: constructor body not run');
    if (typeof p.on !== 'function') throw new Error('extends events: .on not inherited');

    // Same identity contract for `stream` (require('stream') === stream.Stream).
    const stream = require('stream');
    if (typeof stream !== 'function') throw new Error('stream typeof ' + typeof stream);
    if (stream !== stream.Stream) throw new Error('stream !== stream.Stream');
    class SubStream extends stream {
        constructor() { super(); this.made = true; }
    }
    const s = new SubStream();
    if (!s.made) throw new Error('extends stream: constructor body not run');
    if (typeof s.on !== 'function') throw new Error('extends stream: .on not inherited');
    if (typeof stream.Readable !== 'function') throw new Error('stream.Readable missing');
    return 'extends events/stream OK';
})()
"#,
            )
            .expect("class extends require('events')");
    }

    /// llrt's native `net` module (the socket layer the `http` shim's server half rides on):
    /// `createServer` + `listen` on a loopback port accept a connection and echo bytes back.
    #[test]
    fn net_server_accepts_a_loopback_connection() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const net = require('net');
    if (typeof net.createServer !== 'function') throw new Error('net.createServer missing');
    if (typeof net.connect !== 'function') throw new Error('net.connect missing');
    const server = net.createServer(function (socket) {
        socket.on('data', function (chunk) {
            socket.write('pong:' + chunk, function () { socket.end(); });
        });
    });
    server.listen(0, '127.0.0.1', function () {
        const address = server.address();
        if (!address || typeof address.port !== 'number') throw new Error('server.address() broke: ' + JSON.stringify(address));
        const client = net.connect(address.port, '127.0.0.1', function () {
            client.write('ping');
        });
        let body = '';
        client.on('data', function (chunk) { body += chunk; });
        client.on('end', function () {
            globalThis.__net_roundtrip = body;
            server.close();
        });
        client.on('error', function (err) { globalThis.__net_roundtrip = 'err:' + err; });
    });
    server.on('error', function (err) { globalThis.__net_roundtrip = 'err:' + err; });
})()
"#,
            )
            .unwrap();
        assert_eventually(
            &engine,
            "if (globalThis.__net_roundtrip !== 'pong:ping') throw new Error('net round-trip broke: ' + globalThis.__net_roundtrip);",
        );
    }

    /// The `tls` load-time surface (task 42): the module requires, the DEFAULT_* constants are
    /// Node 24's documented values, and every socket/context factory throws the named FR-011 gap
    /// at call time — including `connect`, the one member the port.anchor bundle's WebSocket
    /// dependency invokes.
    #[test]
    fn tls_loads_with_constants_and_call_time_named_gaps() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const assert = require('assert');
    const tls = require('tls');
    if (require('node:tls') !== tls) throw new Error('node:tls !== tls');
    assert.strictEqual(tls.DEFAULT_ECDH_CURVE, 'auto');
    assert.strictEqual(tls.DEFAULT_MAX_VERSION, 'TLSv1.3');
    assert.strictEqual(tls.DEFAULT_MIN_VERSION, 'TLSv1.2');
    assert.ok(tls.DEFAULT_CIPHERS.indexOf('TLS_AES_256_GCM_SHA384') !== -1, 'DEFAULT_CIPHERS');
    for (const name of ['connect', 'createServer', 'createSecureContext', 'checkServerIdentity', 'getCiphers', 'TLSSocket', 'Server', 'SecureContext']) {
        let caught = null;
        try {
            if (typeof tls[name] === 'function') {
                tls[name]();
            } else {
                throw new Error('tls.' + name + ' is not a function: ' + typeof tls[name]);
            }
        } catch (error) {
            caught = error;
        }
        if (!caught) throw new Error('tls.' + name + '() did not throw');
        if (caught.name !== 'UnsupportedBuiltin') throw new Error('tls.' + name + ' threw ' + caught.name);
        if (caught.code !== 'ERR_UNSUPPORTED_BUILTIN') throw new Error('tls.' + name + ' missing code');
        if (caught.message.indexOf('tls') === -1) throw new Error('tls.' + name + ' message names the wrong module');
    }
    let rootCaught = null;
    try {
        void tls.rootCertificates;
    } catch (error) {
        rootCaught = error;
    }
    if (!rootCaught || rootCaught.code !== 'ERR_UNSUPPORTED_BUILTIN') throw new Error('tls.rootCertificates getter must throw the named gap');
})()
"#,
            )
            .unwrap();
    }

    /// The `diagnostics_channel` shim (task 42): channels are named singletons with working
    /// subscribe/publish/unsubscribe, `node:` resolves identically, `tracingChannel(name)` maps the
    /// five `tracing:<name>:*` channels, and `traceSync` publishes start/end around the callback.
    #[test]
    fn diagnostics_channel_pub_sub_and_tracing() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const assert = require('assert');
    const dc = require('diagnostics_channel');
    for (const name of ['channel', 'subscribe', 'unsubscribe', 'Channel', 'TracingChannel', 'tracingChannel']) {
        assert.strictEqual(typeof dc[name], 'function', 'diagnostics_channel.' + name);
    }
    if (require('node:diagnostics_channel') !== dc) throw new Error('node:diagnostics_channel mismatch');

    const ch = dc.channel('probe');
    assert.strictEqual(dc.channel('probe'), ch, 'channel() is a named singleton');
    assert.strictEqual(ch.hasSubscribers, false);
    const seen = [];
    const onMessage = function (message, name) { seen.push(name + ':' + message); };
    ch.subscribe(onMessage);
    assert.strictEqual(ch.hasSubscribers, true);
    ch.publish('one');
    assert.deepStrictEqual(seen, ['probe:one']);
    assert.strictEqual(ch.unsubscribe(onMessage), true);
    assert.strictEqual(ch.unsubscribe(onMessage), false, 'second unsubscribe reports not-found');
    assert.strictEqual(ch.hasSubscribers, false);
    ch.publish('two');
    assert.deepStrictEqual(seen, ['probe:one'], 'no delivery after unsubscribe');
    assert.strictEqual(dc.hasSubscribers('probe'), false, 'module-level query tracks the named channel');
    ch.subscribe(onMessage);
    ch.unsubscribe(onMessage);
    assert.strictEqual(dc.hasSubscribers('probe'), false);

    const tracing = dc.tracingChannel('probe-trace');
    assert.ok(tracing instanceof dc.TracingChannel);
    assert.strictEqual(dc.channel('tracing:probe-trace:start'), tracing.start, 'named tracing channels');
    const events = [];
    tracing.start.subscribe(function () { events.push('start'); });
    tracing.end.subscribe(function () { events.push('end'); });
    const result = tracing.traceSync(function (value) { events.push('fn'); return value * 2; }, {}, null, 21);
    assert.strictEqual(result, 42, 'traceSync returns the callback result');
    assert.deepStrictEqual(events, ['start', 'fn', 'end'], 'traceSync publishes start/end around fn');
})()
"#,
            )
            .unwrap();
    }

    #[test]
    fn node_prefix_resolves_identically() {        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    if (require('node:fs') !== require('fs')) throw new Error('node:fs !== fs');
    if (require('node:querystring') !== require('querystring')) throw new Error('node:querystring shim mismatch');
    if (require('node:stream') !== require('stream')) throw new Error('node:stream shim mismatch');
    if (require('node:events') !== require('events')) throw new Error('node:events shim mismatch');
})()
"#,
            )
            .unwrap();
    }

    /// The `events` shim: Node's own EventEmitter semantics where the ecosystem depends on them —
    /// subclassing by `util.inherits` without a constructor call (mocha's `Suite`), `class
    /// extends` (mocha's `Runner`), once-wrapping, and unlistened 'error' throwing.
    #[test]
    fn events_shim_supports_subclassing() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const assert = require('assert');
    const util = require('util');
    const { EventEmitter } = require('events');

    // mocha's Suite pattern: inherits without EventEmitter.call(this) — state initializes lazily.
    function Suite(title) { this.title = title; }
    util.inherits(Suite, EventEmitter);
    const suite = new Suite('root');
    const seen = [];
    suite.on('pre-require', function (ctx) { seen.push(['pre', ctx, this.title]); });
    suite.emit('pre-require', 'ctx');
    assert.ok(suite instanceof EventEmitter, 'inherits instanceof');
    assert.deepStrictEqual(seen, [['pre', 'ctx', 'root']], 'inherits emit: ' + JSON.stringify(seen));

    // mocha's Runner pattern: class extends with super().
    class Runner extends EventEmitter {
        constructor() { super(); this.kind = 'runner'; }
    }
    const runner = new Runner();
    runner.on('end', function () { seen.push(['end', this.kind]); });
    runner.emit('end');
    assert.deepStrictEqual(seen[1], ['end', 'runner'], 'class extends emit');

    // once wraps once, exposes the original through listeners(), and survives emit copies.
    let onceCalls = 0;
    function original() { onceCalls += 1; }
    runner.once('boom', original);
    assert.deepStrictEqual(runner.listeners('boom'), [original], 'listeners unwraps once');
    runner.emit('boom');
    runner.emit('boom');
    assert.ok(onceCalls === 1 && runner.listenerCount('boom') === 0, 'once fired once');

    // An unlistened 'error' emission throws the error itself.
    let thrown = null;
    try {
        runner.emit('error', new Error('kaboom'));
    } catch (error) {
        thrown = error;
    }
    assert.ok(thrown && thrown.message === 'kaboom', 'error event throws: ' + thrown);

    // events.once resolves with the emission's argument list.
    const pending = require('events').once(runner, 'go');
    runner.emit('go', 1, 'two');
    pending.then(function (args) {
        globalThis.__events_once_args = JSON.stringify(args);
    });

    // Off and eventNames round out the surface the reporters touch.
    runner.on('temp', function () {});
    runner.off('temp', runner.listeners('temp')[0]);
    assert.deepStrictEqual(runner.eventNames().sort(), ['end'], 'eventNames after off: ' + runner.eventNames());

    globalThis.__events_shim_ok = true;
})()
"#,
            )
            .unwrap();
        assert_eventually(
            &engine,
            "if (globalThis.__events_once_args !== '[1,\"two\"]') throw new Error('events.once args: ' + globalThis.__events_once_args);",
        );
        engine
            .eval("if (globalThis.__events_shim_ok !== true) throw new Error('events fixture incomplete');")
            .unwrap();
    }

    /// `module.createRequire` from an ESM entry: the polyfill binds relative specifiers to the
    /// supplied path and builtins load through it (design §6.3's "the module loader itself").
    #[test]
    fn create_require_works_from_esm() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir(
            "create-require",
            &[
                ("helper.js", "exports.answer = 42;"),
                (
                    "entry.mjs",
                    "import { createRequire } from 'module'; import { createRequire as named } from 'node:module'; export function activate() { if (createRequire !== named) throw new Error('module and node:module diverge'); const require2 = createRequire(import.meta.url); const helper = require2('./helper.js'); if (helper.answer !== 42) throw new Error('relative require broke'); const fs = require2('node:fs'); if (typeof fs.readFileSync !== 'function') throw new Error('builtin via createRequire broke'); globalThis.__create_require_ok = true; }",
                ),
            ],
        );
        engine
            .activate_module("acme.createrequire", &dir.join("entry.mjs"), &dir.join("entry.mjs").parent().unwrap(), &[])
            .unwrap();
        engine
            .eval("if (globalThis.__create_require_ok !== true) throw new Error('createRequire fixture incomplete');")
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// FR-011's contract: every deferred builtin throws the named `UnsupportedBuiltin` error — with
    /// the module name in the message — from require, dynamic import, and static import; repeated
    /// loads keep the same error; the engine keeps serving afterwards.
    #[test]
    fn deferred_builtins_throw_named_errors_and_the_host_keeps_running() {
        let mut engine = Engine::new("0.0.0-test");
        // Each eval requires every deferred name exactly once, in one specifier form per channel:
        // llrt's require leaks its in-flight RequireState marker when a deferred require throws, so
        // a second require of the same name inside the SAME eval would hit the stale marker and
        // return an empty object (named gap, port/notes.md). Across evals the engine's post-eval
        // sweep clears the markers, so every eval below sees first-require semantics.
        let per_name_assertions = r#"
    const deferred = ['worker_threads', 'vm', 'http2', 'v8', 'inspector', 'punycode', 'readline', 'repl', 'cluster', 'domain', 'sys', 'wasi', 'trace_events', 'path/win32', 'stream/consumers', 'timers/promises', 'dns/promises', 'readline/promises'];
    for (const name of deferred) {
        const spec = SPEC_FORM === 'node' ? 'node:' + name : name;
        let caught = null;
        try {
            REQUIRE_FN(spec);
        } catch (error) {
            caught = error;
        }
        if (!caught) throw new Error(LABEL + '(' + spec + ') did not throw');
        if (caught.name !== 'UnsupportedBuiltin') throw new Error(LABEL + '(' + spec + ') threw ' + caught.name + ': ' + caught.message);
        if (caught.code !== 'ERR_UNSUPPORTED_BUILTIN') throw new Error(LABEL + '(' + spec + ') missing code');
        if (caught.message.indexOf("'" + name + "'") === -1) throw new Error(LABEL + '(' + spec + ') message names the wrong module: ' + caught.message);
    }
"#;
        for (label, spec_form, require_fn) in [
            ("require", "bare", "require"),
            ("require", "node", "require"),
            (
                "createRequire require",
                "bare",
                "globalThis.__mrequire || (globalThis.__mrequire = require('module').createRequire('/tmp/x/entry.cjs'))",
            ),
            (
                "createRequire require",
                "node",
                "globalThis.__mrequire || (globalThis.__mrequire = require('module').createRequire('/tmp/x/entry.cjs'))",
            ),
        ] {
            engine
                .eval(&format!(
                    "(function () {{ const LABEL = '{label}'; const SPEC_FORM = '{spec_form}'; const REQUIRE_FN = {require_fn};\n{per_name_assertions}\n}})()"
                ))
                .unwrap();
        }

        // Repeated loads across evals: the post-eval sweep cleared the leaked markers, so the same
        // named error comes back — never a loader-consumption fallback or a stale empty module.
        // One specifier per eval: llrt keys RequireState.progress by the stripped name, so a
        // require('vm') followed by require('node:vm') inside ONE eval would hit the marker the
        // first require leaked (the documented same-eval residual gap, port/notes.md).
        for spec in ["vm", "node:vm"] {
            engine
                .eval(&format!(
                    r#"
(function () {{
    let caught = null;
    try {{
        require('{spec}');
    }} catch (error) {{
        caught = error;
    }}
    if (!caught) throw new Error('repeat require({spec}) did not throw');
    if (caught.name !== 'UnsupportedBuiltin') throw new Error('repeat require({spec}) threw ' + caught.name + ': ' + caught.message);
}})()
"#,
                ))
                .unwrap();
        }

        // Dynamic import() of a deferred builtin rejects with the same named error.
        engine
            .eval(
                "import('worker_threads').then(function () { globalThis.__deferred_import = 'resolved'; }, function (error) { globalThis.__deferred_import = error.name + '|' + error.message; });",
            )
            .unwrap();
        assert_eventually(
            &engine,
            r#"if (typeof globalThis.__deferred_import !== 'string') throw new Error('import() unsettled');
if (!globalThis.__deferred_import.startsWith('UnsupportedBuiltin|')) throw new Error('import() rejection was: ' + globalThis.__deferred_import);
if (globalThis.__deferred_import.indexOf("'worker_threads'") === -1) throw new Error('import() message names the wrong module: ' + globalThis.__deferred_import);"#,
        );

        // Static import of a deferred builtin fails activation with the named error, and a CJS
        // extension activates fine afterwards on the same engine (FR-005 + FR-011).
        let dir = fixture_dir(
            "deferred-esm",
            &[(
                "entry.mjs",
                "import 'vm'; export function activate() { globalThis.__never = true; }",
            )],
        );
        let error = engine
            .activate_module("acme.deferred", &dir.join("entry.mjs"), &dir.join("entry.mjs").parent().unwrap(), &[])
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("worker_threads")
                || format!("{error:#}").contains("'vm'"),
            "the static-import failure names the module, got: {error:#}"
        );
        let cjs_dir = fixture_dir(
            "after-deferred",
            &[(
                "entry.js",
                "exports.activate = function () { globalThis.__after_deferred = true; };",
            )],
        );
        engine
            .activate_module("acme.after", &cjs_dir.join("entry.js"), &cjs_dir.join("entry.js").parent().unwrap(), &[])
            .unwrap();
        engine
            .eval("if (globalThis.__after_deferred !== true) throw new Error('engine did not survive a deferred load');")
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&cjs_dir).unwrap();
    }

    /// Environment hygiene (design §6.2/§6.3, P4 item 7): a `.env` file in the extension's directory
    /// is never auto-loaded — `process.env` is exactly the spawned child environment.
    #[test]
    fn dotenv_in_the_extension_directory_is_never_loaded() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir(
            "dotenv",
            &[
                (".env", "RSCODE_DOTENV_MARKER=leaked\n"),
                (
                    "entry.js",
                    "exports.activate = function () { if (process.env.RSCODE_DOTENV_MARKER !== undefined) { throw new Error('.env was auto-loaded'); } globalThis.__dotenv_clean = true; };",
                ),
            ],
        );
        engine
            .activate_module("acme.dotenv", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[])
            .unwrap();
        engine
            .eval("if (globalThis.__dotenv_clean !== true) throw new Error('.env hygiene fixture incomplete');")
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `process.env` reads the live child environment — a variable set in the host process is
    /// visible to the guest. A guest write is guest-local only: llrt's env proxy stores it on the
    /// proxy target and never calls `setenv`, so the host environment is not mutated. That write
    /// divergence from Node is a named gap in `port/notes.md`; the read path (the one design §6.2's
    /// environment hygiene cares about) is exact.
    #[test]
    fn process_env_is_the_live_child_environment() {
        // SAFETY: the test process is single-threaded at this point with respect to env access.
        unsafe { std::env::set_var("RSCODE_ENV_PROBE", "from-host") };
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                "if (process.env.RSCODE_ENV_PROBE !== 'from-host') throw new Error('host env not visible'); process.env.RSCODE_ENV_PROBE_BACK = 'from-guest'; if (process.env.RSCODE_ENV_PROBE_BACK !== 'from-guest') throw new Error('guest env write not visible to the guest');",
            )
            .unwrap();
        assert!(
            std::env::var("RSCODE_ENV_PROBE_BACK").is_err(),
            "llrt's env proxy keeps guest writes guest-local (named gap, port/notes.md)"
        );
        // SAFETY: same single-threaded window as the set_var above.
        unsafe { std::env::remove_var("RSCODE_ENV_PROBE") };
    }

    /// The module loader itself: `module.builtinModules` lists the tier (llrt-native, shims, and
    /// deferred names — Node lists deferred builtins too), and `module.isBuiltin` agrees.
    #[test]
    fn module_module_lists_the_tier() {
        let engine = Engine::new("0.0.0-test");
        engine
            .eval(
                r#"
(function () {
    const m = require('module');
    const list = m.builtinModules;
    for (const name of ['fs', 'path', 'os', 'util', 'crypto', 'events', 'buffer', 'process', 'timers', 'url', 'stream', 'console', 'querystring', 'constants', 'worker_threads', 'vm']) {
        if (list.indexOf(name) === -1) throw new Error('builtinModules missing ' + name);
        if (!m.isBuiltin(name)) throw new Error('isBuiltin false for ' + name);
        if (!m.isBuiltin('node:' + name)) throw new Error('isBuiltin false for node:' + name);
    }
    if (m.isBuiltin('not-a-builtin')) throw new Error('isBuiltin true for a non-builtin');
})()
"#,
            )
            .unwrap();
    }

    /// A recording spawn sink for the attribution test: every bridge call lands here.
    struct RecordingSink {
        spawned: std::sync::Mutex<Vec<(u32, String, String)>>,
        exited: std::sync::Mutex<Vec<u32>>,
    }

    impl crate::spawn::SpawnSink for RecordingSink {
        fn spawned(&self, pid: u32, extension_id: &str, command: &str) {
            self.spawned
                .lock()
                .unwrap()
                .push((pid, extension_id.to_string(), command.to_string()));
        }
        fn exited(&self, pid: u32) {
            self.exited.lock().unwrap().push(pid);
        }
    }

    /// The attributed-spawn chain (design §10.2, FR-021, task 21): a guest `child_process.spawn`
    /// registers the child against the extension stamped as current, and the child's `exit`
    /// unregisters it. The fixture spawns `cat` (which stays alive on its open stdin) so the
    /// registration is observable between spawn and kill.
    #[test]
    fn guest_spawn_is_attributed_and_unregistered_on_exit() {
        let sink = std::sync::Arc::new(RecordingSink {
            spawned: std::sync::Mutex::new(Vec::new()),
            exited: std::sync::Mutex::new(Vec::new()),
        });
        crate::spawn::set_spawn_sink(sink.clone());

        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir(
            "spawn",
            &[(
                "entry.js",
                r#"
const { spawn } = require('child_process');
const child = spawn('cat');
if (typeof child.pid !== 'number') throw new Error('llrt did not set pid synchronously');
globalThis.__spawnedPid = child.pid;
globalThis.__killSpawned = function () { child.kill(); };
// Registered after the shim's own once('exit') listener, so when this flag flips the unregister
// bridge has already run.
child.on('exit', function () { globalThis.__spawnExitSeen = true; });
exports.activate = function () {};
"#,
            )],
        );
        engine
            .activate_module("acme.spawner", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[])
            .unwrap();

        // Registered synchronously at spawn, attributed to the activating extension.
        {
            let spawned = sink.spawned.lock().unwrap();
            assert_eq!(
                spawned.len(),
                1,
                "exactly one spawn registered: {spawned:?}"
            );
            assert_eq!(spawned[0].1, "acme.spawner");
            assert_eq!(spawned[0].2, "cat");
        }
        let pid = sink.spawned.lock().unwrap()[0].0;

        // Kill the child and drive the runtime until the exit event unregisters it.
        engine.eval("globalThis.__killSpawned()").unwrap();
        assert_eventually(
            &engine,
            "if (!globalThis.__spawnExitSeen) { throw new Error('exit not yet'); }",
        );
        // The shim unregisters from its own once('exit') listener; llrt also emits 'exit' to guest
        // listeners, so arm one for the poll above to observe.
        let exited = sink.exited.lock().unwrap();
        assert!(
            exited.contains(&pid),
            "exit did not unregister pid {pid}: {exited:?}"
        );

        crate::spawn::clear_spawn_sink();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
