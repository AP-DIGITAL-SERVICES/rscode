// The `vscode` facade's runtime half (design §6.4, task 22, FR-008), evaluated once at engine boot —
// before any extension runs, so host→guest feeds that arrive before the first `require('vscode')`
// (the pre-start configuration call, the document deltas of `$startExtensionHost`) land in stores
// instead of vanishing. The facade module (`vscode_facade.js`) is the API surface; everything here
// is transport and raw state:
//
// - `__rscodeRpc(proxy, method, ...args)` → Promise: queues a facade→parent call through the
//   `__rscodeRpcSend` bridge and parks the promise until the session settles it from the wire reply
//   (`__rscodeRpcSettle`, driven by `LlrtEngine::settle_guest_call`).
// - `__rscodeHostCall(proxy, method, argsJson)`: the session's dispatch for parent→facade requests
//   (contributed commands, language providers). Handlers are registered by the facade at require
//   time; a handler's promise outcome crosses back through `__rscodeHostCallSettled` when it cannot
//   settle inside the calling eval.
// - `__rscodeFeed(target, method, argsJson)`: the session's event feed. Built-in stores keep the
//   session init data, the configuration, the document mirror and the editor model; listeners the
//   facade subscribes (`__rscodeOnFeed`) fire after the store update so an emitter always observes
//   post-update state.
//
// The stores mirror upstream's ExtHost actors: ExtHostDocuments keeps its own document model from
// the same `$accept*` frames the Rust mirror (task 14) consumes — one wire, two mirrors, as upstream
// keeps one in the extension host and one on the main side.

(function () {
    'use strict';

    // ---------------------------------------------------------------------------------------------
    // Transport: facade → parent calls
    // ---------------------------------------------------------------------------------------------

    const rpcPending = new Map();

    function errorFromPayload(payload) {
        const err = new Error((payload && payload.message) || 'RPC call failed');
        if (payload && payload.name) err.name = payload.name;
        if (payload && payload.stack) err.stack = payload.stack;
        if (payload && payload.code) err.code = payload.code;
        return err;
    }

    // Called from Rust (`settle_guest_call`) with the wire reply: `payloadJson` is the reply value
    // serialized by the session (`{ $kind: 'buffer', data: number[] }` for a buffer reply, the JSON
    // value otherwise), or the error object on the error leg.
    globalThis.__rscodeRpcSettle = function (localId, ok, payloadJson) {
        const pending = rpcPending.get(localId);
        if (!pending) return;
        rpcPending.delete(localId);
        let payload = null;
        if (payloadJson !== undefined && payloadJson !== null) {
            try {
                payload = JSON.parse(payloadJson);
            } catch (e) {
                pending.reject(e);
                return;
            }
        }
        if (!ok) {
            pending.reject(errorFromPayload(payload));
        } else if (payload && payload.$kind === 'buffer') {
            pending.resolve(Uint8Array.from(payload.data || []));
        } else {
            pending.resolve(payload);
        }
    };

    globalThis.__rscodeRpc = function (proxy, method) {
        const args = Array.prototype.slice.call(arguments, 2);
        return new Promise(function (resolve, reject) {
            let argsJson;
            try {
                argsJson = JSON.stringify(args);
            } catch (e) {
                reject(e);
                return;
            }
            const localId = __rscodeRpcSend(proxy, method, argsJson);
            rpcPending.set(localId, { resolve: resolve, reject: reject });
        });
    };

    // ---------------------------------------------------------------------------------------------
    // Transport: parent → facade calls
    // ---------------------------------------------------------------------------------------------

    const hostHandlers = new Map();
    let nextHostCallId = 1;

    globalThis.__rscodeRegisterHostHandler = function (proxy, method, fn) {
        hostHandlers.set(proxy + ':' + method, fn);
    };

    function errorJson(e) {
        return {
            $isError: true,
            name: (e && e.name) || 'Error',
            message: (e && e.message) || String(e),
            stack: e && e.stack ? String(e.stack) : undefined,
        };
    }
    globalThis.__rscodeErrorJson = errorJson;

    // The session's `host_call`: runs the facade handler and reports the outcome as a JSON string —
    // `{ settled: true, ok, value }` when the handler's result (or throw) is known inside this eval,
    // `{ settled: false, callId }` when the handler returned a real promise: the session parks the
    // wire request under `callId`, and the promise's settlement crosses through the
    // `__rscodeHostCallSettled` bridge from a later pump. `undefined` answers "no handler": the
    // session falls through to its unknown-method error, so a facade gap is the honest wire shape.
    globalThis.__rscodeHostCall = function (proxy, method, argsJson) {
        const handler = hostHandlers.get(proxy + ':' + method);
        if (!handler) return undefined;
        let args = [];
        try {
            args = argsJson ? JSON.parse(argsJson) : [];
        } catch (e) {
            return JSON.stringify({ settled: true, ok: false, value: errorJson(e) });
        }
        let out;
        try {
            out = handler(args);
        } catch (e) {
            return JSON.stringify({ settled: true, ok: false, value: errorJson(e) });
        }
        if (out && typeof out.then === 'function') {
            const callId = nextHostCallId++;
            out.then(
                function (value) {
                    __rscodeHostCallSettled(callId, true, JSON.stringify(value === undefined ? null : value));
                },
                function (e) {
                    __rscodeHostCallSettled(callId, false, JSON.stringify(errorJson(e)));
                }
            );
            return JSON.stringify({ settled: false, callId: callId });
        }
        return JSON.stringify({ settled: true, ok: true, value: out === undefined ? null : out });
    };

    // ---------------------------------------------------------------------------------------------
    // Feeds: session init, configuration, documents, editors, workspace
    // ---------------------------------------------------------------------------------------------

    const state = {
        // The init payload the session feeds at `$startExtensionHost` (environment, workspace,
        // extensions, remote, version, quality, commit).
        session: null,
        // IConfigurationInitData of `$initializeConfiguration`.
        configuration: null,
        // The last `$acceptConfigurationChanged` [data, change] pair.
        configurationChange: null,
        // Derived from the session init payload (see the session:$init handler): the backing
        // store of the facade's `env` namespace.
        env: null,
        // The ExtHostDocuments mirror: uri key → { uri, languageId, version, lines, eol, isDirty }.
        documents: new Map(),
        // The editor model: editor id → { id, documentKey, selections, options, viewColumn, visibleRanges }.
        editors: new Map(),
        activeEditorId: null,
        // IWorkspaceData of the workspace feeds.
        workspace: null,
        // The tab model of `$acceptEditorTabModel`, kept raw.
        tabModel: null,
        // Extension descriptions keyed by id, derived from the session init payload (upstream's
        // IExtHostInitData.extensions); the backing store of the facade's `extensions` namespace.
        extensions: {},
    };
    globalThis.__rscodeState = state;

    // The uri key both mirrors agree on: upstream keys documents by `uri.toString()`, and the wire
    // components round-trip through the same rendering the facade's Uri.toString produces.
    function uriKey(u) {
        if (!u) return '';
        if (typeof u === 'string') return u;
        let out = (u.scheme || '') + '://';
        if (u.authority) out += u.authority;
        out += u.path || '';
        if (u.query) out += '?' + u.query;
        if (u.fragment) out += '#' + u.fragment;
        return out;
    }
    globalThis.__rscodeUriKey = uriKey;

    // ---------------------------------------------------------------------------------------------
    // ExtensionContext: the object passed to an extension's activate(context)
    // ---------------------------------------------------------------------------------------------

    // The context's storage/log URIs, as upstream's `ExtensionContext` builds them:
    // `globalStorageUri = Uri.joinPath(globalStorageHome, id)`,
    // `storageUri = Uri.joinPath(workspaceStorageHome, workspaceId, id)` (undefined without a
    // workspace), `logUri = Uri.joinPath(logsLocation, id)`. The anchor reads
    // `context.globalStorageUri.fsPath` for its server's working directory; `undefined` made the
    // spawn throw `cannot read property 'fsPath' of undefined`.
    function storageUris(id) {
        const Uri = globalThis.__rscodeUri;
        if (!Uri) return { globalStorageUri: undefined, storageUri: undefined, logUri: undefined };
        const session = globalThis.__rscodeState && globalThis.__rscodeState.session;
        const environment = (session && session.environment) || {};
        const lower = String(id).toLowerCase();
        const join = (base, ...segments) => (base ? Uri.joinPath(Uri.from(base), ...segments) : undefined);
        const workspace = globalThis.__rscodeState && globalThis.__rscodeState.workspace;
        return {
            globalStorageUri: join(environment.globalStorageHome, lower),
            storageUri: workspace && workspace.id ? join(environment.workspaceStorageHome, String(workspace.id), lower) : undefined,
            logUri: join(environment.logsLocation, lower),
        };
    }

    // Disposable stack for this activation. Deactivation iterates in reverse and nulls the list.
    function makeContext(id, dir, packageJSON) {
        const subscriptions = [];
        // A real `vscode.Uri` (facade `__rscodeUri`) when the facade is loaded — the extension reads
        // `context.extensionUri.fsPath`; the plain-object fallback keeps a context-shaped value if the
        // facade is not up yet, as the port's own Uri mirror would.
        const extensionUri = globalThis.__rscodeUri
            ? globalThis.__rscodeUri.file(dir)
            : { scheme: 'file', authority: '', path: dir, query: '', fragment: '' };
        return {
            subscriptions: subscriptions,
            extension: {
                id: id,
                extensionUri: extensionUri,
                extensionPath: dir,
                packageJSON: packageJSON || {},
                isActive: true,
            },
            extensionUri: extensionUri,
            // Upstream's deprecated-but-present `ExtensionContext.extensionPath`
            // (`extHostExtensionService.ts` `get extensionPath() { return extensionDescription.extensionLocation.fsPath; }`):
            // the anchor reads `context.extensionPath` to join its bundled `bin/cfactory` CLI.
            extensionPath: dir,
            asAbsolutePath: function (relativePath) {
                if (!relativePath) return dir;
                return (dir.replace(/\/$/, '') + '/' + String(relativePath).replace(/^\//, '')).replace(/\\/g, '/');
            },
            ...storageUris(id),
            workspaceState: {
                get: function () { return undefined; },
                update: function () { return Promise.resolve(); },
            },
            globalState: {
                get: function () { return undefined; },
                update: function () { return Promise.resolve(); },
            },
            secrets: {
                get: function () { return Promise.resolve(undefined); },
                store: function () { return Promise.resolve(); },
                delete: function () { return Promise.resolve(); },
            },
            environmentVariableCollection: undefined,
        };
    }

    globalThis.__rscodeMakeContext = function (id, dir, packageJSON) {
        return makeContext(id, dir, packageJSON);
    };

    function offsetAt(lines, eol, lineNumber, column) {
        let offset = 0;
        for (let i = 0; i < lineNumber - 1 && i < lines.length; i++) {
            offset += lines[i].length + eol.length;
        }
        return offset + (column - 1);
    }

    // Upstream's ExtHostDocumentData._acceptChanges at full-text fidelity: every content change
    // splices the joined text by its (1-based) range and the wire's authoritative rangeLength, then
    // the lines re-split. Same frames, same result as the Rust mirror's line-splice (C5 lives in
    // `documents.rs`; the facade's mirror deals in whole lines and never converts columns itself).
    function applyModelChanged(data, event) {
        if (typeof event.eol === 'string' && event.eol.length > 0) {
            data.eol = event.eol;
        }
        const changes = event.changes || [];
        for (let i = 0; i < changes.length; i++) {
            const change = changes[i];
            if (!change.range) {
                // A full-model change carries no range.
                data.lines = String(change.text || '').split(/\r\n|\r|\n/);
                continue;
            }
            const text = data.lines.join(data.eol);
            const start = offsetAt(data.lines, data.eol, change.range.startLineNumber, change.range.startColumn);
            const next = text.slice(0, start) + (change.text || '') + text.slice(start + (change.rangeLength || 0));
            data.lines = next.split(/\r\n|\r|\n/);
        }
        if (typeof event.versionId === 'number') {
            data.version = event.versionId;
        }
    }

    function acceptDocumentsAndEditorsDelta(delta) {
        const removed = delta.removedDocuments || [];
        for (let i = 0; i < removed.length; i++) {
            state.documents.delete(uriKey(removed[i]));
        }
        const added = delta.addedDocuments || [];
        for (let i = 0; i < added.length; i++) {
            const doc = added[i];
            const eol = doc.eol === '\r\n' ? '\r\n' : '\n';
            state.documents.set(uriKey(doc.uri), {
                uri: doc.uri,
                languageId: doc.languageId || 'plaintext',
                version: typeof doc.versionId === 'number' ? doc.versionId : 1,
                lines: Array.isArray(doc.lines) ? doc.lines.slice() : [''],
                eol: eol,
                isDirty: !!doc.isDirty,
            });
        }
        const removedEditors = delta.removedEditors || [];
        for (let i = 0; i < removedEditors.length; i++) {
            state.editors.delete(typeof removedEditors[i] === 'string' ? removedEditors[i] : removedEditors[i] && removedEditors[i].id);
        }
        const addedEditors = delta.addedEditors || [];
        for (let i = 0; i < addedEditors.length; i++) {
            const editor = addedEditors[i];
            if (!editor || !editor.id) continue;
            state.editors.set(editor.id, {
                id: editor.id,
                documentKey: uriKey(editor.documentUri),
                selections: editor.selections || [],
                options: editor.options || null,
                viewColumn: editor.editorPosition,
                visibleRanges: editor.visibleRanges || [],
            });
        }
        if (delta.newActiveEditor !== undefined) {
            state.activeEditorId = delta.newActiveEditor;
        }
    }

    const feedHandlers = new Map();
    const feedListeners = new Map();

    globalThis.__rscodeOnFeed = function (target, method, fn) {
        const key = target + ':' + method;
        let list = feedListeners.get(key);
        if (!list) {
            list = [];
            feedListeners.set(key, list);
        }
        list.push(fn);
    };

    globalThis.__rscodeFeed = function (target, method, argsJson) {
        let args = [];
        try {
            args = argsJson ? JSON.parse(argsJson) : [];
        } catch (e) {
            return;
        }
        const key = target + ':' + method;
        const handler = feedHandlers.get(key);
        if (handler) handler(args);
        const listeners = feedListeners.get(key);
        if (listeners) {
            for (let i = 0; i < listeners.length; i++) {
                try {
                    listeners[i](args);
                } catch (e) {
                    // A facade listener never kills the feed (FR-005's guest-error isolation).
                    console.error(e);
                }
            }
        }
    };

    feedHandlers.set('session:$init', function (args) {
        state.session = args[0] || null;
        if (state.session && state.session.workspace) {
            state.workspace = state.session.workspace;
        }
        // The facade's `env` namespace reads `state.env`: derive it from the init payload the
        // way upstream's ExtHost does (IExtHostInitData.environment + telemetryInfo) — env.language
        // is appLanguage on the wire, uriScheme is appUriScheme, and the ids come from
        // telemetryInfo. cfly.cfactory reads vscode.env.language at module scope to pick its
        // locale table and crashed on the unmapped undefined.
        if (state.session) {
            const environment = state.session.environment || {};
            const telemetry = state.session.telemetryInfo || {};
            const remote = state.session.remote || {};
            state.env = {
                appName: environment.appName,
                appRoot: environment.appRoot,
                language: environment.appLanguage,
                machineId: telemetry.machineId,
                sessionId: telemetry.sessionId,
                shell: environment.shell,
                uriScheme: environment.appUriScheme,
                remoteName: remote.isRemote ? (remote.authority == null ? undefined : String(remote.authority)) : undefined,
            };
        } else {
            state.env = null;
        }
        // Upstream keys its extension registry by description id; descriptions cross as
        // IExtensionDescription objects with `identifier`/`extensionLocation` wire names.
        const registry = {};
        // The wire shape is IExtensionsInitData: { allExtensions, myExtensions, activationEvents }.
        const extensionsData = (state.session && state.session.extensions) || {};
        const descriptions = Array.isArray(extensionsData.allExtensions) ? extensionsData.allExtensions : [];
        for (const description of descriptions) {
            const id = description.identifier && (description.identifier.value || description.identifier);
            if (typeof id !== 'string') continue;
            registry[id] = {
                id: id,
                extensionUri: description.extensionLocation,
                extensionPath: description.extensionLocation && description.extensionLocation.path,
                isActive: !!description.isActive,
                packageJSON: description,
            };
        }
        state.extensions = registry;
    });
    feedHandlers.set('ExtHostConfiguration:$initializeConfiguration', function (args) {
        state.configuration = args[0] || null;
    });
    feedHandlers.set('ExtHostConfiguration:$acceptConfigurationChanged', function (args) {
        state.configuration = args[0] || state.configuration;
        state.configurationChange = [args[0], args[1]];
    });
    feedHandlers.set('ExtHostDocumentsAndEditors:$acceptDocumentsAndEditorsDelta', function (args) {
        if (args[0]) acceptDocumentsAndEditorsDelta(args[0]);
    });
    feedHandlers.set('ExtHostDocuments:$acceptModelChanged', function (args) {
        const key = uriKey(args[0]);
        const data = state.documents.get(key);
        if (!data) return;
        applyModelChanged(data, args[1] || {});
        data.isDirty = !!args[2];
    });
    feedHandlers.set('ExtHostWorkspace:$initializeWorkspace', function (args) {
        state.workspace = args[0] || state.workspace;
    });
    feedHandlers.set('ExtHostWorkspace:$acceptWorkspaceData', function (args) {
        const previous = state.workspace;
        state.workspace = args[0] || null;
        state.workspacePrevious = previous;
    });
    feedHandlers.set('ExtHostEditorTabs:$acceptEditorTabModel', function (args) {
        state.tabModel = args[0] || null;
    });
})();
