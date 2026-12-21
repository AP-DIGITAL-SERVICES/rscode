// Node `diagnostics_channel` builtin: in-process pub/sub channels plus the TracingChannel helper
// (task 42's cfly.cfactory smoke path — the bundle requires the module at module scope through a
// dependency). The surface is pure JS semantics over the guest's own AsyncLocalStorage (llrt's
// native async_hooks), so no host capability is involved and nothing here is deferred.
//
// Semantics deltas vs Node, recorded in port/notes.md:
// - `publish` calls subscribers synchronously in subscription order; a throwing subscriber
//   propagates to the publisher (Node's exact unwinding around subscriber errors is not
//   replicated — it has changed between Node versions).
// - The module-level `hasSubscribers` (deprecated upstream) is a live getter for CJS consumers
//   (the returned object IS the module exports); the statically-declared ESM named export is a
//   snapshot from module-eval time.
// - `bindStore`/`runStores` chain `store.run(transform(context), next)` around the callback, so
//   synchronous publishes inside observe the store contexts; stores are the guest's own
//   AsyncLocalStorage instances.
// Evaluated as a plain script by the `diagnostics_channel` JsBuiltin ModuleDef; the returned
// object becomes the module's exports.
(function () {
    'use strict';

    const channels = new Map(); // name -> Channel

    function invalidArgType(what, value) {
        const err = new TypeError(
            'The "' + what + '" argument must be of type string or function. Received ' + typeof value,
        );
        err.code = 'ERR_INVALID_ARG_TYPE';
        return err;
    }

    // ----------------------------------------------------------------- Channel

    function Channel(name) {
        this.name = name;
        this.hasSubscribers = false;
        this._subscribers = [];
        this._stores = [];
    }

    Channel.prototype.subscribe = function (onMessage) {
        if (typeof onMessage !== 'function') {
            throw invalidArgType('onMessage', onMessage);
        }
        this._subscribers.push(onMessage);
        this.hasSubscribers = true;
    };

    Channel.prototype.unsubscribe = function (onMessage) {
        const index = this._subscribers.indexOf(onMessage);
        if (index === -1) {
            return false;
        }
        this._subscribers.splice(index, 1);
        this.hasSubscribers = this._subscribers.length > 0;
        return true;
    };

    Channel.prototype.publish = function (message) {
        // Snapshot: an unsubscribe from inside a subscriber must not disturb the in-flight pass.
        const subscribers = this._subscribers.slice();
        for (const onMessage of subscribers) {
            onMessage(message, this.name);
        }
    };

    Channel.prototype.bindStore = function (store, transform) {
        if (!store || typeof store.run !== 'function') {
            const err = new TypeError('The "store" argument must be an AsyncLocalStorage-like object with a run() method');
            err.code = 'ERR_INVALID_ARG_TYPE';
            throw err;
        }
        this._stores.push({ store: store, transform: typeof transform === 'function' ? transform : null });
    };

    Channel.prototype.unbindStore = function (store) {
        for (let i = 0; i < this._stores.length; i++) {
            if (this._stores[i].store === store) {
                this._stores.splice(i, 1);
                return true;
            }
        }
        return false;
    };

    Channel.prototype.runStores = function (context, fn, thisArg) {
        const args = Array.prototype.slice.call(arguments, 3);
        const self = this;
        let next = function () {
            return fn.apply(thisArg, args);
        };
        // Chain right-to-left so store[0] is outermost; a synchronous publish inside fn runs
        // within every bound store's context.
        for (let i = self._stores.length - 1; i >= 0; i--) {
            const entry = self._stores[i];
            const inner = next;
            next = function () {
                const data = entry.transform ? entry.transform(context) : context;
                return entry.store.run(data, inner);
            };
        }
        return next();
    };

    // ----------------------------------------------------------------- module functions

    function channel(name) {
        if (typeof name !== 'string' && typeof name !== 'symbol') {
            const err = new TypeError('The "name" argument must be of type string or symbol. Received ' + typeof name);
            err.code = 'ERR_INVALID_ARG_TYPE';
            throw err;
        }
        let found = channels.get(name);
        if (!found) {
            found = new Channel(name);
            channels.set(name, found);
        }
        return found;
    }

    // Deprecated legacy top-level pair: subscribe/unsubscribe by channel name.
    function subscribe(name, onMessage) {
        channel(name).subscribe(onMessage);
    }
    function unsubscribe(name, onMessage) {
        return channel(name).unsubscribe(onMessage);
    }

    // ----------------------------------------------------------------- TracingChannel

    function noopChannel(name) {
        const noop = function () {};
        return {
            name: name,
            hasSubscribers: false,
            subscribe: noop,
            unsubscribe: function () {
                return false;
            },
            publish: noop,
            bindStore: noop,
            unbindStore: function () {
                return false;
            },
            runStores: function (context, fn, thisArg) {
                return fn.apply(thisArg, Array.prototype.slice.call(arguments, 3));
            },
        };
    }

    function TracingChannel(channelsByKey) {
        this.start = channelsByKey.start || noopChannel('start');
        this.end = channelsByKey.end || noopChannel('end');
        this.asyncStart = channelsByKey.asyncStart || noopChannel('asyncStart');
        this.asyncEnd = channelsByKey.asyncEnd || noopChannel('asyncEnd');
        this.error = channelsByKey.error || noopChannel('error');
    }

    Object.defineProperty(TracingChannel.prototype, 'hasSubscribers', {
        get: function () {
            return (
                this.start.hasSubscribers ||
                this.end.hasSubscribers ||
                this.asyncStart.hasSubscribers ||
                this.asyncEnd.hasSubscribers ||
                this.error.hasSubscribers
            );
        },
    });

    TracingChannel.prototype.subscribe = function (onMessage) {
        this.start.subscribe(onMessage);
        this.end.subscribe(onMessage);
        this.asyncStart.subscribe(onMessage);
        this.asyncEnd.subscribe(onMessage);
        this.error.subscribe(onMessage);
    };

    TracingChannel.prototype.unsubscribe = function (onMessage) {
        let any = false;
        any = this.start.unsubscribe(onMessage) || any;
        any = this.end.unsubscribe(onMessage) || any;
        any = this.asyncStart.unsubscribe(onMessage) || any;
        any = this.asyncEnd.unsubscribe(onMessage) || any;
        any = this.error.unsubscribe(onMessage) || any;
        return any;
    };

    TracingChannel.prototype.traceSync = function (fn, context, thisArg) {
        if (typeof fn !== 'function') {
            throw invalidArgType('fn', fn);
        }
        context = context || {};
        const args = Array.prototype.slice.call(arguments, 3);
        const { start, end, error } = this;
        return start.runStores(context, function () {
            try {
                start.publish(context);
                const result = fn.apply(thisArg, args);
                context.result = result;
                end.publish(context);
                return result;
            } catch (err) {
                context.error = err;
                error.publish(context);
                end.publish(context);
                throw err;
            }
        });
    };

    TracingChannel.prototype.tracePromise = function (fn, context, thisArg) {
        if (typeof fn !== 'function') {
            throw invalidArgType('fn', fn);
        }
        context = context || {};
        const args = Array.prototype.slice.call(arguments, 3);
        const { start, end, asyncStart, asyncEnd, error } = this;
        return start.runStores(context, function () {
            try {
                start.publish(context);
                const promise = fn.apply(thisArg, args);
                context.promise = promise;
                end.publish(context);
                return asyncStart.runStores(context, function () {
                    return promise.then(
                        function (result) {
                            context.result = result;
                            asyncStart.publish(context);
                            asyncEnd.publish(context);
                            return result;
                        },
                        function (err) {
                            context.error = err;
                            error.publish(context);
                            asyncStart.publish(context);
                            asyncEnd.publish(context);
                            throw err;
                        },
                    );
                });
            } catch (err) {
                context.error = err;
                error.publish(context);
                end.publish(context);
                throw err;
            }
        });
    };

    TracingChannel.prototype.traceCallback = function (fn, position, context, thisArg) {
        if (typeof fn !== 'function') {
            throw invalidArgType('fn', fn);
        }
        if (position === undefined || position === null) {
            position = -1;
        }
        context = context || {};
        const args = Array.prototype.slice.call(arguments, 4);
        const { start, end, asyncStart, asyncEnd, error } = this;
        let index = position < 0 ? args.length + position : position;
        if (index < 0 || index >= args.length) {
            const err = new RangeError('The "position" argument must reference a callback argument');
            err.code = 'ERR_OUT_OF_RANGE';
            throw err;
        }
        const callback = args[index];
        if (typeof callback !== 'function') {
            throw invalidArgType('callback', callback);
        }
        args[index] = function (err, result) {
            if (err) {
                context.error = err;
                error.publish(context);
            } else {
                context.result = result;
            }
            const callbackArgs = arguments;
            const self = this;
            return asyncStart.runStores(context, function () {
                asyncStart.publish(context);
                try {
                    return callback.apply(self, callbackArgs);
                } finally {
                    asyncEnd.publish(context);
                }
            });
        };
        return start.runStores(context, function () {
            try {
                start.publish(context);
                const result = fn.apply(thisArg, args);
                end.publish(context);
                return result;
            } catch (err) {
                context.error = err;
                error.publish(context);
                end.publish(context);
                throw err;
            }
        });
    };

    function tracingChannel(nameOrChannels) {
        if (typeof nameOrChannels === 'string' || typeof nameOrChannels === 'symbol') {
            return new TracingChannel({
                start: channel('tracing:' + String(nameOrChannels) + ':start'),
                end: channel('tracing:' + String(nameOrChannels) + ':end'),
                asyncStart: channel('tracing:' + String(nameOrChannels) + ':asyncStart'),
                asyncEnd: channel('tracing:' + String(nameOrChannels) + ':asyncEnd'),
                error: channel('tracing:' + String(nameOrChannels) + ':error'),
            });
        }
        if (nameOrChannels && typeof nameOrChannels === 'object') {
            return new TracingChannel(nameOrChannels);
        }
        const err = new TypeError('The "nameOrChannels" argument must be a string, symbol, or channel map. Received ' + typeof nameOrChannels);
        err.code = 'ERR_INVALID_ARG_TYPE';
        throw err;
    }

    const exportsObject = {
        channel: channel,
        subscribe: subscribe,
        unsubscribe: unsubscribe,
        Channel: Channel,
        TracingChannel: TracingChannel,
        tracingChannel: tracingChannel,
    };
    // Deprecated upstream; live for CJS (this object IS the module exports), a snapshot for the
    // statically-declared ESM named export (header).
    Object.defineProperty(exportsObject, 'hasSubscribers', {
        enumerable: true,
        get: function () {
            for (const ch of channels.values()) {
                if (ch.hasSubscribers) {
                    return true;
                }
            }
            return false;
        },
    });
    return exportsObject;
})()
