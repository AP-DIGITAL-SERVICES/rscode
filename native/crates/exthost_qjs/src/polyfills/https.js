// Node `https` builtin, v1 client tier: the `http` shim's client core (polyfills/http.js)
// re-parameterized for the https protocol and port 443. This SHADOWS llrt's native `https`
// module, which exports `Agent` alone — no `request`/`get` — so any extension's `https.get`
// failed against the native surface (recorded in port/notes.md). The transport is the global
// `fetch` (rustls-backed); Node's per-request TLS options (`ca`/`cert`/`key`/`rejectUnauthorized`)
// are not honored — fetch has no per-request TLS configuration, recorded in port/notes.md. The
// server half stays the FR-011 named gap, same as http's. Evaluated as a plain script by the
// `https` JsBuiltin ModuleDef; the returned object becomes the module's exports.
(function () {
    'use strict';
    const http = require('http');
    return http.__make('https:', 443);
})()
