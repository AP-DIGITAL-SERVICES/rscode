// Node `constants` builtin, v1 subset (design §6.3, FR-009): the bootstrap's `os.constants` groups
// flattened to the top level the way Node's deprecated `constants` module exposes them, plus the fs
// access/copyfile/open flags extensions read. OpenSSL/engine/zlib constant groups are the recorded
// gap — no consumer in the probe-27 corpus (subset-fit.md §2). Evaluated as a plain script by the
// `constants` JsBuiltin ModuleDef.
(function () {
    'use strict';

    const osConstants = require('os').constants || {};

    const fsConstants = {
        // Access modes (fs.access / fs.constants).
        F_OK: 0,
        R_OK: 4,
        W_OK: 2,
        X_OK: 1,
        // copyfile flags.
        COPYFILE_EXCL: 1,
        COPYFILE_FICLONE: 2,
        COPYFILE_FICLONE_FORCE: 4,
        // uv fs open flags — numeric values are stable libuv ABI.
        O_RDONLY: 0,
        O_WRONLY: 1,
        O_RDWR: 2,
        O_CREAT: 64,
        O_EXCL: 128,
        O_TRUNC: 512,
        O_APPEND: 1024,
        O_SYNC: 1052672,
        S_IFMT: 61440,
        S_IFREG: 32768,
        S_IFDIR: 16384,
        S_IFLNK: 40960,
    };

    const merged = {};
    for (const group of ['errno', 'signals', 'priority']) {
        const values = osConstants[group];
        if (values && typeof values === 'object') {
            for (const key of Object.keys(values)) {
                merged[key] = values[key];
            }
        }
    }
    for (const key of Object.keys(fsConstants)) {
        merged[key] = fsConstants[key];
    }
    return merged;
})()
