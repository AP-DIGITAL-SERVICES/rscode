// The `module` builtin, substituted for llrt's native one by the load hook in register_hooks.js.
// Served to both consumers through one path: require('module') short-circuits registered builtins
// into Module::import, so CJS and ESM see this same namespace (and QuickJS caches it once under
// the name 'module').
//
// Why a shim instead of patching llrt's native module: ESM namespace bindings are frozen, so the
// bootstrap cannot repair the native exports after the fact; and llrt's native createRequire is
// the bare require function, which treats createRequire(import.meta.url) as "require the URL".
//
// This file is an ES module evaluated as the body of the 'module' builtin. It must NOT
// require('module') itself — that would re-enter the loader for the name currently being loaded.
// Requiring OTHER builtins (path, url) is safe: builtin names short-circuit before llrt's require
// looks up the caller frame, so shim-internal requires resolve regardless of who loaded us.
//
// Rust injects __rscodeBuiltinModules (the full parity name list: llrt-native + JS shims +
// deferred names, sorted) and __rscodeNativeRegisterHooks before the hooks exist.

const names = globalThis.__rscodeBuiltinModules;
const path = require('path');
const url = require('url');

function normalize(specifier) {
    return String(specifier).replace(/^node:/, '').replace(/\/+$/, '');
}

export const builtinModules = names.slice();

// Node's isBuiltin accepts both 'fs' and 'node:fs'; llrt's native one did not strip the prefix.
export function isBuiltin(specifier) {
    return names.indexOf(normalize(specifier)) !== -1;
}

// Node's createRequire(filename | file-url): the returned require resolves relative specifiers
// against the supplied file. Absolute paths and builtin names are caller-independent in llrt's
// require, so delegating to the global require is exact for those. Bare package specifiers
// (node_modules walks) resolve from this shim's location rather than `base` — a named gap,
// recorded in port/notes.md.
export function createRequire(filename) {
    let base = String(filename);
    if (base.startsWith('file://')) {
        base = url.fileURLToPath(base);
    }
    const requireFromBase = function (specifier) {
        if (
            typeof specifier === 'string' &&
            (specifier.startsWith('./') || specifier.startsWith('../'))
        ) {
            return require(path.resolve(path.dirname(base), specifier));
        }
        return require(specifier);
    };
    // Node's `createRequire` returns a require carrying `resolve`: ESM dependencies use it to locate
    // an asset without loading it. Relative specifiers resolve against the same base file.
    requireFromBase.resolve = function (specifier) {
        if (
            typeof specifier === 'string' &&
            (specifier.startsWith('./') || specifier.startsWith('../'))
        ) {
            return path.resolve(path.dirname(base), specifier);
        }
        return require.resolve(specifier);
    };
    return requireFromBase;
}

export function registerHooks(hooks) {
    return globalThis.__rscodeNativeRegisterHooks(hooks);
}

export default { builtinModules, isBuiltin, createRequire, registerHooks };
