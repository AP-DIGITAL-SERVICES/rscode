// The `child_process` builtin, substituted for llrt's native one by the load hook in
// register_hooks.js (design §10.2, FR-021, task 21) — the same substitution mechanism as the
// `module` shim. Every load of `child_process` (CJS require and ESM import alike: llrt's require
// short-circuits registered builtins into Module::import, so both paths land here) gets this
// module, and llrt's native module stays registered underneath, unreachable by name.
//
// Why a shim: the attributed-spawn registry needs every extension child process attributed to its
// owning extension at spawn time and unregistered at exit. llrt's native module is a frozen Rust
// namespace — no after-the-fact patch could wrap `spawn` for ESM importers — so the substitution
// happens at load time, before QuickJS caches the module.
//
// Rust injects, before this module first evaluates:
//   __rscodeNativeChildProcess  — the native module's namespace, instantiated under a private
//                                 module name at engine attach time (it cannot be required from
//                                 here: this shim IS 'child_process', so requiring that name would
//                                 re-enter this module). Captured into module scope and deleted
//                                 from the global so guests have no unmediated spawn path.
//   __rscodeSpawnRegister(pid, extensionId, command) — the attributed-spawn sink's register bridge.
//   __rscodeSpawnUnregister(pid)                     — the sink's unregister bridge.
//
// Attribution reads `globalThis.__rscodeCurrentExtension` at spawn time — the slot
// `activate_module` stamps (the same mechanism the `vscode` facade's proposed-API gating uses).
// The shared-context caveat travels with it: an extension that spawns AFTER another extension
// activated is attributed to the most recently activated one. Recorded in port/notes.md.
//
// Surface parity: llrt's native module exports only `spawn` (+ default). This shim widens the
// surface with `exec`/`execFile` implemented on top of the attributed `spawn` (collecting
// stdout/stderr and delivering Node's callback(err, stdout, stderr) contract) because real
// extensions promisify them (port.anchor's activation failed on promisify(execFile)); the
// widening is recorded in port/notes.md. The synchronous family (execSync/spawnSync/execFileSync)
// and `fork` stay named gaps — llrt has no synchronous spawn — and throw the FR-006
// `UnsupportedBuiltin` error. The default export mirrors the named exports so CJS destructuring
// and ESM named imports see one object.

const native = globalThis.__rscodeNativeChildProcess;
delete globalThis.__rscodeNativeChildProcess;
const nativeSpawn = native.spawn;

function currentExtensionId() {
    const current = globalThis.__rscodeCurrentExtension;
    return current && typeof current.id === 'string' ? current.id : 'unknown';
}

export function spawn(command, args, options) {
    const child = nativeSpawn(command, args, options);
    // llrt sets `pid` synchronously when the process spawned (it stays undefined when the spawn
    // itself failed — the 'error' event fires instead, and there is nothing to register).
    const pid = child && child.pid;
    if (typeof pid === 'number') {
        globalThis.__rscodeSpawnRegister(pid, currentExtensionId(), String(command));
        // 'exit' always follows a successful spawn (even on kill), so the registration cannot
        // leak; an exit that races the listener's registration is still caught because llrt emits
        // 'exit' from its async spawn loop, never synchronously from spawn().
        child.once('exit', function () {
            globalThis.__rscodeSpawnUnregister(pid);
        });
    }
    return child;
}

function normalizeExecArgs(args) {
    const list = Array.prototype.slice.call(args);
    let options = {};
    // The callback is last, so it must come off before the options are read: checking options first
    // saw the callback (not an object) and left the options object in `list`, discarded.
    const callback = typeof list[list.length - 1] === 'function' ? list.pop() : null;
    if (list.length > 0 && typeof list[list.length - 1] === 'object' && list[list.length - 1] !== null && !Array.isArray(list[list.length - 1])) {
        options = list.pop();
    }
    return { list, options, callback };
}

const kCustomPromisifySymbol = Symbol.for('nodejs.util.promisify.custom');

export function execFile(file, args, options, callback) {
    const normalized = normalizeExecArgs(Array.prototype.slice.call(arguments, 1));
    let argv = [];
    if (normalized.list.length > 0 && Array.isArray(normalized.list[0])) {
        argv = normalized.list[0];
    }
    const child = spawn(file, argv, normalized.options);
    return runCollected(child, normalized.callback);
}

export function exec(command, options, callback) {
    const normalized = normalizeExecArgs(Array.prototype.slice.call(arguments, 1));
    // Node's default shell is `/bin/sh -c` on Unix and `%ComSpec% /d /s /c` on Windows; the
    // Windows default fails on any install without `/bin/sh`.
    let shell = normalized.options.shell;
    let shellArgs;
    if (typeof shell === 'string') {
        shellArgs = ['-c', command];
    } else if (process.platform === 'win32') {
        shell = process.env.ComSpec || process.env.COMSPEC || 'cmd.exe';
        shellArgs = ['/d', '/s', '/c', command];
    } else {
        shell = '/bin/sh';
        shellArgs = ['-c', command];
    }
    const child = spawn(shell, shellArgs, normalized.options);
    return runCollected(child, normalized.callback);
}

function runCollected(child, callback) {
    let stdout = '';
    let stderr = '';
    if (child.stdout && typeof child.stdout.on === 'function') {
        child.stdout.on('data', function (chunk) {
            stdout += chunk;
        });
    }
    if (child.stderr && typeof child.stderr.on === 'function') {
        child.stderr.on('data', function (chunk) {
            stderr += chunk;
        });
    }
    let settled = false;
    const finish = function (err, code, signal) {
        if (settled) {
            return;
        }
        settled = true;
        if (!callback) {
            return;
        }
        if (err) {
            err.stdout = stdout;
            err.stderr = stderr;
            // Node passes (error, stdout, stderr) on every failure path, not just the error.
            callback(err, stdout, stderr);
            return;
        }
        if (code !== 0) {
            const error = new Error('Command failed: exit code ' + code);
            error.code = code;
            error.signal = signal || null;
            error.stdout = stdout;
            error.stderr = stderr;
            callback(error, stdout, stderr);
            return;
        }
        callback(null, stdout, stderr);
    };
    child.once('error', function (err) {
        finish(err);
    });
    child.once('exit', function (code, signal) {
        finish(null, code, signal);
    });
    return child;
}

// Node gives `exec`/`execFile` a custom promisify so the promise resolves to `{ stdout, stderr }`
// rather than only the stdout string; the port's `util.promisify` honors this symbol (bootstrap.js).
exec[kCustomPromisifySymbol] = function (command, options) {
    return new Promise(function (resolve, reject) {
        exec(command, options, function (error, stdout, stderr) {
            if (error) {
                reject(error);
            } else {
                resolve({ stdout: stdout, stderr: stderr });
            }
        });
    });
};
execFile[kCustomPromisifySymbol] = function (file, args, options) {
    return new Promise(function (resolve, reject) {
        execFile(file, args, options, function (error, stdout, stderr) {
            if (error) {
                reject(error);
            } else {
                resolve({ stdout: stdout, stderr: stderr });
            }
        });
    });
};

export function execSync() {
    const error = new Error('child_process.execSync is not implemented in the Rust extension host (llrt has no synchronous spawn; named gap)');
    error.name = 'UnsupportedBuiltin';
    error.code = 'ERR_UNSUPPORTED_BUILTIN';
    throw error;
}

export function spawnSync() {
    const error = new Error('child_process.spawnSync is not implemented in the Rust extension host (llrt has no synchronous spawn; named gap)');
    error.name = 'UnsupportedBuiltin';
    error.code = 'ERR_UNSUPPORTED_BUILTIN';
    throw error;
}

export function execFileSync() {
    const error = new Error('child_process.execFileSync is not implemented in the Rust extension host (llrt has no synchronous spawn; named gap)');
    error.name = 'UnsupportedBuiltin';
    error.code = 'ERR_UNSUPPORTED_BUILTIN';
    throw error;
}

export default { spawn, exec, execFile, execSync, spawnSync, execFileSync };
