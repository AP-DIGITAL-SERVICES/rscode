// Node `querystring` builtin, v1 subset (design §6.3, FR-009): parse/stringify/escape/unescape with
// Node's semantics for repeated keys (arrays), `+`-as-space on parse, and per-value custom codecs.
// Evaluated as a plain script by the `querystring` JsBuiltin ModuleDef; the returned object becomes the
// module's exports.
(function () {
    'use strict';

    const hasOwn = Object.prototype.hasOwnProperty;

    const hexTable = (function () {
        const table = new Array(256);
        for (let i = 0; i < 256; i++) {
            table[i] = '%' + (i < 16 ? '0' : '') + i.toString(16).toUpperCase();
        }
        return table;
    })();

    // Node's qsEscape: percent-encodes everything outside [0-9A-Za-z] and - _ . ! ~ * ' ( ).
    function escape(str) {
        str = String(str);
        let out = '';
        for (let i = 0; i < str.length; i++) {
            const code = str.charCodeAt(i);
            const ok =
                (code >= 0x30 && code <= 0x39) || // 0-9
                (code >= 0x41 && code <= 0x5a) || // A-Z
                (code >= 0x61 && code <= 0x7a) || // a-z
                code === 0x2d || // -
                code === 0x5f || // _
                code === 0x2e || // .
                code === 0x21 || // !
                code === 0x7e || // ~
                code === 0x2a || // *
                code === 0x27 || // '
                code === 0x28 || // (
                code === 0x29; // )
            if (ok) {
                out += str[i];
            } else if (code < 0x80) {
                out += hexTable[code];
            } else {
                // Non-latin1 code units go through UTF-8 percent-encoding, matching Node.
                out += encodeURIComponent(str[i]);
            }
        }
        return out;
    }

    function unescape(str) {
        str = String(str);
        let out = '';
        let i = 0;
        while (i < str.length) {
            const ch = str[i];
            if (ch === '+') {
                out += ' ';
                i++;
            } else if (ch === '%') {
                // Gather a run of %XX bytes, then decode the run as UTF-8 (Node decodes multi-byte
                // sequences formed by consecutive escapes).
                let bytes = '';
                while (i < str.length && str[i] === '%' && /^[0-9A-Fa-f]{2}$/.test(str.slice(i + 1, i + 3))) {
                    bytes += str.slice(i, i + 3);
                    i += 3;
                }
                if (bytes.length > 0) {
                    try {
                        out += decodeURIComponent(bytes);
                    } catch (_e) {
                        // Lone surrogates / invalid UTF-8: Node replaces with U+FFFD per byte where
                        // decodeURIComponent throws; fall back to the raw text.
                        out += bytes;
                    }
                } else {
                    out += '%';
                    i++;
                }
            } else {
                out += ch;
                i++;
            }
        }
        return out;
    }

    function parse(qs, sep, eq, options) {
        const obj = Object.create(null);
        if (typeof qs !== 'string' || qs.length === 0) {
            return obj;
        }
        const separator = sep || '&';
        const equal = eq || '=';
        const decode = (options && typeof options.decodeURIComponent === 'function')
            ? options.decodeURIComponent
            : unescape;
        const maxKeys = options && typeof options.maxKeys === 'number' ? options.maxKeys : 1000;

        const pairs = qs.split(separator);
        let count = 0;
        for (const pair of pairs) {
            if (pair.length === 0) {
                continue;
            }
            const idx = pair.indexOf(equal);
            let key;
            let value;
            if (idx === -1) {
                key = pair;
                value = '';
            } else {
                key = pair.slice(0, idx);
                value = pair.slice(idx + equal.length);
            }
            let decodedKey;
            let decodedValue;
            try {
                decodedKey = decode(key);
            } catch (_e) {
                decodedKey = key;
            }
            try {
                decodedValue = decode(value);
            } catch (_e2) {
                decodedValue = value;
            }
            if (maxKeys > 0 && count >= maxKeys && !hasOwn.call(obj, decodedKey)) {
                continue;
            }
            if (hasOwn.call(obj, decodedKey)) {
                if (Array.isArray(obj[decodedKey])) {
                    obj[decodedKey].push(decodedValue);
                } else {
                    obj[decodedKey] = [obj[decodedKey], decodedValue];
                }
            } else {
                obj[decodedKey] = decodedValue;
                count++;
            }
        }
        return obj;
    }

    function stringifyValue(encode, value) {
        if (value === null || value === undefined) {
            return '';
        }
        if (typeof value === 'boolean') {
            return value ? 'true' : 'false';
        }
        return encode(String(value));
    }

    function stringify(obj, sep, eq, options) {
        const separator = sep || '&';
        const equal = eq || '=';
        const encode = (options && typeof options.encodeURIComponent === 'function')
            ? options.encodeURIComponent
            : escape;
        if (obj === null || typeof obj !== 'object') {
            return '';
        }
        const parts = [];
        for (const key of Object.keys(obj)) {
            const value = obj[key];
            const encodedKey = encode(key);
            if (Array.isArray(value)) {
                for (const item of value) {
                    parts.push(encodedKey + equal + stringifyValue(encode, item));
                }
            } else {
                parts.push(encodedKey + equal + stringifyValue(encode, value));
            }
        }
        return parts.join(separator);
    }

    return {
        parse: parse,
        stringify: stringify,
        escape: escape,
        unescape: unescape,
        // Node's deprecated aliases.
        decode: parse,
        encode: stringify,
    };
})()
