// Node `tls` builtin, load-time surface only (task 42's cfly.cfactory smoke path): the bundled
// WebSocket dependency does `require("tls")` at module scope and calls exactly one member —
// `tls.connect(options)` — on the wss:// dial path alone. There is no TLS stack in this host
// (llrt ships no `tls`/`net`-TLS; HTTPS goes through fetch's rustls), so the module LOADS with
// the honest constant surface and every socket/context factory throws the named FR-011 deferred
// error at CALL time — the same contract the `http` shim's server half keeps: `UnsupportedBuiltin`
// with `code` `ERR_UNSUPPORTED_BUILTIN` and the module name in the message. Requiring the module
// and reading the DEFAULT_* constants is truthful; dialing TLS reports the named gap.
//
// `rootCertificates` and `getCiphers` have no honest data source in this host (no OpenSSL, no
// Mozilla bundle plumbed through): `getCiphers` is a throwing function; `rootCertificates` is a
// throwing getter on the CJS exports object (it is deliberately NOT in the ESM declare list — the
// JsBuiltin evaluate reads every declared export eagerly, which would fire the getter at load
// time; an ESM named import of it raises the loader's InvalidExport instead, recorded in
// port/notes.md).
// Evaluated as a plain script by the `tls` JsBuiltin ModuleDef; the returned object becomes the
// module's exports.
(function () {
    'use strict';

    function unsupported(what) {
        const err = new Error(
            "tls's " + what + ' is not available in the Rust extension host (deferred per FR-011)',
        );
        err.name = 'UnsupportedBuiltin';
        err.code = 'ERR_UNSUPPORTED_BUILTIN';
        return err;
    }

    function TLSSocket() {
        throw unsupported('TLSSocket');
    }
    function Server() {
        throw unsupported('Server');
    }
    function SecureContext() {
        throw unsupported('SecureContext');
    }

    const exportsObject = {
        connect: function () {
            throw unsupported('connect');
        },
        createServer: function () {
            throw unsupported('createServer');
        },
        createSecureContext: function () {
            throw unsupported('createSecureContext');
        },
        checkServerIdentity: function () {
            throw unsupported('checkServerIdentity');
        },
        convertALPNProtocols: function () {
            throw unsupported('convertALPNProtocols');
        },
        parseCertString: function () {
            throw unsupported('parseCertString');
        },
        getCiphers: function () {
            throw unsupported('getCiphers');
        },
        TLSSocket: TLSSocket,
        Server: Server,
        SecureContext: SecureContext,
        // Node 24's documented defaults (pure data, same values upstream extensions read).
        DEFAULT_CIPHERS:
            'TLS_AES_256_GCM_SHA384:TLS_CHACHA20_POLY1305_SHA256:TLS_AES_128_GCM_SHA256:' +
            'ECDHE-RSA-AES128-GCM-SHA256:ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES256-GCM-SHA384:' +
            'ECDHE-ECDSA-AES256-GCM-SHA384:DHE-RSA-AES128-GCM-SHA256:ECDHE-RSA-AES128-SHA256:' +
            'DHE-RSA-AES128-SHA256:ECDHE-RSA-AES256-SHA384:DHE-RSA-AES256-SHA384:' +
            'ECDHE-RSA-AES256-SHA256:DHE-RSA-AES256-SHA256:HIGH:' +
            '!aNULL:!eNULL:!EXPORT:!DES:!RC4:!MD5:!PSK:!SRP:!CAMELLIA',
        DEFAULT_ECDH_CURVE: 'auto',
        DEFAULT_MAX_VERSION: 'TLSv1.3',
        DEFAULT_MIN_VERSION: 'TLSv1.2',
    };
    Object.defineProperty(exportsObject, 'rootCertificates', {
        enumerable: true,
        get: function () {
            throw unsupported('rootCertificates');
        },
    });
    return exportsObject;
})()
