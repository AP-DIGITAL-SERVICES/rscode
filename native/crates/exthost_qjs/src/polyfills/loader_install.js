// Task 18 `vscode` interception (design §6.2/§6.4): evaluated from Rust once at engine boot, after the
// builtin hooks (`register_hooks.js`). A single resolve/load hook pair registered with llrt's native
// machinery:
//
//  - **resolve**: short-circuits the `vscode` specifier (and `node:vscode`) to the synthetic facade URL —
//    resolver-level interception, not a require.cache pre-seed. Every other specifier defers to
//    `nextResolve`, so llrt's own CommonJS resolution (relative paths, node_modules walk, package.json
//    `main`/`exports`, the `browser` field, directory `index.js`, JSON modules) keeps its native semantics
//    untouched — task 18 verifies that chain rather than reimplementing it.
//  - **load**: serves the facade module source for the synthetic URL; everything else defers to
//    `nextLoad`. The facade is legitimately an ESM module, which is exactly what a load-hook short-circuit
//    compiles (`Module::declare`).
//
// The same pair intercepts `.node` N-API addons (design §7, rust-exthost task 26): the require hook
// resolves an absolute/relative `.node` specifier against the requiring module to an absolute path
// and answers a `rscode-native:<path>` URL, the resolve hook short-circuits that URL, and the load
// hook serves a one-line ESM stub whose default export is the exports object the Rust
// `__rscodeLoadNativeModule` bridge answers from the installed `exthost_napi` loader.
//
// Why the CJS wrapper vars are NOT injected here: a load-hook `source` short-circuit always compiles as
// ESM, so a Node-style prepended wrapper (whose body assigns `module.exports` and calls a module-scoped
// `require`) cannot be produced this way — it would be invalid ESM with an undefined `require`. llrt's
// native CJS path already binds `require`/`module`/`exports` (name-keyed per resolved module); the absent
// `__filename`/`__dirname` and the wrapper strategy decision are recorded as a named gap in port/notes.md.
//
// Rust injects, before this file runs:
//   __rscodeVscodeFacadeUrl     — the synthetic URL the resolve hook short-circuits `vscode` to
//   __rscodeVscodeFacadeSource  — the facade module source (polyfills/vscode_facade.js, ESM factory form)
//   __rscodeNativeRegisterHooks — llrt's native module.registerHooks function
(function () {
    'use strict';

    const FACADE_URL = globalThis.__rscodeVscodeFacadeUrl;
    const facadeSource = globalThis.__rscodeVscodeFacadeSource;
    const nativeRegisterHooks = globalThis.__rscodeNativeRegisterHooks;

    // The synthetic URL prefix a resolved `.node` specifier short-circuits to (design §7,
    // rust-exthost task 26). The absolute addon path travels inside the URL so llrt's module cache
    // stays keyed per addon file — two addons never alias, and one addon required twice is one
    // load, matching Node's per-env addon caching.
    const NATIVE_PREFIX = 'rscode-native:';

    function isVscodeSpecifier(specifier) {
        const s = String(specifier);
        return s === 'vscode' || s === 'node:vscode';
    }

    // POSIX path helpers for the `.node` resolution below (macOS/Linux only per NFR-004; Windows
    // addons are R4's forwarding-DLL design and never reach this hook). The hook cannot require
    // `path` — it runs before any module machinery serves the guest, and pulling a builtin into the
    // resolver's own resolution path would recurse.
    function stripModulePrefixes(p) {
        let s = String(p);
        if (s.startsWith('__cjs:')) { s = s.slice('__cjs:'.length); }
        if (s.startsWith('file://')) { s = s.slice('file://'.length); }
        return s;
    }

    function normalizePath(p) {
        const absolute = p.charAt(0) === '/';
        const out = [];
        const parts = p.split('/');
        for (let i = 0; i < parts.length; i++) {
            const part = parts[i];
            if (part === '' || part === '.') { continue; }
            if (part === '..') {
                if (out.length > 0 && out[out.length - 1] !== '..') { out.pop(); }
                continue;
            }
            out.push(part);
        }
        return (absolute ? '/' : '') + out.join('/');
    }

    // Resolve a `.node` specifier to an absolute path against the requiring module. Absolute and
    // relative specifiers — how addons actually ship (`./build/Release/addon.node`) — resolve here;
    // a bare specifier defers (returns undefined) so llrt's native resolution fails named, exactly
    // as it would for any module it cannot find.
    function resolveNativePath(specifier, parentPath) {
        if (specifier.charAt(0) === '/') { return normalizePath(specifier); }
        if (specifier.startsWith('./') || specifier.startsWith('../')) {
            const parent = stripModulePrefixes(parentPath || '');
            const slash = parent.lastIndexOf('/');
            const dir = slash >= 0 ? parent.slice(0, slash) : '/';
            return normalizePath(dir + '/' + specifier);
        }
        return undefined;
    }

    // llrt has TWO hook channels, and `vscode` must be intercepted on both:
    //  - `module.registerHooks` (the `ModuleHookState` chain): consulted by ESM `Module::import`, so a
    //    static or dynamic `import 'vscode'` resolves here.
    //  - the `__require_hook` global: a single function the CJS `require()` path calls inside
    //    `require_resolve` BEFORE touching the filesystem. Returning the facade URL there makes
    //    `require('vscode')` resolve to it, after which require drives `Module::import(facadeURL)` — which
    //    lands in the load hook below through the same chain an import would. `vscode` is not a registered
    //    module name, so without this hook require would fall through to filesystem resolution and fail.
    globalThis.__require_hook = function (specifier, parentPath) {
        if (isVscodeSpecifier(specifier)) {
            return FACADE_URL;
        }
        const s = String(specifier);
        if (s.endsWith('.node')) {
            const resolved = resolveNativePath(s, parentPath);
            if (resolved !== undefined) {
                return NATIVE_PREFIX + resolved;
            }
        }
        // ESM-only packages (no `require`/`default` exports condition, e.g. file-type@21) are
        // beyond llrt's native CJS resolution; the fallback stashed by register_hooks.js resolves
        // them through the `module-sync`/`import` conditions the way Node ≥22.12 and Bun do.
        const esmOnly = globalThis.__rscodeEsmOnlyRequireFallback;
        if (typeof esmOnly === 'function') {
            const entry = esmOnly(s, parentPath);
            if (typeof entry === 'string') {
                return entry;
            }
        }
        // Defer: returning undefined lets require_resolve continue its native CommonJS resolution.
        return undefined;
    };

    nativeRegisterHooks({
        resolve: function (specifier, context, nextResolve) {
            // The resolver strips `__cjs:` (CJS_IMPORT_PREFIX) and `node:` before invoking hooks, so a
            // `require('vscode')` round-trip arrives here as the bare facade URL: `__require_hook` answered
            // FACADE_URL, require drove `Module::import('__cjs:' + FACADE_URL)`, and the prefix was
            // stripped upstream. Match it too or a later file loader would try to read the `rscode:` URL
            // from disk. The `node:`-prefixed form is likewise already stripped, but matching it keeps the
            // hook correct under any future invocation path that doesn't strip first.
            const s = String(specifier);
            if (isVscodeSpecifier(s) || s === FACADE_URL) {
                return { url: FACADE_URL, shortCircuit: true };
            }
            // The `__require_hook` answered the native URL, require drove
            // `Module::import('__cjs:' + nativeURL)`, and the prefix was stripped upstream — the
            // same round-trip the facade URL takes. A later file loader must never read the
            // `rscode-native:` URL from disk.
            if (s.startsWith(NATIVE_PREFIX)) {
                return { url: s, shortCircuit: true };
            }
            return nextResolve(specifier, context);
        },
        load: function (url, context, nextLoad) {
            if (String(url) === FACADE_URL) {
                return { format: 'module', shortCircuit: true, source: facadeSource };
            }
            const u = String(url);
            if (u.startsWith(NATIVE_PREFIX)) {
                // The stub is an ESM module whose default export is the exports object the
                // `__rscodeLoadNativeModule` bridge answers. llrt's CJS require of an ESM module
                // returns the default-export object itself (llrt_modules require.rs attaches the
                // named exports onto it), so `require('./addon.node')` yields the addon's exports
                // directly — Node's addon semantics. JSON.stringify quotes the path for the
                // generated source.
                const addonPath = u.slice(NATIVE_PREFIX.length);
                const source = 'const exports = globalThis.__rscodeLoadNativeModule(' +
                    JSON.stringify(addonPath) + ');\nexport default exports;';
                return { format: 'module', shortCircuit: true, source: source };
            }
            return nextLoad(url, context);
        },
    });
})();
