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
        // `$undefined` is the session's marker for a `Reply::Empty` (`ReplyOKEmpty`), which upstream
        // resolves with `undefined`; it is never a serialized JSON value, so it cannot collide.
        if (ok && payloadJson === '$undefined') {
            pending.resolve(undefined);
            return;
        }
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
        // Editor id → the facade's `TextEditor` wrapper. Upstream hands out one `ExtHostTextEditor`
        // per id, so `showTextDocument` and `window.activeTextEditor` yield the same object.
        editorWrappers: new Map(),
        activeEditorId: null,
        // IWorkspaceData of the workspace feeds.
        workspace: null,
        // The tab model of `$acceptEditorTabModel`, kept raw.
        tabModel: null,
        // The `$acceptStaticEntries` of ExtHostStatusBar, kept raw: the parent folds
        // `contributes.statusBarItems` in at startup (before the facade module loads), so the facade's
        // `createStatusBarItem` reads a contribution's properties from here.
        staticStatusItems: [],
        // Extension descriptions keyed by id, derived from the session init payload (upstream's
        // IExtHostInitData.extensions); the backing store of the facade's `extensions` namespace.
        extensions: {},
        // `findTextInFiles` results: request id → the callback that maps a wire `IFileMatch` to the
        // API's `TextSearchResult`. The host feeds `$handleTextSearchResult` before the search's
        // reply, so the callback lives until the reply settles.
        textSearchCallbacks: new Map(),
        textSearchRequestId: 0,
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

    // extHostMemento.ts `ExtensionMemento` over the `MainThreadStorage` proxy: the in-memory value,
    // seeded from `$initializeExtensionStorage(shared, id)` (a JSON string) and written back with
    // `$setValue(shared, id, value)`. `update` reflects in memory synchronously (the API's `keys()`
    // reads it back before the write lands) and persists asynchronously. `shared` picks the profile
    // storage (globalState) or the workspace one (workspaceState).
    function makeMemento(shared, id) {
        const rpc = globalThis.__rscodeRpc;
        const key = String(id).toLowerCase();
        let value = {};
        const seed = (raw) => {
            if (raw) {
                try { value = JSON.parse(raw) || {}; } catch (_error) { value = {}; }
            } else {
                value = {};
            }
        };
        if (rpc) rpc('MainThreadStorage', '$initializeExtensionStorage', shared, key).then(seed).catch(() => {});
        return {
            // extHostMemento.ts `keys()`: the keys whose value is not `undefined`, in insertion order.
            keys() { return Object.entries(value).filter(([, v]) => v !== undefined).map(([k]) => k); },
            get(name, defaultValue) {
                const found = value[name];
                return found === undefined ? defaultValue : found;
            },
            update(name, data) {
                // extHostMemento.ts `update`: a non-null object is stored through a JSON round-trip, so a
                // Date becomes a string, a RegExp or a class instance a plain object, and a cyclic object
                // throws `Converting circular structure to JSON` (issue #209479).
                if (data !== null && typeof data === 'object') value[name] = JSON.parse(JSON.stringify(data));
                else if (data === undefined) delete value[name];
                else value[name] = data;
                if (rpc) rpc('MainThreadStorage', '$setValue', shared, key, value).catch(() => {});
                return Promise.resolve();
            },
            setKeysForSync(_keys) {},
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
            // the anchor reads `context.extensionPath` to join its bundled `bin/anchor` CLI.
            extensionPath: dir,
            asAbsolutePath: function (relativePath) {
                if (!relativePath) return dir;
                return (dir.replace(/\/$/, '') + '/' + String(relativePath).replace(/^\//, '')).replace(/\\/g, '/');
            },
            ...storageUris(id),
            // extHostMemento.ts `ExtensionMemento`: `globalState` is the shared (profile) storage, the
            // `workspaceState` the workspace one; both are `MainThreadStorage`-backed Mementos. The old
            // stubs answered `undefined`/`Promise.resolve()` and had no `keys()`, so `context.globalState`
            // threw `not a function` on `keys()`.
            workspaceState: makeMemento(false, id),
            globalState: makeMemento(true, id),
            secrets: {
                get: function () { return Promise.resolve(undefined); },
                store: function () { return Promise.resolve(); },
                delete: function () { return Promise.resolve(); },
            },
            // Upstream `ExtensionContext.extensionMode`: the port runs a dev build (the reference's
            // own api-tests assert nothing here), so Development (2) matches the packaged app's role.
            extensionMode: 2,
            // `ExtensionContext.environmentVariableCollection` (upstream `extHostExtensionService`
            // builds it per extension through `ExtHostTerminalService.createEnvironmentVariableCollection`):
            // `replace`/`append`/`prepend`/`clear`/`delete` accumulate into a diff the parent applies
            // through `MainThreadTerminalService.$setEnvironmentVariableCollection`. The default mutator
            // is `replace` (upstream `_mutate`), and the collection is per extension, not per terminal.
            environmentVariableCollection: makeEnvironmentVariableCollection(id),
            // `ExtensionContext.withLock(task)` (upstream `extHostExtensionLock.ExtensionLock.withLock`):
            // acquire the extension's lock on the main thread, run the task with a cancellation token,
            // and release it in a `finally`. A connection loss that takes the lock back cancels the task;
            // the port has no reconnect, so the token only fires on deactivation (never observed here).
            withLock: function (task) {
                const rpc = globalThis.__rscodeRpc;
                const callId = makeUuid();
                const source = makeCancellationTokenSource();
                return Promise.resolve(rpc('MainThreadExtensionService', '$acquireExtensionLock', callId, String(id)))
                    .then(function () { return task(source.token); })
                    .finally(function () {
                        source.cancel();
                        rpc('MainThreadExtensionService', '$releaseExtensionLock', callId).catch(function () {});
                    });
            },
        };
    }

    // A uuidv4 from `crypto.randomBytes` (the two engines' `crypto` surface has no `randomUUID`).
    function makeUuid() {
        const bytes = require('crypto').randomBytes(16);
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        const hex = bytes.toString('hex');
        return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
    }

    // The minimum `CancellationToken`/`CancellationTokenSource` `withLock` hands the task: upstream's
    // real classes, reduced to the token shape an extension can read.
    function makeCancellationTokenSource() {
        const listeners = [];
        const token = {
            isCancellationRequested: false,
            onCancellationRequested: function (listener) {
                listeners.push(listener);
                return { dispose: function () {} };
            },
        };
        return {
            token: token,
            cancel: function () {
                if (token.isCancellationRequested) return;
                token.isCancellationRequested = true;
                for (const listener of listeners) { try { listener(); } catch (_) {} }
            },
            dispose: function () {},
        };
    }

    // The `EnvironmentVariableCollection` an `ExtensionContext` exposes: a per-extension diff of the
    // terminal environment, pushed to the parent on every mutation (upstream `_mutate` schedules a
    // `$setEnvironmentVariableCollection`; here each mutation sends the current diff at once).
    function makeEnvironmentVariableCollection(extensionId) {
        // extHostTerminalService.ts `UnifiedEnvironmentVariableCollection` + `ScopedEnvironmentVariableCollection`.
        // `map` keys a mutator by `variable` (unscoped) or `variable:::scopeKey`; each mutator is
        // `{ variable, value, type, options, scope }` with the numeric `EnvironmentVariableMutatorType`.
        // A mutation serializes the whole map and pushes it through `$setEnvironmentVariableCollection`
        // as `[key, mutator]` pairs so the next `createTerminal` already sees it.
        const REPLACE = 1;
        const APPEND = 2;
        const PREPEND = 3;
        const map = new Map();
        const descriptionMap = new Map();
        const scoped = new Map();
        let persistent = true;

        function workspaceKey(workspaceFolder) {
            return workspaceFolder ? String(workspaceFolder.uri) : undefined;
        }
        function scopeKey(scope) {
            return (scope && scope.workspaceFolder ? workspaceKey(scope.workspaceFolder) : undefined) || '';
        }
        function keyOf(variable, scope) {
            const scopeKeyValue = scopeKey(scope);
            return scopeKeyValue.length ? variable + ':::' + scopeKeyValue : variable;
        }
        function send() {
            const entries = Array.from(map.entries());
            globalThis.__rscodeRpc('MainThreadTerminalService', '$setEnvironmentVariableCollection',
                String(extensionId), persistent, entries.length === 0 ? undefined : entries, Array.from(descriptionMap.entries())).catch(function () {});
        }
        function convertMutator(mutator) {
            return { variable: mutator.variable, value: mutator.value, type: mutator.type, options: mutator.options ?? undefined };
        }
        function setIfDiffers(variable, value, type, options, scope) {
            const resolved = options ? { applyAtProcessCreation: options.applyAtProcessCreation ?? false, applyAtShellIntegration: options.applyAtShellIntegration ?? false } : { applyAtProcessCreation: true };
            if (options && options.applyAtProcessCreation === false && !options.applyAtShellIntegration) {
                throw new Error('EnvironmentVariableMutatorOptions must apply at either process creation or shell integration');
            }
            const key = keyOf(variable, scope);
            const current = map.get(key);
            const currentScope = current && current.scope && current.scope.workspaceFolder ? current.scope.workspaceFolder.index : undefined;
            const newScope = scope && scope.workspaceFolder ? scope.workspaceFolder.index : undefined;
            if (!current || current.value !== value || current.type !== type
                || (current.options && current.options.applyAtProcessCreation) !== resolved.applyAtProcessCreation
                || (current.options && current.options.applyAtShellIntegration) !== resolved.applyAtShellIntegration
                || currentScope !== newScope) {
                map.set(key, { variable, value, type, options: resolved, scope: scope });
                send();
            }
        }
        function variableMap(scope) {
            const result = [];
            for (const [, mutator] of map) {
                if (scopeKey(mutator.scope) === scopeKey(scope)) result.push([mutator.variable, convertMutator(mutator)]);
            }
            return result;
        }
        function setDescription(description, scope) {
            const key = scopeKey(scope);
            let text;
            if (typeof description === 'string') text = description;
            else text = description ? String(description.value).split('\n\n')[0] : undefined;
            const current = descriptionMap.get(key);
            if (!current || current.description !== text) {
                descriptionMap.set(key, { description: text, scope: scope });
                send();
            }
        }
        function makeScoped(scope) {
            const collection = {
                get persistent() { return persistent; },
                set persistent(value) { persistent = value; send(); },
                getScoped(innerScope) { return getScoped(innerScope); },
                replace(variable, value, options) { setIfDiffers(variable, String(value), REPLACE, options ?? { applyAtProcessCreation: true }, scope); },
                append(variable, value, options) { setIfDiffers(variable, String(value), APPEND, options ?? { applyAtProcessCreation: true }, scope); },
                prepend(variable, value, options) { setIfDiffers(variable, String(value), PREPEND, options ?? { applyAtProcessCreation: true }, scope); },
                get(variable) {
                    const mutator = map.get(keyOf(variable, scope));
                    return mutator ? convertMutator(mutator) : undefined;
                },
                forEach(callback, thisArg) {
                    for (const [variable, mutator] of variableMap(scope)) callback.call(thisArg, variable, mutator, collection);
                },
                delete(variable) { map.delete(keyOf(variable, scope)); send(); },
                clear() {
                    if (scope && scope.workspaceFolder) {
                        for (const [key, mutator] of map) {
                            if (mutator.scope && mutator.scope.workspaceFolder && mutator.scope.workspaceFolder.index === scope.workspaceFolder.index) map.delete(key);
                        }
                        descriptionMap.delete(scopeKey(scope));
                    } else {
                        map.clear();
                        descriptionMap.clear();
                    }
                    send();
                },
                get description() { const value = descriptionMap.get(scopeKey(scope)); return value ? value.description : undefined; },
                set description(value) { setDescription(value, scope); },
                [Symbol.iterator]() { return variableMap(scope)[Symbol.iterator](); },
            };
            return collection;
        }
        function getScoped(scope) {
            const key = scopeKey(scope);
            let collection = scoped.get(key);
            if (!collection) {
                collection = makeScoped(scope);
                scoped.set(key, collection);
            }
            return collection;
        }
        return getScoped(undefined);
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
            const key = uriKey(removed[i]);
            // The close event fires with the same api object before the store entry goes, so the
            // facade (which owns the emitter) gets one last look at the cached document.
            if (typeof globalThis.__rscodeDocumentRemoved === 'function') globalThis.__rscodeDocumentRemoved(key);
            state.documents.delete(key);
        }
        const added = delta.addedDocuments || [];
        for (let i = 0; i < added.length; i++) {
            const doc = added[i];
            const rawEol = doc.EOL || doc.eol;
            const eol = rawEol === '\r\n' ? '\r\n' : '\n';
            state.documents.set(uriKey(doc.uri), {
                uri: doc.uri,
                languageId: doc.languageId || 'plaintext',
                version: typeof doc.versionId === 'number' ? doc.versionId : 1,
                lines: Array.isArray(doc.lines) ? doc.lines.slice() : [''],
                eol: eol,
                encoding: doc.encoding || 'utf8',
                isDirty: !!doc.isDirty,
                isReadonly: !!doc.isReadonly,
            });
        }
        const removedEditors = delta.removedEditors || [];
        for (let i = 0; i < removedEditors.length; i++) {
            const id = typeof removedEditors[i] === 'string' ? removedEditors[i] : removedEditors[i] && removedEditors[i].id;
            state.editors.delete(id);
            // A removed editor's wrapper must go too, or a later re-add of the same id would hand out
            // the old object (extHostDocumentsAndEditors.ts keeps identity only for live editors).
            state.editorWrappers.delete(id);
        }
        const addedEditors = delta.addedEditors || [];
        for (let i = 0; i < addedEditors.length; i++) {
            const editor = addedEditors[i];
            if (!editor || !editor.id) continue;
            // Mutate a known editor in place (extHostDocumentsAndEditors.ts `_acceptDocumentsAndEditorsDelta`
            // updates the same ExtHostTextEditor): replacing the object would leave the facade's cached
            // TextEditor wrapper — which closes over it — reporting the editor's stale view column.
            const existing = state.editors.get(editor.id);
            if (existing) {
                existing.documentKey = uriKey(editor.documentUri);
                existing.selections = editor.selections || [];
                existing.options = editor.options || null;
                existing.viewColumn = editor.editorPosition;
                existing.visibleRanges = editor.visibleRanges || [];
            } else {
                state.editors.set(editor.id, {
                    id: editor.id,
                    documentKey: uriKey(editor.documentUri),
                    selections: editor.selections || [],
                    options: editor.options || null,
                    viewColumn: editor.editorPosition,
                    visibleRanges: editor.visibleRanges || [],
                });
            }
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
        // telemetryInfo. port.anchor reads vscode.env.language at module scope to pick its
        // locale table and crashed on the unmapped undefined.
        if (state.session) {
            const environment = state.session.environment || {};
            const telemetry = state.session.telemetryInfo || {};
            const remote = state.session.remote || {};
            state.env = {
                appName: environment.appName,
                // extHost.api.impl.ts `get appRoot() { return environment.appRoot?.fsPath ?? ''; }`: the
                // init's appRoot is a Uri, the API's a string path.
                appRoot: environment.appRoot && typeof environment.appRoot === 'object' ? (environment.appRoot.path || '') : (environment.appRoot || ''),
                language: environment.appLanguage,
                machineId: telemetry.machineId,
                sessionId: telemetry.sessionId,
                // extHost.api.impl.ts `get shell() { return extHostTerminalService.getDefaultShell(false); }`:
                // the default shell. The init carries no shell, so read the host process's `$SHELL` (the
                // port's `system_shell`, the same value a launched terminal uses).
                shell: environment.shell || (globalThis.process && globalThis.process.env && globalThis.process.env.SHELL) || '',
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
    feedHandlers.set('ExtHostDocuments:$acceptDirtyStateChanged', function (args) {
        const data = state.documents.get(uriKey(args[0]));
        if (data) data.isDirty = !!args[1];
    });
    feedHandlers.set('ExtHostDocuments:$acceptReadonlyStateChanged', function (args) {
        const data = state.documents.get(uriKey(args[0]));
        if (data) data.isReadonly = !!args[1];
    });
    feedHandlers.set('ExtHostDocuments:$acceptEncodingChanged', function (args) {
        const data = state.documents.get(uriKey(args[0]));
        if (data) data.encoding = args[1];
    });
    // `$acceptModelLanguageChanged` is handled by the facade (vscode_facade.js), which fires the
    // close/open document events around the language update; the runtime must not update `languageId`
    // first, or the close event would already report the new language.
    feedHandlers.set('ExtHostDocuments:$acceptModelSaved', function (args) {
        const data = state.documents.get(uriKey(args[0]));
        if (data) data.isDirty = false;
    });
    feedHandlers.set('ExtHostWorkspace:$initializeWorkspace', function (args) {
        state.workspace = args[0] || state.workspace;
    });
    feedHandlers.set('ExtHostWorkspace:$acceptWorkspaceData', function (args) {
        const previous = state.workspace;
        state.workspace = args[0] || null;
        state.workspacePrevious = previous;
    });
    // mainThreadEditors.ts `$acceptEditorPropertiesChanged`: an editor's options, cursors and visible
    // ranges the parent changed after the editor was created, folded back into the stored editor.
    feedHandlers.set('ExtHostEditors:$acceptEditorPropertiesChanged', function (args) {
        const editor = state.editors.get(args[0]);
        const data = args[1];
        if (!editor || !data) return;
        if (data.options) editor.options = data.options;
        if (data.visibleRanges) editor.visibleRanges = data.visibleRanges;
        if (data.selections && data.selections.selections) {
            editor.selections = data.selections.selections;
            editor.selectionSource = data.selections.source;
        }
    });
    // mainThreadEditors.ts `$acceptEditorPositionData`: the column of each editor, keyed by its id.
    feedHandlers.set('ExtHostEditors:$acceptEditorPositionData', function (args) {
        const positions = args[0];
        if (!positions) return;
        for (const id in positions) {
            const editor = state.editors.get(id);
            if (editor) {
                // Keep the previous column so the facade's `onDidChangeTextEditorViewColumn` listener can
                // tell which editors actually moved (extHostTextEditors.ts `$acceptEditorPositionData`).
                editor.viewColumnPrevious = editor.viewColumn;
                editor.viewColumn = positions[id];
            }
        }
    });
    feedHandlers.set('ExtHostEditorTabs:$acceptEditorTabModel', function (args) {
        state.tabModel = args[0] || null;
    });
    // mainThreadStatusBar.ts `$acceptStaticEntries`: the `statusBarItems` contributions the parent
    // folds once at startup. Kept in the state store so a facade that loads later still sees them.
    feedHandlers.set('ExtHostStatusBar:$acceptStaticEntries', function (args) {
        state.staticStatusItems = args[0] || [];
    });
})();
