// Node `http` builtin, v1 client tier over the global `fetch` (design §6.3, FR-009; FR-011's
// `http` decision, task 21 review): llrt ships no `http` module and its native `https` module
// exports `Agent` alone, so this shim serves the CLIENT half of both modules from one core —
// `request`/`get`, `ClientRequest`, `OutgoingMessage`/`IncomingMessage`, `Agent`/`globalAgent`,
// `METHODS`/`STATUS_CODES`, the header validators. The same snapshot backs the `https` builtin
// through `exports.__make()` re-parameterized for port 443 (see polyfills/https.js). The server
// half (`createServer`, `Server`, `ServerResponse`) landed at task 42's second pass: a
// plain-HTTP/1.1 server over llrt's native `net.Server` — request-head parsing, Content-Length
// bodies, keep-alive pipelining, `connection`/`request`/`listening`/`close` events, `address()`,
// `listen`/`close`/`closeAllConnections`.
//
// Semantics deltas vs Node, recorded in port/notes.md:
// - The transport is the host's fetch client, not a managed socket: redirects are surfaced to the
//   caller like Node (`redirect: 'manual'` — fetch does not follow), but agents are configuration
//   holders only (no connection pooling, keep-alive, or socket reuse control), `req.socket` is
//   absent, and `flushHeaders()` is a no-op (fetch needs the whole request before it starts).
// - The request body buffers: `write()` accumulates chunks and the request goes out at `end()`
//   (no chunked streaming upload).
// - `setTimeout(ms, cb)` aborts the request when it fires (Node only emits 'timeout' and leaves
//   the socket to the caller — here the abort is built in), and the resulting fetch AbortError is
//   swallowed after the 'timeout' event rather than surfaced as a second 'error'.
// - `abort()`/`destroy()` abort the underlying fetch; the AbortError does not surface as 'error'
//   when the caller initiated the abort.
// - Server half: no chunked-request-body or `Expect: 100-continue` handling (a chunked request is
//   answered 501), no `upgrade`/`connect` events (CONNECT gets 501), `write()` before `end()`
//   streams the body raw without chunked framing (the loopback smoke-path servers set
//   Content-Length via writeHead or end only), header arrays serialize with `, `-joining, and
//   `req.socket` is the real `net.Socket`.
(function () {
    'use strict';

    const { Readable, Writable } = require('stream');
    const { Buffer } = require('buffer');
    const net = require('net');
    const EventEmitter = require('events');

    const maxHeaderSize = 16384;

    function unsupportedServer(what) {
        const err = new Error(
            "http's server half (" + what + ") is not available in the Rust extension host (deferred per FR-011)",
        );
        err.name = 'UnsupportedBuiltin';
        err.code = 'ERR_UNSUPPORTED_BUILTIN';
        return err;
    }

    // ----------------------------------------------------------------- Agent (config holder)

    // Node's http.globalAgent defaults (node/lib/_http_agent.js).
    const AGENT_DEFAULTS = {
        keepAlive: false,
        maxSockets: Infinity,
        maxTotalSockets: Infinity,
        maxFreeSockets: 256,
        scheduling: 'fifo',
        timeout: 0,
    };

    function Agent(options) {
        this.options = Object.assign({}, options);
        this.keepAlive = !!this.options.keepAlive;
        this.maxSockets = this.options.maxSockets === undefined ? Infinity : this.options.maxSockets;
        this.maxTotalSockets = this.options.maxTotalSockets === undefined ? Infinity : this.options.maxTotalSockets;
        this.maxFreeSockets = this.options.maxFreeSockets === undefined ? 256 : this.options.maxFreeSockets;
        this.scheduling = this.options.scheduling || 'fifo';
        this.timeout = this.options.timeout || 0;
        this.sockets = {};
        this.freeSockets = {};
        this.requests = {};
        this.destroyed = false;
    }
    Agent.prototype.createConnection = function () {
        throw unsupportedServer('Agent.createConnection');
    };
    Agent.prototype.keepSocketAlive = function () {
        return false;
    };
    Agent.prototype.reuseSocket = function () {};
    Agent.prototype.destroy = function () {
        this.destroyed = true;
    };

    // ----------------------------------------------------------------- OutgoingMessage

    function OutgoingMessage() {
        Writable.call(this);
        this._headers = Object.create(null); // lower-case name -> { name, value }
        this.headersSent = false;
        this.finished = false;
        this.statusCode = 200;
        this.statusMessage = undefined;
        const self = this;
        this.once('finish', function () {
            self.finished = true;
        });
    }
    Object.setPrototypeOf(OutgoingMessage.prototype, Writable.prototype);
    Object.setPrototypeOf(OutgoingMessage, Writable);

    OutgoingMessage.prototype.setHeader = function (name, value) {
        validateHeaderName(name);
        validateHeaderValue(name, value);
        this._headers[String(name).toLowerCase()] = { name: String(name), value: value };
        return this;
    };
    OutgoingMessage.prototype.getHeader = function (name) {
        const entry = this._headers[String(name).toLowerCase()];
        return entry ? entry.value : undefined;
    };
    OutgoingMessage.prototype.getHeaders = function () {
        const out = {};
        for (const key of Object.keys(this._headers)) {
            out[key] = this._headers[key].value;
        }
        return out;
    };
    OutgoingMessage.prototype.getHeaderNames = function () {
        return Object.keys(this._headers);
    };
    OutgoingMessage.prototype.getRawHeaderNames = function () {
        return Object.keys(this._headers).map((key) => this._headers[key].name);
    };
    OutgoingMessage.prototype.hasHeader = function (name) {
        return Object.prototype.hasOwnProperty.call(this._headers, String(name).toLowerCase());
    };
    OutgoingMessage.prototype.removeHeader = function (name) {
        delete this._headers[String(name).toLowerCase()];
    };
    OutgoingMessage.prototype.flushHeaders = function () {
        // Buffered transport: headers and body leave together at end(). No-op by design (header).
        this.headersSent = true;
    };
    OutgoingMessage.prototype.writeHead = function (statusCode, statusMessage, headers) {
        if (typeof statusMessage !== 'string') {
            headers = statusMessage;
        } else {
            this.statusMessage = statusMessage;
        }
        this.statusCode = statusCode;
        if (headers) {
            for (const name of Object.keys(headers)) {
                this.setHeader(name, headers[name]);
            }
        }
        this.headersSent = true;
        return this;
    };
    OutgoingMessage.prototype.appendHeader = function (name, value) {
        const key = String(name).toLowerCase();
        const entry = this._headers[key];
        if (entry) {
            entry.value = Array.isArray(entry.value) ? entry.value.concat(value) : [entry.value].concat(value);
        } else {
            this.setHeader(name, value);
        }
        return this;
    };
    OutgoingMessage.prototype.setTimeout = function (_msecs, callback) {
        if (callback) {
            this.once('timeout', callback);
        }
        return this;
    };

    // ----------------------------------------------------------------- IncomingMessage

    function IncomingMessage() {
        Readable.call(this, { read: function () {} });
        this.statusCode = null;
        this.statusMessage = '';
        this.httpVersion = '1.1';
        this.httpVersionMajor = 1;
        this.httpVersionMinor = 1;
        this.headers = {};
        this.rawHeaders = [];
        this.trailers = {};
        this.rawTrailers = [];
        this.method = null;
        this.url = '';
        this.complete = false;
        this.aborted = false;
        this.upgrade = false;
        // No managed socket exists (fetch transport): a null placeholder keeps `res.socket`
        // reads truthful rather than a stub that lies about being a net.Socket.
        this.socket = null;
        this.connection = null;
        this._encoding = null;
    }
    Object.setPrototypeOf(IncomingMessage.prototype, Readable.prototype);
    Object.setPrototypeOf(IncomingMessage, Readable);

    IncomingMessage.prototype.setEncoding = function (encoding) {
        this._encoding = encoding;
        return this;
    };
    IncomingMessage.prototype.setTimeout = function (_msecs, callback) {
        if (callback) {
            this.once('timeout', callback);
        }
        return this;
    };
    // setEncoding converts at push time (Node converts at read time; equivalent for consumers).
    IncomingMessage.prototype._pushBody = function (buffer) {
        if (this._encoding && buffer) {
            this.push(buffer.toString(this._encoding));
            return;
        }
        this.push(buffer);
    };

    function fillResponseHead(res, response, method, url) {
        res.statusCode = response.status;
        res.statusMessage = response.statusText || STATUS_CODES[response.status] || '';
        res.method = method;
        res.url = url;
        const raw = [];
        const headers = response.headers;
        let cookies = null;
        if (headers && typeof headers.getSetCookie === 'function') {
            cookies = headers.getSetCookie();
        }
        if (headers && typeof headers.forEach === 'function') {
            headers.forEach(function (value, name) {
                if (cookies && name === 'set-cookie') {
                    return;
                }
                raw.push(name, value);
                const key = name.toLowerCase();
                if (res.headers[key] === undefined) {
                    res.headers[key] = value;
                } else if (Array.isArray(res.headers[key])) {
                    res.headers[key].push(value);
                } else {
                    res.headers[key] = [res.headers[key], value];
                }
            });
        }
        if (cookies && cookies.length > 0) {
            res.headers['set-cookie'] = cookies;
            for (const cookie of cookies) {
                raw.push('set-cookie', cookie);
            }
        }
        res.rawHeaders = raw;
    }

    function pumpBody(res, response, done) {
        const finish = function () {
            res.complete = true;
            res.push(null);
            done();
        };
        const fail = function (err) {
            res.complete = true;
            res.destroy(err);
            done();
        };
        // llrt's fetch Response has no readable `body` stream (the getter returns undefined);
        // the whole body arrives through arrayBuffer() and is pushed as a single chunk.
        if (typeof response.arrayBuffer !== 'function') {
            finish();
            return;
        }
        response.arrayBuffer().then(function (buffer) {
            if (buffer && buffer.byteLength > 0) {
                res._pushBody(Buffer.from(buffer));
            }
            finish();
        }, fail);
    }

    // ----------------------------------------------------------------- ClientRequest

    function ClientRequest(input, options, cb, protocol, defaultPort) {
        const args = normalizeArguments(input, options, protocol, defaultPort);
        // The effective URL `normalizeArguments` folded together (`input`, `options.href`, the field
        // overrides) is what `fetch` opens. The earlier `assertHttpsProtocol` only inspects the raw
        // `input`/`options`, so `https.get('https://…', {href: 'http://…'})` would slip an `http:`
        // effective URL past it and send credentials and a payload in the clear; reject the effective
        // scheme here, before any header or body is written.
        if (protocol === 'https:') {
            assertEffectiveHttpsUrl(args.url);
        }
        const self = this;
        this._requestUrl = args.url;
        this._requestMethod = args.method;
        this._fetchOptions = null;
        this._abort = new AbortController();
        this._aborted = false;
        this._timedOut = false;
        this._timeoutMsecs = 0;
        this._timeoutTimer = null;
        this._bodyChunks = [];
        this._response = null;

        OutgoingMessage.call(this);
        if (args.headers) {
            for (const name of Object.keys(args.headers)) {
                this.setHeader(name, args.headers[name]);
            }
        }
        if (cb) {
            this.once('response', cb);
        }

        this._write = function (chunk, _encoding, writeCb) {
            self._bodyChunks.push(typeof chunk === 'string' ? Buffer.from(chunk) : chunk);
            writeCb(null);
        };
        this._final = function (finalCb) {
            self.headersSent = true;
            self._dispatch(finalCb);
        };
        this._destroy = function (err, destroyCb) {
            if (self._timeoutTimer) {
                clearTimeout(self._timeoutTimer);
                self._timeoutTimer = null;
            }
            if (!self._abort.signal.aborted) {
                self._abort.abort();
            }
            destroyCb(null);
        };
    }
    Object.setPrototypeOf(ClientRequest.prototype, OutgoingMessage.prototype);
    Object.setPrototypeOf(ClientRequest, OutgoingMessage);

    ClientRequest.prototype._dispatch = function (done) {
        const self = this;
        if (this._abort.signal.aborted) {
            done(null);
            return;
        }
        if (this._timeoutMsecs > 0) {
            this._timeoutTimer = setTimeout(function () {
                self._timedOut = true;
                if (!self._abort.signal.aborted) {
                    self._abort.abort();
                }
                self.emit('timeout');
                if (self._response) {
                    self._response.emit('timeout');
                }
            }, this._timeoutMsecs);
            if (typeof this._timeoutTimer.unref === 'function') {
                this._timeoutTimer.unref();
            }
        }
        const method = this._requestMethod;
        const body =
            method === 'GET' || method === 'HEAD' || this._bodyChunks.length === 0
                ? undefined
                : Buffer.concat(this._bodyChunks);
        const init = {
            method: method,
            headers: this.getHeaders(),
            // Node does not follow redirects; the caller sees the 3xx (fetch's default would).
            redirect: 'manual',
            signal: this._abort.signal,
        };
        if (body !== undefined) {
            init.body = body;
        }
        fetch(this._requestUrl, init).then(
            function (response) {
                if (self._timedOut) {
                    // The timeout already surfaced; a late response is dropped.
                    return;
                }
                const res = new IncomingMessage();
                self._response = res;
                fillResponseHead(res, response, method, self._requestUrl);
                self.emit('response', res);
                pumpBody(res, response, function () {
                    if (self._timeoutTimer) {
                        clearTimeout(self._timeoutTimer);
                        self._timeoutTimer = null;
                    }
                });
            },
            function (err) {
                if (self._timedOut) {
                    return;
                }
                if (self._aborted && err && err.name === 'AbortError') {
                    // Caller-initiated abort: no 'error' event (Node semantics).
                    return;
                }
                const failure = err instanceof Error ? err : new Error(String(err));
                if (failure.code === undefined) {
                    failure.code = 'ECONNREFUSED';
                }
                self.destroy(failure);
            },
        );
        done(null);
    };

    ClientRequest.prototype.setTimeout = function (msecs, callback) {
        this._timeoutMsecs = msecs || 0;
        if (callback) {
            this.once('timeout', callback);
        }
        return this;
    };
    ClientRequest.prototype.setNoDelay = function () {
        return this;
    };
    ClientRequest.prototype.setSocketKeepAlive = function () {
        return this;
    };
    ClientRequest.prototype.abort = function () {
        this._aborted = true;
        if (!this._abort.signal.aborted) {
            this._abort.abort();
        }
        this.aborted = true;
        this.emit('abort');
        Writable.prototype.destroy.call(this);
    };
    ClientRequest.prototype.destroy = function (err) {
        if (err) {
            this._aborted = false;
        }
        return Writable.prototype.destroy.call(this, err);
    };
    ClientRequest.prototype.getHeaderNames = OutgoingMessage.prototype.getHeaderNames;
    Object.defineProperty(ClientRequest.prototype, 'path', {
        get: function () {
            try {
                const parsed = new URL(this._requestUrl);
                return parsed.pathname + parsed.search;
            } catch (_err) {
                return this._requestUrl;
            }
        },
    });
    Object.defineProperty(ClientRequest.prototype, 'method', {
        get: function () {
            return this._requestMethod;
        },
    });
    Object.defineProperty(ClientRequest.prototype, 'host', {
        get: function () {
            try {
                return new URL(this._requestUrl).host;
            } catch (_err) {
                return '';
            }
        },
    });
    Object.defineProperty(ClientRequest.prototype, 'protocol', {
        get: function () {
            try {
                return new URL(this._requestUrl).protocol;
            } catch (_err) {
                return '';
            }
        },
    });
    ClientRequest.prototype.reusedSocket = false;
    ClientRequest.prototype.maxHeadersCount = 2000;

    // ----------------------------------------------------------------- argument normalization

    function normalizeArguments(input, options, protocol, defaultPort) {
        let url = null;
        let opts = {};
        if (typeof input === 'string' || input instanceof URL) {
            url = String(input);
            if (options && typeof options === 'object') {
                opts = options;
            }
        } else if (input && typeof input === 'object') {
            opts = input;
        }
        if (opts.href || opts.protocol || opts.hostname || opts.host || opts.port || opts.path) {
            url = buildUrl(opts, url, protocol, defaultPort);
        }
        if (!url) {
            const err = new Error('The "url" argument must be of type string or an instance of URL. Received undefined');
            err.code = 'ERR_INVALID_ARG_TYPE';
            throw err;
        }
        if (url.startsWith('//')) {
            url = protocol + url;
        }
        return {
            url: url,
            method: (opts.method || 'GET').toUpperCase(),
            headers: opts.headers || null,
        };
    }

    function buildUrl(opts, base, protocol, defaultPort) {
        if (opts.href && !opts.hostname && !opts.host) {
            return opts.href;
        }
        // The base URL (from `get(urlString, options)`) supplies any field the options do not
        // override — its hostname and port were previously discarded, so a `path` override landed on
        // `localhost` instead of the requested server.
        const baseUrl = base ? new URL(base) : undefined;
        if (baseUrl && !opts.host && !opts.hostname && !opts.port && !opts.path && !opts.protocol) {
            return base;
        }
        const proto = opts.protocol || (baseUrl ? baseUrl.protocol : protocol);
        const hostname = opts.hostname || (opts.host ? String(opts.host).split(':')[0] : (baseUrl ? baseUrl.hostname : 'localhost'));
        const port = opts.port || (opts.host && String(opts.host).includes(':') ? String(opts.host).split(':')[1] : (baseUrl && baseUrl.port ? baseUrl.port : String(defaultPort)));
        const path = opts.path || (opts.pathname || (baseUrl ? baseUrl.pathname : '/')) + (opts.search || (baseUrl ? baseUrl.search : ''));
        let url = proto + '//' + hostname + ':' + port + path;
        if (opts.auth) {
            url = proto + '//' + opts.auth + '@' + hostname + ':' + port + path;
        }
        return url;
    }

    // Node's `https` client refuses a non-`https:` URL with `ERR_INVALID_PROTOCOL` before any header
    // or body is written, so credentials or a payload never travel over plaintext through `https`.
    function assertHttpsProtocol(input, options) {
        const candidates = [];
        if (typeof input === 'string') {
            candidates.push(input);
        } else if (input && typeof input === 'object') {
            if (typeof input.href === 'string') candidates.push(input.href);
            if (typeof input.protocol === 'string') candidates.push(input.protocol + '//');
        }
        if (options && typeof options === 'object' && typeof options.protocol === 'string') {
            candidates.push(options.protocol + '//');
        }
        for (const candidate of candidates) {
            if (/^http:/i.test(candidate)) {
                const error = new Error('Protocol "http:" not supported. Expected "https:"');
                error.code = 'ERR_INVALID_PROTOCOL';
                throw error;
            }
        }
    }

    // The same guard on the *effective* URL `normalizeArguments` produced: any non-`https:` scheme is
    // rejected with Node's `ERR_INVALID_PROTOCOL` and message shape, so an `http:` reached through
    // `options.href` cannot carry an `https` client's headers over plaintext.
    function assertEffectiveHttpsUrl(url) {
        const match = /^([a-z][a-z0-9+.-]*):/i.exec(url);
        if (match && match[1].toLowerCase() !== 'https') {
            const error = new Error(`Protocol "${match[1].toLowerCase()}:" not supported. Expected "https:"`);
            error.code = 'ERR_INVALID_PROTOCOL';
            throw error;
        }
    }

    // ----------------------------------------------------------------- header validation

    const INVALID_HEADER_NAME = /[^0-9A-Za-z!#$%&'*+.^_`|~-]/;
    function validateHeaderName(name) {
        if (typeof name !== 'string' || name.length === 0 || INVALID_HEADER_NAME.test(name)) {
            const err = new TypeError('Header name must be a valid HTTP token ["' + name + '"]');
            err.code = 'ERR_INVALID_HTTP_TOKEN';
            throw err;
        }
    }
    function validateHeaderValue(name, value) {
        if (value === undefined) {
            const err = new TypeError('Invalid value "undefined" for header "' + name + '"');
            err.code = 'ERR_HTTP_INVALID_HEADER_VALUE';
            throw err;
        }
        const text = Array.isArray(value) ? value.join(', ') : String(value);
        for (let index = 0; index < text.length; index++) {
            const code = text.charCodeAt(index);
            if (code === 10 || code === 13 || code === 0) {
                const err = new TypeError('Invalid character in header content ["' + name + '"]');
                err.code = 'ERR_INVALID_CHAR';
                throw err;
            }
        }
    }

    // ----------------------------------------------------------------- module surface factory

    const STATUS_CODES = {
        100: 'Continue', 101: 'Switching Protocols', 102: 'Processing', 103: 'Early Hints',
        200: 'OK', 201: 'Created', 202: 'Accepted', 203: 'Non-Authoritative Information',
        204: 'No Content', 205: 'Reset Content', 206: 'Partial Content', 207: 'Multi-Status',
        208: 'Already Reported', 226: 'IM Used',
        300: 'Multiple Choices', 301: 'Moved Permanently', 302: 'Found', 303: 'See Other',
        304: 'Not Modified', 305: 'Use Proxy', 307: 'Temporary Redirect', 308: 'Permanent Redirect',
        400: 'Bad Request', 401: 'Unauthorized', 402: 'Payment Required', 403: 'Forbidden',
        404: 'Not Found', 405: 'Method Not Allowed', 406: 'Not Acceptable',
        407: 'Proxy Authentication Required', 408: 'Request Timeout', 409: 'Conflict',
        410: 'Gone', 411: 'Length Required', 412: 'Precondition Failed', 413: 'Payload Too Large',
        414: 'URI Too Long', 415: 'Unsupported Media Type', 416: 'Range Not Satisfiable',
        417: 'Expectation Failed', 418: "I'm a Teapot", 421: 'Misdirected Request',
        422: 'Unprocessable Entity', 423: 'Locked', 424: 'Failed Dependency',
        425: 'Too Early', 426: 'Upgrade Required', 428: 'Precondition Required',
        429: 'Too Many Requests', 431: 'Request Header Fields Too Large',
        451: 'Unavailable For Legal Reasons',
        500: 'Internal Server Error', 501: 'Not Implemented', 502: 'Bad Gateway',
        503: 'Service Unavailable', 504: 'Gateway Timeout', 505: 'HTTP Version Not Supported',
        506: 'Variant Also Negotiates', 507: 'Insufficient Storage', 508: 'Loop Detected',
        509: 'Bandwidth Limit Exceeded', 510: 'Not Extended', 511: 'Network Authentication Required',
    };

    const METHODS = [
        'ACL', 'BIND', 'CHECKOUT', 'CONNECT', 'COPY', 'DELETE', 'GET', 'HEAD', 'LINK', 'LOCK',
        'M-SEARCH', 'MERGE', 'MKACTIVITY', 'MKCALENDAR', 'MKCOL', 'MOVE', 'NOTIFY', 'OPTIONS',
        'PATCH', 'POST', 'PROPFIND', 'PROPPATCH', 'PURGE', 'PUT', 'QUERY', 'REBIND', 'REPORT',
        'SEARCH', 'SOURCE', 'SUBSCRIBE', 'TRACE', 'UNBIND', 'UNLINK', 'UNLOCK', 'UNSUBSCRIBE',
    ];

    // ----------------------------------------------------------------- ServerResponse

    function toBodyBuffer(chunk, encoding) {
        if (chunk === undefined || chunk === null) {
            return Buffer.alloc(0);
        }
        if (typeof chunk === 'string') {
            return Buffer.from(chunk, encoding || 'utf8');
        }
        if (Buffer.isBuffer(chunk)) {
            return chunk;
        }
        if (chunk instanceof Uint8Array) {
            return Buffer.from(chunk);
        }
        throw new TypeError('The "chunk" argument must be of type string or an instance of Buffer or Uint8Array.');
    }

    function serializeHeaders(headers, chunks) {
        for (const key of Object.keys(headers)) {
            const entry = headers[key];
            const values = Array.isArray(entry.value) ? entry.value : [entry.value];
            for (const value of values) {
                chunks.push(entry.name + ': ' + value + '\r\n');
            }
        }
    }

    function ServerResponse(req, socket) {
        OutgoingMessage.call(this);
        this.req = req;
        this.socket = socket;
        this.connection = socket;
        this.statusCode = 200;
        this.sendDate = true;
        this.shouldKeepAlive = true;
        this.useChunkedEncodingByDefault = true;
        this._ended = false;
        this._writtenBodyBytes = 0;
        this._isHead = req && req.method === 'HEAD';
    }
    Object.setPrototypeOf(ServerResponse.prototype, OutgoingMessage.prototype);
    Object.setPrototypeOf(ServerResponse, OutgoingMessage);

    ServerResponse.prototype._sendHead = function (contentLength) {
        if (this._headSent) {
            return;
        }
        this._headSent = true;
        this.headersSent = true;
        const reason =
            typeof this.statusMessage === 'string' ? this.statusMessage : STATUS_CODES[this.statusCode] || '';
        const chunks = ['HTTP/1.1 ' + this.statusCode + ' ' + reason + '\r\n'];
        if (this.sendDate && !this.hasHeader('date')) {
            chunks.push('Date: ' + new Date().toUTCString() + '\r\n');
        }
        if (!this.hasHeader('connection')) {
            chunks.push('Connection: ' + (this.shouldKeepAlive ? 'keep-alive' : 'close') + '\r\n');
        }
        if (contentLength !== undefined && contentLength !== null && !this.hasHeader('content-length') && !this.hasHeader('transfer-encoding')) {
            chunks.push('Content-Length: ' + contentLength + '\r\n');
        }
        serializeHeaders(this._headers, chunks);
        chunks.push('\r\n');
        this.socket.write(chunks.join(''));
    };

    ServerResponse.prototype.write = function (chunk, encoding, callback) {
        if (typeof encoding === 'function') {
            callback = encoding;
            encoding = undefined;
        }
        if (this._ended) {
            const err = new Error('write after end');
            err.code = 'ERR_STREAM_WRITE_AFTER_END';
            if (callback) {
                callback(err);
            } else {
                this.emit('error', err);
            }
            return false;
        }
        const body = toBodyBuffer(chunk, encoding);
        this._sendHead();
        this._writtenBodyBytes += body.length;
        if (!this._isHead && body.length > 0) {
            this.socket.write(body);
        }
        if (callback) {
            callback();
        }
        return true;
    };

    ServerResponse.prototype.end = function (chunk, encoding, callback) {
        if (typeof chunk === 'function') {
            callback = chunk;
            chunk = undefined;
            encoding = undefined;
        } else if (typeof encoding === 'function') {
            callback = encoding;
            encoding = undefined;
        }
        if (this._ended) {
            if (callback) {
                callback();
            }
            return this;
        }
        this._ended = true;
        const body = toBodyBuffer(chunk, encoding);
        const declaredLength =
            this._writtenBodyBytes === 0 && !this._headSent && !this.hasHeader('content-length')
                ? body.length
                : undefined;
        this._sendHead(declaredLength);
        if (!this._isHead && body.length > 0) {
            this.socket.write(body);
        }
        const response = this;
        this.socket.write('', function () {
            response.emit('finish');
            if (!response.shouldKeepAlive) {
                response.socket.end();
            }
        });
        if (callback) {
            callback();
        }
        return this;
    };

    ServerResponse.prototype.assignSocket = function (socket) {
        this.socket = socket;
        this.connection = socket;
    };
    ServerResponse.prototype.detachSocket = function () {
        this.socket = null;
        this.connection = null;
    };

    // ----------------------------------------------------------------- Server

    function indexOfHeaderEnd(buffer, start) {
        for (let i = start; i + 3 < buffer.length; i++) {
            if (buffer[i] === 13 && buffer[i + 1] === 10 && buffer[i + 2] === 13 && buffer[i + 3] === 10) {
                return i;
            }
        }
        return -1;
    }

    function makeServerIncomingMessage(head, socket) {
        const req = new IncomingMessage();
        const lines = head.split('\r\n');
        const requestLine = lines[0].split(' ');
        req.method = requestLine[0] || 'GET';
        req.url = requestLine[1] || '/';
        const version = /^HTTP\/(\d+)\.(\d+)$/.exec(requestLine[2] || 'HTTP/1.1');
        if (version) {
            req.httpVersionMajor = Number(version[1]);
            req.httpVersionMinor = Number(version[2]);
            req.httpVersion = version[1] + '.' + version[2];
        }
        const headers = {};
        const rawHeaders = [];
        for (const line of lines.slice(1)) {
            if (!line) {
                continue;
            }
            const colon = line.indexOf(':');
            if (colon === -1) {
                continue;
            }
            const name = line.slice(0, colon).trim();
            const value = line.slice(colon + 1).trim();
            rawHeaders.push(name, value);
            const key = name.toLowerCase();
            if (headers[key] === undefined) {
                headers[key] = value;
            } else if (key === 'set-cookie') {
                headers[key] = (Array.isArray(headers[key]) ? headers[key] : [headers[key]]).concat(value);
            } else {
                headers[key] = String(headers[key]) + ', ' + value;
            }
        }
        req.headers = headers;
        req.rawHeaders = rawHeaders;
        req.socket = socket;
        req.connection = socket;
        return req;
    }

    function sendSimpleError(socket, statusCode) {
        const reason = STATUS_CODES[statusCode] || 'Error';
        // llrt's socket.end() takes no data argument — write, then end.
        socket.write(
            'HTTP/1.1 ' + statusCode + ' ' + reason + '\r\nContent-Length: 0\r\nConnection: close\r\n\r\n',
            function () {
                socket.end();
            },
        );
    }

    function attachServerConnection(server, socket) {
        server.emit('connection', socket);
        let buffer = Buffer.alloc(0);
        socket.on('data', function (chunk) {
            buffer = buffer.length === 0 ? toBodyBuffer(chunk) : Buffer.concat([buffer, toBodyBuffer(chunk)]);
            // Parse every complete request in the buffer; a pipelined second request waits in the
            // remainder for the next data event.
            for (;;) {
                const headEnd = indexOfHeaderEnd(buffer, 0);
                if (headEnd === -1) {
                    if (buffer.length > maxHeaderSize) {
                        sendSimpleError(socket, 431);
                        socket.destroy();
                        return;
                    }
                    break;
                }
                // A *complete* header larger than the limit is rejected too; the check above only
                // covers an unterminated one, so a single 17,000-character value slipped through.
                if (headEnd + 4 > maxHeaderSize) {
                    sendSimpleError(socket, 431);
                    socket.destroy();
                    return;
                }
                const head = buffer.slice(0, headEnd).toString('latin1');
                const req = makeServerIncomingMessage(head, socket);
                const transferEncoding = String(req.headers['transfer-encoding'] || '').toLowerCase();
                if (transferEncoding === 'chunked' || req.method === 'CONNECT') {
                    sendSimpleError(socket, 501);
                    socket.destroy();
                    return;
                }
                // A valid Content-Length is one non-negative integer. A duplicated header ("31, 31")
                // or any other value is rejected rather than coerced to 0 (which let the declared body
                // be parsed as the next request).
                const rawContentLength = req.headers['content-length'];
                let contentLength = 0;
                if (rawContentLength !== undefined) {
                    const text = Array.isArray(rawContentLength) ? rawContentLength.join(', ') : String(rawContentLength);
                    if (!/^\d+$/.test(text.trim())) {
                        sendSimpleError(socket, 400);
                        socket.destroy();
                        return;
                    }
                    contentLength = Number(text.trim());
                }
                const bodyEnd = headEnd + 4 + contentLength;
                if (buffer.length < bodyEnd) {
                    break;
                }
                const body = buffer.slice(headEnd + 4, bodyEnd);
                buffer = buffer.slice(bodyEnd);
                const res = new ServerResponse(req, socket);
                res.shouldKeepAlive =
                    req.httpVersionMajor > 1 || (req.httpVersionMajor === 1 && req.httpVersionMinor >= 1)
                        ? String(req.headers.connection || '').toLowerCase() !== 'close'
                        : String(req.headers.connection || '').toLowerCase() === 'keep-alive';
                server.emit('request', req, res);
                if (body.length > 0) {
                    req.push(body);
                }
                req.push(null);
                req.complete = true;
                if (buffer.length === 0) {
                    break;
                }
            }
        });
        socket.on('close', function () {
            server._connections.delete(socket);
        });
        socket.on('error', function (err) {
            server.emit('clientError', err, socket);
        });
    }

    function Server(options, requestListener) {
        if (typeof options === 'function') {
            requestListener = options;
            options = undefined;
        }
        this._connections = new Set();
        const server = this;
        this._netServer = net.createServer(function (socket) {
            server._connections.add(socket);
            attachServerConnection(server, socket);
        });
        EventEmitter.call(this);
        if (requestListener) {
            this.on('request', requestListener);
        }
        this._netServer.on('listening', function () {
            server.emit('listening');
        });
        this._netServer.on('close', function () {
            server.emit('close');
        });
        this._netServer.on('error', function (err) {
            server.emit('error', err);
        });
        this.listening = false;
        this.maxRequestsPerSocket = 0;
        this.timeout = 0;
        this.keepAliveTimeout = 5000;
        this.headersTimeout = 60000;
        this.requestTimeout = 300000;
        const self = this;
        this.on('listening', function () {
            self.listening = true;
        });
        this.on('close', function () {
            self.listening = false;
        });
    }
    Object.setPrototypeOf(Server.prototype, EventEmitter.prototype);
    Object.setPrototypeOf(Server, EventEmitter);

    Server.prototype.listen = function (port, hostname, backlog, callback) {
        // Node's overload lattice, reduced to the smoke path shapes: (port[, host][, cb]),
        // (port[, backlog][, cb]), (options[, cb]).
        let options = null;
        const args = Array.prototype.slice.call(arguments);
        if (typeof args[0] === 'object' && args[0] !== null) {
            options = args.shift();
        }
        callback = typeof args[args.length - 1] === 'function' ? args.pop() : undefined;
        if (options) {
            port = options.port;
            hostname = options.host || options.hostname;
            if (options.backlog !== undefined) {
                backlog = options.backlog;
            }
        } else {
            port = args.shift();
            if (typeof args[0] === 'string') {
                hostname = args.shift();
            }
            if (typeof args[0] === 'number') {
                backlog = args.shift();
            }
        }
        if (callback) {
            this.once('listening', callback);
        }
        const netArgs = [];
        if (port === undefined && options && options.path) {
            netArgs.push({ path: options.path });
        } else {
            netArgs.push(port === undefined ? 0 : port);
            if (hostname !== undefined) {
                netArgs.push(hostname);
            }
        }
        if (backlog !== undefined) {
            netArgs.push(backlog);
        }
        this._netServer.listen.apply(this._netServer, netArgs);
        return this;
    };

    Server.prototype.close = function (callback) {
        if (callback) {
            this.once('close', callback);
        }
        this._netServer.close();
        return this;
    };

    Server.prototype.address = function () {
        return this._netServer.address();
    };

    Server.prototype.closeAllConnections = function () {
        for (const socket of this._connections) {
            socket.destroy();
        }
        this._connections.clear();
    };
    Server.prototype.closeIdleConnections = function () {};

    Server.prototype.setTimeout = function (msecs, callback) {
        this.timeout = msecs;
        if (callback) {
            this.on('timeout', callback);
        }
        return this;
    };

    function createServer(options, requestListener) {
        return new Server(options, requestListener);
    }

    function makeModule(protocol, defaultPort) {
        const request = function (input, options, cb) {
            if (typeof options === 'function') {
                cb = options;
                options = undefined;
            }
            if (protocol === 'https:') {
                assertHttpsProtocol(input, options);
            }
            return new ClientRequest(input, options, cb, protocol, defaultPort);
        };
        const get = function (input, options, cb) {
            const req = request(input, options, cb);
            req.end();
            return req;
        };
        const agent = new Agent(AGENT_DEFAULTS);
        const isHttp = protocol === 'http:';
        const serverCtor = isHttp
            ? Server
            : function () {
                  throw unsupportedServer('https server half (createServer/Server)');
              };
        const serverResponseCtor = isHttp
            ? ServerResponse
            : function () {
                  throw unsupportedServer('https server half (ServerResponse)');
              };
        return {
            Agent: Agent,
            ClientRequest: ClientRequest,
            IncomingMessage: IncomingMessage,
            OutgoingMessage: OutgoingMessage,
            Server: serverCtor,
            ServerResponse: serverResponseCtor,
            globalAgent: agent,
            METHODS: METHODS,
            STATUS_CODES: STATUS_CODES,
            maxHeaderSize: 16384,
            request: request,
            get: get,
            // The server half is plain HTTP/1.1 over `net.Server` — only the `http` module gets
            // it; `https.createServer` needs TLS and stays the FR-011 named gap.
            createServer: isHttp
                ? createServer
                : function () {
                      throw unsupportedServer('https server half (createServer/Server)');
                  },
            validateHeaderName: validateHeaderName,
            validateHeaderValue: validateHeaderValue,
            setMaxIdleHTTPParsers: function () {},
            closeAllConnections: function () {},
            closeIdleConnections: function () {},
        };
    }

    const httpSurface = makeModule('http:', 80);
    // The `https` builtin is this same client core over port 443 (see polyfills/https.js).
    httpSurface.__make = makeModule;
    return httpSurface;
})()
