// Node `events` builtin, v1 subset (design §6.3, FR-009): a JavaScript EventEmitter that tolerates
// being subclassed. llrt's native `events` module is a native class whose methods demand a native
// `this`, so neither `util.inherits(Sub, EventEmitter)` nor `class Sub extends EventEmitter` can
// produce an instance its methods accept ("cannot convert from js 'object' into type
// 'EventEmitter'") — and subclassing EventEmitter is how the ecosystem builds emitters (mocha's
// Suite/Runnable/Runner, the api-tests harness). Node's own lib/events.js is function-style
// JavaScript with lazily-initialized per-instance state precisely so `inherits` without a
// constructor call (mocha's `Suite`) still works; this shim follows that design, which is why it
// is also a function constructor rather than a `class` (a class constructor cannot be invoked via
// `EventEmitter.call(this)` from a legacy subclass).
//
// Semantics deltas vs Node, recorded in port/notes.md: no max-listeners warning (setMaxListeners
// and getMaxListeners work, the >N console warning is omitted), no `errorMonitor` /
// `captureRejections` symbols, no async-iterator `on`, `getEventListeners`,
// `EventEmitterAsyncResource`, or static `setMaxListeners`, and instances of llrt's *native*
// emitters (e.g. the object `child_process.spawn` returns) are not `instanceof` this class and
// vice versa — `require('events')` consumers see this shim, native modules keep their own.
// Evaluated as a plain script by the `events` JsBuiltin ModuleDef; the returned object becomes the
// module's exports.
(function () {
    'use strict';

    function lazyInit(target) {
        // Mirrors Node's EventEmitter.init: a subclass that never ran the EventEmitter constructor
        // (util.inherits without `EventEmitter.call(this)`, mocha's `Suite`) gets its own state on
        // first use; an `_events` inherited through the prototype chain is shadowed, not shared.
        if (
            target._events === undefined ||
            target._events === null ||
            (Object.getPrototypeOf(target) !== null &&
                target._events === Object.getPrototypeOf(target)._events)
        ) {
            target._events = Object.create(null);
            target._eventsCount = 0;
        }
    }

    function EventEmitter() {
        lazyInit(this);
    }

    EventEmitter.defaultMaxListeners = 10;

    function typeError(what, value) {
        return new TypeError(
            'The "' + what + '" argument must be of type function. Received type ' + typeof value
        );
    }

    function addListener(target, type, listener, prepend) {
        if (typeof listener !== 'function') {
            throw typeError('listener', listener);
        }
        lazyInit(target);
        const events = target._events;
        if (events.newListener !== undefined) {
            target.emit('newListener', type, listener.listener !== undefined ? listener.listener : listener);
            lazyInit(target);
        }
        const existing = target._events[type];
        if (existing === undefined) {
            target._events[type] = listener;
            target._eventsCount += 1;
        } else if (typeof existing === 'function') {
            target._events[type] = prepend ? [listener, existing] : [existing, listener];
        } else if (prepend) {
            existing.unshift(listener);
        } else {
            existing.push(listener);
        }
        return target;
    }

    function onceWrap(target, type, listener) {
        const state = { fired: false, wrapFn: undefined, target: target, type: type, listener: listener };
        function wrapped() {
            if (!state.fired) {
                state.target.removeListener(state.type, state.wrapFn);
                state.fired = true;
                return state.listener.apply(state.target, arguments);
            }
        }
        wrapped.listener = listener;
        state.wrapFn = wrapped;
        return wrapped;
    }

    EventEmitter.prototype.on = function on(type, listener) {
        return addListener(this, type, listener, false);
    };
    EventEmitter.prototype.addListener = EventEmitter.prototype.on;

    EventEmitter.prototype.prependListener = function prependListener(type, listener) {
        return addListener(this, type, listener, true);
    };

    EventEmitter.prototype.once = function once(type, listener) {
        if (typeof listener !== 'function') {
            throw typeError('listener', listener);
        }
        this.on(type, onceWrap(this, type, listener));
        return this;
    };

    EventEmitter.prototype.prependOnceListener = function prependOnceListener(type, listener) {
        if (typeof listener !== 'function') {
            throw typeError('listener', listener);
        }
        this.prependListener(type, onceWrap(this, type, listener));
        return this;
    };

    EventEmitter.prototype.removeListener = function removeListener(type, listener) {
        if (typeof listener !== 'function') {
            throw typeError('listener', listener);
        }
        lazyInit(this);
        const events = this._events;
        const list = events[type];
        if (list === undefined) {
            return this;
        }
        if (list === listener || list.listener === listener) {
            delete events[type];
            this._eventsCount -= 1;
            if (events.removeListener !== undefined) {
                this.emit('removeListener', type, list.listener !== undefined ? list.listener : listener);
            }
        } else if (typeof list !== 'function') {
            let position = -1;
            for (let i = list.length - 1; i >= 0; i--) {
                if (list[i] === listener || list[i].listener === listener) {
                    position = i;
                    break;
                }
            }
            if (position >= 0) {
                const original = list[position];
                if (list.length === 1) {
                    delete events[type];
                    this._eventsCount -= 1;
                } else {
                    list.splice(position, 1);
                }
                if (events.removeListener !== undefined) {
                    this.emit(
                        'removeListener',
                        type,
                        original.listener !== undefined ? original.listener : listener
                    );
                }
            }
        }
        return this;
    };
    EventEmitter.prototype.off = EventEmitter.prototype.removeListener;

    EventEmitter.prototype.removeAllListeners = function removeAllListeners(type) {
        lazyInit(this);
        const events = this._events;
        if (events.removeListener === undefined) {
            if (type === undefined) {
                this._events = Object.create(null);
                this._eventsCount = 0;
            } else if (events[type] !== undefined) {
                delete events[type];
                this._eventsCount -= 1;
            }
            return this;
        }
        if (type === undefined) {
            // `Reflect.ownKeys` includes symbol-named events; `Object.keys` would drop them (and skip
            // their `removeListener` notifications).
            for (const key of Reflect.ownKeys(events)) {
                if (key === 'removeListener') {
                    continue;
                }
                this.removeAllListeners(key);
            }
            this.removeAllListeners('removeListener');
            this._events = Object.create(null);
            this._eventsCount = 0;
            return this;
        }
        const list = events[type];
        if (typeof list === 'function') {
            this.removeListener(type, list);
        } else if (list !== undefined) {
            for (let i = list.length - 1; i >= 0; i--) {
                this.removeListener(type, list[i]);
            }
        }
        return this;
    };

    EventEmitter.prototype.emit = function emit(type) {
        lazyInit(this);
        const handler = this._events[type];
        if (handler === undefined) {
            if (type === 'error') {
                const error = arguments.length > 1 ? arguments[1] : undefined;
                if (error instanceof Error) {
                    throw error;
                }
                throw new Error('Unhandled error.' + (error !== undefined ? ' (' + String(error) + ')' : ''));
            }
            return false;
        }
        const args = [];
        for (let i = 1; i < arguments.length; i++) {
            args.push(arguments[i]);
        }
        if (typeof handler === 'function') {
            handler.apply(this, args);
        } else {
            // A copy: a `once` wrapper removing itself must not disturb the iteration in flight.
            const listeners = handler.slice();
            for (const listener of listeners) {
                listener.apply(this, args);
            }
        }
        return true;
    };

    function arrayListeners(target, type, unwrap) {
        lazyInit(target);
        const handler = target._events[type];
        if (handler === undefined) {
            return [];
        }
        if (typeof handler === 'function') {
            return [unwrap && handler.listener !== undefined ? handler.listener : handler];
        }
        const list = handler.slice();
        if (unwrap) {
            for (let i = 0; i < list.length; i++) {
                if (list[i].listener !== undefined) {
                    list[i] = list[i].listener;
                }
            }
        }
        return list;
    }

    EventEmitter.prototype.listeners = function listeners(type) {
        return arrayListeners(this, type, true);
    };

    EventEmitter.prototype.rawListeners = function rawListeners(type) {
        return arrayListeners(this, type, false);
    };

    EventEmitter.prototype.eventNames = function eventNames() {
        lazyInit(this);
        return this._eventsCount > 0 ? Reflect.ownKeys(this._events) : [];
    };

    EventEmitter.prototype.listenerCount = function listenerCount(type) {
        lazyInit(this);
        const handler = this._events[type];
        if (handler === undefined) {
            return 0;
        }
        return typeof handler === 'function' ? 1 : handler.length;
    };

    EventEmitter.prototype.setMaxListeners = function setMaxListeners(n) {
        if (typeof n !== 'number' || n < 0 || !Number.isInteger(n)) {
            throw new RangeError('The value of "n" is out of range. It must be a non-negative integer. Received ' + n);
        }
        this._maxListeners = n;
        return this;
    };

    EventEmitter.prototype.getMaxListeners = function getMaxListeners() {
        lazyInit(this);
        return this._maxListeners !== undefined ? this._maxListeners : EventEmitter.defaultMaxListeners;
    };

    EventEmitter.listenerCount = function (emitter, type) {
        if (typeof emitter.listenerCount === 'function') {
            return emitter.listenerCount(type);
        }
        return 0;
    };

    /// `events.once` / `EventEmitter.once`: a Promise for the next emission, resolving with the
    /// argument list the way Node's does, rejecting with the error on an 'error' emission.
    function once(emitter, name) {
        return new Promise(function (resolve, reject) {
            function errorListener(err) {
                emitter.removeListener(name, resolver);
                reject(err);
            }
            function resolver() {
                if (typeof emitter.removeListener === 'function') {
                    emitter.removeListener('error', errorListener);
                }
                resolve(Array.prototype.slice.call(arguments));
            }
            emitter.once(name, resolver);
            if (name !== 'error') {
                emitter.once('error', errorListener);
            }
        });
    }
    EventEmitter.once = once;

    // Node's identity contract: `require('events')` IS the EventEmitter function itself, with
    // every other member hung off it (`events === events.EventEmitter`), so both
    // `new (require('events'))` and `class X extends require('events')` work (port.anchor's
    // bundled WebSocket dependency does the latter). The JsBuiltin ModuleDef exports each declared
    // name individually AND the returned value as `default`; returning the function here makes the
    // `default` export the function while the named exports still resolve. `once` and
    // `defaultMaxListeners` already live on EventEmitter (lines above), so no property copying is
    // needed — the named-export reads in the ModuleDef pick them off the same function.
    EventEmitter.EventEmitter = EventEmitter;

    return EventEmitter;
})()
