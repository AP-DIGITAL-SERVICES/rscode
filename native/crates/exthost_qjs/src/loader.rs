//! Task 18's `vscode` interception and CommonJS-resolution verification (design §6.2/§6.4).
//!
//! The `vscode` specifier is intercepted at the **resolver** (not a require.cache pre-seed): a resolve hook
//! registered with llrt's native machinery short-circuits `vscode`/`node:vscode` to a synthetic facade URL,
//! and a load hook serves the facade's ESM source for that URL. Everything else defers to llrt's own
//! resolver and loader, so Node's CommonJS resolution — relative paths, the `node_modules` walk, package.json
//! `main`/`exports`/`browser`, directory `index.js`, JSON modules — keeps its native semantics; the
//! conformance tests below exercise that chain rather than reimplement it.
//!
//! Proposed-API gating mirrors upstream's `checkProposedApiEnabled` (extensions.ts:341): the facade reads the
//! current extension's `{ id, enabledApiProposals }` slot (stamped by `activate_module`, since llrt's resolve
//! hook never reports the requiring file) and calls the `__rscodeCheckProposedApi` bridge here, which answers
//! through `guest_proposed_api` so the error text is byte-identical to upstream's.
//!
//! The CJS wrapper variables are resolved without a Node-style prepended wrapper (which a load-hook
//! short-circuit cannot inject, since it always compiles ESM): llrt's native CJS path already binds
//! `require`/`module`/`exports` name-keyed per module, and `install` adds `__filename`/`__dirname` as
//! name-keyed accessors beside them (see `filename_global`/`dirname_global`).

use std::sync::Mutex;

use llrt_core::modules::CJS_IMPORT_PREFIX;
use llrt_core::object::Accessor;
use llrt_core::prelude::Func;
use llrt_core::{Array, Ctx, Exception, Object, Result, Value};
use llrt_utils::ctx::CtxExt;

use crate::guest_proposed_api;

/// The synthetic module URL the resolve hook short-circuits `vscode` to. Not a real path; the load hook
/// recognizes it and serves the facade source, so the specifier never touches the filesystem.
pub const VSCODE_FACADE_URL: &str = "rscode:vscode-facade";

/// The facade module source (ESM), served by the load hook for `VSCODE_FACADE_URL`.
const VSCODE_FACADE_SOURCE: &str = include_str!("polyfills/vscode_facade.js");

/// The hook installer: registers the resolve/load pair with llrt's native machinery.
const LOADER_INSTALL_SOURCE: &str = include_str!("polyfills/loader_install.js");

/// The attach-time global installer: publishes the facade URL/source, the native `registerHooks` function,
/// and the `__rscodeCheckProposedApi` bridge, then evaluates the hook installer. Registered on the
/// `ModuleBuilder` so it runs inside `Vm::new` — after llrt's module init and the builtin-hook install,
/// before any guest code — keeping one ordered install sequence: the builtin hooks were registered first
/// and defer to these via their own `nextResolve`/`nextLoad`, so a deferred builtin still throws its named
/// error before `vscode` is ever considered.
pub fn install(ctx: &Ctx<'_>) -> Result<()> {
    let globals = ctx.globals();
    globals.set("__rscodeVscodeFacadeUrl", VSCODE_FACADE_URL)?;
    globals.set("__rscodeVscodeFacadeSource", VSCODE_FACADE_SOURCE)?;
    globals.set(
        "__rscodeNativeRegisterHooks",
        Func::from(llrt_core::modules::module::register_hooks),
    )?;
    globals.set("__rscodeCheckProposedApi", Func::from(check_proposed_api))?;
    // The facade's RPC transport (design §6.4, task 22): `__rscodeRpcSend` queues a facade→parent
    // call for the session to issue on its Client; `__rscodeHostCallSettled` queues the outcome of
    // an async parent→facade call for the session to answer. Both are plain queues in `crate::rpc`;
    // the session drains them after every eval.
    globals.set("__rscodeRpcSend", Func::from(rpc_send))?;
    globals.set("__rscodeHostCallSettled", Func::from(host_call_settled))?;
    // The `.node` N-API addon loader (design §7, rust-exthost task 26): the load hook calls this for a
    // resolved `.node` path; the returned namespace object becomes the addon module's exports.
    globals.set(
        "__rscodeLoadNativeModule",
        Func::from(load_native_module),
    )?;
    // Node's CJS wrapper variables (the `loader.rs` header's named gap): llrt binds `require`/`module`/
    // `exports` as name-keyed globals but never defines `__dirname`/`__filename`. Install them the same
    // way — an accessor that reads the currently-running module's name (`__cjs:<abs path>` for a required
    // CJS module, `file://<abs path>` for an ESM one) and derives the absolute file path. Because the
    // getter resolves through the module name, a closure defined in one module keeps its own directory
    // even when invoked later from another (the same reason llrt's `require` works inside callbacks).
    globals.prop(
        "__filename",
        Accessor::new_get(filename_global).configurable().enumerable(),
    )?;
    globals.prop(
        "__dirname",
        Accessor::new_get(dirname_global).configurable().enumerable(),
    )?;
    ctx.eval::<(), _>(LOADER_INSTALL_SOURCE)?;
    Ok(())
}

/// The currently-running module's absolute file path, or `.` when the engine reports no name — the same
/// fallback `CtxExt` uses. `__cjs:<abs path>` (a required CJS module) and `file://<abs path>` (an ESM
/// one) both reduce to the path Node's `__filename` would report.
fn current_module_file(ctx: Ctx<'_>) -> String {
    let name = ctx
        .get_script_or_module_name()
        .unwrap_or_else(|_| ".".to_string());
    name.trim_start_matches(CJS_IMPORT_PREFIX)
        .trim_start_matches("file://")
        .to_string()
}

/// `__filename`: the running module's file path.
fn filename_global(ctx: Ctx<'_>) -> String {
    current_module_file(ctx)
}

/// `__dirname`: the running module's directory. A bare file name with no directory keeps the file name, so
/// a module reached through a synthetic (non-path) name still reads back something stable.
fn dirname_global(ctx: Ctx<'_>) -> String {
    let file = current_module_file(ctx);
    std::path::Path::new(&file)
        .parent()
        .map(|dir| dir.to_string_lossy().into_owned())
        .filter(|dir| !dir.is_empty())
        .unwrap_or(file)
}

/// The native-addon loader exthost_rt plugs in (design §7, rust-exthost task 26): given the live
/// engine context and a resolved absolute `.node` path, answer the addon's exports object as a JS
/// value. Process-wide for the same reason the RPC queues are (`rpc.rs`): llrt's `with_global`
/// takes plain `fn` pointers, so the bridge below cannot capture per-engine state. The dependency
/// direction is design §3.2's — `exthost_qjs` exposes the slot and `exthost_rt` fills it with its
/// `exthost_napi::load_addon` closure; `exthost_qjs` never names `exthost_napi`.
pub type NativeLoaderFn = for<'js> fn(&Ctx<'js>, &str) -> Result<Value<'js>>;

/// The installed loader; `None` until `exthost_rt` constructs its engine adapter.
static NATIVE_LOADER: Mutex<Option<NativeLoaderFn>> = Mutex::new(None);

/// Install the native-addon loader. Called once by `exthost_rt` at engine construction; a repeat
/// call overwrites (tests that build several engines in one process).
pub fn set_native_loader(loader: NativeLoaderFn) {
    *NATIVE_LOADER.lock().expect("native loader slot locks") = Some(loader);
}

/// The `__rscodeLoadNativeModule(path)` bridge: hand a resolved absolute `.node` path to the
/// installed loader, answer the exports object, and record the load for the session's Window log
/// (NFR-008). Without an installed loader the throw names the missing seam rather than crashing —
/// FR-006's named-error contract, same as the deferred-symbol walk.
fn load_native_module(ctx: Ctx<'_>, path: String) -> Result<Value<'_>> {
    let loader = *NATIVE_LOADER.lock().expect("native loader slot locks");
    let Some(loader) = loader else {
        let exception = Exception::from_message(
            ctx.clone(),
            "no native addon loader is installed (exthost_rt did not plug the exthost_napi seam)",
        )?;
        return Err(ctx.throw(exception.into_value()));
    };
    let exports = loader(&ctx, &path)?;
    let extension_id = ctx
        .globals()
        .get::<_, Object>("__rscodeCurrentExtension")
        .and_then(|slot| slot.get::<_, String>("id"))
        .unwrap_or_else(|_| "<unknown>".to_string());
    crate::native_load::record(extension_id, path);
    Ok(exports)
}

/// The `__rscodeRpcSend(proxy, method, argsJson)` bridge: queue one facade→parent call, answer the
/// local id the facade's pending-promise map keys on.
fn rpc_send(proxy: String, method: String, args: String) -> u32 {
    crate::rpc::send_guest_call(proxy, method, args)
}

/// The `__rscodeHostCallSettled(callId, ok, payloadJson)` bridge: queue an async host→guest call's
/// outcome; the session answers the wire request it parked for it.
fn host_call_settled(call_id: u32, ok: bool, payload: String) {
    crate::rpc::host_call_settled(call_id, ok, payload);
}

/// The `__rscodeCheckProposedApi(id, enabledApiProposals, proposal)` bridge: `None` (JS `null`) when the
/// proposal is allowed, the exact upstream error string when it is not. The facade throws whatever string
/// comes back, so the guest-facing message is byte-identical to extensions.ts:341.
fn check_proposed_api(
    id: String,
    enabled_api_proposals: Option<Array<'_>>,
    proposal: String,
) -> Result<Option<String>> {
    let proposals: Vec<String> = match enabled_api_proposals {
        Some(array) => array.iter::<String>().collect::<Result<Vec<String>>>()?,
        None => Vec::new(),
    };
    // `None` (no allowlist) and `Some(&[])` (empty allowlist) both gate identically here; the empty-array
    // vs `[]` rendering distinction lives in `guest_proposed_api` and is exercised by its own unit test.
    Ok(guest_proposed_api::check_proposed_api_enabled(&id, Some(&proposals), &proposal).err())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use crate::Engine;

    /// A unique temp dir per fixture (parallel tests share the process id, so the tag disambiguates).
    fn fixture_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qjs-t18-{tag}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(dir: &Path, rel: &str, body: &str) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    /// Task 18 (1): an unmodified CommonJS extension resolves and activates through llrt's native
    /// resolution chain, untouched by the `vscode` interception — bare `node_modules` specifiers with
    /// package.json `main`, a dependency's **nested** `node_modules` shadowing the top-level copy (and the
    /// upward walk that finds it), a JSON module, and a directory-as-entry `index.js`. The same entry also
    /// The regression the facade tests above can't reach: vscode.git requires the ESM-only
    /// `file-type` package from CJS at module scope, resolving through the hoisted ref node_modules
    /// and the `exports` map's `import`/`module-sync` conditions — plus `file-type`'s own transitive
    /// imports of `token-types`/`@tokenizer/inflate`, whose `"exports": "./lib/index.js"` string
    /// shorthand llrt's `package_exports_resolve` cannot read. A probe module written into the real
    /// extensions/git/out requires the package and records the namespace it got back, so a resolved
    /// path whose own import graph is broken would still fail here.
    #[test]
    fn require_esm_only_file_type_from_cjs() {
        let probe = concat!(
            env!("HOME"),
            "/Developer/vscode-ref-1.151.0/extensions/git/out/____probe____.js"
        );
        if !std::path::Path::new(probe).exists() {
            eprintln!("probe not present; skipping");
            return;
        }
        let engine = Engine::new("0.0.0-test");
        let source = format!("require({});", serde_json::to_string(probe).unwrap());
        engine.eval(&source).unwrap();
        let out = std::fs::read_to_string("/tmp/rscode-file-type-probe.txt")
            .unwrap_or_else(|_| "probe wrote nothing".to_owned());
        assert!(
            out.starts_with("require=OK kind=object"),
            "file-type require probe: {out}"
        );
        for key in ["fileTypeFromFile", "fileTypeFromBuffer", "FileTypeParser"] {
            assert!(out.contains(key), "missing export {key} in: {out}");
        }
    }

    #[test]
    fn cjs_resolution_chain_matches_node() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir("resolve");
        write(
            &dir,
            "entry.js",
            "const vscode = require('vscode');\n\
             const words = require('words');\n\
             const shouter = require('shouter');\n\
             const data = require('./data.json');\n\
             const lib = require('./lib');\n\
             exports.activate = function () {\n\
             \x20 if (vscode.version !== '0.0.0-test') throw new Error('facade version broke');\n\
             \x20 if (words.word !== 'hello') throw new Error('bare specifier main broke: ' + words.word);\n\
             \x20 if (shouter.shout !== 'NESTED') throw new Error('nested shadowing broke: ' + shouter.shout);\n\
             \x20 if (data.answer !== 42) throw new Error('json require broke');\n\
             \x20 if (lib.kind !== 'directory-entry') throw new Error('directory index broke');\n\
             };",
        );
        write(&dir, "data.json", "{ \"answer\": 42 }");
        write(&dir, "lib/index.js", "exports.kind = 'directory-entry';");
        // A bare specifier resolved through package.json `main`.
        write(
            &dir,
            "node_modules/words/package.json",
            "{ \"name\": \"words\", \"version\": \"1.0.0\", \"main\": \"index.js\" }",
        );
        write(
            &dir,
            "node_modules/words/index.js",
            "exports.word = 'hello';",
        );
        // A dependency whose own nested node_modules copy shadows the top-level one: `shout.js` walks up
        // from its own directory and must find `nested`, while the entry's top-level require sees `hello`.
        write(
            &dir,
            "node_modules/shouter/package.json",
            "{ \"name\": \"shouter\", \"version\": \"2.0.0\", \"main\": \"shout.js\" }",
        );
        write(
            &dir,
            "node_modules/shouter/shout.js",
            "const words = require('words'); exports.shout = words.word.toUpperCase();",
        );
        write(
            &dir,
            "node_modules/shouter/node_modules/words/package.json",
            "{ \"name\": \"words\", \"version\": \"9.9.9\", \"main\": \"index.js\" }",
        );
        write(
            &dir,
            "node_modules/shouter/node_modules/words/index.js",
            "exports.word = 'nested';",
        );

        engine
            .activate_module("acme.resolver", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[])
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Task 18 (3): the proposed-API gate, both directions, through the one process-wide facade module.
    /// Extension A declares the proposal and passes; extension B activates afterwards through the same
    /// cached facade and is rejected with upstream's exact text **naming B** — the lazy-slot proof that
    /// gating follows the activating extension (the facade was first evaluated during A's activation, so a
    /// captured slot would name A forever).
    /// Task 42's port.anchor smoke path reads `window.activeColorTheme.kind` at activation; the
    /// facade reports the host's default workbench theme (vs-dark → Dark) until a theme feed lands,
    /// and the enum/event surface must match vscode.d.ts.
    #[test]
    fn facade_exposes_active_color_theme() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir("color-theme");
        write(
            &dir,
            "entry.js",
            "const vscode = require('vscode');\n\
             exports.activate = function () {\n\
             \x20 if (typeof vscode.ColorThemeKind !== 'object') throw new Error('ColorThemeKind missing');\n\
             \x20 if (vscode.ColorThemeKind.Light !== 1 || vscode.ColorThemeKind.Dark !== 2 ||\n\
             \x20     vscode.ColorThemeKind.HighContrast !== 3 || vscode.ColorThemeKind.HighContrastLight !== 4) {\n\
             \x20   throw new Error('ColorThemeKind values differ from vscode.d.ts');\n\
             \x20 }\n\
             \x20 const theme = vscode.window.activeColorTheme;\n\
             \x20 if (!theme || theme.kind !== vscode.ColorThemeKind.Dark) throw new Error('activeColorTheme.kind broke');\n\
             \x20 if (typeof vscode.window.onDidChangeActiveColorTheme !== 'function') throw new Error('color-theme event missing');\n\
             \x20 vscode.window.onDidChangeActiveColorTheme(() => {});\n\
             \x20 if (require('vscode').window.activeColorTheme !== theme) throw new Error('theme identity unstable');\n\
             };",
        );
        let entry = dir.join("entry.js");
        engine.activate_module("acme.theme", &entry, &entry.parent().unwrap(), &[]).unwrap();
    }

    /// Task 42's port.anchor smoke path subscribes to `env.onDidChangeTelemetryEnabled` at
    /// activation scope; the facade reports telemetry as disabled (the host's session init carries
    /// no consent signal) with a subscribable, never-firing change event, matching vscode.d.ts's
    /// surface shape.
    #[test]
    fn facade_exposes_telemetry_surface() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir("telemetry");
        write(
            &dir,
            "entry.js",
            "const vscode = require('vscode');\n\
             exports.activate = function () {\n\
             \x20 if (vscode.env.isTelemetryEnabled !== false) throw new Error('isTelemetryEnabled broke');\n\
             \x20 if (typeof vscode.env.onDidChangeTelemetryEnabled !== 'function') throw new Error('telemetry event missing');\n\
             \x20 const sub = vscode.env.onDidChangeTelemetryEnabled(() => {});\n\
             \x20 if (typeof sub.dispose !== 'function') throw new Error('event subscription disposable missing');\n\
             \x20 sub.dispose();\n\
             \x20 if (require('vscode').env.onDidChangeTelemetryEnabled !== vscode.env.onDidChangeTelemetryEnabled) {\n\
             \x20   throw new Error('telemetry event identity unstable');\n\
             \x20 }\n\
             };",
        );
        let entry = dir.join("entry.js");
        engine.activate_module("acme.telemetry", &entry, &entry.parent().unwrap(), &[]).unwrap();
    }

    /// Task 42's port.anchor smoke path registers its sidebar through
    /// `window.registerWebviewViewProvider`; the facade registers with MainThreadWebviewViews and a
    /// later `$resolveWebviewView` host call must reach the provider's `resolveWebviewView`.
    #[test]
    fn facade_registers_and_resolves_webview_view_provider() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir("webview-view");
        write(
            &dir,
            "entry.js",
            "const vscode = require('vscode');\n\
             exports.activate = function () {\n\
             \x20 let resolved = null;\n\
             \x20 const disposable = vscode.window.registerWebviewViewProvider('acme.sidebar', {\n\
             \x20   resolveWebviewView(view, context, state) {\n\
             \x20     if (view.viewType !== 'acme.sidebar') throw new Error('viewType mismatch');\n\
             \x20     if (typeof view.webview.postMessage !== 'function') throw new Error('webview shape broke');\n\
             \x20     if (typeof view.onDidChangeVisibility !== 'function') throw new Error('visibility event missing');\n\
             \x20     resolved = { title: view.title, state };\n\
             \x20     view.webview.html = '<p>hi</p>';\n\
             \x20   },\n\
             \x20 }, { webviewOptions: { retainContextWhenHidden: true } });\n\
             \x20 if (typeof disposable.dispose !== 'function') throw new Error('registration disposable missing');\n\
             \x20 let threw = false;\n\
             \x20 try { vscode.window.registerWebviewViewProvider('acme.sidebar', { resolveWebviewView() {} }); }\n\
             \x20 catch (e) { threw = /already registered/.test(e.message); }\n\
             \x20 if (!threw) throw new Error('double registration did not throw');\n\
             \x20 globalThis.__resolved = resolved;\n\
             };",
        );
        let entry = dir.join("entry.js");
        engine.activate_module("acme.views", &entry, &entry.parent().unwrap(), &[]).unwrap();

        // The main side's resolve call reaches the provider; the answer carries the html the provider
        // assigned (extHostWebviewViews.ts `$resolveWebviewView` resolves with the webview's html, as
        // `$deserializeWebviewPanel` does), and the assignment itself crosses as one coalesced
        // MainThreadWebviews.$setHtml for the panel entry the view resolved into.
        let resolved = engine
            .host_call(
                "ExtHostWebviewViews",
                "$resolveWebviewView",
                r#"["webview-view-1", "acme.sidebar", "Sidebar", null]"#,
            )
            .unwrap()
            .expect("facade serves $resolveWebviewView");
        let outcome: serde_json::Value = serde_json::from_str(&resolved).expect("resolve outcome is JSON");
        let value = if outcome["settled"] == true {
            assert_eq!(outcome["ok"], true, "$resolveWebviewView failed: {resolved}");
            outcome["value"].clone()
        } else {
            let (_, ok, payload) = engine
                .take_host_settlements()
                .into_iter()
                .next()
                .expect("resolve settled");
            assert!(ok, "$resolveWebviewView failed: {payload}");
            serde_json::from_str(&payload).unwrap()
        };
        assert_eq!(value, "<p>hi</p>", "resolve answers the webview html");
        let calls = engine.take_guest_calls();
        assert!(
            calls.iter().any(|call| call.proxy == "MainThreadWebviewViews" && call.method == "$registerWebviewViewProvider"),
            "$registerWebviewViewProvider was forwarded"
        );
        let set_html = calls.iter().find(|call| call.proxy == "MainThreadWebviews" && call.method == "$setHtml");
        let set_html = set_html.expect("the html assignment crosses as $setHtml");
        let args: serde_json::Value = serde_json::from_str(&set_html.args).unwrap_or_default();
        assert_eq!(args.get(0).and_then(|a| a.as_str()), Some("webview-view-1"));
        assert_eq!(args.get(1).and_then(|a| a.as_str()), Some("<p>hi</p>"));
    }

    /// Task 42's port.anchor smoke path registers a URI handler (`window.registerUriHandler`)
    /// at activation; the facade registers with MainThreadUrls as (handle, extensionId, label),
    /// rejects a second handler for the same extension, and an `ExtHostUrls.$handleExternalUri`
    /// feed revives the wire URI DTO and reaches the handler.
    #[test]
    fn facade_registers_uri_handler_and_feeds_external_uris() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir("uri-handler");
        write(
            &dir,
            "entry.js",
            "const vscode = require('vscode');\n\
             exports.activate = function () {\n\
             \x20 let seen = null;\n\
             \x20 const disposable = vscode.window.registerUriHandler({\n\
             \x20   handleUri(uri) {\n\
             \x20     if (!(uri instanceof vscode.Uri)) throw new Error('uri not revived');\n\
             \x20     seen = { scheme: uri.scheme, authority: uri.authority, path: uri.path, query: uri.query };\n\
             \x20   },\n\
             \x20 });\n\
             \x20 if (typeof disposable.dispose !== 'function') throw new Error('registration disposable missing');\n\
             \x20 let threw = false;\n\
             \x20 let caught = '';\n\
             \x20 try { vscode.window.registerUriHandler({ handleUri() {} }); }\n\
             \x20 catch (e) { caught = String(e && e.message); threw = /already registered/.test(caught); }\n\
             \x20 if (!threw) throw new Error('double registration did not throw: ' + caught);\n\
             \x20 globalThis.__seen = () => seen;\n\
             };",
        );
        let entry = dir.join("entry.js");
        engine.activate_module("acme.uris", &entry, &entry.parent().unwrap(), &[]).unwrap();

        engine
            .feed(
                "ExtHostUrls",
                "$handleExternalUri",
                r#"[0,{"scheme":"vscode","authority":"acme.uris","path":"/anchor/s/abc","query":"token=1"}]"#,
            )
            .unwrap();
        // The feed dispatches the handler on a microtask; assert through a throwing eval so the
        // guest's own observation is the pass/fail signal (eval surfaces a guest throw as Err).
        engine
            .eval(
                "const seen = globalThis.__seen();\n\
                 if (!seen) throw new Error('handler never ran');\n\
                 if (seen.path !== '/anchor/s/abc' || seen.query !== 'token=1' || seen.authority !== 'acme.uris') {\n\
                 \x20 throw new Error('revived URI mismatch: ' + JSON.stringify(seen));\n\
                 }",
            )
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The activation context carries a real `vscode.Uri` for `extensionUri` (and `extension.extensionUri`):
    /// the anchor extension reads `context.extensionUri.fsPath` to locate its bundled CLI (`port.anchor`
    /// `getCliPath`), and a plain object without `fsPath` makes that `undefined` — the exact failure the
    /// packaged anchor hit on the Rust host once the startup-finished sweep brought it up. `fsPath` is the
    /// POSIX path unchanged, as upstream's `uriToFsPath(uri, false)`. The storage/log URIs come from the
    /// init payload's environment (the anchor's `context.globalStorageUri.fsPath`).
    #[test]
    fn activation_context_extension_uri_is_a_real_uri_with_fs_path() {
        let mut engine = Engine::new("0.0.0-test");
        // The init payload the session would feed: environment storage homes plus the workspace id, the
        // inputs `storageUris` joins into the context's `globalStorageUri`/`storageUri`/`logUri`.
        engine
            .eval(
                "globalThis.__rscodeState.session = { environment: {\n\
                 \x20 globalStorageHome: { scheme: 'file', authority: '', path: '/ud/User/globalStorage' },\n\
                 \x20 workspaceStorageHome: { scheme: 'file', authority: '', path: '/ud/User/workspaceStorage' },\n\
                 \x20 logsLocation: { scheme: 'file', authority: '', path: '/ud/logs' },\n\
                 }, workspace: { id: 'ws1' } };\n\
                 globalThis.__rscodeState.workspace = { id: 'ws1' };",
            )
            .unwrap();
        let dir = fixture_dir("context-uri");
        write(
            &dir,
            "entry.js",
            "const vscode = require('vscode');\n\
             exports.activate = function (context) {\n\
             \x20 if (!(context.extensionUri instanceof vscode.Uri)) throw new Error('extensionUri is not a vscode.Uri');\n\
             \x20 if (typeof context.extensionUri.fsPath !== 'string' || !context.extensionUri.fsPath) throw new Error('extensionUri.fsPath is not a non-empty string');\n\
             \x20 if (typeof context.extensionPath !== 'string' || !context.extensionPath) throw new Error('context.extensionPath is not a non-empty string');\n\
             \x20 if (context.extensionPath !== context.extensionUri.fsPath) throw new Error('context.extensionPath != extensionUri.fsPath');\n\
             \x20 if (!(context.extension.extensionUri instanceof vscode.Uri)) throw new Error('extension.extensionUri is not a vscode.Uri');\n\
             \x20 if (!(context.globalStorageUri instanceof vscode.Uri) || context.globalStorageUri.fsPath !== '/ud/User/globalStorage/acme.ctx') throw new Error('globalStorageUri ' + (context.globalStorageUri && context.globalStorageUri.fsPath));\n\
             \x20 if (!(context.storageUri instanceof vscode.Uri) || context.storageUri.fsPath !== '/ud/User/workspaceStorage/ws1/acme.ctx') throw new Error('storageUri ' + (context.storageUri && context.storageUri.fsPath));\n\
             \x20 if (!(context.logUri instanceof vscode.Uri) || context.logUri.fsPath !== '/ud/logs/acme.ctx') throw new Error('logUri ' + (context.logUri && context.logUri.fsPath));\n\
             \x20 globalThis.__ctxPath = context.extensionUri.fsPath;\n\
             };",
        );
        let entry = dir.join("entry.js");
        engine.activate_module("acme.ctx", &entry, &dir, &[]).unwrap();
        let expected = dir.canonicalize().unwrap().to_string_lossy().replace('\\', "/");
        engine
            .eval(&format!(
                "if (globalThis.__ctxPath !== {}) throw new Error('fsPath ' + globalThis.__ctxPath + ' != {}');",
                serde_json::to_string(&expected).unwrap(),
                expected,
            ))
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Task 42's port.anchor smoke path registers a code action provider at activation; the
    /// facade registers with MainThreadLanguageFeatures as (handle, selector, metadata,
    /// displayName, extensionId, supportsResolve=false), and an `ExtHostLanguageFeatures
    /// $provideCodeActions` request reaches the provider with a revived document, range and
    /// context, returning the cached DTO list the host's light bulb renders.
    #[test]
    fn facade_registers_code_actions_provider_and_provides_actions() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir("code-actions");
        write(
            &dir,
            "entry.js",
            "const vscode = require('vscode');\n\
             exports.activate = function () {\n\
             \x20 let call = null;\n\
             \x20 const disposable = vscode.languages.registerCodeActionsProvider('javascript', {\n\
             \x20   provideCodeActions(document, range, context, token) {\n\
             \x20     call = { uri: document.uri.toString(), line: range.start.line, trigger: context.trigger };\n\
             \x20     const fix = new vscode.CodeAction('Fix it', vscode.CodeActionKind.QuickFix);\n\
             \x20     fix.command = { command: 'acme.fix', title: 'Fix it', arguments: [1] };\n\
             \x20     return [fix];\n\
             \x20   },\n\
             \x20 }, { providedCodeActionKinds: [vscode.CodeActionKind.QuickFix] });\n\
             \x20 if (typeof disposable.dispose !== 'function') throw new Error('registration disposable missing');\n\
             \x20 globalThis.__call = () => call;\n\
             };",
        );
        let entry = dir.join("entry.js");
        engine.activate_module("acme.actions", &entry, &entry.parent().unwrap(), &[]).unwrap();
        // Documents the host has open arrive through the ExtHostDocumentsAndEditors delta feed;
        // the facade answers makeTextDocument only for known documents, so feed the open file.
        engine.feed(
            "ExtHostDocumentsAndEditors",
            "$acceptDocumentsAndEditorsDelta",
            r#"[{"addedDocuments":[{"uri":"file:///tmp/a.js","languageId":"javascript","versionId":1,"lines":["const a = 1;"],"eol":"\n"}]}]"#,
        )
        .unwrap();

        let outcome = engine
            .host_call(
                "ExtHostLanguageFeatures",
                "$provideCodeActions",
                r#"[0,"file:///tmp/a.js",{"startLineNumber":3,"startColumn":1,"endLineNumber":3,"endColumn":5},{"trigger":2}]"#,
            )
            .unwrap();
        let outcome = outcome.unwrap_or_default();
        assert!(outcome.contains("\"settled\":true"), "the provider answered inside the call, got: {outcome}");
        assert!(outcome.contains("Fix it"), "the DTO carries the action title, got: {outcome}");
        assert!(outcome.contains("quickfix"), "the DTO carries the kind value, got: {outcome}");
        engine
            .eval(
                "const call = globalThis.__call();\n\
                 if (!call) throw new Error('provider never ran');\n\
                 if (call.uri !== 'file:///tmp/a.js' || call.line !== 2 || call.trigger !== 2) {\n\
                 \x20 throw new Error('provider call mismatch: ' + JSON.stringify(call));\n\
                 }",
            )
            .unwrap();
        engine
            .host_call("ExtHostLanguageFeatures", "$releaseCodeActions", "[0,1]")
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn facade_gates_proposed_api_per_extension() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir("gate");
        write(
            &dir,
            "entry.js",
            "const vscode = require('vscode');\n\
             exports.activate = function () { vscode.__checkProposedApi('testProposal'); };",
        );
        let entry = dir.join("entry.js");

        engine
            .activate_module("acme.gated-a", &entry, &entry.parent().unwrap(), &["testProposal".to_string()])
            .unwrap();

        let error = engine
            .activate_module("acme.gated-b", &entry, &entry.parent().unwrap(), &[])
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("Extension 'acme.gated-b' CANNOT use API proposal: testProposal."),
            "upstream's exact sentence naming the rejected extension, got: {message}"
        );
        // A present-but-empty allowlist joins to the empty string (extensions.ts's
        // `enabledApiProposals?.join(', ')` branch), so 'declares:' is followed by two spaces.
        assert!(
            message.contains("declares:  but NOT testProposal"),
            "the empty-allowlist rendering, got: {message}"
        );

        // A's gate is unaffected by B's rejection: the slot is re-stamped on every activation.
        engine
            .activate_module("acme.gated-a2", &entry, &entry.parent().unwrap(), &["testProposal".to_string()])
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Task 18 (2)/C1: two extensions with a same-named bare dependency (and a same-named relative file)
    /// each resolve their own copy. llrt's require cache is keyed by the resolved absolute path, so no
    /// cross-extension poisoning is possible — this proves resolution stays per-requirer directory and the
    /// second activation is not served the first extension's cached module.
    #[test]
    fn module_cache_isolation_between_extensions() {
        let mut engine = Engine::new("0.0.0-test");
        let root = fixture_dir("isolation");
        for (ext, who) in [("exta", "a"), ("extb", "b")] {
            let dir = root.join(ext);
            write(
                &dir,
                "entry.js",
                "const dep = require('shared'); const util = require('./util');\n\
                 exports.activate = function () { globalThis['__dep_' + dep.who] = dep.who; globalThis['__util_' + util.who] = util.who; };",
            );
            write(
                &dir,
                "node_modules/shared/package.json",
                "{ \"name\": \"shared\", \"version\": \"1.0.0\", \"main\": \"index.js\" }",
            );
            write(
                &dir,
                "node_modules/shared/index.js",
                &format!("exports.who = '{who}';"),
            );
            write(&dir, "util.js", &format!("exports.who = '{who}';"));
        }

        engine
            .activate_module("acme.iso-a", &root.join("exta/entry.js"), &root.join("exta/entry.js").parent().unwrap(), &[])
            .unwrap();
        engine
            .activate_module("acme.iso-b", &root.join("extb/entry.js"), &root.join("extb/entry.js").parent().unwrap(), &[])
            .unwrap();
        engine
            .eval(
                "if (globalThis.__dep_a !== 'a' || globalThis.__util_a !== 'a') throw new Error('extension a lost its own modules');\n\
                 if (globalThis.__dep_b !== 'b' || globalThis.__util_b !== 'b') throw new Error('extension b was served extension a\\'s cache');",
            )
            .unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    /// Task 18 (4)/R5: a circular require pair loads with no deadlock, panic, or error — and the cycle
    /// behaves the way llrt's loader actually specifies it: the cyclic requirer receives the module's
    /// placeholder object, which is EMPTY while the cycle is in flight and is populated in place once the
    /// in-progress module finishes (llrt `require.rs` copies the completed namespace onto the same object
    /// and caches it). So lazy cross-cycle reads after load see the full exports, while a synchronous read
    /// during the cycle sees the empty placeholder — a divergence from Node's live partial exports,
    /// recorded as a named gap in `port/notes.md`. This test pins both halves so the gap is a contract,
    /// not an accident.
    #[test]
    fn circular_requires_follow_llrt_cycle_semantics() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir("cycle");
        write(
            &dir,
            "a.js",
            "exports.aValue = 'a'; const b = require('./b'); exports.bValue = b.bValue;",
        );
        write(
            &dir,
            "b.js",
            "const a = require('./a');\n\
             exports.aValueSync = (a.aValue === undefined) ? 'placeholder-empty' : ('visible:' + a.aValue);\n\
             exports.aValueLazy = function () { return a.aValue; };\n\
             exports.bValue = 'b';",
        );
        write(
            &dir,
            "entry.js",
            "const a = require('./a'); const b = require('./b');\n\
             exports.activate = function () {\n\
             \x20 if (a.aValue !== 'a' || a.bValue !== 'b') throw new Error('cycle a broke: ' + JSON.stringify(a));\n\
             \x20 if (b.bValue !== 'b') throw new Error('cycle b broke: ' + JSON.stringify(b));\n\
             \x20 if (b.aValueSync !== 'placeholder-empty') throw new Error('sync cycle read diverged: ' + b.aValueSync);\n\
             \x20 if (b.aValueLazy() !== 'a') throw new Error('lazy cycle read broke: ' + b.aValueLazy());\n\
             };",
        );

        engine
            .activate_module("acme.cycle", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[])
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Task 18 (4)/R5: the loader fuzz fixtures fail with named errors and never panic — a malformed
    /// package.json, a directory whose index.js does not parse, and a directory with neither package.json
    /// nor index.js. (The missing-entry fixture lives in `lib.rs` as `missing_entry_is_an_error`.) Each
    /// case gets a fresh engine so a poisoned require cache cannot mask a crash in a later case.
    #[test]
    fn fuzz_fixtures_fail_with_named_errors_not_panics() {
        let root = fixture_dir("fuzz");

        // Malformed package.json: directory resolution must surface the parse failure as an error.
        let dir = root.join("badpkg-root");
        write(
            &dir,
            "entry.js",
            "require('./badpkg'); exports.activate = function () {};",
        );
        write(&dir, "badpkg/package.json", "{ this is not json");
        let error = Engine::new("0.0.0-test")
            .activate_module("acme.fuzz-badpkg", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[])
            .unwrap_err();
        assert!(
            !format!("{error:#}").is_empty(),
            "a named error, not a silent failure"
        );

        // Directory-as-entry whose index.js has a syntax error: the compile failure is the named error.
        let dir = root.join("badindex-root");
        write(
            &dir,
            "entry.js",
            "require('./badindex'); exports.activate = function () {};",
        );
        write(&dir, "badindex/index.js", "exports.x = ;");
        let error = Engine::new("0.0.0-test")
            .activate_module("acme.fuzz-badindex", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[])
            .unwrap_err();
        assert!(
            !format!("{error:#}").is_empty(),
            "a named error, not a silent failure"
        );

        // A directory with neither package.json nor index.js: resolution itself fails, named.
        let dir = root.join("empty-root");
        write(
            &dir,
            "entry.js",
            "require('./emptydir'); exports.activate = function () {};",
        );
        fs::create_dir_all(dir.join("emptydir")).unwrap();
        let error = Engine::new("0.0.0-test")
            .activate_module("acme.fuzz-empty", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[])
            .unwrap_err();
        assert!(
            !format!("{error:#}").is_empty(),
            "a named error, not a silent failure"
        );

        fs::remove_dir_all(&root).unwrap();
    }

    /// Task 18's CJS-wrapper gap: `__dirname`/`__filename` resolve through the running module's name, the
    /// same mechanism llrt uses for `require`/`module`/`exports`. A required CJS module reads its own
    /// directory at top level AND from a closure it exports, even when that closure is invoked from a
    /// different module's activation — proving the getter follows the *defining* module, not the caller.
    /// Pins the `workspace.test.ts` `rootPath`/`workspaceFolders`/`getWorkspaceFolder` shape, which all
    /// derive `join(__dirname, ...)`.
    #[test]
    fn cjs_dirname_and_filename_follow_the_defining_module() {
        let mut engine = Engine::new("0.0.0-test");
        let dir = fixture_dir("dirname");
        write(
            &dir,
            "a.js",
            "exports.topDir = __dirname;\n\
             exports.topFile = __filename;\n\
             exports.lazyDir = function () { return __dirname; };\n\
             exports.lazyFile = function () { return __filename; };",
        );
        write(
            &dir,
            "entry.js",
            "const a = require('./a');\n\
             exports.activate = function () {\n\
             \x20 if (typeof __filename !== 'string' || __filename.length === 0) throw new Error('entry has no __filename');\n\
             \x20 if (typeof __dirname !== 'string' || __dirname.length === 0) throw new Error('entry has no __dirname');\n\
             \x20 if (a.topFile !== a.topDir + '/a.js') throw new Error('a.__filename is not beside a.__dirname: ' + a.topFile + ' vs ' + a.topDir);\n\
             \x20 if (a.lazyDir() !== a.topDir) throw new Error('a.__dirname diverged when read from a closure: ' + a.lazyDir() + ' vs ' + a.topDir);\n\
             \x20 if (a.lazyFile() !== a.topFile) throw new Error('a.__filename diverged when read from a closure');\n\
             \x20 if (a.topDir.indexOf('qjs-t18-dirname') === -1) throw new Error('a.__dirname is not the fixture dir: ' + a.topDir);\n\
             };",
        );

        engine
            .activate_module(
                "acme.dirname",
                &dir.join("entry.js"),
                &dir.join("entry.js").parent().unwrap(),
                &[],
            )
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
