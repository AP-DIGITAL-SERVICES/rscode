// Node `fs` builtin, v1 subset (design §6.3, FR-009): the callback-shaped API the extension test
// tree's dependencies (glob 7, mocha, source-map-support) consume — readdir/stat/lstat/realpath/
// readFile/access with (error, result) callbacks, plus the sync half and the constants. llrt's
// native `fs` module ships ONLY the promise-returning functions and *Sync variants — no callbacks
// — so a `fs.readdir(path, options, callback)` call silently makes the callback the options object
// and glob crashes on the returned promise. This shim shadows the native module. Every callback
// function delegates to the native `fs/promises` implementation and converts the settled promise
// to Node's (error, result) shape; the *Sync functions re-export the native ones unchanged (they
// already answer Node semantics), and `promises` is the native promise module re-exported as-is.
//
// Semantics deltas vs Node, recorded in port/notes.md: callback scheduling follows the resolved
// promise's microtask (Node defers to a libuv callback — the relative order against the caller's
// own microtasks matches, against process.nextTick it does not), `options` is forwarded to the
// native implementation (llrt answers `withFileTypes` and `encoding`; it does not answer
// `recursive` on readdir), realpath has no `cache` option, and fs.writeFile's options are limited
// to what llrt's writeFile parses. Evaluated as a plain script by the `fs` JsBuiltin ModuleDef;
// the returned object becomes the module's exports. Because this shim shadows `fs`, its
// `require('fs/promises')` must reach the NATIVE promise module: the shim is registered AFTER the
// `fs/promises` alias builtin, and the resolver satisfies `fs/promises` from that alias, which
// shadows nothing native.
(function () {
    'use strict';

    const native = require('fs/promises');
    // The native fs namespace, instantiated under a private name at attach time and stashed as a
    // global — the shim IS `fs`, so it cannot require the native module by name without re-entering
    // itself (the same constraint as child_process_shim.js).
    const sync = globalThis.__rscodeNativeFs;
    delete globalThis.__rscodeNativeFs;

    function callbackify(fn) {
        return function (...args) {
            const callback = args[args.length - 1];
            if (typeof callback !== 'function') {
                throw new TypeError('The "cb" argument must be of type function. Received type ' + typeof callback);
            }
            args.pop();
            let promise;
            try {
                promise = fn.apply(undefined, args);
            } catch (error) {
                // Node runs every callback asynchronously: a synchronous throw still has to reach the
                // callback after the caller's function returns, not before it.
                const thrown = withCode(error);
                Promise.resolve().then(function () { callback(thrown); });
                return;
            }
            Promise.resolve(promise).then(
                function (result) { callback(null, result); },
                function (error) { callback(withCode(error)); },
            );
        };
    }

    // llrt's fs errors are plain IO Error objects with no Node-style `code`; consumers (glob's
    // ENOENT branches, source-map-support) branch on it. Map the message llrt renders from
    // std::io::Error onto the Node code. The delta (only the codes the test tree hits are mapped)
    // is in port/notes.md.
    function withCode(error) {
        if (error === null || typeof error !== 'object' || error.code !== undefined) {
            return error;
        }
        const message = String(error.message || error);
        let code;
        if (/No such file or directory/.test(message)) code = 'ENOENT';
        else if (/Not a directory/.test(message)) code = 'ENOTDIR';
        else if (/Is a directory/.test(message)) code = 'EISDIR';
        else if (/Permission denied/.test(message)) code = 'EACCES';
        else if (/File exists/.test(message)) code = 'EEXIST';
        else if (/Directory not empty/.test(message)) code = 'ENOTEMPTY';
        else if (/already exists/.test(message)) code = 'EEXIST';
        if (code !== undefined) {
            try { error.code = code; } catch (_ignored) { /* non-extensible error: leave as-is */ }
        }
        return error;
    }

    // copyFile/copyFileSync come from the vendored llrt_fs (see native/vendor/llrt_fs): the native
    // `fs/promises` declares and exports copyFile natively, so the ESM linker — through which llrt
    // routes `require('fs/promises')` — binds it, and the callback/sync forms below re-export the
    // same native functions. No shim implementation is needed (or possible: a JS property-add is
    // invisible to the linker).

    // fs.promises.open returns a FileHandle in llrt; glob never opens handles, so the callback
    // fs.open is left unimplemented rather than half-answered.
    const api = {
        readdir: callbackify(native.readdir),
        stat: callbackify(native.stat),
        lstat: callbackify(native.lstat),
        realpath: callbackify(function (path, options) {
            // llrt has no native realpath; resolve through path semantics and validate the target
            // exists (glob's realpath calls are cache-warmups on paths it already stat'ed, so the
            // error path is the same ENOENT/ENOTDIR stat raises). No symlink-target normalization —
            // that delta is in port/notes.md.
            const resolved = require('path').resolve(String(path));
            sync.statSync(resolved);
            return Promise.resolve(resolved);
        }),
        realpathSync: function realpathSync(path, options) {
            const resolved = require('path').resolve(String(path));
            sync.statSync(resolved);
            return resolved;
        },
        // Node `fs.existsSync`: a boolean probe that never throws (any stat failure is `false`). The
        // anchor's ServerManager gates its CLI spawn on `fs.existsSync(cliPath)`.
        existsSync: function existsSync(path) {
            try {
                sync.statSync(path);
                return true;
            } catch (_ignored) {
                return false;
            }
        },
        readFile: callbackify(native.readFile),
        writeFile: callbackify(native.writeFile),
        access: callbackify(native.access),
        mkdir: callbackify(native.mkdir),
        mkdtemp: callbackify(native.mkdtemp),
        rename: callbackify(native.rename),
        rm: callbackify(native.rm),
        rmdir: callbackify(native.rmdir),
        chmod: callbackify(native.chmod),
        symlink: callbackify(native.symlink),
        copyFile: callbackify(native.copyFile),
        unlink: callbackify(native.unlink),

        // The sync half is the native module's unchanged — it already answers Node semantics.
        copyFileSync: sync.copyFileSync,
        accessSync: sync.accessSync,
        chmodSync: sync.chmodSync,
        lstatSync: sync.lstatSync,
        mkdirSync: sync.mkdirSync,
        mkdtempSync: sync.mkdtempSync,
        readdirSync: sync.readdirSync,
        readFileSync: sync.readFileSync,
        renameSync: sync.renameSync,
        rmSync: sync.rmSync,
        rmdirSync: sync.rmdirSync,
        statSync: sync.statSync,
        symlinkSync: sync.symlinkSync,
        unlinkSync: sync.unlinkSync,
        writeFileSync: sync.writeFileSync,

        constants: sync.constants,
        promises: native,
    };

    return api;
})()
