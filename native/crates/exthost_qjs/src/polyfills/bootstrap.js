// Builtin-tier bootstrap (design §6.3, FR-009/FR-011), evaluated once at engine boot after the Vm
// and its native modules exist. Two jobs:
//   1. Augment llrt's native module surfaces with the v1 members llrt does not carry
//      (util.promisify/inspect/types, fs.promises/constants, console methods, os.constants) — the
//      require cache holds each namespace object, so the augmentation is visible to every later
//      require of the same module.
//   2. Stamp the Node-compatibility identity on `process` (llrt reports its own version and
//      node: "0.0.0"; extensions semver-gate on process.version — the claimed version is the engine's
//      NODE_COMPAT_VERSION, stamped here by the Rust side as __nodeCompatVersion).
//
// Deliberately NOT here: the deferred-builtin guards and the `module` shim live in
// register_hooks.js, installed from Rust at attach time — before this bootstrap — because QuickJS
// caches modules per name and llrt's require resolves callers by frame, so neither a later hook
// registration nor a JS require wrapper could do the job without side effects.
(function () {
    'use strict';

    // ---------------------------------------------------------------- util

    const util = require('util');

    const kCustomPromisifySymbol = Symbol('util.promisify.custom');

    function promisify(fn) {
        if (typeof fn !== 'function') {
            const err = new TypeError('The "original" argument must be of type function');
            err.code = 'ERR_INVALID_ARG_TYPE';
            throw err;
        }
        if (fn[kCustomPromisifySymbol]) {
            return fn[kCustomPromisifySymbol];
        }
        function promisified() {
            const args = Array.prototype.slice.call(arguments);
            const self = this;
            return new Promise(function (resolve, reject) {
                args.push(function (err, value) {
                    if (err) {
                        reject(err);
                    } else {
                        resolve(value);
                    }
                });
                try {
                    fn.apply(self, args);
                } catch (thrown) {
                    reject(thrown);
                }
            });
        }
        Object.setPrototypeOf(promisified, Object.getPrototypeOf(fn));
        Object.defineProperties(promisified, {
            length: { value: fn.length, writable: true, configurable: true },
            name: { value: fn.name, configurable: true },
        });
        return promisified;
    }
    promisify.custom = kCustomPromisifySymbol;

    const types = {
        isDate: function (v) {
            return v instanceof Date;
        },
        isRegExp: function (v) {
            return v instanceof RegExp;
        },
        isPromise: function (v) {
            return v instanceof Promise;
        },
        isMap: function (v) {
            return v instanceof Map;
        },
        isSet: function (v) {
            return v instanceof Set;
        },
        isWeakMap: function (v) {
            return v instanceof WeakMap;
        },
        isWeakSet: function (v) {
            return v instanceof WeakSet;
        },
        isArrayBuffer: function (v) {
            return v instanceof ArrayBuffer;
        },
        isTypedArray: function (v) {
            return typeof ArrayBuffer !== 'undefined' && ArrayBuffer.isView(v) && !(v instanceof DataView);
        },
        isDataView: function (v) {
            return typeof DataView !== 'undefined' && v instanceof DataView;
        },
        isUint8Array: function (v) {
            return v instanceof Uint8Array;
        },
        isBuffer: function (v) {
            return typeof Buffer !== 'undefined' && Buffer.isBuffer(v);
        },
        isError: function (v) {
            return v instanceof Error;
        },
        isFunction: function (v) {
            return typeof v === 'function';
        },
        isAsyncFunction: function (v) {
            return typeof v === 'function' && v.constructor && v.constructor.name === 'AsyncFunction';
        },
        isNumberObject: function (v) {
            return v instanceof Number;
        },
        isStringObject: function (v) {
            return v instanceof String;
        },
        isBooleanObject: function (v) {
            return v instanceof Boolean;
        },
    };

    // Minimal inspect: Node-shaped for the values extensions log (primitives, arrays, plain objects,
    // Errors), depth-limited, circular-safe. Not a full printf-inspect port — recorded gap.
    function inspect(value, options) {
        const opts = options || {};
        const depth = typeof opts.depth === 'number' ? opts.depth : 2;
        const seen = [];
        function fmt(v, level) {
            if (v === null) {
                return 'null';
            }
            if (v === undefined) {
                return 'undefined';
            }
            const t = typeof v;
            if (t === 'string') {
                return "'" + v.replace(/'/g, "\\'") + "'";
            }
            if (t === 'number' || t === 'bigint' || t === 'boolean') {
                return String(v);
            }
            if (t === 'function') {
                return '[Function' + (v.name ? ': ' + v.name : '') + ']';
            }
            if (t === 'symbol') {
                return String(v);
            }
            if (seen.indexOf(v) !== -1) {
                return '[Circular]';
            }
            if (v instanceof Error) {
                return v.stack || String(v);
            }
            if (v instanceof Date) {
                return v.toISOString();
            }
            if (v instanceof RegExp) {
                return String(v);
            }
            if (typeof Buffer !== 'undefined' && Buffer.isBuffer(v)) {
                return '<Buffer ' + Array.prototype.map.call(v, function (b) {
                    return b.toString(16).padStart(2, '0');
                }).join(' ') + '>';
            }
            if (level >= depth) {
                return Array.isArray(v) ? '[Array]' : '[Object]';
            }
            seen.push(v);
            let out;
            if (Array.isArray(v)) {
                out = '[ ' + v.map(function (item) {
                    return fmt(item, level + 1);
                }).join(', ') + ' ]';
            } else {
                const keys = Object.keys(v);
                if (keys.length === 0) {
                    out = '{}';
                } else {
                    out = '{ ' + keys.map(function (k) {
                        return k + ': ' + fmt(v[k], level + 1);
                    }).join(', ') + ' }';
                }
            }
            seen.pop();
            return out;
        }
        if (typeof value === 'string') {
            return value;
        }
        return fmt(value, 0);
    }

    function deprecate(fn, msg) {
        let warned = false;
        return function () {
            if (!warned) {
                warned = true;
                if (typeof console !== 'undefined' && console.warn) {
                    console.warn('DeprecationWarning: ' + msg);
                }
            }
            return fn.apply(this, arguments);
        };
    }

    if (typeof util.promisify !== 'function') {
        util.promisify = promisify;
    }
    if (typeof util.inspect !== 'function') {
        util.inspect = inspect;
    }
    if (typeof util.deprecate !== 'function') {
        util.deprecate = deprecate;
    }
    if (!util.types) {
        util.types = types;
    }

    // ---------------------------------------------------------------- fs

    const fs = require('fs');
    if (!fs.promises) {
        fs.promises = require('fs/promises');
    }
    if (!fs.constants) {
        const constants = require('constants');
        fs.constants = {
            F_OK: constants.F_OK,
            R_OK: constants.R_OK,
            W_OK: constants.W_OK,
            X_OK: constants.X_OK,
            COPYFILE_EXCL: constants.COPYFILE_EXCL,
            COPYFILE_FICLONE: constants.COPYFILE_FICLONE,
            COPYFILE_FICLONE_FORCE: constants.COPYFILE_FICLONE_FORCE,
            O_RDONLY: constants.O_RDONLY,
            O_WRONLY: constants.O_WRONLY,
            O_RDWR: constants.O_RDWR,
            O_CREAT: constants.O_CREAT,
            O_EXCL: constants.O_EXCL,
            O_TRUNC: constants.O_TRUNC,
            O_APPEND: constants.O_APPEND,
        };
    }

    // ---------------------------------------------------------------- console module

    // Node's require('console') carries the global console's methods beside the Console class;
    // llrt's module exports only the class. Merge the global methods in.
    const consoleModule = require('console');
    for (const key of Object.getOwnPropertyNames(globalThis.console)) {
        if (typeof globalThis.console[key] === 'function' && consoleModule[key] === undefined) {
            consoleModule[key] = globalThis.console[key].bind(globalThis.console);
        }
    }

    // ----------------------------------------------------------------- os.constants

    // llrt's os module carries no constants table; Node's os.constants groups errno, signals,
    // priority and fs access modes. Values are the stable libuv ABI (same on darwin/linux; the
    // handful that differ on Windows are recorded as a gap in port/notes.md).
    const os = require('os');
    if (typeof os.constants !== 'object' || os.constants === null) {
        os.constants = {
            errno: {
                E2BIG: 7, EACCES: 13, EADDRINUSE: 48, EADDRNOTAVAIL: 49, EAFNOSUPPORT: 47,
                EAGAIN: 35, EALREADY: 37, EBADF: 9, EBADMSG: 94, EBUSY: 16, ECANCELED: 89,
                ECHILD: 10, ECONNABORTED: 53, ECONNREFUSED: 61, ECONNRESET: 54, EDEADLK: 11,
                EDESTADDRREQ: 39, EDOM: 33, EDQUOT: 69, EEXIST: 17, EFAULT: 14, EFBIG: 27,
                EHOSTUNREACH: 65, EIDRM: 90, EILSEQ: 92, EINPROGRESS: 36, EINTR: 4, EINVAL: 22,
                EIO: 5, EISCONN: 56, EISDIR: 21, ELOOP: 62, EMFILE: 24, EMLINK: 31, EMSGSIZE: 40,
                EMULTIHOP: 95, ENAMETOOLONG: 63, ENETDOWN: 50, ENETRESET: 52, ENETUNREACH: 51,
                ENFILE: 23, ENOBUFS: 55, ENODATA: 96, ENODEV: 19, ENOENT: 2, ENOEXEC: 8,
                ENOLCK: 77, ENOLINK: 97, ENOMEM: 12, ENOMSG: 91, ENOPROTOOPT: 42, ENOSPC: 28,
                ENOSR: 98, ENOSTR: 99, ENOSYS: 78, ENOTCONN: 57, ENOTDIR: 20, ENOTEMPTY: 66,
                ENOTSOCK: 38, ENOTSUP: 45, ENOTTY: 25, ENXIO: 6, EOPNOTSUPP: 102, EOVERFLOW: 84,
                EPERM: 1, EPIPE: 32, EPROTO: 100, EPROTONOSUPPORT: 43, EPROTOTYPE: 41,
                ERANGE: 34, EROFS: 30, ESPIPE: 29, ESRCH: 3, ESTALE: 70, ETIME: 101,
                ETIMEDOUT: 60, ETXTBSY: 26, EWOULDBLOCK: 35, EXDEV: 18,
            },
            signals: {
                SIGHUP: 1, SIGINT: 2, SIGQUIT: 3, SIGILL: 4, SIGTRAP: 5, SIGABRT: 6,
                SIGEMT: 7, SIGFPE: 8, SIGKILL: 9, SIGBUS: 10, SIGSEGV: 11, SIGSYS: 12,
                SIGPIPE: 13, SIGALRM: 14, SIGTERM: 15, SIGURG: 16, SIGSTOP: 17, SIGTSTP: 18,
                SIGCONT: 19, SIGCHLD: 20, SIGTTIN: 21, SIGTTOU: 22, SIGIO: 23, SIGXCPU: 24,
                SIGXFSZ: 25, SIGVTALRM: 26, SIGPROF: 27, SIGWINCH: 28, SIGINFO: 29,
                SIGUSR1: 30, SIGUSR2: 31,
            },
            priority: {
                PRIORITY_LOW: 19,
                PRIORITY_BELOW_NORMAL: 10,
                PRIORITY_NORMAL: 0,
                PRIORITY_ABOVE_NORMAL: -7,
                PRIORITY_HIGH: -14,
                PRIORITY_HIGHEST: -20,
            },
            fs: {
                F_OK: 0,
                R_OK: 4,
                W_OK: 2,
                X_OK: 1,
            },
        };
    }

    // ---------------------------------------------------------------- process identity

    // llrt stamps its own version and `node: "0.0.0"`; extensions semver-gate on process.version, so
    // the host claims the Node LTS line the embedder picked (NODE_COMPAT_VERSION in builtins.rs) and
    // keeps the llrt version under versions.llrt for honesty.
    const nodeVersion = globalThis.__nodeCompatVersion;
    process.version = 'v' + nodeVersion;
    process.versions.node = nodeVersion;
    // llrt's release.name is a non-configurable property, so the whole release object is replaced —
    // `process.release` itself is a plain writable field.
    process.release = { name: 'node' };

    // llrt 0.8.1-beta's process module ships no `nextTick`; the CJS ecosystem schedules on it
    // (glob 5's `inflight` wraps every readdir callback in `process.nextTick(...)`), and a missing
    // one throws inside the promise reaction that called it — a rejection nobody awaits, surfacing
    // as a run that parks forever with nothing queued. `queueMicrotask` is the closest primitive
    // the engine has: Node drains the nextTick queue ahead of promise jobs and QuickJS keeps one
    // microtask queue, so callback-vs-promise ordering inside one drain differs — the named delta,
    // same one stream.js already records. Microtasks queued from a microtask run in the same drain
    // in both, matching nextTick's recursion semantics.
    if (typeof process.nextTick !== 'function') {
        process.nextTick = function (callback, ...args) {
            if (typeof callback !== 'function') {
                throw new TypeError('The "callback" argument must be of type function');
            }
            queueMicrotask(() => callback(...args));
        };
    }

    // ---------------------------------------------------------------- process as EventEmitter

    // llrt's process is a plain Object: no on/removeListener/listenerCount. Node's process is an
    // EventEmitter, and mocha's Runner registers crash handlers on it
    // (`process.removeListener('uncaughtException', ...)` at Runner#run) — on a plain object that
    // call throws a TypeError inside Runner's promise executor, a rejection `.then(done)` never
    // observes, so the run parks forever with nothing queued. Graft the shim EventEmitter's
    // methods onto the existing process object (replacing it would orphan require-cache
    // references); the shim lazily initializes per-instance state on first use, so no constructor
    // call is needed.
    if (typeof process.on !== 'function') {
        const emitterProto = require('events').EventEmitter.prototype;
        for (const name of [
            'on', 'addListener', 'once', 'off', 'removeListener', 'removeAllListeners', 'emit',
            'listenerCount', 'listeners', 'rawListeners', 'eventNames', 'setMaxListeners',
            'getMaxListeners', 'prependListener', 'prependOnceListener',
        ]) {
            if (typeof emitterProto[name] === 'function') {
                process[name] = emitterProto[name];
            }
        }
    }

    // ---------------------------------------------------------------- process stdio

    // llrt's process has no stdout/stderr. Upstream spawns the extension host with piped stdio, so
    // there a guest's process.stdout is a pipe WriteStream: no isTTY, no columns/rows, writes
    // reaching the app's log. Mocha's reporters and supports-color touch both facts
    // (`process.stdout.isTTY` truthiness, `.write` for dots/progress). A write goes through the
    // global console at call time — patched by the host to forward like any extension console.* —
    // buffering partial lines the way Node's stream does before a flush.
    function stdioStream(err) {
        let pending = '';
        const stream = {
            fd: err ? 2 : 1,
            writable: true,
            write: function (chunk, encoding, callback) {
                if (typeof encoding === 'function') {
                    callback = encoding;
                }
                pending += String(chunk);
                let at;
                while ((at = pending.indexOf('\n')) !== -1) {
                    const line = pending.slice(0, at);
                    pending = pending.slice(at + 1);
                    if (err) {
                        console.error(line);
                    } else {
                        console.log(line);
                    }
                }
                if (typeof callback === 'function') {
                    callback();
                }
                return true;
            },
            end: function (chunk) {
                if (chunk !== undefined && chunk !== null) {
                    stream.write(chunk);
                }
                if (pending.length > 0) {
                    const rest = pending;
                    pending = '';
                    if (err) {
                        console.error(rest);
                    } else {
                        console.log(rest);
                    }
                }
            },
            on: function () { return stream; },
            once: function () { return stream; },
            addListener: function () { return stream; },
            removeListener: function () { return stream; },
        };
        return stream;
    }
    if (process.stdout === undefined) {
        process.stdout = stdioStream(false);
    }
    if (process.stderr === undefined) {
        process.stderr = stdioStream(true);
    }
})()
