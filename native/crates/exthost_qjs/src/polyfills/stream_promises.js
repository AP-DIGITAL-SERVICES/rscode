// Node `stream/promises` builtin, v1 subset (design §6.3, FR-009): promise forms of the shim's
// `pipeline` and `finished` (polyfills/stream.js), the two members the anchor `cfly.cfactory` and
// the probe-27 language-server extensions call. Semantics match Node: `pipeline(...streams)`
// resolves `undefined` on clean completion and rejects with the first stream error; `finished(stream)`
// resolves `undefined` when the stream ends/closes cleanly and rejects on error. Evaluated as a
// plain script by the `stream/promises` JsBuiltin ModuleDef; the returned object becomes the
// module's exports.
(function () {
    'use strict';

    const { pipeline, finished } = require('stream');

    function pipelineAsync() {
        const args = Array.prototype.slice.call(arguments);
        return new Promise(function (resolve, reject) {
            args.push(function (err) {
                if (err) {
                    reject(err);
                } else {
                    resolve();
                }
            });
            pipeline.apply(null, args);
        });
    }

    function finishedAsync(stream) {
        return new Promise(function (resolve, reject) {
            finished(stream, function (err) {
                if (err) {
                    reject(err);
                } else {
                    resolve();
                }
            });
        });
    }

    return {
        pipeline: pipelineAsync,
        finished: finishedAsync,
    };
})()
