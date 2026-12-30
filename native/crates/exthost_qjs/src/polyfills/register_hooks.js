// Module-hook installation (design §6.3, FR-009/FR-011), evaluated from Rust at global-attach time
// — before the bootstrap and before any guest code. Install order matters: QuickJS caches modules
// per resolved name after the first load, so the `module` shim below must be in place before the
// first `require('module')`/`import 'module'` happens, or the native (broken-createRequire) module
// would be cached forever.
//
// Two hooks cover llrt's two load paths:
//  - resolve: ESM static/dynamic imports of a deferred builtin fail here, at resolution time.
//  - load:    require() of a deferred builtin reaches here because llrt's require short-circuits
//             registered builtin names into Module::import, which runs this hook before the
//             native lookup. The same hook substitutes the `module` builtin with the shim whose
//             createRequire actually honors Node's createRequire(filename) contract (llrt's native
//             module exports the bare require function under that name), and the `child_process`
//             builtin with the attributed-spawn shim (design §10.2, task 21: every guest spawn is
//             registered against its owning extension and unregistered at exit).
//
// Rust injects, before this file runs:
//   __rscodeDeferredBuiltinNames   — Array of deferred builtin names (DEFERRED_BUILTINS)
//   __rscodeModuleShimSource       — the `module` shim source (polyfills/module_shim.js)
//   __rscodeChildProcessShimSource — the `child_process` shim source (polyfills/child_process_shim.js)
//   __rscodeNativeRegisterHooks    — llrt's native module.registerHooks function
(function () {
    'use strict';

    const DEFERRED = new Set(globalThis.__rscodeDeferredBuiltinNames);
    const moduleShimSource = globalThis.__rscodeModuleShimSource;
    const childProcessShimSource = globalThis.__rscodeChildProcessShimSource;
    const nativeRegisterHooks = globalThis.__rscodeNativeRegisterHooks;

    function normalize(specifier) {
        return String(specifier).replace(/^node:/, '').replace(/\/+$/, '');
    }

    function unsupported(name) {
        const error = new Error(
            "module '" + name + "' is not available in the Rust extension host (deferred per FR-011)"
        );
        error.name = 'UnsupportedBuiltin';
        error.code = 'ERR_UNSUPPORTED_BUILTIN';
        return error;
    }

    // Node ≥22.12 honors the `module-sync` exports condition for require() of an ESM package that
    // has no top-level await, and Bun (the baseline host) resolves the same packages. llrt's CJS
    // require resolves only the `require`/`default` conditions, so an ESM-only package with no
    // `require` condition — vscode.git's `file-type@21`, whose `.` export is
    // `{ node: { import, module-sync }, default: { import, module-sync } }` — fails with
    // `IO Error: No such file or directory`. llrt's CJS require reads a single global
    // `__require_hook(x, y)` before its native resolver (llrt_modules require.rs), and
    // `loader_install.js` owns that global (it intercepts `vscode` and `.node` there), so this
    // fallback is stashed under its own name and loader_install's hook delegates to it when it
    // does not handle the specifier itself. The fallback returns the ESM entry's absolute path for
    // an ESM-only package and `undefined` for anything else, letting llrt's native resolution
    // proceed. llrt compiles ESM, and its require() hands the ESM namespace back to the CJS
    // consumer, so serving the ESM file keeps require()'s semantics. Only the subpath shapes the
    // test tree hits are resolved (`.` and `./<subpath>`, Node's condition order
    // module-sync → import → default under `node` then bare); anything else defers.

    // `require` is module-local, not a global — the hook cannot call it. The native fs namespace is
    // stashed as `__rscodeNativeFs` before this file evaluates (builtins.rs); capturing it here
    // survives the fs shim deleting the global when it captures the same object.
    const nativeFs = globalThis.__rscodeNativeFs;

    function exists(path) {
        try {
            nativeFs.statSync(path);
            return true;
        } catch (_ignored) {
            return false;
        }
    }

    // Condition priority for a `require()` context: `require` wins, then a require-able ESM's
    // `module-sync`, then `default`; `import` is the last resort (this fallback exists for packages
    // with no `require`/`default`, e.g. file-type@21). Picking `import` ahead of `require` made a
    // dual-export package (`{"import":"./esm.mjs","require":"./cjs.cjs"}`) load its ESM entry
    // through `require()`.
    function pickCondition(target, platforms) {
        if (typeof target === 'string') {
            return target;
        }
        if (!target || typeof target !== 'object') {
            return undefined;
        }
        for (const platform of platforms) {
            const scoped = target[platform];
            if (scoped && typeof scoped === 'object') {
                const hit = scoped['require'] || scoped['module-sync'] || scoped['default'] || scoped['import'];
                if (typeof hit === 'string') {
                    return hit;
                }
            } else if (typeof scoped === 'string') {
                return scoped;
            }
        }
        const direct = target['require'] || target['module-sync'] || target['default'] || target['import'];
        return typeof direct === 'string' ? direct : undefined;
    }

    globalThis.__rscodeEsmOnlyRequireFallback = function (x, y) {
        if (typeof x !== 'string' || x === '' || x[0] === '.' || x[0] === '/' || x[0] === '#') {
            return undefined;
        }
        // y is the requiring module's path (a directory or file URL-less path). Node's walk starts
        // at its directory.
        let dir = String(y || '').replace(/^file:\/\//, '');
        if (exists(dir) && !nativeFs.statSync(dir).isDirectory()) {
            dir = dir.slice(0, dir.lastIndexOf('/'));
        }
        const segments = x.split('/');
        const packageName = x[0] === '@' ? segments.slice(0, 2).join('/') : segments[0];
        const subpath = x.slice(packageName.length); // '' or '/...'
        while (dir !== '') {
            const packageRoot = dir + '/node_modules/' + packageName;
            const manifestPath = packageRoot + '/package.json';
            if (!exists(manifestPath)) {
                const parent = dir.slice(0, dir.lastIndexOf('/'));
                if (parent === dir) {
                    return undefined;
                }
                dir = parent;
                continue;
            }
            let manifest;
            try {
                manifest = JSON.parse(nativeFs.readFileSync(manifestPath, 'utf8'));
            } catch (_ignored) {
                return undefined;
            }
            const exportsMap = manifest.exports;
            // llrt's package_exports_resolve cannot handle either shape the file-type family
            // needs: the object form without a `require`/`default` condition (file-type itself)
            // and the string shorthand `"exports": "./lib/index.js"` (token-types,
            // @tokenizer/inflate), which is sugar for `{ ".": ... }` in Node.
            let target;
            if (typeof exportsMap === 'string') {
                target = subpath === '' ? exportsMap : undefined;
            } else if (exportsMap && typeof exportsMap === 'object') {
                const key = subpath === '' ? '.' : '.' + subpath;
                target = pickCondition(exportsMap[key], ['node', 'default']);
            }
            const relative = typeof target === 'string' ? target : undefined;
            if (typeof relative !== 'string') {
                return undefined;
            }
            const entry = packageRoot + '/' + relative.replace(/^\.\//, '');
            if (!exists(entry)) {
                return undefined;
            }
            return entry;
        }
        return undefined;
    };

    // The resolve-hook half of the same gap: a package whose exports map llrt cannot read fails
    // llrt's PackageResolver with `IO Error` before ModuleLoader (and any load hook) ever runs, so
    // only the resolve hook can intercept it. Returning the fallback-resolved entry path here makes
    // llrt's resolver chain pass that path to PackageLoader, which reads the ESM source and the
    // import keeps its semantics. This covers a direct `import 'file-type'` from guest ESM the way
    // the CJS channel covers `require('file-type')`.
    function resolveEsmOnlyFallback(specifier, context) {
        const s = String(specifier).replace(/^file:\/\//, '');
        if (s[0] === '/' || s[0] === '.' || s === '' || s[0] === '#') {
            return undefined;
        }
        const parent = context && typeof context.parentURL === 'string' ? context.parentURL : '/';
        const entry = globalThis.__rscodeEsmOnlyRequireFallback(s, parent);
        if (typeof entry !== 'string') {
            return undefined;
        }
        return { url: entry, shortCircuit: true };
    }

    nativeRegisterHooks({
        resolve: function (specifier, context, nextResolve) {
            const normalized = normalize(specifier);
            if (DEFERRED.has(normalized)) {
                throw unsupported(normalized);
            }
            const fallback = resolveEsmOnlyFallback(specifier, context);
            if (fallback !== undefined) {
                return fallback;
            }
            return nextResolve(specifier, context);
        },
        load: function (url, context, nextLoad) {
            const normalized = normalize(url);
            if (DEFERRED.has(normalized)) {
                throw unsupported(normalized);
            }
            if (normalized === 'module') {
                return { format: 'module', shortCircuit: true, source: moduleShimSource };
            }
            if (normalized === 'child_process') {
                return { format: 'module', shortCircuit: true, source: childProcessShimSource };
            }
            return nextLoad(url, context);
        },
    });
})();
