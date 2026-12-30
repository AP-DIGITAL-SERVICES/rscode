// Node `assert` builtin, v1 subset (design §6.3, FR-009): the assertion surface the extension API
// test suite (test/extensions/vscode-api-tests) and glob's constructor guards consume — strictEqual,
// ok, deepStrictEqual, match, throws, fail, notStrictEqual, equal, deepEqual, rejects, doesNotThrow,
// plus the rest of the family they grow from. llrt's native `assert` module ships `ok` alone, so
// this shim shadows it. The exports are a CALLABLE function (Node's `assert(value)` is `assert.ok`
// — glob's `assert(this instanceof Glob)` depends on that), with every method attached as a
// property; llrt's require() hands the default export to CommonJS consumers, so both `assert(x)`
// and `assert.strictEqual(x, y)` work, and ESM named imports link against the declared names.
//
// Semantics deltas vs Node, recorded in port/notes.md: AssertionError carries no diff-formatted
// message (Node's deepStrictEqual prints a property diff; this shim reports inspected actual and
// expected), Map/Set deep matching is a greedy first-match (Node backtracks on ambiguous members),
// error validators match an expected object's enumerable own properties with deepStrictEqual but
// ignore non-enumerable ones, and `assert.strict`'s loose-mode variants are the strict ones (Node's
// strict object aliases the strict family, which is all this shim implements). Evaluated as a plain
// script by the `assert` JsBuiltin ModuleDef; the returned function becomes the module's exports.
(function () {
    'use strict';

    let inspect;
    try {
        inspect = require('util').inspect;
    } catch (_ignored) {
        inspect = undefined;
    }
    const show = function (value) {
        if (inspect !== undefined) {
            try {
                return inspect(value, { depth: 2 });
            } catch (_ignored) {
                // Fall through to the primitive rendering below.
            }
        }
        if (typeof value === 'string') {
            return JSON.stringify(value);
        }
        try {
            return String(value);
        } catch (_ignored2) {
            return Object.prototype.toString.call(value);
        }
    };

    class AssertionError extends Error {
        constructor(options) {
            super(options.message !== undefined ? String(options.message) : defaultMessage(options));
            this.name = 'AssertionError';
            this.code = 'ERR_ASSERTION';
            this.actual = options.actual;
            this.expected = options.expected;
            this.operator = options.operator;
            this.generatedMessage = options.message === undefined;
        }
    }

    function defaultMessage(options) {
        const actual = show(options.actual);
        const expected = show(options.expected);
        switch (options.operator) {
            case 'strictEqual':
                return actual + ' !== ' + expected;
            case 'notStrictEqual':
                return actual + ' === ' + expected;
            case 'equal':
                return actual + ' == ' + expected;
            case 'notEqual':
                return actual + ' != ' + expected;
            case 'deepStrictEqual':
            case 'deepEqual':
                return 'Expected values to be deep-equal:\n' + actual + ' !== ' + expected;
            case 'notDeepStrictEqual':
            case 'notDeepEqual':
                return 'Expected values not to be deep-equal:\n' + actual + ' === ' + expected;
            case 'fail':
                return 'Failed';
            default:
                return actual + ' ' + options.operator + ' ' + expected;
        }
    }

    function fail(message) {
        throw new AssertionError({ message: message, operator: 'fail' });
    }

    function ok(value, message) {
        if (!value) {
            throw new AssertionError({
                message: message !== undefined ? message : 'The expression evaluated to a falsy value: ' + show(value),
                actual: value,
                expected: true,
                operator: '==',
            });
        }
    }

    function strictEqual(actual, expected, message) {
        if (!Object.is(actual, expected)) {
            throw new AssertionError({
                message: message,
                actual: actual,
                expected: expected,
                operator: 'strictEqual',
            });
        }
    }

    function notStrictEqual(actual, expected, message) {
        if (Object.is(actual, expected)) {
            throw new AssertionError({
                message: message,
                actual: actual,
                expected: expected,
                operator: 'notStrictEqual',
            });
        }
    }

    function equal(actual, expected, message) {
        // eslint-disable-next-line eqeqeq
        if (actual != expected) {
            throw new AssertionError({ message: message, actual: actual, expected: expected, operator: 'equal' });
        }
    }

    function notEqual(actual, expected, message) {
        // eslint-disable-next-line eqeqeq
        if (actual == expected) {
            throw new AssertionError({ message: message, actual: actual, expected: expected, operator: 'notEqual' });
        }
    }

    // ---------------------------------------------------------------- deep equality

    const objectToString = Object.prototype.toString;

    function isBoxedPrimitive(value) {
        return (
            value instanceof Number ||
            value instanceof String ||
            value instanceof Boolean ||
            (typeof BigInt !== 'undefined' && objectToString.call(value) === '[object BigInt]') ||
            (typeof Symbol !== 'undefined' && objectToString.call(value) === '[object Symbol]')
        );
    }

    function enumerableOwnKeys(value) {
        const keys = Object.keys(value);
        for (const symbol of Object.getOwnPropertySymbols(value)) {
            if (Object.getOwnPropertyDescriptor(value, symbol).enumerable) {
                keys.push(symbol);
            }
        }
        return keys;
    }

    function bytesEqual(a, b) {
        const va = new Uint8Array(a.buffer !== undefined ? a.buffer : a, a.byteOffset || 0, a.byteLength);
        const vb = new Uint8Array(b.buffer !== undefined ? b.buffer : b, b.byteOffset || 0, b.byteLength);
        if (va.byteLength !== vb.byteLength) {
            return false;
        }
        for (let i = 0; i < va.byteLength; i++) {
            if (va[i] !== vb[i]) {
                return false;
            }
        }
        return true;
    }

    function innerDeepEqual(a, b, loose, seen) {
        if (loose ? a == b : Object.is(a, b)) { // eslint-disable-line eqeqeq
            return true;
        }
        if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) {
            return false;
        }

        // Cycle detection over the *current comparison path* only: the pair is popped once this
        // node's comparison finishes, so the same object appearing twice against two different
        // values (a repeated reference, not a cycle) is compared both times instead of reporting
        // the second pair unequal.
        for (const pair of seen) {
            if (pair[0] === a) {
                return pair[1] === b;
            }
        }
        seen.push([a, b]);
        try {

        if (!loose && Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) {
            return false;
        }

        const tag = objectToString.call(a);
        if (tag !== objectToString.call(b)) {
            return false;
        }

        if (a instanceof Date) {
            return Object.is(a.getTime(), b.getTime());
        }
        if (a instanceof RegExp) {
            return a.source === b.source && a.flags === b.flags && a.lastIndex === b.lastIndex;
        }
        if (isBoxedPrimitive(a)) {
            // The wrapped value must match; own enumerable properties are then compared below.
            if (!(loose ? a.valueOf() == b.valueOf() : Object.is(a.valueOf(), b.valueOf()))) { // eslint-disable-line eqeqeq
                return false;
            }
        }
        if (a instanceof Error) {
            if (a.name !== b.name || a.message !== b.message) {
                return false;
            }
            // Own enumerable properties of an Error still compare below.
        }
        if (ArrayBuffer.isView(a)) {
            if (a.constructor !== b.constructor) {
                return false;
            }
            return bytesEqual(a, b);
        }
        if (
            a instanceof ArrayBuffer ||
            (typeof SharedArrayBuffer !== 'undefined' && a instanceof SharedArrayBuffer)
        ) {
            return bytesEqual(a, b);
        }
        if (Array.isArray(a) !== Array.isArray(b)) {
            return false;
        }
        // `length` is a non-enumerable own property, so the key comparison below would miss a
        // length difference between two sparse arrays that share their present indices.
        if (Array.isArray(a) && a.length !== b.length) {
            return false;
        }

        if (a instanceof Map) {
            if (a.size !== b.size) {
                return false;
            }
            const matched = new Set();
            outer: for (const [key, value] of a) {
                if (b.has(key) && innerDeepEqual(value, b.get(key), loose, seen)) {
                    continue;
                }
                let index = 0;
                for (const [otherKey, otherValue] of b) {
                    if (!matched.has(index) && innerDeepEqual(key, otherKey, loose, seen) && innerDeepEqual(value, otherValue, loose, seen)) {
                        matched.add(index);
                        continue outer;
                    }
                    index++;
                }
                return false;
            }
            return true;
        }
        if (a instanceof Set) {
            if (a.size !== b.size) {
                return false;
            }
            const otherValues = [];
            for (const other of b) {
                otherValues.push(other);
            }
            const matched = new Set();
            outerSet: for (const value of a) {
                let otherIndex = 0;
                for (const other of otherValues) {
                    if (!matched.has(otherIndex) && innerDeepEqual(value, other, loose, seen)) {
                        matched.add(otherIndex);
                        continue outerSet;
                    }
                    otherIndex++;
                }
                return false;
            }
            return true;
        }

        const aKeys = enumerableOwnKeys(a);
        const bKeys = enumerableOwnKeys(b);
        if (aKeys.length !== bKeys.length) {
            return false;
        }
        for (const key of aKeys) {
            if (!Object.prototype.propertyIsEnumerable.call(b, key)) {
                return false;
            }
            if (!innerDeepEqual(a[key], b[key], loose, seen)) {
                return false;
            }
        }
        return true;
        } finally {
            seen.pop();
        }
    }

    function deepEqual(actual, expected, message, loose, negate, operator) {
        const equalResult = innerDeepEqual(actual, expected, loose, []);
        if (negate ? equalResult : !equalResult) {
            throw new AssertionError({ message: message, actual: actual, expected: expected, operator: operator });
        }
    }

    function deepStrictEqual(actual, expected, message) {
        deepEqual(actual, expected, message, false, false, 'deepStrictEqual');
    }

    function notDeepStrictEqual(actual, expected, message) {
        deepEqual(actual, expected, message, false, true, 'notDeepStrictEqual');
    }

    function legacyDeepEqual(actual, expected, message) {
        deepEqual(actual, expected, message, true, false, 'deepEqual');
    }

    function notDeepEqual(actual, expected, message) {
        deepEqual(actual, expected, message, true, true, 'notDeepEqual');
    }

    // ---------------------------------------------------------------- exception validation

    function expectedException(actual, expected, message) {
        if (typeof expected === 'function') {
            if (expected.prototype !== undefined && actual instanceof expected) {
                return true;
            }
            // Otherwise a validation function (Node calls it with the thrown value and expects true).
            return expected.call({}, actual) === true;
        }
        if (expected instanceof RegExp) {
            return expected.test(String(actual && actual.message !== undefined ? actual.message : actual));
        }
        if (expected !== null && typeof expected === 'object') {
            for (const key of Object.keys(expected)) {
                if (!(key in (actual || {}))) {
                    throw new AssertionError({
                        message: message,
                        actual: actual,
                        expected: expected,
                        operator: 'throws',
                    });
                }
                if (!innerDeepEqual(actual[key], expected[key], false, [])) {
                    return false;
                }
            }
            return true;
        }
        if (expected === undefined) {
            return true;
        }
        throw new TypeError('The "expected" argument must be a function, an object, a RegExp, or an Error constructor.');
    }

    function throws(fn, expected, message) {
        if (typeof fn !== 'function') {
            throw new TypeError('The "fn" argument must be a function.');
        }
        if (typeof expected === 'string') {
            message = expected;
            expected = undefined;
        }
        try {
            fn();
        } catch (error) {
            if (expectedException(error, expected, message)) {
                return;
            }
            throw new AssertionError({
                message: message !== undefined ? message : 'Got unwanted exception: ' + show(error && error.message !== undefined ? error.message : error),
                actual: error,
                expected: expected,
                operator: 'throws',
            });
        }
        throw new AssertionError({
            message: message !== undefined ? message : 'Missing expected exception' + (expected !== undefined ? ': ' + show(expected) : ''),
            actual: undefined,
            expected: expected,
            operator: 'throws',
        });
    }

    function doesNotThrow(fn, expected, message) {
        if (typeof fn !== 'function') {
            throw new TypeError('The "fn" argument must be a function.');
        }
        if (typeof expected === 'string') {
            message = expected;
            expected = undefined;
        }
        try {
            fn();
        } catch (error) {
            if (expected !== undefined && expectedException(error, expected)) {
                throw new AssertionError({
                    message: message !== undefined ? message : 'Got unwanted exception: ' + show(error && error.message !== undefined ? error.message : error),
                    actual: error,
                    expected: expected,
                    operator: 'doesNotThrow',
                });
            }
            throw error;
        }
    }

    function waitOnPromise(promise) {
        if (promise === null || typeof promise !== 'object' || typeof promise.then !== 'function') {
            return Promise.reject(new TypeError('The "promise" argument must be a thenable.'));
        }
        return promise;
    }

    function rejects(asyncFnOrPromise, expected, message) {
        const promise = typeof asyncFnOrPromise === 'function' ? asyncFnOrPromise() : asyncFnOrPromise;
        return waitOnPromise(Promise.resolve(promise)).then(
            function () {
                throw new AssertionError({
                    message: message !== undefined ? message : 'Missing expected rejection',
                    actual: undefined,
                    expected: expected,
                    operator: 'rejects',
                });
            },
            function (error) {
                if (!expectedException(error, expected, message)) {
                    throw new AssertionError({
                        message: message,
                        actual: error,
                        expected: expected,
                        operator: 'rejects',
                    });
                }
            }
        );
    }

    function doesNotReject(asyncFnOrPromise, expected, message) {
        const promise = typeof asyncFnOrPromise === 'function' ? asyncFnOrPromise() : asyncFnOrPromise;
        return waitOnPromise(Promise.resolve(promise)).then(
            function () {},
            function (error) {
                if (expected !== undefined && expectedException(error, expected)) {
                    throw new AssertionError({
                        message: message !== undefined ? message : 'Got unwanted rejection: ' + show(error && error.message !== undefined ? error.message : error),
                        actual: error,
                        expected: expected,
                        operator: 'doesNotReject',
                    });
                }
                throw error;
            }
        );
    }

    function ifError(value) {
        if (value !== null && value !== undefined) {
            throw new AssertionError({
                message: 'ifError got unwanted exception: ' + show(value && value.message !== undefined ? value.message : value),
                actual: value,
                expected: null,
                operator: 'ifError',
            });
        }
    }

    function match(value, regexp, message) {
        if (typeof value !== 'string' || !(regexp instanceof RegExp) || !regexp.test(value)) {
            throw new AssertionError({ message: message, actual: value, expected: regexp, operator: 'match' });
        }
    }

    function notMatch(value, regexp, message) {
        if (typeof value !== 'string' || !(regexp instanceof RegExp) || regexp.test(value)) {
            throw new AssertionError({ message: message, actual: value, expected: regexp, operator: 'doesNotMatch' });
        }
    }

    function assert(value, message) {
        ok(value, message);
    }

    assert.AssertionError = AssertionError;
    assert.ok = ok;
    assert.strictEqual = strictEqual;
    assert.notStrictEqual = notStrictEqual;
    assert.equal = equal;
    assert.notEqual = notEqual;
    assert.deepStrictEqual = deepStrictEqual;
    assert.notDeepStrictEqual = notDeepStrictEqual;
    assert.deepEqual = legacyDeepEqual;
    assert.notDeepEqual = notDeepEqual;
    assert.throws = throws;
    assert.doesNotThrow = doesNotThrow;
    assert.rejects = rejects;
    assert.doesNotReject = doesNotReject;
    assert.ifError = ifError;
    assert.match = match;
    assert.doesNotMatch = notMatch;
    assert.fail = fail;
    // Node's `assert.strict` (and the `node:assert/strict` registration): a CALLABLE that behaves as
    // `assert.strict.ok`, with every loose-named method pointing at its strict implementation, so
    // `assert.strict(true)` passes and `assert.strict.equal(1, '1')` /
    // `assert.strict.deepEqual({x:1},{x:'1'})` both reject. Ordinary `assert.equal` stays loose.
    const strict = function strict(value, message) {
        ok(value, message);
    };
    for (const key of Object.keys(assert)) {
        strict[key] = assert[key];
    }
    strict.equal = strictEqual;
    strict.notEqual = notStrictEqual;
    strict.deepEqual = deepStrictEqual;
    strict.notDeepEqual = notDeepStrictEqual;
    strict.strict = strict;
    assert.strict = strict;

    return assert;
})()
