export const version = globalThis.__hostVersion;

const rpc = globalThis.__rscodeRpc;
const registerHostHandler = globalThis.__rscodeRegisterHostHandler;
const onFeed = globalThis.__rscodeOnFeed;
const state = globalThis.__rscodeState;
const checkProposedApi = globalThis.__rscodeCheckProposedApi;
const uriKeyOf = globalThis.__rscodeUriKey;

function currentExtension() {
    // Upstream binds each extension its own API factory; this shared facade approximates it: the active
    // activation's slot first, then the test runner's development extension, then the last activation's
    // (a listener firing after its `activate` returned still belongs to that extension).
    return globalThis.__rscodeCurrentExtension || globalThis.__rscodeTestExtension || globalThis.__rscodeLastExtension || { id: 'unknown', enabledApiProposals: [] };
}

function notImplemented(name) {
    const err = new Error(`NotImplemented: ${name}`);
    err.name = 'NotImplemented';
    throw err;
}

function unsupported(name) {
    const err = new Error(`Unsupported: ${name} is not available in this host`);
    err.name = 'Unsupported';
    throw err;
}

function proposed(proposal) {
    // The native bridge answers `null` when the proposal is allowed and the upstream error string
    // when it is not; the facade throws it so the guest sees extensions.ts:341's exact message.
    // Upstream passes the whole extension descriptor (extensions.ts:339); the bridge takes the
    // two fields the gate reads, from the activating extension's context.
    if (!checkProposedApi) return;
    const extension = currentExtension();
    const message = checkProposedApi(extension.id, extension.enabledApiProposals || null, proposal);
    if (typeof message === 'string') throw new Error(message);
}

function isUri(thing) {
    return thing instanceof Uri || (thing && typeof thing === 'object' && thing._tag === 'uri');
}

export class Uri {
    constructor(scheme, authority, path, query, fragment) {
        this.scheme = scheme || '';
        this.authority = authority || '';
        this.path = path || '';
        this.query = query || '';
        this.fragment = fragment || '';
        this._tag = 'uri';
    }

    static parse(value, strict) {
        if (typeof value !== 'string') throw new TypeError('Uri.parse expects a string');
        const hash = value.indexOf('#');
        const fragment = hash >= 0 ? value.slice(hash + 1) : '';
        let rest = hash >= 0 ? value.slice(0, hash) : value;
        const schemeMatch = rest.match(/^([a-zA-Z][a-zA-Z0-9+\-.]*):/);
        if (!schemeMatch) throw new Error('URI malformed');
        const scheme = schemeMatch[1];
        rest = rest.slice(schemeMatch[0].length);
        let authority = '';
        let path = '';
        let query = '';
        if (rest.startsWith('//')) {
            const authEnd = rest.indexOf('/', 2);
            if (authEnd < 0) {
                authority = rest.slice(2);
                rest = '';
            } else {
                authority = rest.slice(2, authEnd);
                rest = rest.slice(authEnd);
            }
        }
        const q = rest.indexOf('?');
        if (q >= 0) {
            query = rest.slice(q + 1);
            path = rest.slice(0, q);
        } else {
            path = rest;
        }
        return new Uri(scheme, authority, path, query, fragment);
    }

    static file(path) {
        return new Uri('file', '', path || '', '', '');
    }

    static joinPath(base, ...pathSegments) {
        if (!isUri(base)) throw new TypeError('Uri.joinPath expects a Uri');
        let p = base.path || '';
        for (const segment of pathSegments) {
            const s = String(segment || '');
            if (!s) continue;
            if (p.endsWith('/')) p = p + s;
            else if (p) p = p + '/' + s;
            else p = s;
        }
        return new Uri(base.scheme, base.authority, p.replace(/\/+/g, '/'), base.query, base.fragment);
    }

    static from(thing) {
        if (thing instanceof Uri) return thing;
        if (thing && typeof thing === 'object') {
            return new Uri(thing.scheme, thing.authority, thing.path, thing.query, thing.fragment);
        }
        throw new Error('Invalid URI argument');
    }

    static isUri(thing) {
        return isUri(thing);
    }

    get fsPath() {
        // Upstream `uriToFsPath(uri, false)`: on Windows the path is drive-normalized (`/c:/foo` → `c:\foo`)
        // and separators become `\`; on POSIX the path is returned unchanged. The port's `process.platform`
        // is the Rust OS constant, so both Windows spellings are accepted.
        const platform = typeof process !== 'undefined' ? process.platform : undefined;
        if (platform !== 'win32' && platform !== 'windows') return this.path;
        let p = this.path;
        if (/^\/[a-zA-Z]:/.test(p)) p = p.slice(1);
        return p.replace(/\//g, '\\');
    }

    with(change) {
        if (!change) return this;
        return new Uri(
            change.scheme !== undefined ? change.scheme : this.scheme,
            change.authority !== undefined ? change.authority : this.authority,
            change.path !== undefined ? change.path : this.path,
            change.query !== undefined ? change.query : this.query,
            change.fragment !== undefined ? change.fragment : this.fragment
        );
    }

    toString() {
        let out = this.scheme + '://';
        if (this.authority) out += this.authority;
        out += this.path;
        if (this.query) out += '?' + this.query;
        if (this.fragment) out += '#' + this.fragment;
        return out;
    }

    toJSON() {
        return {
            $mid: 1,
            scheme: this.scheme,
            authority: this.authority,
            path: this.path,
            query: this.query,
            fragment: this.fragment,
        };
    }
}

// The activation context (vscode_runtime.js `makeContext`) is built before the facade may be evaluated, so
// it resolves `Uri` lazily through this global: a real Uri carries `fsPath`/`with`/`joinPath`, which the
// anchor extension reads (`context.extensionUri.fsPath`) to locate its bundled CLI.
globalThis.__rscodeUri = Uri;

export class Position {
    constructor(line, character) {
        this.line = line | 0;
        this.character = character | 0;
    }

    static isPosition(thing) {
        return thing instanceof Position || (thing && typeof thing === 'object' && typeof thing.line === 'number' && typeof thing.character === 'number');
    }

    isBefore(other) {
        return this.line < other.line || (this.line === other.line && this.character < other.character);
    }

    isBeforeOrEqual(other) {
        return this.line < other.line || (this.line === other.line && this.character <= other.character);
    }

    isAfter(other) {
        return !this.isBeforeOrEqual(other);
    }

    isAfterOrEqual(other) {
        return !this.isBefore(other);
    }

    isEqual(other) {
        return this.line === other.line && this.character === other.character;
    }

    compareTo(other) {
        if (this.line === other.line) return this.character - other.character;
        return this.line - other.line;
    }

    translate(lineDelta, characterDelta) {
        const ld = lineDelta === undefined ? 0 : lineDelta;
        const cd = characterDelta === undefined ? 0 : characterDelta;
        return new Position(this.line + ld, this.character + cd);
    }

    with(change) {
        if (!change) return this;
        return new Position(
            change.line !== undefined ? change.line : this.line,
            change.character !== undefined ? change.character : this.character
        );
    }
}

export class Range {
    constructor(startLineOrStart, startCharacterOrEnd, endLine, endCharacter) {
        if (Position.isPosition(startLineOrStart)) {
            this.start = new Position(startLineOrStart.line, startLineOrStart.character);
            this.end = new Position(startCharacterOrEnd.line, startCharacterOrEnd.character);
        } else {
            this.start = new Position(startLineOrStart | 0, startCharacterOrEnd | 0);
            this.end = new Position(endLine | 0, endCharacter | 0);
        }
    }

    static isRange(thing) {
        return thing instanceof Range || (thing && typeof thing === 'object' && Position.isPosition(thing.start) && Position.isPosition(thing.end));
    }

    get isEmpty() {
        return this.start.isEqual(this.end);
    }

    get isSingleLine() {
        return this.start.line === this.end.line;
    }

    contains(positionOrRange) {
        if (Position.isPosition(positionOrRange)) {
            return this.start.isBeforeOrEqual(positionOrRange) && this.end.isAfterOrEqual(positionOrRange);
        }
        return this.start.isBeforeOrEqual(positionOrRange.start) && this.end.isAfterOrEqual(positionOrRange.end);
    }

    isEqual(other) {
        return this.start.isEqual(other.start) && this.end.isEqual(other.end);
    }

    intersection(other) {
        const start = this.start.isAfter(other.start) ? this.start : other.start;
        const end = this.end.isBefore(other.end) ? this.end : other.end;
        if (start.isAfter(end)) return undefined;
        return new Range(start, end);
    }

    union(other) {
        const start = this.start.isBefore(other.start) ? this.start : other.start;
        const end = this.end.isAfter(other.end) ? this.end : other.end;
        return new Range(start, end);
    }

    with(change) {
        if (!change) return this;
        return new Range(
            change.start !== undefined ? change.start : this.start,
            change.end !== undefined ? change.end : this.end
        );
    }
}

export class Selection extends Range {
    constructor(anchorLineOrAnchor, anchorCharacterOrActive, activeLine, activeCharacter) {
        let anchor, active;
        if (Position.isPosition(anchorLineOrAnchor)) {
            anchor = anchorLineOrAnchor;
            active = anchorCharacterOrActive;
        } else {
            anchor = new Position(anchorLineOrAnchor | 0, anchorCharacterOrActive | 0);
            active = new Position(activeLine | 0, activeCharacter | 0);
        }
        super(anchor, active);
        this.anchor = anchor;
        this.active = active;
    }

    static isSelection(thing) {
        return thing instanceof Selection || (Range.isRange(thing) && typeof thing.anchor === 'object' && typeof thing.active === 'object');
    }

    get isReversed() {
        return this.anchor.isAfter(this.active);
    }
}

export class Location {
    constructor(uri, rangeOrPosition) {
        this.uri = isUri(uri) ? uri : Uri.from(uri);
        if (Position.isPosition(rangeOrPosition)) {
            this.range = new Range(rangeOrPosition, rangeOrPosition);
        } else {
            this.range = Range.isRange(rangeOrPosition) ? rangeOrPosition : new Range(0, 0, 0, 0);
        }
    }
}

export class DocumentLink {
    constructor(range, target) {
        this.range = range;
        this.target = target;
        this.tooltip = undefined;
    }
}

export class DiagnosticRelatedInformation {
    constructor(location, message) {
        this.location = location;
        this.message = message;
    }
}

export const DiagnosticSeverity = { Error: 0, Warning: 1, Information: 2, Hint: 3 };
export const DiagnosticTag = { Unnecessary: 1, Deprecated: 2 };

export class Diagnostic {
    constructor(range, message, severity) {
        this.range = range;
        this.message = message;
        this.severity = severity;
        this.source = undefined;
        this.code = undefined;
        this.relatedInformation = undefined;
        this.tags = undefined;
    }
}

export class TextEdit {
    constructor(range, newText) {
        this.range = range;
        this.newText = newText;
        this.newEol = undefined;
    }

    static replace(range, newText) {
        return new TextEdit(range, newText);
    }

    static insert(position, newText) {
        return new TextEdit(new Range(position, position), newText);
    }

    static delete(range) {
        return new TextEdit(range, '');
    }

    static isTextEdit(thing) {
        return thing instanceof TextEdit || (thing && typeof thing === 'object' && Range.isRange(thing.range) && typeof thing.newText === 'string');
    }

    setEndOfLine(eol) {
        this.newEol = eol;
    }
}

export class WorkspaceEdit {
    constructor() {
        this._entries = [];
    }

    replace(uri, range, newText) {
        this._entries.push(['replace', isUri(uri) ? uri.toString() : uri, range, newText]);
    }

    insert(uri, position, newText) {
        this._entries.push(['insert', isUri(uri) ? uri.toString() : uri, position, newText]);
    }

    delete(uri) {
        this._entries.push(['delete', isUri(uri) ? uri.toString() : uri]);
    }

    has(uri) {
        const key = isUri(uri) ? uri.toString() : uri;
        return this._entries.some(e => e[1] === key);
    }

    size() {
        return this._entries.length;
    }

    entries() {
        return this._entries.slice();
    }
}

export class Disposable {
    constructor(callOnDispose) {
        this._callOnDispose = callOnDispose;
    }

    dispose() {
        if (this._callOnDispose) {
            this._callOnDispose();
            this._callOnDispose = undefined;
        }
    }

    static from(...disposables) {
        return new Disposable(() => {
            for (const d of disposables) {
                if (d && typeof d.dispose === 'function') d.dispose();
            }
        });
    }
}

export class EventEmitter {
    constructor() {
        this._listeners = [];
        this._event = (listener, thisArgs, disposables) => {
            const wrapped = thisArgs ? listener.bind(thisArgs) : listener;
            this._listeners.push(wrapped);
            const disp = new Disposable(() => {
                const i = this._listeners.indexOf(wrapped);
                if (i >= 0) this._listeners.splice(i, 1);
            });
            if (disposables) disposables.push(disp);
            return disp;
        };
    }

    get event() {
        return this._event;
    }

    fire(data) {
        for (const listener of this._listeners.slice()) {
            try {
                listener(data);
            } catch (e) {
                console.error(e);
            }
        }
    }

    dispose() {
        this._listeners = [];
    }
}

export class CancellationTokenSource {
    constructor() {
        this._isCancelled = false;
        this._emitter = new EventEmitter();
        this.token = {
            isCancellationRequested: false,
            onCancellationRequested: (listener, thisArgs, disposables) => {
                return this._emitter.event(listener, thisArgs, disposables);
            },
        };
    }

    cancel() {
        if (this._isCancelled) return;
        this._isCancelled = true;
        this.token.isCancellationRequested = true;
        this._emitter.fire(undefined);
    }

    dispose() {
        this._emitter.dispose();
    }
}

// Upstream vs/base/common/errors.ts CancellationError: name and message are both 'Canceled', which
// is what `errors.isCancellationError` recognizes on either side of the wire.
export class CancellationError extends Error {
    constructor() {
        super('Canceled');
        this.name = this.message;
    }
}

export class ThemeIcon {
    constructor(id, color) {
        this.id = id;
        this.color = color;
    }

    static File = new ThemeIcon('file');
    static Folder = new ThemeIcon('folder');
}

// vscode.d.ts `ColorThemeKind`: the numeric enum `window.activeColorTheme.kind` reports.
// The facade has no theme RPC feed yet (task 42's cfly.cfactory smoke path is the first consumer
// — it reads `.kind` at activation to pick a preferred theme), so the host reports its default
// workbench theme (vs-dark) until an $acceptColorTheme feed lands; see port/notes.md.
export const ColorThemeKind = {
    Light: 1,
    Dark: 2,
    HighContrast: 3,
    HighContrastLight: 4,
};

// Default workbench theme (vs-dark → ColorThemeKind.Dark); frozen like vscode.d.ts's ColorTheme
// contract, and a singleton so `activeColorTheme` reads are identity-stable like upstream's.
const defaultColorTheme = Object.freeze({ kind: ColorThemeKind.Dark });

export class CodeActionKind {
    constructor(value) {
        this.value = value;
    }

    append(part) {
        return new CodeActionKind(this.value ? this.value + '.' + part : part);
    }

    contains(other) {
        return this.value === other.value || other.value.startsWith(this.value + '.');
    }

    intersects(other) {
        return this.contains(other) || other.contains(this);
    }
}

CodeActionKind.Empty = new CodeActionKind('');
CodeActionKind.QuickFix = new CodeActionKind('quickfix');
CodeActionKind.Refactor = new CodeActionKind('refactor');
CodeActionKind.RefactorExtract = new CodeActionKind('refactor.extract');
CodeActionKind.RefactorInline = new CodeActionKind('refactor.inline');
CodeActionKind.RefactorRewrite = new CodeActionKind('refactor.rewrite');
CodeActionKind.Source = new CodeActionKind('source');
CodeActionKind.SourceOrganizeImports = new CodeActionKind('source.organizeImports');
CodeActionKind.SourceFixAll = new CodeActionKind('source.fixAll');

// vscode.d.ts CodeAction: the guest constructs these (or Command-shaped plain objects) and hands
// them to provideCodeActions; the DTO side is codeActionToDto below.
export class CodeAction {
    constructor(title, kind) {
        this.title = title;
        if (kind) this.kind = kind;
    }
}

export const CompletionItemKind = {
    Text: 0, Method: 1, Function: 2, Constructor: 3, Field: 4, Variable: 5,
    Class: 6, Interface: 7, Module: 8, Property: 9, Unit: 10, Value: 11,
    Enum: 12, Keyword: 13, Snippet: 14, Color: 15, Reference: 16, File: 17,
    Folder: 18, EnumMember: 19, Constant: 20, Struct: 21, Event: 22, Operator: 23,
    TypeParameter: 24, Issue: 25, User: 26,
};

export const CompletionItemTag = { Deprecated: 1 };
export const CompletionItemInsertTextRule = { KeepWhitespace: 1, InsertAsSnippet: 4 };

export const SymbolKind = {
    File: 0, Module: 1, Namespace: 2, Package: 3, Class: 4, Method: 5,
    Property: 6, Field: 7, Constructor: 8, Enum: 9, Interface: 10,
    Function: 11, Variable: 12, Constant: 13, String: 14, Number: 15,
    Boolean: 16, Array: 17, Object: 18, Key: 19, Null: 20, EnumMember: 21,
    Struct: 22, Event: 23, Operator: 24, TypeParameter: 25,
};

export const SymbolTag = { Deprecated: 1 };

export class DocumentSymbol {
    constructor(name, detail, kind, range, selectionRange) {
        this.name = name;
        this.detail = detail;
        this.kind = kind;
        this.range = range;
        this.selectionRange = selectionRange;
        this.children = [];
    }
}

export class SymbolInformation {
    constructor(name, kind, containerNameOrRange, locationOrUri, containerName) {
        this.name = name;
        this.kind = kind;
        if (Range.isRange(containerNameOrRange)) {
            this.location = new Location(locationOrUri, containerNameOrRange);
            this.containerName = containerName || '';
        } else {
            this.location = locationOrUri;
            this.containerName = containerNameOrRange || '';
        }
    }
}

export class CompletionItem {
    constructor(label, kind) {
        this.label = label;
        this.kind = kind;
    }
}

export class MarkdownString {
    constructor(value, supportThemeIcons) {
        this.value = value || '';
        this.supportThemeIcons = !!supportThemeIcons;
        this.supportHtml = false;
        this.baseUri = undefined;
        this.isTrusted = false;
    }

    appendText(value) {
        this.value += value;
        return this;
    }

    appendMarkdown(value) {
        this.value += value;
        return this;
    }

    appendCodeblock(value, language) {
        this.value += '```' + (language || '') + '\n' + value + '\n```';
        return this;
    }
}

export class SnippetString {
    constructor(value) {
        this.value = value || '';
    }
}

export const FileType = { Unknown: 0, File: 1, Directory: 2, SymbolicLink: 64 };
export const FileChangeType = { Changed: 1, Created: 2, Deleted: 3 };

export class DocumentDropOrPasteEditKind {
    constructor(value) {
        this.value = value || '';
    }

    static Empty = new DocumentDropOrPasteEditKind('');
    static Text = new DocumentDropOrPasteEditKind('text');
    static TextUpdateImports = new DocumentDropOrPasteEditKind('text.updateImports');

    append(...parts) {
        return new DocumentDropOrPasteEditKind(this.value ? [this.value, ...parts].join('.') : parts.join('.'));
    }

    intersects(other) {
        const parts = this.value.split('.');
        const otherParts = other.value.split('.');
        for (let i = 0; i < Math.min(parts.length, otherParts.length); i++) {
            if (parts[i] !== otherParts[i]) return false;
        }
        return true;
    }

    contains(other) {
        if (!other.value.startsWith(this.value)) return false;
        return other.value === this.value || other.value[this.value.length] === '.';
    }
}

export const TerminalCompletionItemKind = {
    File: 0, Folder: 1, Method: 2, Alias: 3, Argument: 4,
    Option: 5, OptionValue: 6, Flag: 7, SymbolicLinkFile: 8,
    SymbolicLinkFolder: 9, ScmCommit: 10, ScmBranch: 11, ScmTag: 12,
    ScmStash: 13, ScmRemote: 14, PullRequest: 15, PullRequestDone: 16,
};

export const ExternalUriOpenerPriority = { None: 0, Option: 1, Default: 2, Preferred: 3 };

export class FileSystemError extends Error {
    constructor(messageOrUri, code, name) {
        super(typeof messageOrUri === 'string' ? messageOrUri : `FileSystemError`);
        this.name = name || 'FileSystemError';
        this.code = code || '';
    }

    static FileExists(messageOrUri) { return new FileSystemError(messageOrUri, 'FileExists', 'FileExists'); }
    static FileNotFound(messageOrUri) { return new FileSystemError(messageOrUri, 'FileNotFound', 'FileNotFound'); }
    static FileNotADirectory(messageOrUri) { return new FileSystemError(messageOrUri, 'FileNotADirectory', 'FileNotADirectory'); }
    static FileIsADirectory(messageOrUri) { return new FileSystemError(messageOrUri, 'FileIsADirectory', 'FileIsADirectory'); }
    static NoPermissions(messageOrUri) { return new FileSystemError(messageOrUri, 'NoPermissions', 'NoPermissions'); }
    static Unavailable(messageOrUri) { return new FileSystemError(messageOrUri, 'Unavailable', 'Unavailable'); }
}

export const ViewColumn = {
    Active: -1,
    Beside: -2,
    One: 1,
    Two: 2,
    Three: 3,
    Four: 4,
    Five: 5,
    Six: 6,
    Seven: 7,
    Eight: 8,
    Nine: 9,
};

export const EndOfLine = { LF: 1, CRLF: 2 };
export const ConfigurationTarget = { Global: 1, Workspace: 2, WorkspaceFolder: 3 };
export const TreeItemCollapsibleState = { None: 0, Collapsed: 1, Expanded: 2 };

export class TreeItem {
    constructor(label, collapsibleState) {
        if (typeof label === 'string') {
            this.label = label;
        } else if (label && typeof label === 'object') {
            this.resourceUri = label;
        }
        this.collapsibleState = collapsibleState;
    }
}

export const QuickPickItemKind = { Separator: -1, Default: 0 };
export const StatusBarAlignment = { Left: 0, Right: 1 };
export const ProgressLocation = { SourceControl: 1, Window: 10, Notification: 15 };
export const UIKind = { Desktop: 1, Web: 2 };
export const ExtensionMode = { Production: 1, Development: 2, Test: 3 };
export const ExtensionKind = { UI: 1, Workspace: 2 };

// Upstream vs/platform/log/common/log.ts LogLevel: vscode.github reads LogLevel at module scope to
// build its output channel. Values match upstream's enum exactly.
export const LogLevel = { Off: 0, Trace: 1, Debug: 2, Info: 3, Warning: 4, Error: 5 };

const staticCancellationToken = {
    isCancellationRequested: false,
    onCancellationRequested: () => new Disposable(),
};

// ---------------------------------------------------------------------------------------------
// Provider handles: each facade-side registration gets one the parent quotes back in its calls.
// ---------------------------------------------------------------------------------------------

let nextProviderHandle = 0;

// 0-based facade positions to the parent's 1-based IRange.
function rangeToDto(range) {
    return {
        startLineNumber: range.start.line + 1,
        startColumn: range.start.character + 1,
        endLineNumber: range.end.line + 1,
        endColumn: range.end.character + 1,
    };
}

// SerializedDocumentFilter: a language string, or the filter object as the parent scores it.
function selectorToDto(selector) {
    const entries = Array.isArray(selector) ? selector : [selector];
    return entries.map(entry => typeof entry === 'string' ? { language: entry } : entry);
}

function folderFromUri(uri) {
    if (!uri) return undefined;
    const revived = isUri(uri) ? uri : Uri.from(uri);
    const name = revived.path.split('/').filter(Boolean).pop() || '';
    return { uri: revived, name, index: 0 };
}

const commandHandlers = new Map();

registerHostHandler('ExtHostCommands', '$executeContributedCommand', (args) => {
    const [id, commandArgs] = args || [];
    const fn = commandHandlers.get(id);
    if (!fn) throw new Error(`command '${id}' not found`);
    return fn.apply(undefined, commandArgs || []);
});

export const commands = {
    registerCommand(command, callback, thisArg) {
        const id = typeof command === 'string' ? command : command.identifier;
        if (commandHandlers.has(id)) {
            throw new Error(`command '${id}' already exists`);
        }
        const wrapped = thisArg ? callback.bind(thisArg) : callback;
        commandHandlers.set(id, wrapped);
        rpc('MainThreadCommands', '$registerCommand', id);
        return new Disposable(() => {
            commandHandlers.delete(id);
            rpc('MainThreadCommands', '$unregisterCommand', id).catch(() => {});
        });
    },

    executeCommand(command, ...args) {
        return rpc('MainThreadCommands', '$executeCommand', command, args);
    },

    getCommands(filterInternal) {
        return rpc('MainThreadCommands', '$getCommands', !!filterInternal).then(list => list || []);
    },

    registerTextEditorCommand(command, callback, thisArg) {
        return commands.registerCommand(command, (...args) => {
            const [textEditor, edit] = args;
            return callback.apply(thisArg, [textEditor, edit, ...args.slice(2)]);
        });
    },
};

const activeEditorChanged = new EventEmitter();
const visibleEditorsChanged = new EventEmitter();
const activeTerminalChanged = new EventEmitter();
const closedTerminal = new EventEmitter();
const textEditorSelectionChanged = new EventEmitter();

onFeed('ExtHostDocumentsAndEditors', '$acceptDocumentsAndEditorsDelta', () => {
    activeEditorChanged.fire(window.activeTextEditor);
    visibleEditorsChanged.fire(window.visibleTextEditors);
});

onFeed('ExtHostTerminalService', '$acceptTerminalClosed', ([id, exitCode]) => {
    closedTerminal.fire({ name: '', processId: undefined, exitCode });
});

function lineCharToOffset(lines, eol, line, character) {
    let offset = 0;
    for (let i = 0; i < line && i < lines.length; i++) offset += lines[i].length + eol.length;
    if (line < lines.length) offset += Math.min(character, lines[line].length);
    return offset;
}

function offsetToLineChar(lines, eol, offset) {
    let remaining = offset;
    for (let i = 0; i < lines.length; i++) {
        const len = lines[i].length + eol.length;
        if (remaining <= lines[i].length) return new Position(i, Math.max(0, remaining));
        remaining -= len;
    }
    return new Position(lines.length, 0);
}

function makeTextDocument(key) {
    const data = state.documents.get(key);
    if (!data) return undefined;
    const eol = data.eol === '\r\n' ? EndOfLine.CRLF : EndOfLine.LF;
    // The wire document uri is either the UriComponents DTO the parent renders (revived by
    // Uri.from) or, in the unit fixture, the plain string form the feed carried.
    const revivedUri = isUri(data.uri) ? data.uri : typeof data.uri === 'string' ? Uri.parse(data.uri) : Uri.from(data.uri);
    return {
        uri: revivedUri,
        languageId: data.languageId,
        version: data.version,
        isDirty: !!data.isDirty,
        isClosed: false,
        isUntitled: false,
        eol,
        lineCount: data.lines.length,
        getText(range) {
            const text = data.lines.join(data.eol);
            if (!range) return text;
            const start = lineCharToOffset(data.lines, data.eol, range.start.line, range.start.character);
            const end = lineCharToOffset(data.lines, data.eol, range.end.line, range.end.character);
            return text.slice(start, end);
        },
        lineAt(line) {
            const idx = typeof line === 'object' ? line.line : line;
            const text = data.lines[idx] || '';
            return {
                lineNumber: idx,
                text,
                range: new Range(idx, 0, idx, text.length),
                rangeIncludingLineBreak: new Range(idx, 0, idx, text.length + data.eol.length),
                firstNonWhitespaceCharacterIndex: text.search(/\S/),
                isEmptyOrWhitespace: !text.trim(),
            };
        },
        offsetAt(position) {
            return lineCharToOffset(data.lines, data.eol, position.line, position.character);
        },
        positionAt(offset) {
            return offsetToLineChar(data.lines, data.eol, offset);
        },
        getWordRangeAtPosition(position, regex) {
            const re = regex || /[a-zA-Z0-9_]+/g;
            const line = data.lines[position.line] || '';
            let m;
            while ((m = re.exec(line)) !== null) {
                if (m.index <= position.character && position.character <= m.index + m[0].length) {
                    return new Range(position.line, m.index, position.line, m.index + m[0].length);
                }
            }
            return undefined;
        },
        save() {
            return rpc('MainThreadDocuments', '$save', data.uri).then(() => true);
        },
    };
}

function makeTextEditor(id) {
    const ed = state.editors.get(id);
    if (!ed) return undefined;
    const doc = makeTextDocument(ed.documentKey);
    if (!doc) return undefined;
    return {
        document: doc,
        selection: Selection.isSelection(ed.selections[0]) ? ed.selections[0] : new Selection(0, 0, 0, 0),
        selections: ed.selections.map(s => Selection.isSelection(s) ? s : new Selection(0, 0, 0, 0)),
        options: ed.options || {},
        viewColumn: ed.viewColumn,
        visibleRanges: ed.visibleRanges.map(r => Range.isRange(r) ? r : new Range(0, 0, 0, 0)),
        edit(callback, options) {
            const edit = new WorkspaceEdit();
            callback(edit);
            return workspace.applyEdit(edit, options);
        },
    };
}

// ---------------------------------------------------------------------------------------------
// Webview panel serializers (MainThreadWebviewPanels): a registered viewType revives the panels
// the parent restored, through `$deserializeWebviewPanel`.
// ---------------------------------------------------------------------------------------------

function newWebviewHandle() {
    // extHostWebviewPanels.ts newHandle: a uuid, per panel. crypto.randomUUID is not in both
    // engines' crypto surface, so format one from randomBytes — uuidv4's 16 random bytes with
    // the version/variant nibble set.
    const bytes = require('crypto').randomBytes(16);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    const hex = bytes.toString('hex');
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

const webviewSerializers = new Map();
const webviewPanels = new Map();

function reviveWebviewPanel(handle, viewType, initData) {
    const receiveMessage = new EventEmitter();
    const disposed = new EventEmitter();
    const viewStateChanged = new EventEmitter();
    const entry = { receiveMessage, disposed, viewStateChanged };
    const webview = {
        html: '',
        options: initData.webviewOptions || {},
        cspSource: '',
        postMessage(message) {
            return rpc('MainThreadWebviewPanels', '$postMessage', handle, message, undefined).then(r => !!r);
        },
        onDidReceiveMessage: receiveMessage.event,
        asWebviewUri(uri) { return uri; },
    };
    const panel = {
        viewType,
        title: initData.title || '',
        iconPath: undefined,
        webview,
        options: initData.panelOptions || {},
        viewColumn: initData.position,
        active: !!initData.active,
        visible: true,
        onDidDispose: disposed.event,
        onDidChangeViewState: viewStateChanged.event,
        reveal(viewColumn, preserveFocus) {
            rpc('MainThreadWebviewPanels', '$reveal', handle, { viewColumn, preserveFocus: !!preserveFocus }).catch(() => {});
        },
        dispose() {
            rpc('MainThreadWebviewPanels', '$disposeWebview', handle).catch(() => {});
        },
    };
    entry.panel = panel;
    webviewPanels.set(handle, entry);
    return panel;
}

registerHostHandler('ExtHostWebviewPanels', '$deserializeWebviewPanel', async ([handle, viewType, initData, position]) => {
    const serializer = webviewSerializers.get(viewType);
    if (!serializer || webviewPanels.has(handle)) return undefined;
    const panel = reviveWebviewPanel(handle, viewType, { ...(initData || {}), position });
    await serializer.deserializeWebviewPanel(panel, initData && initData.state);
    return panel.webview.html;
});

onFeed('ExtHostWebviewPanels', '$onDidDisposeWebviewPanel', ([handle]) => {
    const entry = webviewPanels.get(handle);
    if (!entry) return;
    webviewPanels.delete(handle);
    entry.disposed.fire();
});

onFeed('ExtHostWebviewPanels', '$onDidChangeWebviewPanelViewStates', ([states]) => {
    for (const handle of Object.keys(states || {})) {
        const entry = webviewPanels.get(handle);
        if (!entry) continue;
        entry.panel.active = !!states[handle].active;
        entry.panel.visible = !!states[handle].visible;
        entry.panel.viewColumn = states[handle].position;
        entry.viewStateChanged.fire({ webviewPanel: entry.panel });
    }
});

onFeed('ExtHostWebviews', '$onMessage', ([handle, message]) => {
    const entry = webviewPanels.get(handle);
    if (entry) entry.receiveMessage.fire(message);
});

// ---------------------------------------------------------------------------------------------
// Webview views (MainThreadWebviewViews, extHostWebviewViews.ts): a registered provider resolves
// the webview of a contributed `type: webview` view when the main side shows its pane. The main
// side of this port is complete (workbench/webview_views.rs: provider registry, pane model,
// `$resolveWebviewView` host call with [handle, viewId, title, state], visibility feeds), so the
// ext-host side is the missing half (task 42's cfly.cfactory smoke path registers its sidebar
// this way). The view's webview shares the panel webview shape (same `$onMessage` feed key, same
// MainThreadWebviews message RPCs) since the main side models it as a WebviewPanel entry.
// ---------------------------------------------------------------------------------------------

const webviewViewProviders = new Map();
const webviewViews = new Map();

// registerUriHandler: handle → handler, extension id → handle (one handler per extension, the
// upstream extHostUrls.ts rule). Inbound `vscode://` URIs arrive through the ExtHostUrls
// $handleExternalUri feed (wired below, after the Uri class the revival depends on).
const uriHandlers = new Map();
const uriHandlerOwners = new Map();
let nextUriHandlerHandle = 0;

// The main side sends ExtHostUrls.$handleExternalUri (workbench/url_handler.rs); upstream's
// extHostUrls.ts names the same method $handleExternalUri.
onFeed('ExtHostUrls', '$handleExternalUri', ([handle, uriDto]) => {
    const handler = uriHandlers.get(handle);
    if (!handler) return;
    // The wire URI is a UriComponents DTO; Uri.from revives it.
    Promise.resolve().then(() => handler.handleUri(Uri.from(uriDto))).catch(e => console.error(e));
});

class WebviewViewImpl {
    constructor(handle, viewType, title, state) {
        this._handle = handle;
        this.viewType = viewType;
        this._title = title || undefined;
        this._badge = undefined;
        this._visible = true;
        const visibilityChanged = new EventEmitter();
        this._visibilityChanged = visibilityChanged;
        const disposed = new EventEmitter();
        this._disposed = disposed;
        this._isDisposed = false;
        const receiveMessage = new EventEmitter();
        const view = this;
        const webview = {
            html: '',
            options: {},
            cspSource: "'self' https://*.vscode-cdn.net",
            get visible() { return view._visible; },
            postMessage(message) {
                if (view._isDisposed) return Promise.resolve(false);
                // MainThreadWebviewPanels owns `$postMessage` for every webview handle, including
                // the panel entries webview views resolve into (workbench/webview_panels.rs).
                return rpc('MainThreadWebviewPanels', '$postMessage', handle, message, undefined).then(r => !!r);
            },
            onDidReceiveMessage: receiveMessage.event,
            asWebviewUri(resource) {
                // webview.ts asWebviewUri: http(s) passes through; everything else goes behind the
                // app's `vscode-resource.vscode-cdn.net` authority (webview.rs resource_uri).
                if (resource.scheme === 'http' || resource.scheme === 'https') return resource;
                const encodedAuthority = String(resource.authority || '').replace(/./g, char => {
                    const code = char.charCodeAt(0);
                    if ((code >= 97 && code <= 122) || (code >= 65 && code <= 90) || (code >= 48 && code <= 57) || char === '-' || char === '.') {
                        return char;
                    }
                    return '-' + code.toString(16).padStart(4, '0');
                });
                return new Uri('https', `${resource.scheme}+${encodedAuthority}.vscode-resource.vscode-cdn.net`, resource.path, resource.query, resource.fragment);
            },
            // Task 42: the provider exposes state through the panel-shaped entry, not a vscode.d.ts
            // member — kept private so a guest reading it sees the main side's parsed value.
            _state: state,
        };
        // extHostWebviewViews.ts WebviewImpl: the html write crosses as MainThreadWebviews.$setHtml,
        // coalesced per microtask as the panel webview's does — the main side's webview-view panels
        // update their content from exactly this call (cfly.cfactory's sidebar never rendered
        // without it: its resolveWebviewView only assigns webview.html).
        let html = '';
        let htmlUpdate;
        Object.defineProperty(webview, 'html', {
            get() { return html; },
            set(value) {
                if (view._isDisposed) throw new Error('Webview view is disposed');
                html = String(value == null ? '' : value);
                htmlUpdate = htmlUpdate || Promise.resolve().then(() => {
                    htmlUpdate = undefined;
                    rpc('MainThreadWebviews', '$setHtml', handle, html).catch(() => {});
                });
            },
        });
        this.webview = webview;
        this._receiveMessage = receiveMessage;
        this.onDidChangeVisibility = visibilityChanged.event;
        this.onDidDispose = disposed.event;
    }

    get visible() { return this._visible; }
    get title() { return this._title; }
    set title(value) {
        if (this._isDisposed) throw new Error('Webview view is disposed');
        this._title = value;
        rpc('MainThreadWebviewViews', '$setWebviewViewTitle', this._handle, value).catch(() => {});
    }
    get description() { return this._description; }
    set description(value) {
        if (this._isDisposed) throw new Error('Webview view is disposed');
        this._description = value;
        rpc('MainThreadWebviewViews', '$setWebviewViewDescription', this._handle, value).catch(() => {});
    }
    get badge() { return this._badge; }
    set badge(value) {
        if (this._isDisposed) throw new Error('Webview view is disposed');
        if (value && (typeof value.value !== 'number' || typeof value.tooltip !== 'string')) {
            throw new Error('Invalid badge: value and tooltip are required');
        }
        this._badge = value;
        rpc('MainThreadWebviewViews', '$setWebviewViewBadge', this._handle, value).catch(() => {});
    }

    show(preserveFocus) {
        rpc('MainThreadWebviewViews', '$show', this._handle, !!preserveFocus).catch(() => {});
    }

    _dispose() {
        if (this._isDisposed) return;
        this._isDisposed = true;
        webviewViews.delete(this._handle);
        this._disposed.fire();
    }
}

registerHostHandler('ExtHostWebviewViews', '$resolveWebviewView', async ([handle, viewType, title, state]) => {
    const provider = webviewViewProviders.get(viewType);
    if (!provider) throw new Error('No provider registered for webview view: ' + viewType);
    if (webviewViews.has(handle)) return;
    const view = new WebviewViewImpl(handle, viewType, title, state);
    webviewViews.set(handle, view);
    // extHostWebviewViews.ts: cancellation token + the memento state the main side parsed.
    await provider.resolveWebviewView(view, { isCancellationRequested: false, onCancellationRequested: new EventEmitter().event }, state);
    // extHostWebviewViews.ts `$resolveWebviewView` resolves with the webview's html, as
    // `$deserializeWebviewPanel` does: the html the provider assigned during resolve crosses with the
    // answer, and the coalesced `$setHtml` covers any later assignment.
    return view.webview.html;
});

onFeed('ExtHostWebviewViews', '$onDidChangeWebviewViewVisibility', ([handle, visible]) => {
    const view = webviewViews.get(handle);
    if (!view) return;
    view._visible = !!visible;
    view._visibilityChanged.fire();
});

onFeed('ExtHostWebviewViews', '$onDidDisposeWebviewView', ([handle]) => {
    const view = webviewViews.get(handle);
    if (view) view._dispose();
});

// ---------------------------------------------------------------------------------------------
// Tree views (MainThreadTreeViews): the view's elements keep their handles so `$getChildren`,
// `$resolve` and the event feeds find them again.
// ---------------------------------------------------------------------------------------------

const treeViews = new Map();

function serializeTreeItem(item, tree, parentHandle) {
    let handle = tree.handles.get(item);
    if (handle === undefined) {
        handle = String(tree.nextHandle++);
        tree.handles.set(item, handle);
        tree.elements.set(handle, item);
        tree.parents.set(handle, parentHandle);
    }
    const dto = { handle, collapsibleState: item.collapsibleState || TreeItemCollapsibleState.None };
    if (parentHandle !== undefined && parentHandle !== null) dto.parentHandle = parentHandle;
    const label = item.label;
    if (typeof label === 'string') {
        dto.label = { label };
    } else if (label && typeof label === 'object' && typeof label.label === 'string') {
        dto.label = { label: label.label, highlights: label.highlights };
    }
    if (item.resourceUri) dto.resourceUri = item.resourceUri;
    if (item.description !== undefined) dto.description = item.description;
    if (item.tooltip !== undefined) dto.tooltip = item.tooltip;
    if (item.command) dto.command = item.command;
    if (item.contextValue) dto.contextValue = item.contextValue;
    if (item.accessibilityInformation) dto.accessibilityInformation = item.accessibilityInformation;
    const icon = item.iconPath;
    if (icon instanceof Uri) {
        dto.icon = icon;
    } else if (icon && typeof icon === 'object' && icon.id !== undefined) {
        dto.themeIcon = { id: icon.id, color: icon.color };
    } else if (icon && typeof icon === 'object' && (icon.light || icon.dark)) {
        if (icon.light) dto.icon = icon.light;
        if (icon.dark) dto.iconDark = icon.dark;
    }
    if (item.checkboxState !== undefined) {
        const stateValue = typeof item.checkboxState === 'object' ? item.checkboxState.state : item.checkboxState;
        dto.checkbox = { isChecked: stateValue === 1, isVisible: true };
    }
    return dto;
}

registerHostHandler('ExtHostTreeViews', '$hasResolve', ([id]) => {
    const tree = treeViews.get(id);
    return !!(tree && typeof tree.provider.resolveTreeItem === 'function');
});

registerHostHandler('ExtHostTreeViews', '$getChildren', async ([id, parents]) => {
    const tree = treeViews.get(id);
    if (!tree) return [];
    const keys = parents == null ? [null] : parents;
    const groups = [];
    for (let index = 0; index < keys.length; index++) {
        const key = keys[index];
        const element = key === null || key === undefined ? undefined : tree.elements.get(String(key));
        if (key !== null && key !== undefined && element === undefined) {
            groups.push([index]);
            continue;
        }
        try {
            const children = await tree.provider.getChildren(element);
            groups.push([index, ...(children || []).map(child => serializeTreeItem(child, tree, key))]);
        } catch (err) {
            groups.push({ message: String((err && err.message) || err) });
        }
    }
    return groups;
});

registerHostHandler('ExtHostTreeViews', '$resolve', async ([id, handle]) => {
    const tree = treeViews.get(id);
    const element = tree && tree.elements.get(String(handle));
    if (!element || typeof tree.provider.resolveTreeItem !== 'function') return {};
    const item = await tree.provider.resolveTreeItem(element, staticCancellationToken);
    return serializeTreeItem(item || element, tree, tree.parents.get(String(handle)));
});

onFeed('ExtHostTreeViews', '$setExpanded', ([id, handle, expanded]) => {
    const tree = treeViews.get(id);
    const element = tree && tree.elements.get(String(handle));
    if (!element) return;
    (expanded ? tree.expandedEmitter : tree.collapsedEmitter).fire({ element });
});

onFeed('ExtHostTreeViews', '$setSelectionAndFocus', ([id, selection]) => {
    const tree = treeViews.get(id);
    if (!tree) return;
    tree.view.selection = (selection || []).map(handle => tree.elements.get(String(handle))).filter(element => element !== undefined);
    tree.selectionEmitter.fire({ selection: tree.view.selection });
});

onFeed('ExtHostTreeViews', '$setVisible', ([id, visible]) => {
    const tree = treeViews.get(id);
    if (!tree) return;
    tree.view.visible = !!visible;
    tree.visibilityEmitter.fire({ visible: tree.view.visible });
});

onFeed('ExtHostTreeViews', '$changeCheckboxState', ([id, updates]) => {
    const tree = treeViews.get(id);
    if (!tree) return;
    const items = (updates || [])
        .map(update => [tree.elements.get(String(update.treeItemHandle)), update.newState ? 1 : 0])
        .filter(([element]) => element !== undefined);
    if (items.length) tree.checkboxEmitter.fire({ items });
});

// ---------------------------------------------------------------------------------------------
// Browser tabs (MainThreadBrowsers, extHostBrowsers.ts): the proposed `browser` API. The main
// side tracks the browser editors and feeds opens, closes, the active tab and state changes;
// CDP sessions relay raw messages through `$startCDPSession`/`$sendCDPMessage`.
// ---------------------------------------------------------------------------------------------

const browserTabs = new Map();
const browserCDPSessions = new Map();
let activeBrowserTabId = undefined;

const onDidOpenBrowserTabEmitter = new EventEmitter();
const onDidCloseBrowserTabEmitter = new EventEmitter();
const onDidChangeActiveBrowserTabEmitter = new EventEmitter();
const onDidChangeBrowserTabStateEmitter = new EventEmitter();

class FacadeBrowserTab {
    constructor(id, data) {
        this.id = id;
        this._url = data && data.url || '';
        this._title = data && data.title || '';
        this._favicon = data && data.favicon || undefined;
        const that = this;
        // extHostBrowsers.ts ExtHostBrowserTab: the public object reads the tracked state.
        this.value = {
            get url() { return that._url; },
            get title() { return that._title; },
            get icon() {
                return that._favicon ? Uri.parse(that._favicon) : new ThemeIcon('globe');
            },
            startCDPSession() {
                const sessionId = newWebviewHandle();
                return rpc('MainThreadBrowsers', '$startCDPSession', sessionId, that.id).then(() => {
                    const session = new FacadeBrowserCDPSession(sessionId);
                    browserCDPSessions.set(sessionId, session);
                    return session.value;
                });
            },
            close() {
                return rpc('MainThreadBrowsers', '$closeBrowserTab', that.id).then(() => undefined);
            },
        };
    }

    update(data) {
        let changed = false;
        if (data.url !== undefined && data.url !== this._url) {
            this._url = data.url;
            changed = true;
        }
        if (data.title !== undefined && data.title !== this._title) {
            this._title = data.title;
            changed = true;
        }
        if (data.favicon !== this._favicon) {
            this._favicon = data.favicon;
            changed = true;
        }
        return changed;
    }
}

class FacadeBrowserCDPSession {
    constructor(id) {
        this.id = id;
        this._closed = false;
        this._messageEmitter = new EventEmitter();
        this._closeEmitter = new EventEmitter();
        const that = this;
        this.value = {
            get onDidReceiveMessage() { return that._messageEmitter.event; },
            get onDidClose() { return that._closeEmitter.event; },
            sendMessage(message) {
                // extHostBrowsers.ts ExtHostBrowserCDPSession._sendMessage's checks.
                if (that._closed) {
                    return Promise.reject(new Error('Session is closed'));
                }
                if (!message || typeof message !== 'object') {
                    return Promise.reject(new Error('Message must be an object'));
                }
                if (typeof message.id !== 'number') {
                    return Promise.reject(new Error('Message must have a numeric id'));
                }
                if (typeof message.method !== 'string') {
                    return Promise.reject(new Error('Message must have a method string'));
                }
                if (message.params !== undefined && typeof message.params !== 'object') {
                    return Promise.reject(new Error('Message params must be an object'));
                }
                if (message.sessionId !== undefined && typeof message.sessionId !== 'string') {
                    return Promise.reject(new Error('Message sessionId must be a string'));
                }
                return rpc('MainThreadBrowsers', '$sendCDPMessage', that.id, { id: message.id, method: message.method, params: message.params, sessionId: message.sessionId }).then(() => undefined);
            },
            close() {
                that._closed = true;
                return rpc('MainThreadBrowsers', '$closeCDPSession', that.id).then(() => undefined);
            },
        };
    }
}

function getOrCreateBrowserTab(dto) {
    let tab = browserTabs.get(dto.id);
    if (!tab) {
        tab = new FacadeBrowserTab(dto.id, dto);
        browserTabs.set(dto.id, tab);
        onDidOpenBrowserTabEmitter.fire(tab.value);
    } else {
        tab.update(dto);
    }
    return tab;
}

onFeed('ExtHostBrowsers', '$onDidOpenBrowserTab', ([dto]) => {
    getOrCreateBrowserTab(dto);
});

onFeed('ExtHostBrowsers', '$onDidCloseBrowserTab', ([browserId]) => {
    const tab = browserTabs.get(browserId);
    if (!tab) return;
    browserTabs.delete(browserId);
    if (activeBrowserTabId === browserId) {
        activeBrowserTabId = undefined;
    }
    onDidCloseBrowserTabEmitter.fire(tab.value);
});

onFeed('ExtHostBrowsers', '$onDidChangeActiveBrowserTab', ([browserId]) => {
    activeBrowserTabId = browserId === null ? undefined : browserId;
    const tab = activeBrowserTabId ? browserTabs.get(activeBrowserTabId) : undefined;
    onDidChangeActiveBrowserTabEmitter.fire(tab && tab.value);
});

onFeed('ExtHostBrowsers', '$onDidChangeBrowserTabState', ([data]) => {
    const tab = browserTabs.get(data && data.id);
    if (tab && tab.update(data)) {
        onDidChangeBrowserTabStateEmitter.fire(tab.value);
    }
});

onFeed('ExtHostBrowsers', '$onCDPSessionMessage', ([sessionId, message]) => {
    const session = browserCDPSessions.get(sessionId);
    if (session) session._messageEmitter.fire(message);
});

onFeed('ExtHostBrowsers', '$onCDPSessionClosed', ([sessionId]) => {
    const session = browserCDPSessions.get(sessionId);
    if (!session) return;
    browserCDPSessions.delete(sessionId);
    session._closed = true;
    session._closeEmitter.fire();
});


export const window = {
    get activeTextEditor() {
        return state.activeEditorId ? makeTextEditor(state.activeEditorId) : undefined;
    },

    get visibleTextEditors() {
        const out = [];
        for (const id of state.editors.keys()) {
            const ed = makeTextEditor(id);
            if (ed) out.push(ed);
        }
        return out;
    },

    get activeNotebookEditor() {
        return undefined;
    },

    get visibleNotebookEditors() {
        return [];
    },

    showTextDocument(document, options) {
        const uri = isUri(document) ? document : (document && document.uri);
        return rpc('MainThreadTextEditors', '$showTextDocument', uri, options || {});
    },

    showInformationMessage(message, ...items) {
        return rpc('MainThreadMessageService', '$showMessage', 1, message, items).then(r => r);
    },

    showWarningMessage(message, ...items) {
        return rpc('MainThreadMessageService', '$showMessage', 2, message, items).then(r => r);
    },

    showErrorMessage(message, ...items) {
        return rpc('MainThreadMessageService', '$showMessage', 3, message, items).then(r => r);
    },

    createOutputChannel(name, options) {
        const id = name;
        rpc('MainThreadOutputService', '$register', id, name, false, options || null).catch(() => {});
        return {
            name,
            append(value) {
                rpc('MainThreadOutputService', '$append', id, String(value)).catch(() => {});
            },
            appendLine(value) {
                rpc('MainThreadOutputService', '$append', id, String(value) + '\n').catch(() => {});
            },
            clear() {
                rpc('MainThreadOutputService', '$clear', id).catch(() => {});
            },
            show() {
                rpc('MainThreadOutputService', '$reveal', id, 1).catch(() => {});
            },
            hide() {
                rpc('MainThreadOutputService', '$close', id).catch(() => {});
            },
            dispose() {
                rpc('MainThreadOutputService', '$dispose', id).catch(() => {});
            },
        };
    },

    createStatusBarItem(alignment, priority) {
        const id = Math.random().toString(36).slice(2);
        const align = alignment === StatusBarAlignment.Right ? 1 : 0;
        rpc('MainThreadStatusBar', '$setEntry', id, '', '', align, priority || 0, undefined, undefined, undefined, undefined).catch(() => {});
        return {
            id,
            alignment: alignment || StatusBarAlignment.Left,
            priority: priority || 0,
            text: '',
            tooltip: undefined,
            color: undefined,
            command: undefined,
            show() {
                rpc('MainThreadStatusBar', '$setEntry', id, this.text, this.tooltip, align, this.priority, this.command, this.color, undefined, undefined).catch(() => {});
            },
            hide() {
                rpc('MainThreadStatusBar', '$setEntry', id, '', '', align, this.priority, undefined, undefined, undefined, undefined).catch(() => {});
            },
            dispose() {
                rpc('MainThreadStatusBar', '$dispose', id).catch(() => {});
            },
        };
    },

    createTerminal(nameOrOptions, shellPath, shellArgs) {
        const options = typeof nameOrOptions === 'object' ? nameOrOptions : { name: nameOrOptions, shellPath, shellArgs };
        return rpc('MainThreadTerminalService', '$createTerminal', options).then(id => ({
            name: options.name || '',
            processId: Promise.resolve(undefined),
            sendText(text, addNewLine) {
                rpc('MainThreadTerminalService', '$sendText', id, text, addNewLine !== false).catch(() => {});
            },
            show() {
                rpc('MainThreadTerminalService', '$show', id, true).catch(() => {});
            },
            hide() {
                rpc('MainThreadTerminalService', '$hide', id).catch(() => {});
            },
            dispose() {
                rpc('MainThreadTerminalService', '$dispose', id).catch(() => {});
            },
        }));
    },

    createTextEditorDecorationType(options) {
        return { key: Math.random().toString(36).slice(2) };
    },

    onDidChangeActiveTextEditor: activeEditorChanged.event,
    onDidChangeVisibleTextEditors: visibleEditorsChanged.event,
    onDidChangeTextEditorSelection: textEditorSelectionChanged.event,
    onDidChangeActiveTerminal: activeTerminalChanged.event,
    onDidCloseTerminal: closedTerminal.event,

    // Singleton declared next to ColorThemeKind above; event never fires until a theme feed lands.
    get activeColorTheme() {
        return defaultColorTheme;
    },
    onDidChangeActiveColorTheme: new EventEmitter().event,

    showQuickPick(items, options) {
        return rpc('MainThreadQuickOpen', '$pick', items, options || {});
    },

    showInputBox(options) {
        return rpc('MainThreadQuickOpen', '$input', options || {});
    },

    showOpenDialog(options) {
        return rpc('MainThreadDialogs', '$showOpenDialog', options || {});
    },

    showSaveDialog(options) {
        return rpc('MainThreadDialogs', '$showSaveDialog', options || {});
    },

    withProgress(options, task) {
        return Promise.resolve(task({ report: () => {} }, staticCancellationToken));
    },


    createWebviewPanel(viewType, title, showOptions, options) {
        // extHostWebviewPanels.ts createWebviewPanel: one `$createWebviewPanel` carries the panel,
        // then html/message traffic rides the returned handle. The webview the extension drives
        // lives guest-side; the parent reaches it through the `webviewPanels` entries above
        // (feeds $onDidDisposeWebviewPanel / $onDidChangeWebviewPanelViewStates / $onMessage).
        options = options || {};
        const extension = currentExtension();
        const extensionData = state.extensions ? state.extensions[extension.id] : undefined;
        const viewColumn = typeof showOptions === 'object' && showOptions !== null ? showOptions.viewColumn : showOptions;
        const webviewShowOptions = {
            viewColumn,
            preserveFocus: typeof showOptions === 'object' && showOptions !== null && !!showOptions.preserveFocus,
        };
        const workspaceFolders = state.workspaceFolders || [];
        const localResourceRoots = options.localResourceRoots
            ? options.localResourceRoots
            : [extensionData && extensionData.extensionUri, ...workspaceFolders.map(folder => folder.uri)].filter(Boolean);
        const handle = newWebviewHandle();
        rpc('MainThreadWebviewPanels', '$createWebviewPanel',
            { id: extension.id, location: extensionData && extensionData.extensionUri },
            handle,
            viewType,
            {
                title,
                panelOptions: { enableFindWidget: options.enableFindWidget, retainContextWhenHidden: options.retainContextWhenHidden },
                webviewOptions: {
                    enableCommandUris: options.enableCommandUris,
                    enableScripts: options.enableScripts,
                    enableForms: options.enableForms,
                    portMapping: options.portMapping,
                    localResourceRoots,
                },
                serializeBuffersForPostMessage: false,
            },
            webviewShowOptions);
        const receiveMessage = new EventEmitter();
        const disposed = new EventEmitter();
        const viewStateChanged = new EventEmitter();
        const entry = { receiveMessage, disposed, viewStateChanged };
        const webview = {
            html: '',
            options: {
                enableCommandUris: options.enableCommandUris,
                enableScripts: options.enableScripts,
                enableForms: options.enableForms,
                portMapping: options.portMapping,
                localResourceRoots,
            },
            cspSource: "'self' https://*.vscode-cdn.net",
            postMessage(message) {
                return rpc('MainThreadWebviewPanels', '$postMessage', handle, message, undefined).then(r => !!r);
            },
            onDidReceiveMessage: receiveMessage.event,
            asWebviewUri(resource) {
                // webview.ts asWebviewUri: http(s) passes through; everything else goes behind the
                // app's `vscode-resource.vscode-cdn.net` authority (webview.rs resource_uri).
                if (resource.scheme === 'http' || resource.scheme === 'https') return resource;
                const encodedAuthority = String(resource.authority || '').replace(/./g, char => {
                    const code = char.charCodeAt(0);
                    if ((code >= 97 && code <= 122) || (code >= 65 && code <= 90) || (code >= 48 && code <= 57) || char === '-' || char === '.') {
                        return char;
                    }
                    return '-' + code.toString(16).padStart(4, '0');
                });
                return new Uri('https', `${resource.scheme}+${encodedAuthority}.vscode-resource.vscode-cdn.net`, resource.path, resource.query, resource.fragment);
            },
        };
        const panel = {
            viewType,
            title,
            iconPath: undefined,
            webview,
            options: { enableFindWidget: options.enableFindWidget, retainContextWhenHidden: options.retainContextWhenHidden },
            viewColumn,
            active: true,
            visible: true,
            onDidDispose: disposed.event,
            onDidChangeViewState: viewStateChanged.event,
            reveal(revealColumn, preserveFocus) {
                rpc('MainThreadWebviewPanels', '$reveal', handle, { viewColumn: revealColumn, preserveFocus: !!preserveFocus }).catch(() => {});
            },
            dispose() {
                rpc('MainThreadWebviewPanels', '$disposeWebview', handle).catch(() => {});
            },
        };
        entry.panel = panel;
        webviewPanels.set(handle, entry);
        let html = '';
        let htmlUpdate;
        Object.defineProperty(webview, 'html', {
            get() { return html; },
            set(value) {
                html = String(value == null ? '' : value);
                // One $setHtml per microtask: a loop of assignments sends the final document once.
                htmlUpdate = htmlUpdate || Promise.resolve().then(() => {
                    htmlUpdate = undefined;
                    rpc('MainThreadWebviews', '$setHtml', handle, html).catch(() => {});
                });
            },
        });
        return panel;
    },

    registerWebviewPanelSerializer(viewType, serializer) {
        if (webviewSerializers.has(viewType)) {
            throw new Error(`Serializer for view type '${viewType}' already registered`);
        }
        webviewSerializers.set(viewType, serializer);
        rpc('MainThreadWebviewPanels', '$registerSerializer', viewType);
        return new Disposable(() => {
            webviewSerializers.delete(viewType);
            rpc('MainThreadWebviewPanels', '$unregisterSerializer', viewType).catch(() => {});
        });
    },

    registerWebviewViewProvider(viewId, provider, options) {
        // extHostWebviewViews.ts registerWebviewViewProvider: one provider per view id, the
        // retainContextWhenHidden option crosses at registration, and the disposable unregisters.
        if (webviewViewProviders.has(viewId)) {
            throw new Error('View provider already registered for ' + viewId);
        }
        webviewViewProviders.set(viewId, provider);
        const extension = currentExtension();
        rpc('MainThreadWebviewViews', '$registerWebviewViewProvider', { id: extension.id }, viewId, {
            retainContextWhenHidden: !!(options && options.webviewOptions && options.webviewOptions.retainContextWhenHidden),
        }).catch(() => {});
        return new Disposable(() => {
            webviewViewProviders.delete(viewId);
            rpc('MainThreadWebviewViews', '$unregisterWebviewViewProvider', viewId).catch(() => {});
        });
    },

    registerUriHandler(handler) {
        // extHostUrls.ts registerUriHandler: one handler per extension, registered with
        // MainThreadUrls as (handle, extensionId, label). Inbound `vscode://` URIs reach the
        // guest through the ExtHostUrls $handleUri feed (see the uriHandlers map below).
        const extension = currentExtension();
        if (uriHandlerOwners.has(extension.id)) {
            throw new Error('URI handler already registered for ' + extension.id);
        }
        const handle = nextUriHandlerHandle++;
        uriHandlers.set(handle, handler);
        uriHandlerOwners.set(extension.id, handle);
        rpc('MainThreadUrls', '$registerUriHandler', handle, { value: extension.id, _lower: extension.id.toLowerCase() }, extension.displayName || extension.id).catch(() => {});
        return new Disposable(() => {
            uriHandlers.delete(handle);
            uriHandlerOwners.delete(extension.id);
            rpc('MainThreadUrls', '$unregisterUriHandler', handle).catch(() => {});
        });
    },

    registerExternalUriOpener(openerId, opener, metadata) {
        // The port's main side already has an unknown-method fallback for MainThreadUriOpeners,
        // so the facade registers a no-op disposable: extensions can call it without crashing.
        return new Disposable(() => {});
    },

    createTreeView(viewId, options) {
        const provider = options && options.treeDataProvider;
        if (!provider) throw new Error('treeDataProvider is required');
        const dnd = options.dragAndDropController;
        const tree = {
            provider,
            nextHandle: 0,
            handles: new Map(),
            elements: new Map(),
            parents: new Map(),
            expandedEmitter: new EventEmitter(),
            collapsedEmitter: new EventEmitter(),
            selectionEmitter: new EventEmitter(),
            visibilityEmitter: new EventEmitter(),
            checkboxEmitter: new EventEmitter(),
            view: undefined,
        };
        const view = {
            get selection() { return tree._selection || []; },
            set selection(_value) { tree._selection = _value; },
            visible: false,
            message: undefined,
            title: undefined,
            description: undefined,
            badge: undefined,
            onDidExpandElement: tree.expandedEmitter.event,
            onDidCollapseElement: tree.collapsedEmitter.event,
            onDidChangeSelection: tree.selectionEmitter.event,
            onDidChangeVisibility: tree.visibilityEmitter.event,
            onDidChangeCheckboxState: tree.checkboxEmitter.event,
            reveal(element, revealOptions) {
                const handle = tree.handles.get(element);
                if (handle === undefined) return Promise.reject(new Error('element is not in the tree'));
                const chain = [];
                let parent = tree.parents.get(handle);
                while (parent !== undefined && parent !== null) {
                    chain.unshift({ handle: String(parent) });
                    parent = tree.parents.get(String(parent));
                }
                return rpc('MainThreadTreeViews', '$reveal', viewId, { item: { handle }, parentChain: chain }, revealOptions || {}).then(() => undefined);
            },
            dispose() {
                treeViews.delete(viewId);
                rpc('MainThreadTreeViews', '$disposeTree', viewId).catch(() => {});
            },
        };
        tree.view = view;
        for (const property of ['message', 'title', 'description', 'badge']) {
            let value;
            Object.defineProperty(view, property, {
                get() { return value; },
                set(next) {
                    value = next;
                    const method = property === 'badge' ? '$setBadge' : property === 'message' ? '$setMessage' : '$setTitle';
                    if (method === '$setTitle') {
                        rpc('MainThreadTreeViews', method, viewId, view.title, view.description).catch(() => {});
                    } else {
                        rpc('MainThreadTreeViews', method, viewId, next === undefined ? null : next).catch(() => {});
                    }
                },
            });
        }
        treeViews.set(viewId, tree);
        rpc('MainThreadTreeViews', '$registerTreeViewDataProvider', viewId, {
            showCollapseAll: !!options.showCollapseAll,
            canSelectMany: !!options.canSelectMany,
            manuallyManageCheckboxes: !!options.manageCheckboxStateManually,
            hasHandleDrag: !!(dnd && dnd.handleDrag),
            hasHandleDrop: !!(dnd && dnd.handleDrop),
            dropMimeTypes: (dnd && dnd.dropMimeTypes) || [],
            dragMimeTypes: (dnd && dnd.dragMimeTypes) || [],
        });
        if (provider.onDidChangeTreeData) {
            provider.onDidChangeTreeData(elements => {
                const items = {};
                for (const element of elements === undefined ? [] : Array.isArray(elements) ? elements : [elements]) {
                    if (element === null || element === undefined) continue;
                    const handle = tree.handles.get(element);
                    if (handle !== undefined) items[handle] = serializeTreeItem(element, tree, tree.parents.get(handle));
                }
                rpc('MainThreadTreeViews', '$refresh', viewId, items).catch(() => {});
            });
        }
        return view;
    },

// ---------------------------------------------------------------------------------------------

    openBrowserTab(uri, options) {
        proposed('browser');
        // extHostTypeConverters.ts ViewColumn.from: One..Nine shift to the group's zero index, Beside is
        // SIDE_GROUP (-2), Active and anything else the ACTIVE_GROUP (-1).
        const column = options ? options.viewColumn : undefined;
        const viewColumn = typeof column === 'number' && column >= ViewColumn.One ? column - 1
            : column === ViewColumn.Beside ? column
            : ViewColumn.Active;
        return rpc('MainThreadBrowsers', '$openBrowserTab', uri, viewColumn, {
            preserveFocus: options ? options.preserveFocus : undefined,
            inactive: options ? options.background : undefined,
        }).then(dto => getOrCreateBrowserTab(dto).value);
    },

    get browserTabs() {
        proposed('browser');
        return [...browserTabs.values()].map(tab => tab.value);
    },

    get activeBrowserTab() {
        proposed('browser');
        const tab = activeBrowserTabId ? browserTabs.get(activeBrowserTabId) : undefined;
        return tab && tab.value;
    },

    onDidOpenBrowserTab: onDidOpenBrowserTabEmitter.event,
    onDidCloseBrowserTab: onDidCloseBrowserTabEmitter.event,
    onDidChangeActiveBrowserTab: onDidChangeActiveBrowserTabEmitter.event,
    onDidChangeBrowserTabState: onDidChangeBrowserTabStateEmitter.event,
};

const workspaceFoldersChanged = new EventEmitter();
const onDidChangeConfiguration = new EventEmitter();
const onDidSaveTextDocument = new EventEmitter();
const onDidOpenTextDocument = new EventEmitter();
const onDidCloseTextDocument = new EventEmitter();
const onDidChangeTextDocument = new EventEmitter();
const onWillSaveTextDocument = new EventEmitter();
const onDidCreateFiles = new EventEmitter();
const onDidDeleteFiles = new EventEmitter();
const onDidRenameFiles = new EventEmitter();
const onDidGrantWorkspaceTrust = new EventEmitter();

onFeed('ExtHostWorkspace', '$acceptWorkspaceFoldersData', (folders) => {
    state.workspaceFolders = (folders || []).map(f => ({ uri: Uri.from(f.uri), name: f.name, index: f.index }));
    workspaceFoldersChanged.fire({ added: state.workspaceFolders, removed: [] });
});

onFeed('ExtHostConfiguration', '$acceptConfigurationChanged', (change, data) => {
    state.configuration = data;
    onDidChangeConfiguration.fire({ affectsConfiguration: (section) => !!change[section] });
});

onFeed('ExtHostDocuments', '$acceptModelChanged', (uri, changes, version) => {
    const key = isUri(uri) ? uri.toString() : uri;
    const doc = state.documents.get(key);
    if (!doc) return;
    for (const c of changes) {
        const text = doc.lines.join(doc.eol);
        const start = lineCharToOffset(doc.lines, doc.eol, c.range.start.line, c.range.start.character);
        const end = lineCharToOffset(doc.lines, doc.eol, c.range.end.line, c.range.end.character);
        doc.lines = (text.slice(0, start) + c.text + text.slice(end)).split(doc.eol);
        doc.version = version;
        onDidChangeTextDocument.fire({ document: makeTextDocument(key), contentChanges: changes, reason: undefined });
    }
});

onFeed('ExtHostDocuments', '$acceptDirtyStateChanged', ([uri, isDirty]) => {
    const key = isUri(uri) ? uri.toString() : uri;
    const doc = state.documents.get(key);
    if (doc) doc.isDirty = isDirty;
});

onFeed('ExtHostDocuments', '$acceptModelSaved', (uri) => {
    const key = isUri(uri) ? uri.toString() : uri;
    onDidSaveTextDocument.fire(makeTextDocument(key));
});

onFeed('ExtHostFileSystemEventService', '$onFileEvent', (events) => {
    if (events.created) onDidCreateFiles.fire({ files: events.created.map(u => isUri(u) ? u : Uri.from(u)) });
    if (events.deleted) onDidDeleteFiles.fire({ files: events.deleted.map(u => isUri(u) ? u : Uri.from(u)) });
    if (events.renamed) onDidRenameFiles.fire({ files: events.renamed.map(r => ({ oldUri: isUri(r.oldUri) ? r.oldUri : Uri.from(r.oldUri), newUri: isUri(r.newUri) ? r.newUri : Uri.from(r.newUri) })) });
});

// ---- File system providers + workspace.fs (upstream extHostFileSystem + extHostFileSystemConsumer) ----
// Capability bits, matching `native/crates/files` and upstream `files.FileSystemProviderCapabilities`.
const FS_CAP_FILE_READ_WRITE = 2;              // FileReadWrite
const FS_CAP_PATH_CASE_SENSITIVE = 1 << 10;    // PathCaseSensitive
const FS_CAP_PROVIDER_READONLY = 1 << 11;      // Readonly

// scheme → { handle, provider }, registered through `registerFileSystemProvider`.
const fsProviders = new Map();
let nextFsProviderHandle = 1;
// scheme → readonly flag for `isWritableFileSystem` (locally registered schemes only).
const fsWritableByScheme = new Map();
// Local + main-thread capability snapshot for `workspace.fs`'s shortcut and readonly checks.
const fsCapabilitiesByScheme = new Map();

// `Uri.file` short-circuits to the main thread; every other scheme routes through the registered provider.
function fsViaShortcut(uri) {
    return isUri(uri) && uri.scheme === 'file';
}

function fsToBuffer(content) {
    if (content instanceof Uint8Array) return content;
    if (typeof Buffer !== 'undefined' && Buffer.isBuffer && Buffer.isBuffer(content)) return new Uint8Array(content);
    if (content && typeof content === 'object' && typeof content.byteLength === 'number') return new Uint8Array(content);
    return new Uint8Array(0);
}

function fsBase64(u8) {
    return Buffer.from(u8.buffer, u8.byteOffset, u8.byteLength).toString('base64');
}

function fsFromBase64(s) {
    return new Uint8Array(Buffer.from(s, 'base64'));
}

// Map a thrown provider or main-thread error to a facade `FileSystemError`, mirroring
// `extHostFileSystemConsumer._handleError`. A facade `FileSystemError` passes through.
function fsMapError(err) {
    if (err instanceof FileSystemError) throw err;
    const code = (err && (err.code || err.name)) || '';
    const message = (err && err.message) || String(err);
    if (err && (err.name === 'ENOPRO' || message.includes('ENOPRO'))) throw FileSystemError.Unavailable(message);
    switch (code) {
        case 'FileExists': throw FileSystemError.FileExists(message);
        case 'FileNotFound': throw FileSystemError.FileNotFound(message);
        case 'FileNotADirectory': throw FileSystemError.FileNotADirectory(message);
        case 'FileIsADirectory': throw FileSystemError.FileIsADirectory(message);
        case 'NoPermissions': throw FileSystemError.NoPermissions(message);
        case 'Unavailable': throw FileSystemError.Unavailable(message);
        default: throw new FileSystemError(message, code || 'Unknown', code || 'Unknown');
    }
}

function fsCapabilities(uri) {
    const scheme = isUri(uri) ? uri.scheme : undefined;
    return fsCapabilitiesByScheme.get(scheme) || 0;
}

function fsCheckWritable(uri) {
    if (fsCapabilities(uri) & FS_CAP_PROVIDER_READONLY) {
        throw FileSystemError.NoPermissions(isUri(uri) ? uri.toString() : String(uri));
    }
}

// `vscode.workspace.fs`. `file:` short-circuits to the main thread; other schemes call the registered provider.
const fsFacade = {
    async stat(uri) {
        if (fsViaShortcut(uri)) {
            try { return await rpc('MainThreadFileSystem', '$stat', uri.toString()); } catch (e) { fsMapError(e); }
        }
        const entry = fsProviders.get(uri.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${uri.toString()}'`);
        try { return await entry.provider.stat(uri); } catch (e) { fsMapError(e); }
    },
    async readDirectory(uri) {
        if (fsViaShortcut(uri)) {
            try { return await rpc('MainThreadFileSystem', '$readdir', uri.toString()); } catch (e) { fsMapError(e); }
        }
        const entry = fsProviders.get(uri.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${uri.toString()}'`);
        try { return await entry.provider.readDirectory(uri); } catch (e) { fsMapError(e); }
    },
    async createDirectory(uri) {
        fsCheckWritable(uri);
        if (fsViaShortcut(uri)) {
            try { return await rpc('MainThreadFileSystem', '$mkdir', uri.toString()); } catch (e) { fsMapError(e); }
        }
        const entry = fsProviders.get(uri.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${uri.toString()}'`);
        try { return await entry.provider.createDirectory(uri); } catch (e) { fsMapError(e); }
    },
    async readFile(uri) {
        if (fsViaShortcut(uri)) {
            try {
                const r = await rpc('MainThreadFileSystem', '$readFile', uri.toString());
                return r && typeof r.$vsbuffer === 'string' ? fsFromBase64(r.$vsbuffer) : (r instanceof Uint8Array ? r : new Uint8Array(0));
            } catch (e) { fsMapError(e); }
        }
        const entry = fsProviders.get(uri.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${uri.toString()}'`);
        try { return fsToBuffer(await entry.provider.readFile(uri)); } catch (e) { fsMapError(e); }
    },
    async writeFile(uri, content) {
        fsCheckWritable(uri);
        if (fsViaShortcut(uri)) {
            try { return await rpc('MainThreadFileSystem', '$writeFile', uri.toString(), { $vsbuffer: fsBase64(fsToBuffer(content)) }); } catch (e) { fsMapError(e); }
        }
        const entry = fsProviders.get(uri.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${uri.toString()}'`);
        try { return await entry.provider.writeFile(uri, fsToBuffer(content), { create: true, overwrite: true }); } catch (e) { fsMapError(e); }
    },
    async delete(uri, options) {
        fsCheckWritable(uri);
        const opts = { recursive: !!(options && options.recursive), useTrash: !!(options && options.useTrash) };
        if (fsViaShortcut(uri)) {
            try { return await rpc('MainThreadFileSystem', '$delete', uri.toString(), opts); } catch (e) { fsMapError(e); }
        }
        const entry = fsProviders.get(uri.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${uri.toString()}'`);
        try { return await entry.provider.delete(uri, opts); } catch (e) { fsMapError(e); }
    },
    async rename(source, target, options) {
        fsCheckWritable(source);
        fsCheckWritable(target);
        const overwrite = !!(options && options.overwrite);
        if (fsViaShortcut(source) && fsViaShortcut(target)) {
            try { return await rpc('MainThreadFileSystem', '$rename', source.toString(), target.toString(), { overwrite }); } catch (e) { fsMapError(e); }
        }
        if (source.scheme !== target.scheme) throw FileSystemError.NoPermissions('Cannot rename across file systems');
        const entry = fsProviders.get(source.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${source.toString()}'`);
        try { return await entry.provider.rename(source, target, { overwrite }); } catch (e) { fsMapError(e); }
    },
    async copy(source, target, options) {
        fsCheckWritable(target);
        const overwrite = !!(options && options.overwrite);
        if (fsViaShortcut(source) && fsViaShortcut(target)) {
            try { return await rpc('MainThreadFileSystem', '$copy', source.toString(), target.toString(), { overwrite }); } catch (e) { fsMapError(e); }
        }
        if (source.scheme === target.scheme && fsProviders.has(source.scheme)) {
            const entry = fsProviders.get(source.scheme);
            if (typeof entry.provider.copy === 'function') {
                try { return await entry.provider.copy(source, target, { overwrite }); } catch (e) { fsMapError(e); }
            }
            // No provider copy: read + write through the same provider (upstream `extHostFileSystemConsumer.copy`).
            const [stat, content] = await Promise.all([entry.provider.stat(source), entry.provider.readFile(source)]);
            if (!overwrite) {
                try { await entry.provider.stat(target); throw FileSystemError.FileExists(target.toString()); }
                catch (e) { if (e instanceof FileSystemError && e.code === 'FileExists') throw e; /* missing target is fine */ }
            }
            await entry.provider.writeFile(target, fsToBuffer(content), { create: true, overwrite: true });
            if (stat.type === FileType.Directory) await entry.provider.createDirectory(target);
            return;
        }
        throw FileSystemError.NoPermissions('Cannot copy across file systems');
    },
    isWritableFileSystem(scheme) {
        const writable = fsWritableByScheme.get(typeof scheme === 'string' ? scheme : undefined);
        return writable === undefined ? undefined : !writable;
    },
};

function registerFileSystemProviderImpl(scheme, provider, options) {
    const opts = options || {};
    if (fsProviders.has(scheme)) throw new Error(`A provider already exists for scheme '${scheme}'`);
    const handle = nextFsProviderHandle++;
    let capabilities = 0;
    if (opts.isCaseSensitive) capabilities |= FS_CAP_PATH_CASE_SENSITIVE;
    if (opts.isReadonly) capabilities |= FS_CAP_PROVIDER_READONLY;
    if (!opts.isReadonly) capabilities |= FS_CAP_FILE_READ_WRITE;
    fsProviders.set(scheme, { handle, provider });
    fsWritableByScheme.set(scheme, !!opts.isReadonly);
    fsCapabilitiesByScheme.set(scheme, capabilities);
    rpc('MainThreadFileSystem', '$registerFileSystemProvider', handle, scheme, capabilities, opts.isCaseSensitive).catch(e => console.error(e));

    const changeSub = provider.onDidChangeFile ? provider.onDidChangeFile(events => {
        rpc('MainThreadFileSystemEventService', '$onFileSystemChange', handle, (events || []).map(e => ({ resource: isUri(e.uri) ? e.uri.toString() : String(e.uri), type: e.type }))).catch(err => console.error(err));
    }) : null;

    return new Disposable(() => {
        fsProviders.delete(scheme);
        fsWritableByScheme.delete(scheme);
        fsCapabilitiesByScheme.delete(scheme);
        if (changeSub && typeof changeSub.dispose === 'function') changeSub.dispose();
        rpc('MainThreadFileSystem', '$unregisterProvider', handle).catch(e => console.error(e));
    });
}

function fsProviderByHandle(handle) {
    for (const entry of fsProviders.values()) if (entry.handle === handle) return entry.provider;
    return undefined;
}

// A provider error rejects with the error itself; the runtime's `errorJson` ships `{ name, message }`
// across the wire, which `main_thread_files::Providers::remote` reads on `CallResult::Err` and
// `files::provider_error_code` maps back to the right `FileSystemError`. A success resolves with the
// reply body the main thread reads verbatim (`Reply::Json` for stat/readdir, the buffer for readFile).
function fsNoProvider(handle) {
    return Promise.reject(FileSystemError.Unavailable(`No file system provider for handle ${handle}`));
}

// Host → provider calls (upstream `extHostFileSystem`'s MainThreadFileSystemShape). Each returns the
// provider's own promise: resolve = reply body, reject = the wire error.
registerHostHandler('ExtHostFileSystem', '$stat', ([handle, resource]) => {
    const provider = fsProviderByHandle(handle);
    return provider ? provider.stat(Uri.parse(resource)) : fsNoProvider(handle);
});

registerHostHandler('ExtHostFileSystem', '$readdir', ([handle, resource]) => {
    const provider = fsProviderByHandle(handle);
    return provider ? provider.readDirectory(Uri.parse(resource)) : fsNoProvider(handle);
});

registerHostHandler('ExtHostFileSystem', '$readFile', ([handle, resource]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    return Promise.resolve(provider.readFile(Uri.parse(resource))).then(c => ({ $vsbuffer: fsBase64(fsToBuffer(c)) }));
});

registerHostHandler('ExtHostFileSystem', '$writeFile', ([handle, resource, content, opts]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    const bytes = content && typeof content.$vsbuffer === 'string' ? fsFromBase64(content.$vsbuffer) : fsToBuffer(content);
    return Promise.resolve(provider.writeFile(Uri.parse(resource), bytes, opts || {})).then(() => undefined);
});

registerHostHandler('ExtHostFileSystem', '$delete', ([handle, resource, opts]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    return Promise.resolve(provider.delete(Uri.parse(resource), opts || {})).then(() => undefined);
});

registerHostHandler('ExtHostFileSystem', '$rename', ([handle, source, target, opts]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    return Promise.resolve(provider.rename(Uri.parse(source), Uri.parse(target), opts || {})).then(() => undefined);
});

registerHostHandler('ExtHostFileSystem', '$copy', ([handle, source, target, opts]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    if (typeof provider.copy !== 'function') return Promise.reject(FileSystemError.NoPermissions('Provider does not implement copy'));
    return Promise.resolve(provider.copy(Uri.parse(source), Uri.parse(target), opts || {})).then(() => undefined);
});

registerHostHandler('ExtHostFileSystem', '$mkdir', ([handle, resource]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    return Promise.resolve(provider.createDirectory(Uri.parse(resource))).then(() => undefined);
});

onFeed('ExtHostFileSystem', '$watch', () => undefined);
onFeed('ExtHostFileSystem', '$unwatch', () => undefined);
onFeed('ExtHostFileSystem', '$onActivate', () => undefined);

// The folders of `$acceptWorkspaceFoldersData` when that feed has run, else of the workspace data that
// `$initializeWorkspace` and the session init already carry (`ExtHostWorkspace.$initializeWorkspace` in
// vscode_runtime.js): upstream's ExtHostWorkspace has the folders from init, and the browser tests read
// `workspace.rootPath` before any folders feed crosses.
function facadeWorkspaceFolders() {
    if (state.workspaceFolders) return state.workspaceFolders;
    const data = state.workspace;
    const folders = data && data.folders;
    return (folders || []).map(f => ({ uri: Uri.from(f.uri), name: f.name, index: f.index }));
}

export const workspace = {
    // extHost.api.impl.ts `rootPath`: the deprecated alias of the first folder's path (extHostWorkspace
    // `getPath`), undefined for an empty workspace.
    get rootPath() {
        const first = facadeWorkspaceFolders()[0];
        return first && first.uri ? first.uri.fsPath : undefined;
    },

    get workspaceFolders() {
        const folders = facadeWorkspaceFolders();
        return folders.length ? folders : undefined;
    },

    get name() {
        return state.workspaceName || undefined;
    },

    get textDocuments() {
        const out = [];
        for (const key of state.documents.keys()) {
            const doc = makeTextDocument(key);
            if (doc) out.push(doc);
        }
        return out;
    },

    getConfiguration(section, resource) {
        const cfg = state.configuration || {};
        return {
            get(key, defaultValue) {
                const full = section ? `${section}.${key}` : key;
                const parts = full.split('.');
                let v = cfg;
                for (const p of parts) {
                    if (v && typeof v === 'object') v = v[p];
                    else return defaultValue;
                }
                return v !== undefined ? v : defaultValue;
            },
            has(key) {
                const full = section ? `${section}.${key}` : key;
                const parts = full.split('.');
                let v = cfg;
                for (const p of parts) {
                    if (v && typeof v === 'object' && p in v) v = v[p];
                    else return false;
                }
                return true;
            },
            inspect(key) {
                return { key, defaultValue: undefined, globalValue: undefined, workspaceValue: undefined, workspaceFolderValue: undefined };
            },
            update(key, value, target) {
                const full = section ? `${section}.${key}` : key;
                return rpc('MainThreadConfiguration', '$updateConfigurationOption', target || ConfigurationTarget.Global, full, value, { resource });
            },
        };
    },

    openTextDocument(uriOrPath) {
        const arg = typeof uriOrPath === 'string' ? Uri.file(uriOrPath) : uriOrPath;
        return rpc('MainThreadDocuments', '$tryOpenDocument', arg).then(key => makeTextDocument(key));
    },

    applyEdit(edit, options) {
        const changes = edit.entries().map(([op, uri, rangeOrPos, newText]) => {
            if (op === 'replace') return { resource: uri, edit: { range: rangeOrPos, newText } };
            if (op === 'insert') return { resource: uri, edit: { position: rangeOrPos, newText } };
            if (op === 'delete') return { resource: uri, edit: undefined };
        });
        return rpc('MainThreadWorkspace', '$applyEdit', { edits: changes }, options || {}).then(r => r);
    },

    saveAll(includeUntitled) {
        return rpc('MainThreadWorkspace', '$saveAll', includeUntitled).then(() => true);
    },

    getWorkspaceFolder(uri) {
        const folders = state.workspaceFolders || [];
        const target = isUri(uri) ? uri.toString() : String(uri);
        let best;
        for (const f of folders) {
            const fs = f.uri.toString();
            if (target.startsWith(fs) && (!best || fs.length > best.uri.toString().length)) best = f;
        }
        return best;
    },

    asRelativePath(pathOrUri, includeWorkspaceFolder) {
        const target = isUri(pathOrUri) ? pathOrUri : Uri.file(pathOrUri);
        const folder = workspace.getWorkspaceFolder(target);
        if (!folder) return isUri(pathOrUri) ? pathOrUri.fsPath : pathOrUri;
        const rel = target.path.slice(folder.uri.path.length).replace(/^\/+/, '');
        return includeWorkspaceFolder && folder.name ? `${folder.name}/${rel}` : rel;
    },

    createFileSystemWatcher(globPattern, ignoreCreateEvents, ignoreChangeEvents, ignoreDeleteEvents) {
        return {
            ignoreCreateEvents: !!ignoreCreateEvents,
            ignoreChangeEvents: !!ignoreChangeEvents,
            ignoreDeleteEvents: !!ignoreDeleteEvents,
            onDidCreate: ignoreCreateEvents ? { event: () => new Disposable() } : onDidCreateFiles,
            onDidChange: ignoreChangeEvents ? { event: () => new Disposable() } : new EventEmitter().event,
            onDidDelete: ignoreDeleteEvents ? { event: () => new Disposable() } : onDidDeleteFiles,
            dispose() {},
        };
    },

    findFiles(include, exclude, maxResults, token) {
        return rpc('MainThreadWorkspace', '$startFileSearch', include, exclude, { maxResults, useIgnoreFiles: true }).then(r => r || []);
    },

    findTextDocument(uri) {
        const key = isUri(uri) ? uri.toString() : String(uri);
        return makeTextDocument(key);
    },

    updateWorkspaceFolders(start, deleteCount, ...workspaceFoldersToAdd) {
        return rpc('MainThreadWorkspace', '$updateWorkspaceFolders', start, deleteCount, workspaceFoldersToAdd).then(r => r);
    },

    onDidChangeWorkspaceFolders: workspaceFoldersChanged.event,
    onDidChangeConfiguration: onDidChangeConfiguration.event,
    onDidOpenTextDocument: onDidOpenTextDocument.event,
    onDidCloseTextDocument: onDidCloseTextDocument.event,
    onDidChangeTextDocument: onDidChangeTextDocument.event,
    onDidSaveTextDocument: onDidSaveTextDocument.event,
    onWillSaveTextDocument: onWillSaveTextDocument.event,
    onDidCreateFiles: onDidCreateFiles.event,
    onDidDeleteFiles: onDidDeleteFiles.event,
    onDidRenameFiles: onDidRenameFiles.event,
    onDidGrantWorkspaceTrust: onDidGrantWorkspaceTrust.event,

    get fs() {
        return fsFacade;
    },

    registerTextDocumentContentProvider(scheme, provider) {
        return notImplemented('workspace.registerTextDocumentContentProvider');
    },

    registerFileSystemProvider(scheme, provider, options) {
        return registerFileSystemProviderImpl(scheme, provider, options);
    },
};

const diagnosticsMap = new Map();
const diagnosticCollectionChanged = new EventEmitter();
const onDidChangeDiagnostics = new EventEmitter();

function diagnosticsEntries() {
    const out = [];
    for (const [owner, perUri] of diagnosticsMap.entries()) {
        for (const [uri, diags] of perUri.entries()) {
            out.push([uri, diags]);
        }
    }
    return out;
}

// ---------------------------------------------------------------------------------------------
// Document symbol providers (MainThreadLanguageFeatures): `$provideDocumentSymbols` answers the
// parent's outline with 1-based DocumentSymbol DTOs.
// ---------------------------------------------------------------------------------------------

const documentSymbolProviders = new Map();
const definitionProviders = new Map();
const documentLinkProviders = new Map();
const foldingRangeProviders = new Map();

// Code action providers (MainThreadLanguageFeatures $registerCodeActionSupport): the host's light
// bulb and Cmd+. paths call $provideCodeActions with (handle, uri, IRange-or-Selection, context)
// and expect { cacheId, actions } back; $releaseCodeActions frees the cache entry. Resolve stays
// unsupported (registration flag 5 is false), so the host never calls $resolveCodeAction.
const codeActionProviders = new Map();
let nextCodeActionCacheId = 1;
const codeActionCaches = new Map();

function codeActionToDto(action, cacheId, index) {
    const dto = { cacheId, title: String(action.title || '') };
    if (action.kind && typeof action.kind.value === 'string') dto.kind = action.kind.value;
    if (action.command) {
        const command = typeof action.command === 'string' ? { command: action.command } : action.command;
        dto.command = {
            $ident: cacheId * 100000 + index,
            id: command.command || command.id || '',
            title: String(command.title || dto.title),
            arguments: command.arguments || [],
        };
    }
    if (Array.isArray(action.diagnostics)) {
        dto.diagnostics = action.diagnostics.map(d => ({
            message: String(d.message || ''),
            severity: d.severity || 0,
            range: rangeToDto(d.range),
            code: typeof d.code === 'object' && d.code !== null ? d.code.value : d.code,
        }));
    }
    if (action.edit && Array.isArray(action.edit.edits)) {
        dto.edit = { edits: action.edit.edits.map(e => ({ resource: e.resource, edit: e.edit })) };
    }
    if (action.isPreferred) dto.isPreferred = true;
    if (action.disabled && typeof action.disabled === 'object') dto.disabled = String(action.disabled.reason || '');
    return dto;
}

registerHostHandler('ExtHostLanguageFeatures', '$provideCodeActions', ([handle, uri, rangeOrSelection, context]) => {
    const provider = codeActionProviders.get(handle);
    const document = makeTextDocument(uriKeyOf(uri));
    if (!provider || !document) return { cacheId: 0, actions: [] };
    const range = new Range(
        rangeOrSelection.startLineNumber - 1, rangeOrSelection.startColumn - 1,
        rangeOrSelection.endLineNumber - 1, rangeOrSelection.endColumn - 1);
    const ctx = {
        trigger: (context && context.trigger) || 1,
        only: context && typeof context.only === 'string' && context.only !== '@@none@@' ? new CodeActionKind(context.only) : undefined,
    };
    const actions = provider.provideCodeActions(document, range, ctx, staticCancellationToken);
    const list = (actions || []).filter(a => a && typeof a.title === 'string' || (a && typeof a.command === 'string'));
    if (list.length === 0) return { cacheId: 0, actions: [] };
    const cacheId = nextCodeActionCacheId++;
    codeActionCaches.set(cacheId, list);
    return { cacheId, actions: list.map((a, i) => codeActionToDto(typeof a === 'string' ? { title: a, command: a } : a, cacheId, i)) };
});

registerHostHandler('ExtHostLanguageFeatures', '$releaseCodeActions', ([handle, cacheId]) => {
    codeActionCaches.delete(cacheId);
});

function symbolToDto(symbol) {
    if (symbol.location) {
        return {
            name: symbol.name,
            kind: symbol.kind || 0,
            tags: symbol.tags || [],
            containerName: symbol.containerName || '',
            location: { uri: symbol.location.uri, range: rangeToDto(symbol.location.range) },
        };
    }
    return {
        name: symbol.name,
        detail: symbol.detail || '',
        kind: symbol.kind || 0,
        tags: symbol.tags || [],
        containerName: symbol.containerName || '',
        range: rangeToDto(symbol.range),
        selectionRange: rangeToDto(symbol.selectionRange || symbol.range),
        children: (symbol.children || []).map(symbolToDto),
    };
}

registerHostHandler('ExtHostLanguageFeatures', '$provideDocumentSymbols', async ([handle, uri]) => {
    const provider = documentSymbolProviders.get(handle);
    const document = makeTextDocument(uriKeyOf(uri));
    if (!provider || !document) return [];
    const symbols = await provider.provideDocumentSymbols(document, staticCancellationToken);
    return (symbols || []).map(symbolToDto);
});

registerHostHandler('ExtHostLanguageFeatures', '$provideDefinition', async ([handle, uri, position]) => {
    const provider = definitionProviders.get(handle);
    const document = makeTextDocument(uriKeyOf(uri));
    if (!provider || !document) return [];
    const pos = positionFromDto(position);
    const result = await provider.provideDefinition(document, pos, staticCancellationToken);
    if (!result) return [];
    const locations = Array.isArray(result) ? result : [result];
    return locations.map(loc => ({
        uri: loc.uri ? loc.uri.toString() : (loc.targetUri ? loc.targetUri.toString() : ''),
        range: rangeToDto(loc.range || loc.targetRange)
    }));
});

// ---------------------------------------------------------------------------------------------
// Document link providers (MainThreadLanguageFeatures $registerDocumentLinkProvider): the parent
// asks for links via $provideDocumentLinks and expects { links: [...] }.
// ---------------------------------------------------------------------------------------------

registerHostHandler('ExtHostLanguageFeatures', '$provideDocumentLinks', async ([handle, uri]) => {
    const provider = documentLinkProviders.get(handle);
    const document = makeTextDocument(uriKeyOf(uri));
    if (!provider || !document) return { links: [] };
    const links = await provider.provideDocumentLinks(document, staticCancellationToken);
    return {
        links: (links || []).map(link => {
            const dto = { range: rangeToDto(link.range) };
            if (link.tooltip) dto.tooltip = link.tooltip;
            if (link.target) {
                dto.url = typeof link.target === 'string' ? link.target : (link.target.toString ? link.target.toString() : undefined);
            }
            return dto;
        })
    };
});

// ---------------------------------------------------------------------------------------------
// Completion providers (MainThreadLanguageFeatures $registerCompletionsProvider): provide/resolve
// return compressed DTOs matching extHost.protocol.ts ISuggestDataDtoField.
// ---------------------------------------------------------------------------------------------

const completionProviders = new Map();

function completionItemToDto(item, id, defaultInsertRange, defaultReplaceRange) {
    const label = typeof item.label === 'string' ? item.label : (item.label && item.label.label) || '';
    const dto = { a: item.label };
    if (item.kind !== undefined) dto.b = item.kind;
    if (item.detail !== undefined) dto.c = item.detail;
    if (item.documentation !== undefined) {
        if (typeof item.documentation === 'string') {
            dto.d = { value: item.documentation, isTrusted: false };
        } else if (item.documentation && typeof item.documentation === 'object') {
            dto.d = { value: item.documentation.value || '', isTrusted: !!item.documentation.isTrusted };
        }
    }
    if (item.sortText !== undefined && item.sortText !== label) dto.e = item.sortText;
    if (item.filterText !== undefined && item.filterText !== label) dto.f = item.filterText;
    if (item.preselect) dto.g = true;
    let insertTextRules = CompletionItemInsertTextRule.KeepWhitespace;
    if (item.keepWhitespace) {
        insertTextRules = CompletionItemInsertTextRule.KeepWhitespace;
    } else {
        insertTextRules = 0;
    }
    if (item.textEdit) {
        dto.h = item.textEdit.newText;
        dto.j = { insert: rangeToDto(item.textEdit.range), replace: rangeToDto(item.textEdit.range) };
    } else if (item.insertText instanceof SnippetString) {
        dto.h = item.insertText.value;
        insertTextRules |= CompletionItemInsertTextRule.InsertAsSnippet;
    } else if (item.insertText !== undefined && item.insertText !== label) {
        dto.h = item.insertText;
    }
    if (insertTextRules) dto.i = insertTextRules;
    if (item.commitCharacters) dto.k = item.commitCharacters.join('');
    if (item.additionalTextEdits) {
        dto.l = item.additionalTextEdits.map(edit => ({ range: rangeToDto(edit.range), text: edit.newText }));
    }
    if (item.tags) dto.m = item.tags;
    if (item.command) {
        dto.o = item.command.id || item.command.command;
        dto.p = item.command.arguments;
    }
    dto.x = id;
    return dto;
}

function positionFromDto(dto) {
    return new Position((dto.lineNumber || 1) - 1, (dto.column || 1) - 1);
}

registerHostHandler('ExtHostLanguageFeatures', '$provideCompletionItems', async ([handle, uri, position, context]) => {
    const provider = completionProviders.get(handle);
    const document = makeTextDocument(uriKeyOf(uri));
    if (!provider || !document) return { a: { insert: rangeToDto(new Range(positionFromDto(position), positionFromDto(position))), replace: rangeToDto(new Range(positionFromDto(position), positionFromDto(position))) }, b: [], c: undefined, d: 0 };
    const pos = positionFromDto(position);
    const defaultRange = new Range(pos, pos);
    const items = await provider.provideCompletionItems(document, pos, staticCancellationToken, context || {});
    if (!items) return { a: { insert: rangeToDto(defaultRange), replace: rangeToDto(defaultRange) }, b: [], c: undefined, d: 0 };
    const list = Array.isArray(items) ? items : (items.items || []);
    const dtos = [];
    for (const item of list) {
        const id = [handle, dtos.length];
        dtos.push(completionItemToDto(item, id, defaultRange, defaultRange));
    }
    return {
        a: { insert: rangeToDto(defaultRange), replace: rangeToDto(defaultRange) },
        b: dtos,
        c: items.isIncomplete || undefined,
        d: 0,
    };
});

registerHostHandler('ExtHostLanguageFeatures', '$resolveCompletionItem', async ([handle, id, dto]) => {
    const provider = completionProviders.get(handle);
    if (!provider || typeof provider.resolveCompletionItem !== 'function') return undefined;
    // Reconstruct a minimal CompletionItem from the resolved DTO the parent sent back.
    const reconstructed = new CompletionItem(id);
    if (dto && typeof dto === 'object') {
        reconstructed.label = dto.a !== undefined ? dto.a : id;
        reconstructed.kind = dto.b;
        reconstructed.detail = dto.c;
        if (dto.d) reconstructed.documentation = typeof dto.d === 'string' ? dto.d : dto.d.value;
        reconstructed.sortText = dto.e;
        reconstructed.filterText = dto.f;
        reconstructed.preselect = dto.g;
        reconstructed.insertText = dto.h;
        if (dto.i) reconstructed.keepWhitespace = !!(dto.i & CompletionItemInsertTextRule.KeepWhitespace);
        reconstructed.commitCharacters = dto.k ? dto.k.split('') : undefined;
        if (dto.l) reconstructed.additionalTextEdits = dto.l.map(edit => new TextEdit(new Range((edit.range.startLineNumber || 1) - 1, (edit.range.startColumn || 1) - 1, (edit.range.endLineNumber || 1) - 1, (edit.range.endColumn || 1) - 1), edit.text));
        if (dto.m) reconstructed.tags = dto.m;
        if (dto.o) reconstructed.command = { id: dto.o, arguments: dto.p };
    }
    const resolved = await provider.resolveCompletionItem(reconstructed, staticCancellationToken);
    return resolved ? completionItemToDto(resolved, id, undefined, undefined) : undefined;
});

export const languages = {
    createDiagnosticCollection(name) {
        const owner = name || currentExtension().id;
        if (!diagnosticsMap.has(owner)) diagnosticsMap.set(owner, new Map());
        const collection = diagnosticsMap.get(owner);
        const col = {
            name: owner,
            set(uri, diagnostics) {
                const key = isUri(uri) ? uri.toString() : String(uri);
                const list = (diagnostics || []).map(d => d instanceof Diagnostic ? d : new Diagnostic(d.range, d.message, d.severity));
                collection.set(key, list);
                const serialized = list.map(d => ({ ...d, range: d.range, source: d.source || owner }));
                rpc('MainThreadDiagnostics', '$changeMany', owner, [[key, serialized]]).catch(() => {});
                diagnosticCollectionChanged.fire(col);
                onDidChangeDiagnostics.fire({ uris: [isUri(uri) ? uri : Uri.from(uri)] });
            },
            delete(uri) {
                const key = isUri(uri) ? uri.toString() : String(uri);
                collection.delete(key);
                rpc('MainThreadDiagnostics', '$clear', owner).catch(() => {});
                diagnosticCollectionChanged.fire(col);
                onDidChangeDiagnostics.fire({ uris: [isUri(uri) ? uri : Uri.from(uri)] });
            },
            clear() {
                collection.clear();
                rpc('MainThreadDiagnostics', '$clear', owner).catch(() => {});
                diagnosticCollectionChanged.fire(col);
                onDidChangeDiagnostics.fire({ uris: [] });
            },
            forEach(callback, thisArg) {
                collection.forEach((diags, uri) => callback.call(thisArg, diags, Uri.parse(uri), col));
            },
            get(uri) {
                const key = isUri(uri) ? uri.toString() : String(uri);
                return collection.get(key);
            },
            has(uri) {
                const key = isUri(uri) ? uri.toString() : String(uri);
                return collection.has(key);
            },
            dispose() {
                collection.clear();
                diagnosticsMap.delete(owner);
                rpc('MainThreadDiagnostics', '$dispose', owner).catch(() => {});
            },
        };
        return col;
    },

    getDiagnostics(resource) {
        if (resource) {
            const key = isUri(resource) ? resource.toString() : String(resource);
            const out = [];
            for (const perUri of diagnosticsMap.values()) {
                if (perUri.has(key)) out.push(...perUri.get(key));
            }
            return out;
        }
        return diagnosticsEntries();
    },

    onDidChangeDiagnostics: onDidChangeDiagnostics.event,

    createLanguageStatusItem(id) {
        proposed('languageStatus');
        return {
            id,
            selector: { language: '*' },
            text: '',
            detail: '',
            busy: false,
            command: undefined,
            severity: 0,
            dispose() {},
        };
    },

    registerCompletionItemProvider(selector, provider, ...triggerCharacters) {
        const handle = nextProviderHandle++;
        completionProviders.set(handle, provider);
        rpc('MainThreadLanguageFeatures', '$registerCompletionsProvider', handle, selectorToDto(selector), triggerCharacters, typeof provider.resolveCompletionItem === 'function');
        return new Disposable(() => {
            completionProviders.delete(handle);
            rpc('MainThreadLanguageFeatures', '$unregister', handle).catch(() => {});
        });
    },

    registerCodeActionsProvider(selector, provider, metadata) {
        // extHostLanguageFeatures.ts registerCodeActionsProvider: $registerCodeActionSupport
        // crosses as (handle, selector, metadata, displayName, extensionId, supportsResolve).
        const handle = nextProviderHandle++;
        codeActionProviders.set(handle, provider);
        const extension = currentExtension();
        const displayName = (metadata && metadata.displayName) || extension.displayName || extension.id;
        rpc('MainThreadLanguageFeatures', '$registerCodeActionSupport', handle, selectorToDto(selector), metadata || {}, displayName, extension.id, false);
        return new Disposable(() => {
            codeActionProviders.delete(handle);
            rpc('MainThreadLanguageFeatures', '$unregister', handle).catch(() => {});
        });
    },

    registerCodeLensProvider(selector, provider) {
        return notImplemented('languages.registerCodeLensProvider');
    },

    registerDefinitionProvider(selector, provider) {
        const handle = nextProviderHandle++;
        definitionProviders.set(handle, provider);
        rpc('MainThreadLanguageFeatures', '$registerDefinitionSupportProvider', handle, selectorToDto(selector), currentExtension().id);
        return new Disposable(() => {
            definitionProviders.delete(handle);
            rpc('MainThreadLanguageFeatures', '$unregister', handle).catch(() => {});
        });
    },

    registerHoverProvider(selector, provider) {
        return notImplemented('languages.registerHoverProvider');
    },

    registerDocumentHighlightProvider(selector, provider) {
        return notImplemented('languages.registerDocumentHighlightProvider');
    },

    registerDocumentLinkProvider(selector, provider) {
        const handle = nextProviderHandle++;
        documentLinkProviders.set(handle, provider);
        rpc('MainThreadLanguageFeatures', '$registerDocumentLinkProvider', handle, selectorToDto(selector), typeof provider.resolveDocumentLink === 'function');
        return new Disposable(() => {
            documentLinkProviders.delete(handle);
            rpc('MainThreadLanguageFeatures', '$unregister', handle).catch(() => {});
        });
    },

    registerDocumentSymbolProvider(selector, provider, metadata) {
        const handle = nextProviderHandle++;
        documentSymbolProviders.set(handle, provider);
        const extension = currentExtension();
        const displayName = (metadata && metadata.label) || extension.displayName || extension.id;
        rpc('MainThreadLanguageFeatures', '$registerDocumentSymbolProvider', handle, selectorToDto(selector), displayName);
        return new Disposable(() => {
            documentSymbolProviders.delete(handle);
            rpc('MainThreadLanguageFeatures', '$unregister', handle).catch(() => {});
        });
    },

    registerWorkspaceSymbolProvider(provider) {
        return notImplemented('languages.registerWorkspaceSymbolProvider');
    },

    // MainThreadLanguageFeatures $registerFoldingRangeProvider: the host records the registration
    // (language_features.rs) but never calls back for ranges — the port's folding is
    // indentation-based, so providers register and stay idle. git-base activates against this.
    registerFoldingRangeProvider(selector, provider) {
        const handle = nextProviderHandle++;
        foldingRangeProviders.set(handle, provider);
        rpc('MainThreadLanguageFeatures', '$registerFoldingRangeProvider', handle, selectorToDto(selector), currentExtension().id);
        return new Disposable(() => {
            foldingRangeProviders.delete(handle);
            rpc('MainThreadLanguageFeatures', '$unregister', handle).catch(() => {});
        });
    },

    registerReferenceProvider(selector, provider) {
        return notImplemented('languages.registerReferenceProvider');
    },

    registerDocumentFormattingEditProvider(selector, provider) {
        return notImplemented('languages.registerDocumentFormattingEditProvider');
    },

    registerDocumentRangeFormattingEditProvider(selector, provider) {
        return notImplemented('languages.registerDocumentRangeFormattingEditProvider');
    },

    registerOnTypeFormattingEditProvider(selector, provider, firstTriggerCharacter, ...moreTriggerCharacters) {
        return notImplemented('languages.registerOnTypeFormattingEditProvider');
    },

    registerSignatureHelpProvider(selector, provider, triggerCharacters) {
        return notImplemented('languages.registerSignatureHelpProvider');
    },

    registerRenameProvider(selector, provider) {
        return notImplemented('languages.registerRenameProvider');
    },

    registerInlayHintsProvider(selector, provider) {
        return notImplemented('languages.registerInlayHintsProvider');
    },

    registerCallHierarchyProvider(selector, provider) {
        return notImplemented('languages.registerCallHierarchyProvider');
    },

    registerTypeHierarchyProvider(selector, provider) {
        return notImplemented('languages.registerTypeHierarchyProvider');
    },

    registerDocumentSemanticTokensProvider(selector, provider, legend) {
        return notImplemented('languages.registerDocumentSemanticTokensProvider');
    },

    registerColorProvider(selector, provider) {
        return notImplemented('languages.registerColorProvider');
    },

    registerTypeDefinitionProvider(selector, provider) {
        return notImplemented('languages.registerTypeDefinitionProvider');
    },

    registerImplementationProvider(selector, provider) {
        return notImplemented('languages.registerImplementationProvider');
    },

    registerDeclarationProvider(selector, provider) {
        return notImplemented('languages.registerDeclarationProvider');
    },

    registerEvaluatableExpressionProvider(selector, provider) {
        proposed('evaluatableExpression');
        return notImplemented('languages.registerEvaluatableExpressionProvider');
    },
};

const sourceControls = new Map();

export const scm = {
    createSourceControl(id, label, rootUri) {
        const input = new EventEmitter();
        const sc = {
            id,
            label,
            rootUri,
            inputBox: {
                value: '',
                placeholder: '',
                prompt: '',
                onDidChange: input.event,
                set value(v) { this._value = v; input.fire(v); },
                get value() { return this._value; },
            },
            createResourceGroup(id, label) {
                return {
                    id,
                    label,
                    resourceStates: [],
                    dispose() {},
                };
            },
            createResourceUri(relativePath) {
                return rootUri ? Uri.joinPath(rootUri, relativePath) : Uri.file(relativePath);
            },
            dispose() {
                sourceControls.delete(id);
            },
        };
        sourceControls.set(id, sc);
        return sc;
    },

    get inputBox() {
        return { value: '', placeholder: '' };
    },
};

const debugSessionsStarted = new EventEmitter();
const debugSessionsTerminated = new EventEmitter();

// ---------------------------------------------------------------------------------------------
// Debug configuration providers (MainThreadDebugService): registered by debug type, dispatched
// by handle in `$provideDebugConfigurations` and the two `$resolveDebugConfiguration*` calls.
// ---------------------------------------------------------------------------------------------

const debugConfigurationProviders = new Map();

registerHostHandler('ExtHostDebugService', '$provideDebugConfigurations', async ([handle, folderUri]) => {
    const provider = debugConfigurationProviders.get(handle);
    if (!provider || typeof provider.provideDebugConfigurations !== 'function') return [];
    const configs = await provider.provideDebugConfigurations(folderFromUri(folderUri), staticCancellationToken);
    return configs || [];
});

registerHostHandler('ExtHostDebugService', '$resolveDebugConfiguration', async ([handle, folderUri, config]) => {
    const provider = debugConfigurationProviders.get(handle);
    if (!provider || typeof provider.resolveDebugConfiguration !== 'function') return config;
    const resolved = await provider.resolveDebugConfiguration(folderFromUri(folderUri), config, staticCancellationToken);
    return resolved === undefined ? null : resolved;
});

registerHostHandler('ExtHostDebugService', '$resolveDebugConfigurationWithSubstitutedVariables', async ([handle, folderUri, config]) => {
    const provider = debugConfigurationProviders.get(handle);
    if (!provider || typeof provider.resolveDebugConfigurationWithSubstitutedVariables !== 'function') return config;
    const resolved = await provider.resolveDebugConfigurationWithSubstitutedVariables(folderFromUri(folderUri), config, staticCancellationToken);
    return resolved === undefined ? null : resolved;
});

export const DebugConfigurationProviderTriggerKind = { Initial: 1, Dynamic: 2 };

export const debug = {
    registerDebugConfigurationProvider(debugType, provider, triggerKind) {
        const handle = nextProviderHandle++;
        debugConfigurationProviders.set(handle, provider);
        rpc('MainThreadDebugService', '$registerDebugConfigurationProvider',
            debugType,
            triggerKind === undefined ? DebugConfigurationProviderTriggerKind.Initial : triggerKind,
            typeof provider.provideDebugConfigurations === 'function',
            typeof provider.resolveDebugConfiguration === 'function',
            typeof provider.resolveDebugConfigurationWithSubstitutedVariables === 'function',
            handle);
        return new Disposable(() => {
            debugConfigurationProviders.delete(handle);
            rpc('MainThreadDebugService', '$unregisterDebugConfigurationProvider', handle).catch(() => {});
        });
    },

    registerDebugAdapterDescriptorFactory(debugType, factory) {
        return notImplemented('debug.registerDebugAdapterDescriptorFactory');
    },

    registerDebugAdapterTrackerFactory(debugType, factory) {
        return notImplemented('debug.registerDebugAdapterTrackerFactory');
    },

    startDebugging(folder, nameOrConfig, options) {
        return rpc('MainThreadDebugService', '$startDebugging', folder, nameOrConfig, options || {}).then(r => r);
    },

    stopDebugging(session) {
        return rpc('MainThreadDebugService', '$stopDebugging', session ? session.id : undefined).then(() => undefined);
    },

    activeDebugSession: undefined,
    activeDebugConsole: {
        append(value) { console.log(value); },
        appendLine(value) { console.log(value); },
    },
    breakpoints: [],
    onDidChangeActiveDebugSession: new EventEmitter().event,
    onDidStartDebugSession: debugSessionsStarted.event,
    onDidTerminateDebugSession: debugSessionsTerminated.event,
    onDidReceiveDebugSessionCustomEvent: new EventEmitter().event,
    onDidChangeBreakpoints: new EventEmitter().event,
};

export const extensions = {
    getExtension(extensionId) {
        const data = (state.extensions || {})[extensionId];
        if (!data) return undefined;
        return {
            id: data.id,
            extensionUri: isUri(data.extensionUri) ? data.extensionUri : Uri.from(data.extensionUri),
            extensionPath: data.extensionPath,
            isActive: !!data.isActive,
            packageJSON: data.packageJSON || {},
            exports: data.exports,
            activate() {
                return rpc('MainThreadExtensionService', '$activateExtension', extensionId).then(() => undefined);
            },
        };
    },

    get all() {
        return Object.keys(state.extensions || {}).map(id => extensions.getExtension(id));
    },

    onDidChange: new EventEmitter().event,
};

const telemetryEnabledChanged = new EventEmitter();

export const env = {
    get appName() { return state.env && state.env.appName; },
    get appRoot() { return state.env && state.env.appRoot; },
    get language() { return state.env && state.env.language; },
    get machineId() { return state.env && state.env.machineId; },
    get sessionId() { return state.env && state.env.sessionId; },
    get shell() { return state.env && state.env.shell; },
    get uriScheme() { return state.env && state.env.uriScheme; },
    get clipboard() {
        return {
            readText() { return rpc('MainThreadClipboard', '$readText'); },
            writeText(value) { return rpc('MainThreadClipboard', '$writeText', value); },
        };
    },
    get uiKind() { return UIKind.Desktop; },
    get remoteName() { return state.env && state.env.remoteName; },
    get extensionTestsLocationURI() { return undefined; },
    // Telemetry: the host's session init carries no telemetry-consent field, and upstream
    // defaults `isTelemetryEnabled` from the product's telemetry level. The facade reports
    // "disabled" — extensions must treat telemetry as opt-in absent an explicit host signal
    // (cfly.cfactory subscribes to onDidChangeTelemetryEnabled at activation scope and crashed
    // on the missing function; a never-firing event keeps the subscription honest).
    get isTelemetryEnabled() { return false; },
    get onDidChangeTelemetryEnabled() { return telemetryEnabledChanged.event; },
    get logLevel() { return 2; },
    get onDidChangeLogLevel() { return new EventEmitter().event; },
    openExternal(target) {
        return rpc('MainThreadWindow', '$openUri', isUri(target) ? target.toString() : String(target)).then(r => !!r);
    },
    asExternalUri(target) {
        return Promise.resolve(isUri(target) ? target : Uri.parse(target));
    },
};

export const comments = {
    createCommentController(id, label) {
        return {
            id,
            label,
            options: {},
            createCommentThread(uri, range, comments) {
                return {
                    uri,
                    range,
                    comments: comments || [],
                    collapsibleState: 0,
                    canReply: true,
                    dispose() {},
                };
            },
            dispose() {},
        };
    },
};

export const tasks = {
    registerTaskProvider(type, provider) {
        return notImplemented('tasks.registerTaskProvider');
    },
    fetchTasks(filter) {
        return rpc('MainThreadTask', '$fetchTasks', filter || {}).then(r => r || []);
    },
    executeTask(task) {
        return rpc('MainThreadTask', '$executeTask', task).then(r => ({
            execution: { task },
            terminate() { rpc('MainThreadTask', '$terminateTask', r).catch(() => {}); },
        }));
    },
};

export const authentication = {
    getSession(providerId, scopes, options) {
        return rpc('MainThreadAuthentication', '$getSession', providerId, scopes, options || {}).then(r => r);
    },
    registerAuthenticationProvider(id, label, provider, options) {
        return notImplemented('authentication.registerAuthenticationProvider');
    },
};

export const tests = {
    createTestController(id, label) {
        return {
            id,
            label,
            rootItems: [],
            createTestItem(id, label, uri) {
                return { id, label, uri, children: [], busy: false, canResolveChildren: false };
            },
            createRunProfile(label, kind, runHandler, isDefault) {
                return { label, kind, runHandler, isDefault };
            },
            dispose() {},
        };
    },
};

export const l10n = {
    t(message, ...args) {
        if (typeof message === 'string') {
            return args.length ? message.replace(/\{(\d+)\}/g, (_, n) => args[n] ?? `{${n}}`) : message;
        }
        const { message: msg, args: a, comment } = message;
        const arr = a || args;
        return arr.length ? msg.replace(/\{(\d+)\}/g, (_, n) => arr[n] ?? `{${n}}`) : msg;
    },
    bundle: undefined,
    uri: undefined,
};

export const notebook = {
    registerNotebookCellStatusBarItemProvider(selector, provider) {
        return notImplemented('notebook.registerNotebookCellStatusBarItemProvider');
    },
};

export const lm = {
    get languageModels() { return []; },
    get onDidChange() { return new EventEmitter().event; },
    selectLanguageModels() { return Promise.resolve([]); },
    sendChatRequest() { return notImplemented('lm.sendChatRequest'); },
    countTokens() { return Promise.resolve(0); },
    resolveBearerToken() { return Promise.resolve(undefined); },
};

export const windowState = {
    get focused() { return true; },
    get active() { return true; },
    onDidChangeWindowState: new EventEmitter().event,
};

export const defaultExport = {
    version,
    Uri,
    Position,
    Range,
    Selection,
    Location,
    DiagnosticRelatedInformation,
    DiagnosticSeverity,
    DiagnosticTag,
    Diagnostic,
    TextEdit,
    WorkspaceEdit,
    Disposable,
    EventEmitter,
    CancellationTokenSource,
    CancellationError,
    ThemeIcon,
    ColorThemeKind,
    CodeActionKind,
    CompletionItemKind,
    CompletionItemTag,
    CompletionItemInsertTextRule,
    SymbolKind,
    SymbolTag,
    DocumentSymbol,
    SymbolInformation,
    DebugConfigurationProviderTriggerKind,
    DocumentDropOrPasteEditKind,
    TerminalCompletionItemKind,
    ExternalUriOpenerPriority,
    CompletionItem,
    MarkdownString,
    SnippetString,
    FileType,
    FileChangeType,
    FileSystemError,
    ViewColumn,
    EndOfLine,
    ConfigurationTarget,
    TreeItemCollapsibleState,
    TreeItem,
    QuickPickItemKind,
    StatusBarAlignment,
    ProgressLocation,
    UIKind,
    ExtensionMode,
    ExtensionKind,
    LogLevel,
    commands,
    window,
    workspace,
    languages,
    scm,
    debug,
    extensions,
    env,
    comments,
    tasks,
    authentication,
    tests,
    l10n,
    notebook,
    lm,
    windowState,
};

export default defaultExport;

globalThis.vscode = defaultExport;

export const __checkProposedApi = function (api) {
    const ext = currentExtension();
    const enabled = ext.enabledApiProposals || [];
    if (!enabled.includes(api)) {
        throw new Error(`Extension '${ext.id}' CANNOT use API proposal: ${api}. Its package.json declares: ${enabled.join(', ') || ''} but NOT ${api}.`);
    }
};









// Upstream's `ExtHostExtensionService.$extensionTestsExecute` (api-tests, SC-002): load the
// test-runner module the parent named in `extensionTestsLocationURI` and drive its `run` to a
// settled exit code. The caller hands in the already-loaded runner module: the facade is an ES module
// with no `require` of its own, so the engine loads the runner inline (the same IIFE shape an
// activation's `activate_cjs` uses) and passes it here — the runner's `require('vscode')` resolved to
// this facade at load time, and its relative imports (the compiled mocha tree under the tests folder)
// bound exactly as an extension's would. Old-spec runners take a `(testsPath, callback)` pair; new-spec
// runners return a promise — either shape settles to the process exit code the parent maps to its own
// (0 ok, 1 failures, throw = runner error).
globalThis.__rscodeRunExtensionTests = function (testRunner, testsPath) {
    if (!testRunner || typeof testRunner.run !== 'function') {
        throw new Error(`Path ${testsPath} does not point to a valid extension test runner.`);
    }
    return new Promise(function (resolve, reject) {
        const oldTestRunnerCallback = function (error, failures) {
            if (error) {
                reject(error);
            } else {
                resolve(typeof failures === 'number' && failures > 0 ? 1 : 0);
            }
        };
        const runResult = testRunner.run(testsPath, oldTestRunnerCallback);
        if (runResult && typeof runResult.then === 'function') {
            runResult.then(
                function () { resolve(0); },
                function (error) { reject(error); },
            );
        }
    });
};
