// Node `stream` builtin, v1 subset (design §6.3, FR-009): EventEmitter-backed Readable/Writable/
// Duplex/Transform/PassThrough with push/write/end, pipe, pipeline, finished, and Readable.from.
// Semantics deltas vs Node, recorded in port/notes.md: backpressure is boolean-level (write()
// answers false at/above highWaterMark and `drain` fires when the buffer empties — no cork/uncork
// batching), objectMode passes values through untyped, `_read`/`_write` callbacks run on the
// microtask queue rather than process.nextTick, and removing the last 'data' listener does not
// pause a flowing stream (Node pauses). Evaluated as a plain script by the `stream` JsBuiltin
// ModuleDef; the returned object becomes the module's exports.
(function () {
    'use strict';

    const { EventEmitter } = require('events');

    // Streams compose a real emitter and delegate to its methods rather than inherit from it.
    // `require('events')` here resolves to the host's JavaScript shim (polyfills/events.js) — llrt's
    // native EventEmitter rejects subclassed `this` values, so inheritance was never an option and
    // composition works against either resolution. Recorded gaps (port/notes.md):
    // `instanceof EventEmitter` is false for streams, and removeAllListeners/listeners/
    // listenerCount/setMaxListeners/getMaxListeners are absent from the delegated surface. The shim
    // itself must NEVER call a method the emitter lacks: flow control below starts flowing from
    // the listener-attach wrappers (installReadableOn), and unpipe removes the exact 'data'
    // closures pipe() registered.
    const EMITTER_METHODS = [
        'on', 'once', 'off', 'emit', 'addListener', 'removeListener', 'prependListener',
        'prependOnceListener', 'eventNames',
    ];

    function Stream() {
        const emitter = new EventEmitter();
        for (const method of EMITTER_METHODS) {
            if (typeof emitter[method] === 'function') {
                this[method] = emitter[method].bind(emitter);
            }
        }
    }

    // --------------------------------------------------------------------- Readable

    function Readable(options) {
        options = options || {};
        Stream.call(this);
        this._readableState = {
            buffer: [],
            flowing: false,
            ended: false,
            destroyed: false,
            objectMode: !!options.objectMode,
            reading: false,
            encoding: options.encoding || null,
        };
        if (typeof options.read === 'function') {
            this._read = options.read;
        }
        if (typeof options.destroy === 'function') {
            this._destroy = options.destroy;
        }
        installReadableOn(this);
    }
    Object.setPrototypeOf(Readable.prototype, Stream.prototype);
    Object.setPrototypeOf(Readable, Stream);

    Readable.prototype._read = function (_size) {
        const err = new Error('The _read() method is not implemented');
        err.code = 'ERR_METHOD_NOT_IMPLEMENTED';
        this.destroy(err);
    };

    Readable.prototype._destroy = function (_err, cb) {
        cb(null);
    };

    Readable.prototype.push = function (chunk) {
        const state = this._readableState;
        if (state.ended) {
            return false;
        }
        if (chunk === null) {
            state.ended = true;
            scheduleDrain(this);
            return true;
        }
        state.buffer.push(chunk);
        scheduleDrain(this);
        return !state.objectMode && state.buffer.length >= 16 ? false : true;
    };

    Readable.prototype.read = function () {
        const state = this._readableState;
        if (state.buffer.length === 0) {
            if (state.ended) {
                return null;
            }
            pull(this);
            return null;
        }
        const chunk = state.buffer.shift();
        if (state.buffer.length === 0 && !state.ended) {
            pull(this);
        }
        return chunk;
    };

    Readable.prototype.pause = function () {
        this._readableState.flowing = false;
        return this;
    };

    Readable.prototype.resume = function () {
        const state = this._readableState;
        if (!state.flowing) {
            state.flowing = true;
            scheduleDrain(this);
        }
        return this;
    };

    Readable.prototype.isPaused = function () {
        return !this._readableState.flowing;
    };

    Readable.prototype.pipe = function (dest, options) {
        const source = this;
        const opts = options || {};
        const onData = function (chunk) {
            const ok = dest.write(chunk);
            if (ok === false) {
                source.pause();
                if (typeof dest.once === 'function') {
                                    dest.once('drain', function () {
                                        source.resume();
                                    });
                }
            }
        };
        // Remember the exact closure for unpipe: llrt's emitter has no removeAllListeners, so
        // unpipe removes the registered 'data' listener by reference (removeListener exists).
        if (!source._pipes) {
            source._pipes = [];
        }
        source._pipes.push({ dest: dest, onData: onData });
        source.on('data', onData);
        if (opts.end !== false) {
            source.once('end', function () {
                if (typeof dest.end === 'function') {
                    dest.end();
                }
            });
        }
        source.once('error', function (err) {
            if (typeof dest.destroy === 'function') {
                dest.destroy(err);
            } else if (typeof dest.emit === 'function') {
                dest.emit('error', err);
            }
        });
        source.resume();
        return dest;
    };

    Readable.prototype.unpipe = function (dest) {
        const pipes = this._pipes || [];
        const kept = [];
        for (const entry of pipes) {
            if (dest === undefined || entry.dest === dest) {
                this.removeListener('data', entry.onData);
            } else {
                kept.push(entry);
            }
        }
        this._pipes = kept;
        return this;
    };

    Readable.prototype.destroy = function (err) {
        const state = this._readableState;
        if (state.destroyed) {
            return this;
        }
        state.destroyed = true;
        const self = this;
        this._destroy(err || null, function (destroyErr) {
            const finalErr = err || destroyErr;
            if (finalErr) {
                self.emit('error', finalErr);
            }
            self.emit('close');
        });
        return this;
    };

    Readable.prototype[Symbol.asyncIterator] = function () {
        const self = this;
        return {
            next: function () {
                return new Promise(function (resolve, reject) {
                    const chunk = self.read();
                    if (chunk !== null) {
                        resolve({ value: chunk, done: false });
                        return;
                    }
                    if (self._readableState.ended && self._readableState.buffer.length === 0) {
                        resolve({ value: undefined, done: true });
                        return;
                    }
                    self.once('data', function (c) {
                        resolve({ value: c, done: false });
                    });
                    self.once('end', function () {
                        resolve({ value: undefined, done: true });
                    });
                    self.once('error', reject);
                    self.resume();
                });
            },
        };
    };

    Readable.from = function (iterable, options) {
        const iterator = iterable[Symbol.iterator]
            ? iterable[Symbol.iterator]()
            : iterable[Symbol.asyncIterator]();
        const stream = new Readable(
            Object.assign({}, options, {
                objectMode: true,
                read: function () {},
            }),
        );
        const pump = function () {
            Promise.resolve(iterator.next()).then(function (step) {
                if (step.done) {
                    stream.push(null);
                } else {
                    stream.push(step.value);
                    pump();
                }
            }, function (err) {
                stream.destroy(err);
            });
        };
        pump();
        return stream;
    };

    function pull(stream) {
        const state = stream._readableState;
        if (state.reading || state.ended || state.destroyed) {
            return;
        }
        state.reading = true;
        try {
            stream._read(16);
        } catch (err) {
            stream.destroy(err);
        } finally {
            state.reading = false;
        }
    }

    function scheduleDrain(stream) {
        if (stream._drainScheduled) {
            return;
        }
        stream._drainScheduled = true;
        queueMicrotask(function () {
            stream._drainScheduled = false;
            drainReadable(stream);
        });
    }

    function drainReadable(stream) {
        const state = stream._readableState;
        if (state.destroyed) {
            return;
        }
        // Flowing starts only through resume() — called by pipe() and by the listener-attach
        // wrappers installReadableOn puts on every stream. llrt's emitter has no listenerCount,
        // so there is nothing to poll here.
        while (state.flowing && state.buffer.length > 0) {
            const chunk = state.buffer.shift();
            stream.emit('data', chunk);
        }
        if (state.buffer.length === 0) {
            if (state.ended) {
                stream.emit('end');
            } else if (state.flowing) {
                pull(stream);
            }
        }
    }

    // Attaching a 'data' listener starts the flow (Node semantics); attaching 'readable' primes a
    // pull. Every listener-adding method llrt's emitter carries is wrapped — not just `on` — so
    // `once('data')` and `addListener('data')` flow too. The wrappers must be own properties:
    // Stream installs its delegating methods as own properties, which shadow prototypes. Duplex
    // re-runs this after its Writable constructor pass, because that pass re-binds the plain
    // delegating methods over the wrapped ones.
    function installReadableOn(stream) {
        const ADD_METHODS = ['on', 'addListener', 'once', 'prependListener', 'prependOnceListener'];
        for (const name of ADD_METHODS) {
            const base = stream[name];
            if (typeof base !== 'function') {
                continue;
            }
            stream[name] = function (event, listener) {
                base.call(stream, event, listener);
                if (event === 'data') {
                    stream.resume();
                }
                if (event === 'readable') {
                    pull(stream);
                }
                return stream;
            };
        }
    }

    // --------------------------------------------------------------------- Writable

    function Writable(options) {
        options = options || {};
        Stream.call(this);
        this._writableState = {
            buffer: [],
            writing: false,
            ending: false,
            ended: false,
            finished: false,
            destroyed: false,
            objectMode: !!options.objectMode,
            highWaterMark: options.highWaterMark || 16,
        };
        if (typeof options.write === 'function') {
            this._write = options.write;
        }
        if (typeof options.final === 'function') {
            this._final = options.final;
        }
        if (typeof options.destroy === 'function') {
            this._destroy = options.destroy;
        }
    }
    Object.setPrototypeOf(Writable.prototype, Stream.prototype);
    Object.setPrototypeOf(Writable, Stream);

    Writable.prototype._write = function (_chunk, _encoding, cb) {
        cb(new Error('The _write() method is not implemented'));
    };

    Writable.prototype._final = function (cb) {
        cb(null);
    };

    Writable.prototype._destroy = function (_err, cb) {
        cb(null);
    };

    Writable.prototype.write = function (chunk, encoding, cb) {
        const state = this._writableState;
        if (typeof encoding === 'function') {
            cb = encoding;
        }
        if (state.ending || state.ended || state.destroyed) {
            const err = new Error('write after end');
            err.code = 'ERR_STREAM_WRITE_AFTER_END';
            if (cb) {
                cb(err);
            }
            this.emit('error', err);
            return false;
        }
        state.buffer.push({ chunk: chunk, cb: cb });
        pumpWritable(this);
        return state.buffer.length < state.highWaterMark;
    };

    Writable.prototype.end = function (chunk, encoding, cb) {
        const state = this._writableState;
        if (typeof chunk === 'function') {
            cb = chunk;
            chunk = undefined;
        } else if (typeof encoding === 'function') {
            cb = encoding;
        }
        if (chunk !== undefined && chunk !== null) {
            this.write(chunk);
        }
        if (state.ending) {
            if (cb) {
                this.once('finish', cb);
            }
            return this;
        }
        state.ending = true;
        if (cb) {
            this.once('finish', cb);
        }
        pumpWritable(this);
        return this;
    };

    Writable.prototype.destroy = function (err) {
        const state = this._writableState;
        if (state.destroyed) {
            return this;
        }
        state.destroyed = true;
        const self = this;
        this._destroy(err || null, function (destroyErr) {
            const finalErr = err || destroyErr;
            if (finalErr) {
                self.emit('error', finalErr);
            }
            self.emit('close');
        });
        return this;
    };

    Writable.prototype.cork = function () {};
    Writable.prototype.uncork = function () {};

    function pumpWritable(stream) {
        const state = stream._writableState;
        if (state.writing || state.destroyed) {
            return;
        }
        state.writing = true;
        const step = function () {
            if (state.destroyed) {
                return;
            }
            if (state.buffer.length > 0) {
                const entry = state.buffer.shift();
                let called = false;
                const cb = function (err) {
                    if (called) {
                        return;
                    }
                    called = true;
                    if (entry.cb) {
                        entry.cb(err || null);
                    }
                    if (err) {
                        stream.destroy(err);
                        return;
                    }
                    queueMicrotask(step);
                };
                try {
                    stream._write(entry.chunk, 'utf8', cb);
                } catch (err) {
                    cb(err);
                }
                if (state.buffer.length === 0) {
                    queueMicrotask(function () {
                        stream.emit('drain');
                    });
                }
                return;
            }
            state.writing = false;
            if (state.ending && !state.finished) {
                state.finished = true;
                stream._final(function (err) {
                    if (err) {
                        stream.destroy(err);
                        return;
                    }
                    stream.emit('finish');
                });
            }
        };
        step();
    }

    // --------------------------------------------------------------------- Duplex / Transform

    function Duplex(options) {
        options = options || {};
        Readable.call(this, options);
        Writable.call(this, options);
        // Writable's Stream pass re-created the emitter and re-bound the plain delegating methods
        // over the flow-starting wrappers Readable installed — install them again on top.
        installReadableOn(this);
        if (typeof options.read === 'function') {
            this._read = options.read;
        }
        if (typeof options.write === 'function') {
            this._write = options.write;
        }
        if (typeof options.transform === 'function') {
            this._transform = options.transform;
        }
        if (typeof options.flush === 'function') {
            this._flush = options.flush;
        }
    }
    Object.setPrototypeOf(Duplex.prototype, Readable.prototype);
    Object.setPrototypeOf(Duplex, Readable);
    // Mix the Writable surface in (single-inheritance stand-in: copy the prototype methods).
    Object.getOwnPropertyNames(Writable.prototype).forEach(function (name) {
        if (name !== 'constructor' && !(name in Duplex.prototype)) {
            Object.defineProperty(
                Duplex.prototype,
                name,
                Object.getOwnPropertyDescriptor(Writable.prototype, name),
            );
        }
    });

    function Transform(options) {
        Duplex.call(this, options);
    }
    Object.setPrototypeOf(Transform.prototype, Duplex.prototype);
    Object.setPrototypeOf(Transform, Duplex);

    // A transform stream is fed by writes, not pulls: `_read` is a no-op (Node's own Transform
    // treats it as bookkeeping) so the base Readable `_read` — which destroys the stream with
    // ERR_METHOD_NOT_IMPLEMENTED — never runs for Duplex/Transform/PassThrough.
    Transform.prototype._read = function (_size) {};

    Transform.prototype._transform = function (chunk, _encoding, cb) {
        cb(null, chunk);
    };

    Transform.prototype._flush = function (cb) {
        cb(null);
    };

    Transform.prototype._write = function (chunk, encoding, cb) {
        const self = this;
        this._transform(chunk, encoding, function (err, data) {
            if (err) {
                cb(err);
                return;
            }
            if (data !== undefined && data !== null) {
                self.push(data);
            }
            cb(null);
        });
    };

    Transform.prototype._final = function (cb) {
        const self = this;
        this._flush(function (err, data) {
            if (err) {
                cb(err);
                return;
            }
            if (data !== undefined && data !== null) {
                self.push(data);
            }
            self.push(null);
            cb(null);
        });
    };

    function PassThrough(options) {
        Transform.call(this, options);
    }
    Object.setPrototypeOf(PassThrough.prototype, Transform.prototype);
    Object.setPrototypeOf(PassThrough, Transform);

    // --------------------------------------------------------------------- pipeline / finished

    function finished(stream, cb) {
        if (typeof cb !== 'function') {
            return function () {};
        }
        let called = false;
        const done = function (err) {
            if (called) {
                return;
            }
            called = true;
            cleanup();
            cb(err || null);
        };
        const cleanup = function () {
            if (typeof stream.removeListener !== 'function') {
                return;
            }
            stream.removeListener('end', onEnd);
            stream.removeListener('finish', onFinish);
            stream.removeListener('error', onError);
            stream.removeListener('close', onClose);
        };
        const onEnd = function () {
            if (stream._writableState && !stream._writableState.finished) {
                return;
            }
            done();
        };
        const onFinish = function () {
            done();
        };
        const onError = function (err) {
            done(err);
        };
        const onClose = function () {
            done();
        };
        stream.once('end', onEnd);
        stream.once('finish', onFinish);
        stream.once('error', onError);
        stream.once('close', onClose);
        return cleanup;
    }

    function pipeline() {
        const args = Array.prototype.slice.call(arguments);
        const cb = typeof args[args.length - 1] === 'function' ? args.pop() : null;
        const streams = args;
        let promiseResolve;
        let promiseReject;
        const promise = new Promise(function (resolve, reject) {
            promiseResolve = resolve;
            promiseReject = reject;
        });
        let settled = false;
        const settle = function (err) {
            if (settled) {
                return;
            }
            settled = true;
            if (err) {
                if (cb) {
                    cb(err);
                } else {
                    promiseReject(err);
                }
            } else {
                if (cb) {
                    cb(null);
                } else {
                    promiseResolve();
                }
            }
        };
        if (streams.length < 2) {
            const err = new Error('pipeline requires at least two streams');
            err.code = 'ERR_STREAM_INVALID_PIPELINE';
            queueMicrotask(function () {
                settle(err);
            });
            return promise;
        }
        for (let i = 0; i < streams.length; i++) {
            const stream = streams[i];
            if (i < streams.length - 1) {
                stream.pipe(streams[i + 1], { end: true });
            }
            stream.once('error', function (err) {
                settle(err);
            });
        }
        const last = streams[streams.length - 1];
        finished(last, function (err) {
            settle(err);
        });
        return promise;
    }

    // Node's identity contract: `require('stream')` IS the Stream constructor, with every other
    // member hung off it (`stream === stream.Stream`), so `class X extends require('stream')`
    // works — the same contract the `events` shim keeps for EventEmitter, and the shape llrt's
    // CJS require hands consumers when the module's `default` export is the function itself.
    // The named-export reads in the JsBuiltin ModuleDef pick each class off this function.
    Stream.Stream = Stream;
    Stream.Readable = Readable;
    Stream.Writable = Writable;
    Stream.Duplex = Duplex;
    Stream.Transform = Transform;
    Stream.PassThrough = PassThrough;
    Stream.pipeline = pipeline;
    Stream.finished = finished;

    return Stream;
})()
