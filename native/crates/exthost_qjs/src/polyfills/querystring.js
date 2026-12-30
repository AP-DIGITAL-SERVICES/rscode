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

    // Node's qsEscape: percent-encodes everything outside [0-9A-Za-z] and - _ . ! ~ * ' ( ), and
    // encodes non-ASCII code points as UTF-8 — a surrogate pair becomes one four-byte sequence, so
    // it must be read as a code point rather than encoded one lone surrogate at a time.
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
            } else if (code < 0x800) {
                out += hexTable[0xc0 | (code >> 6)] + hexTable[0x80 | (code & 0x3f)];
            } else if (code < 0xd800 || code >= 0xe000) {
                out += hexTable[0xe0 | (code >> 12)] + hexTable[0x80 | ((code >> 6) & 0x3f)] + hexTable[0x80 | (code & 0x3f)];
            } else {
                const pair = str.charCodeAt(++i);
                if (i >= str.length || (pair & 0xfc00) !== 0xdc00) {
                    throw new URIError('URI malformed');
                }
                const point = 0x10000 + ((code & 0x3ff) << 10) + (pair & 0x3ff);
                out += hexTable[0xf0 | (point >> 18)] + hexTable[0x80 | ((point >> 12) & 0x3f)] + hexTable[0x80 | ((point >> 6) & 0x3f)] + hexTable[0x80 | (point & 0x3f)];
            }
        }
        return out;
    }

    // `ignoreBOM: true` keeps a leading U+FEFF: Node's `parse('x=%EF%BB%BFa')` yields its `x` as
    // '\uFEFFa', not 'a'. A default decoder strips the BOM from every percent-decoded run.
    const utf8Decoder = new TextDecoder('utf-8', { fatal: false, ignoreBOM: true });

    // Node's `unescapeBuffer`: `%XX` runs decode as UTF-8 (an invalid sequence becomes one U+FFFD
    // per the bytes it covered, TextDecoder's own replacement), and every other character is copied.
    // `querystring.unescape` does NOT turn `+` into a space; only `parse` does.
    function unescape(str) {
        str = String(str);
        let out = '';
        let i = 0;
        while (i < str.length) {
            if (str[i] === '%') {
                const bytes = [];
                while (i < str.length && str[i] === '%' && /^[0-9A-Fa-f]{2}$/.test(str.substr(i + 1, 2))) {
                    bytes.push(parseInt(str.substr(i + 1, 2), 16));
                    i += 3;
                }
                if (bytes.length === 0) {
                    out += '%';
                    i++;
                } else {
                    out += utf8Decoder.decode(new Uint8Array(bytes));
                }
            } else {
                out += str[i];
                i++;
            }
        }
        return out;
    }

    // `parse`'s default decoder (Node `parse` with no custom decoder): `+` is a space, then the
    // `%XX` run decodes. A caller-supplied decoder is used raw, with no `+` handling.
    function defaultDecode(str) {
        return unescape(String(str).replace(/\+/g, ' '));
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
            : defaultDecode;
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

    // Node `stringify`: every scalar goes through the encoder — `null`/`undefined` as the empty
    // string, booleans and numbers via `String`. The default encoder leaves `true`/`5`/`''` alone;
    // a custom encoder sees them all.
    function stringifyValue(encode, value) {
        if (value === null || value === undefined) {
            return encode('');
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
