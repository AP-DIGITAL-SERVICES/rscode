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

// `URI.revive`: a wire `UriComponents` (`{ "$mid": 1, scheme, authority, path, query, fragment }`), an
// already-revived `Uri`, or a plain string, as the API's `Uri`. Nullish stays undefined so a tab DTO
// that omits an optional uri never aborts the fold.
function reviveUri(value) {
    if (value === undefined || value === null) return undefined;
    return Uri.revive(value);
}

// Upstream `paths.posix.normalize` (base/common/path.ts) for `URI.joinPath`: collapse `//`, resolve `.` and
// `..`, keep a leading `/`. The api's `Uri.joinPath(file, '../new/name')` must not leave a literal `..`,
// or the file service reads the target as being *inside* the source folder.
function normalizePosixPath(path) {
    const isAbsolute = path.startsWith('/');
    const segments = [];
    for (const segment of path.split('/')) {
        if (segment === '' || segment === '.') continue;
        if (segment === '..') {
            if (segments.length && segments[segments.length - 1] !== '..') segments.pop();
            else if (!isAbsolute) segments.push('..');
        } else {
            segments.push(segment);
        }
    }
    const joined = segments.join('/');
    if (isAbsolute) return '/' + joined;
    return joined || '.';
}

export class Uri {
    constructor(scheme, authority, path, query, fragment) {
        this.scheme = scheme || '';
        this.authority = authority || '';
        // base/common/uri.ts `_referenceResolution`: for `http`/`https`/`file` an empty path is `/` and a
        // path without a leading `/` gets one, so `Uri.parse('http://a.com').toString()` is
        // `http://a.com/` (a link's target keeps the slash the api-tests expect).
        const resolved = path || '';
        if (this.scheme === 'http' || this.scheme === 'https' || this.scheme === 'file') {
            this.path = resolved === '' ? '/' : (resolved[0] === '/' ? resolved : '/' + resolved);
        } else {
            this.path = resolved;
        }
        this.query = query || '';
        this.fragment = fragment || '';
        this._tag = 'uri';
    }

    static parse(value, strict) {
        if (typeof value !== 'string') throw new TypeError('Uri.parse expects a string');
        // base/common/uri.ts `_regexp`: the scheme, authority, path, query and fragment are each
        // optional, so a scheme-less string (`Uri.parse('/foo/bar')`) is a path-only URI with an empty
        // scheme; the old code threw `URI malformed` for one.
        const match = /^(([^:/?#]+?):)?(\/\/([^/?#]*))?([^?#]*)(\?([^#]*))?(#(.*))?/.exec(value);
        if (!match) throw new Error('URI malformed');
        return new Uri(match[2] || '', match[4] || '', match[5] || '', match[7] || '', match[9] || '');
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
        // Upstream `URI.joinPath` joins with `paths.posix.join`, which resolves `.` and `..`.
        return new Uri(base.scheme, base.authority, normalizePosixPath(p), base.query, base.fragment);
    }

    static from(thing) {
        if (thing instanceof Uri) return thing;
        if (thing && typeof thing === 'object') {
            return new Uri(thing.scheme, thing.authority, thing.path, thing.query, thing.fragment);
        }
        throw new Error('Invalid URI argument');
    }

    // Upstream `URI.revive`: a value from the main thread is either a serialized `UriComponents`
    // object (`{ $mid, scheme, authority, path, query, fragment }`, what `main_thread_files.rs::uri`
    // sends) or, in the facade's own tests, a URI string. Accept both.
    static revive(thing) {
        return typeof thing === 'string' ? Uri.parse(thing) : Uri.from(thing);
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

// extHostTypes.ts `RelativePattern`: a glob anchored at a folder. `baseUri` names the folder, `pattern` the
// glob; `toJSON` is the `IRelativePatternDto` the search converters send over the wire.
export class RelativePattern {
    constructor(base, pattern) {
        if (typeof pattern !== 'string') throw new Error('pattern');
        if (typeof base === 'string') {
            this.baseUri = Uri.file(base);
        } else if (isUri(base)) {
            this.baseUri = base;
        } else if (base && base.uri) {
            this.baseUri = base.uri;
        } else {
            throw new Error('base');
        }
        this.pattern = pattern;
    }

    get base() {
        return this.baseUri.fsPath;
    }

    toJSON() {
        return { pattern: this.pattern, base: this.base, baseUri: this.baseUri.toJSON() };
    }
}


export class Position {
    constructor(line, character) {
        // extHostTypes/position.ts stores the raw coordinates (it rejects only negatives). A bitwise
        // `| 0` here would truncate a `Number.MAX_VALUE` coordinate to 0, collapsing a whole-document
        // `Range(0, 0, MAX_VALUE, MAX_VALUE)` (issue #6281) to an empty range; coerce without truncating.
        this.line = Number(line) || 0;
        this.character = Number(character) || 0;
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
        let start; let end;
        if (Position.isPosition(startLineOrStart)) {
            start = new Position(startLineOrStart.line, startLineOrStart.character);
            end = new Position(startCharacterOrEnd.line, startCharacterOrEnd.character);
        } else {
            start = new Position(startLineOrStart, startCharacterOrEnd);
            end = new Position(endLine, endCharacter);
        }
        // extHostTypes.ts Range: a start after the end is swapped, so `start` is always the earlier
        // position. `Selection` keeps anchor/active as given so the direction survives.
        if (end.isBefore(start)) {
            this.start = end;
            this.end = start;
        } else {
            this.start = start;
            this.end = end;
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
            anchor = new Position(anchorLineOrAnchor, anchorCharacterOrActive);
            active = new Position(activeLine, activeCharacter);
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

// vscode.d.ts `OverviewRulerLane` (editor/common/model.ts): where a decoration's ruler mark sits. The
// built-in merge-conflict sets one in a decoration type, so its absence made it fail to activate.
export const OverviewRulerLane = { Left: 1, Center: 2, Right: 4, Full: 7 };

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

    // upstream extHostTypes/textEdit.ts `TextEdit.setEndOfLine`: an edit that carries only the new EOL — an empty
    // range replaced by nothing, with `newEol` set. `workspaceEditDto` maps `newEol` to the wire `EndOfLineSequence`.
    static setEndOfLine(eol) {
        const edit = new TextEdit(new Range(new Position(0, 0), new Position(0, 0)), '');
        edit.newEol = eol;
        return edit;
    }

    static isTextEdit(thing) {
        return thing instanceof TextEdit || (thing && typeof thing === 'object' && Range.isRange(thing.range) && typeof thing.newText === 'string');
    }

    setEndOfLine(eol) {
        this.newEol = eol;
    }
}

// extHostTextEditor.ts `TextEditorEdit`: the callback edits collect into one `$tryApplyEdits` call for the
// editor's document, each range clamped to the document; `insert`/`delete` force marker movement, `replace`
// does not. `finalize` freezes the builder, so a use after the callback throws, as upstream.
class TextEditorEdit {
    constructor(document, options) {
        this._document = document;
        this._documentVersionId = document.version;
        this._undoStopBefore = options.undoStopBefore;
        this._undoStopAfter = options.undoStopAfter;
        this._collectedEdits = [];
        this._setEndOfLine = undefined;
        this._finalized = false;
    }

    finalize() {
        this._finalized = true;
        return {
            documentVersionId: this._documentVersionId,
            edits: this._collectedEdits,
            setEndOfLine: this._setEndOfLine,
            undoStopBefore: this._undoStopBefore,
            undoStopAfter: this._undoStopAfter,
        };
    }

    _throwIfFinalized() {
        if (this._finalized) throw new Error('Edit is only valid while callback runs');
    }

    replace(location, value) {
        this._throwIfFinalized();
        let range;
        if (Position.isPosition(location)) range = new Range(location, location);
        else if (Range.isRange(location)) range = location;
        else throw new Error('Unrecognized location');
        this._pushEdit(range, value, false);
    }

    insert(location, value) {
        this._throwIfFinalized();
        this._pushEdit(new Range(location, location), value, true);
    }

    delete(location) {
        this._throwIfFinalized();
        if (!Range.isRange(location)) throw new Error('Unrecognized location');
        this._pushEdit(location, null, true);
    }

    _pushEdit(range, text, forceMoveMarkers) {
        this._collectedEdits.push({ range: this._document.validateRange(range), text, forceMoveMarkers });
    }

    setEndOfLine(endOfLine) {
        this._throwIfFinalized();
        if (endOfLine !== EndOfLine.LF && endOfLine !== EndOfLine.CRLF) throw new Error('endOfLine');
        this._setEndOfLine = endOfLine;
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

    // upstream workspaceEdit.ts `WorkspaceEdit.set(uri, edits)`: replace every edit of one resource with the given
    // `TextEdit`/`SnippetTextEdit`s. Each edit becomes a `text` entry carrying its EOL (from a `TextEdit.setEndOfLine`
    // marker) or its snippet flags, which `workspaceEditDto` maps to the wire DTO.
    set(uri, textEdits) {
        const key = isUri(uri) ? uri.toString() : uri;
        for (const edit of textEdits || []) {
            if (SnippetTextEdit.isSnippetTextEdit(edit)) {
                this._entries.push(['text', key, {
                    range: edit.range,
                    text: edit.snippet ? edit.snippet.value : '',
                    insertAsSnippet: true,
                    keepWhitespace: !!edit.keepWhitespace,
                }]);
            } else {
                const entry = { range: edit.range, text: edit.newText };
                if (typeof edit.newEol === 'number') entry.eol = edit.newEol === EndOfLine.CRLF ? 1 : 0;
                this._entries.push(['text', key, entry]);
            }
        }
    }

    // upstream workspaceEdit.ts `WorkspaceEdit.delete(uri, range)` deletes the text in `range`: it is
    // `replace(uri, range, '')`, a text edit, never a resource deletion (that is `deleteFile`).
    delete(uri, range) {
        this.replace(uri, range, '');
    }

    // extHostBulkEdits `WorkspaceEdit.createFile`/`renameFile`/`deleteFile`: the resource operations the parent's
    // bulk edit service runs (`IWorkspaceFileEditDto`), each with its `WorkspaceEditEntryMetadata` options.
    createFile(uri, options) {
        this._entries.push(['createFile', isUri(uri) ? uri.toString() : uri, options || {}]);
    }

    renameFile(oldUri, newUri, options) {
        this._entries.push(['renameFile', isUri(oldUri) ? oldUri.toString() : oldUri, isUri(newUri) ? newUri.toString() : newUri, options || {}]);
    }

    deleteFile(uri, options) {
        this._entries.push(['deleteFile', isUri(uri) ? uri.toString() : uri, options || {}]);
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
    constructor(options) {
        this._listeners = [];
        // vs/base/common/event.ts `EmitterOptions`: the first-listener / last-listener hooks the terminal
        // service uses to toggle the parent's data and command event streams (`$startSendingDataEvents`).
        this._options = options || {};
        this._event = (listener, thisArgs, disposables) => {
            const wrapped = thisArgs ? listener.bind(thisArgs) : listener;
            if (this._listeners.length === 0 && typeof this._options.onWillAddFirstListener === 'function') this._options.onWillAddFirstListener();
            this._listeners.push(wrapped);
            const disp = new Disposable(() => {
                const i = this._listeners.indexOf(wrapped);
                if (i >= 0) {
                    this._listeners.splice(i, 1);
                    if (this._listeners.length === 0 && typeof this._options.onDidRemoveLastListener === 'function') this._options.onDidRemoveLastListener();
                }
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
}

// vscode.d.ts `ThemeIcon.File`/`Folder`: assigned outside the class body (like CodeActionKind.*),
// because the guest engine does not evaluate `static x = ...` class fields — leaving them undefined
// made `ThemeIcon.File instanceof ThemeIcon` false (the `types` api-test).
ThemeIcon.File = new ThemeIcon('file');
ThemeIcon.Folder = new ThemeIcon('folder');

// vscode.d.ts `ThemeColor` (extHostTypes.ts): a theme-scoped color id. The built-in git extension
// builds one in a static field (`gitDecoration.ignoredResourceForeground`), so its absence made
// vscode.git fail to activate with `not a function`.
export class ThemeColor {
    constructor(id) {
        this.id = id;
    }
}

// vscode.d.ts `ColorThemeKind`: the numeric enum `window.activeColorTheme.kind` reports.
// The facade has no theme RPC feed yet (task 42's port.anchor smoke path is the first consumer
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
CodeActionKind.RefactorMove = new CodeActionKind('refactor.move');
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

// vscode.d.ts classes the bundled `vscode-languageclient` subclasses at load time (`ProtocolCodeLens
// extends vscode.CodeLens`, `ProtocolInlayHint extends vscode.InlayHint`, and the two hierarchy
// items): `class X extends Y` throws `parent class must be constructor` when Y is missing, which is
// why an extension that only imports the client failed to activate. The constructors match
// extHostTypes.ts; the providers themselves stay `notImplemented`, so these only need to exist.
export class CodeLens {
    constructor(range, command) {
        this.range = range;
        this.command = command;
    }
    get isResolved() {
        return !!this.command;
    }
}

export const InlayHintKind = { Type: 1, Parameter: 2 };

export class InlayHintLabelPart {
    constructor(value) {
        this.value = value;
    }
}

export class InlayHint {
    constructor(position, label, kind) {
        this.position = position;
        this.label = label;
        this.kind = kind;
    }
}

class HierarchyItem {
    constructor(kind, name, detail, uri, range, selectionRange) {
        this.kind = kind;
        this.name = name;
        this.detail = detail;
        this.uri = uri;
        this.range = range;
        this.selectionRange = selectionRange;
    }
}

export class TypeHierarchyItem extends HierarchyItem {}
export class CallHierarchyItem extends HierarchyItem {}

// vscode.d.ts `TimelineItem` (extHostTypes.ts): the built-in git extension's `GitTimelineItem`
// extends it, so its absence made vscode.git fail to activate with `parent class must be
// constructor`. The first argument is a label (string) or a resource URI.
export class TimelineItem {
    constructor(arg1, timestamp) {
        if (isUri(arg1)) this.resourceUri = arg1;
        else this.label = arg1;
        this.timestamp = timestamp;
    }
}

// vscode.d.ts `Hover` (extHostTypes.ts): the built-in php-language-features builds `new Hover(...)`
// in its provider, so it must exist for the provider to run.
export class Hover {
    constructor(contents, range) {
        this.contents = Array.isArray(contents) ? contents : [contents];
        this.range = range;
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

// vscode.d.ts `CompletionList` (extHostTypes.ts): the result of a completion request.
export class CompletionList {
    constructor(items, isIncomplete) {
        this.items = items || [];
        this.isIncomplete = !!isIncomplete;
    }
}

// vscode.d.ts `FoldingRange` (extHostTypes.ts) and its `FoldingRangeKind` (Comment = 1, Imports = 2,
// Region = 3); the wire kind is the string `comment`/`imports`/`region`.
export class FoldingRange {
    constructor(start, end, kind) {
        this.start = start;
        this.end = end;
        this.kind = kind;
    }
}

export const FoldingRangeKind = { Comment: 1, Imports: 2, Region: 3 };

// `escapeMarkdownSyntaxTokens` (`base/common/htmlContent.ts`): backslash every markdown syntax token and
// every leading `-` of a list line, so plain text appended through `appendText` renders literally.
function escapeMarkdownSyntaxTokens(text) {
    return text.replace(/[\\`*_{}[\]()#+!~]/g, '\\$&').replace(/^([ \t]*)-/gm, '$1\\-');
}

export class MarkdownString {
    constructor(value, supportThemeIcons) {
        this.value = value || '';
        this.supportThemeIcons = !!supportThemeIcons;
        this.supportHtml = false;
        // `isTrusted` defaults to `undefined`, as upstream's base MarkdownString leaves it (the vscode
        // facade's `isTrusted` setter accepts a boolean or trusted-options object).
        this.isTrusted = undefined;
        this.baseUri = undefined;
    }

    appendText(value) {
        this.value += escapeMarkdownSyntaxTokens(value)
            .replace(/([ \t]+)/g, (_match, g1) => '&nbsp;'.repeat(g1.length))
            .replace(/\>/gm, '\\>')
            .replace(/\n/g, '\n\n');
        return this;
    }

    appendMarkdown(value) {
        this.value += value;
        return this;
    }

    appendCodeblock(code, language) {
        this.value += '\n```' + (language || '') + '\n' + code + '\n```\n';
        return this;
    }

    static isMarkdownString(thing) {
        if (thing instanceof MarkdownString) {
            return true;
        }
        if (!thing || typeof thing !== 'object') {
            return false;
        }
        return thing.appendCodeblock && thing.appendMarkdown && thing.appendText && thing.value !== undefined;
    }
}

export class SnippetString {
    constructor(value) {
        this._tabstop = 1;
        this.value = value || '';
    }

    static isSnippetString(thing) {
        return thing instanceof SnippetString || (!!thing && typeof thing === 'object' && typeof thing.value === 'string');
    }

    // extHostTypes/snippetString.ts `_escape`.
    static _escape(value) {
        return value.replace(/\$|}|\\/g, '\\$&');
    }

    appendText(string) {
        this.value += SnippetString._escape(string);
        return this;
    }

    appendTabstop(number = this._tabstop++) {
        this.value += '$';
        this.value += number;
        return this;
    }

    appendPlaceholder(value, number = this._tabstop++) {
        if (typeof value === 'function') {
            const nested = new SnippetString();
            nested._tabstop = this._tabstop;
            value(nested);
            this._tabstop = nested._tabstop;
            value = nested.value;
        } else {
            value = SnippetString._escape(value);
        }
        this.value += '${';
        this.value += number;
        this.value += ':';
        this.value += value;
        this.value += '}';
        return this;
    }

    appendChoice(values, number = this._tabstop++) {
        const value = values.map(s => s.replace(/[|\\,]/g, '\\$&')).join(',');
        this.value += '${';
        this.value += number;
        this.value += '|';
        this.value += value;
        this.value += '|}';
        return this;
    }

    appendVariable(name, defaultValue) {
        if (typeof defaultValue === 'function') {
            const nested = new SnippetString();
            nested._tabstop = this._tabstop;
            defaultValue(nested);
            this._tabstop = nested._tabstop;
            defaultValue = nested.value;
        } else if (typeof defaultValue === 'string') {
            defaultValue = defaultValue.replace(/\$|}/g, '\\$&');
        }
        this.value += '${';
        this.value += name;
        if (defaultValue) {
            this.value += ':';
            this.value += defaultValue;
        }
        this.value += '}';
        return this;
    }
}

// upstream extHostTypes/snippetTextEdit.ts: a text edit whose text is a snippet. `workspaceEditDto` sends its
// `insertAsSnippet`/`keepWhitespace` flags, which the workbench's snippet controller reads.
export class SnippetTextEdit {
    static isSnippetTextEdit(thing) {
        if (thing instanceof SnippetTextEdit) return true;
        if (!thing) return false;
        return Range.isRange(thing.range) && SnippetString.isSnippetString(thing.snippet);
    }

    static replace(range, snippet) {
        return new SnippetTextEdit(range, snippet);
    }

    static insert(position, snippet) {
        return SnippetTextEdit.replace(new Range(position, position), snippet);
    }

    constructor(range, snippet) {
        this.range = range;
        this.snippet = snippet;
    }
}

export const FileType = { Unknown: 0, File: 1, Directory: 2, SymbolicLink: 64 };
export const FileChangeType = { Changed: 1, Created: 2, Deleted: 3 };

export class DocumentDropOrPasteEditKind {
    constructor(value) {
        this.value = value || '';
    }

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

// Assigned outside the class body: the guest engine does not evaluate `static x = ...` fields.
DocumentDropOrPasteEditKind.Empty = new DocumentDropOrPasteEditKind('');
DocumentDropOrPasteEditKind.Text = new DocumentDropOrPasteEditKind('text');
DocumentDropOrPasteEditKind.TextUpdateImports = new DocumentDropOrPasteEditKind('text.updateImports');

export const TerminalCompletionItemKind = {
    File: 0, Folder: 1, Method: 2, Alias: 3, Argument: 4,
    Option: 5, OptionValue: 6, Flag: 7, SymbolicLinkFile: 8,
    SymbolicLinkFolder: 9, ScmCommit: 10, ScmBranch: 11, ScmTag: 12,
    ScmStash: 13, ScmRemote: 14, PullRequest: 15, PullRequestDone: 16,
};

export const ExternalUriOpenerPriority = { None: 0, Option: 1, Default: 2, Preferred: 3 };

// `files.ts markAsFileSystemProviderError`: the wire `name` of a provider error is `<code> (FileSystemError)`
// with the *provider* code (`FileNotFound` -> `EntryNotFound`), not the API terminator. The host reads that
// name back with `toFileSystemProviderErrorCode`, so it must carry the provider spelling.
const FS_PROVIDER_CODE = {
    FileExists: 'EntryExists',
    FileNotFound: 'EntryNotFound',
    FileNotADirectory: 'EntryNotADirectory',
    FileIsADirectory: 'EntryIsADirectory',
    FileExceedsStorageQuota: 'EntryExceedsStorageQuota',
    FileTooLarge: 'EntryTooLarge',
    FileWriteLocked: 'EntryWriteLocked',
    NoPermissions: 'NoPermissions',
    Unavailable: 'Unavailable',
    Unknown: 'Unknown',
};

export class FileSystemError extends Error {
    constructor(messageOrUri, code) {
        super(typeof messageOrUri === 'string' ? messageOrUri : `FileSystemError`);
        // `code` keeps the API terminator (`FileNotFound`); `name` carries the provider name for the wire.
        this.code = code || 'Unknown';
        this.name = this.code === 'Unknown' || !FS_PROVIDER_CODE[this.code] ? 'FileSystemError' : `${FS_PROVIDER_CODE[this.code]} (FileSystemError)`;
    }

    static FileExists(messageOrUri) { return new FileSystemError(messageOrUri, 'FileExists'); }
    static FileNotFound(messageOrUri) { return new FileSystemError(messageOrUri, 'FileNotFound'); }
    static FileNotADirectory(messageOrUri) { return new FileSystemError(messageOrUri, 'FileNotADirectory'); }
    static FileIsADirectory(messageOrUri) { return new FileSystemError(messageOrUri, 'FileIsADirectory'); }
    static NoPermissions(messageOrUri) { return new FileSystemError(messageOrUri, 'NoPermissions'); }
    static Unavailable(messageOrUri) { return new FileSystemError(messageOrUri, 'Unavailable'); }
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
// extHostTypes.ts `TextEditorLineNumbersStyle` and editorOptions.ts `TextEditorCursorStyle` values.
export const TextEditorLineNumbersStyle = { Off: 0, On: 1, Relative: 2, Interval: 3 };
export const TextEditorCursorStyle = { Line: 1, Block: 2, Underline: 3, LineThin: 4, BlockOutline: 5, UnderlineThin: 6 };
// searchExtTypes.ts `ExcludeSettingOptions`: whether a search honors `files.exclude` and `search.exclude`.
export const ExcludeSettingOptions = { None: 1, FilesExclude: 2, SearchAndFilesExclude: 3 };
// extHostTypes.ts `TextDocumentSaveReason`: Manual = 1, AfterDelay = 2, FocusOut = 3.
export const TextDocumentSaveReason = { Manual: 1, AfterDelay: 2, FocusOut: 3 };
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
// `QuickInputButtons.Back` (upstream `quickInput.ts`): the one built-in button, its handle -1.
export const QuickInputButtons = { Back: { iconPath: { id: 'arrow-left' }, tooltip: 'Back' } };
export const StatusBarAlignment = { Left: 0, Right: 1 };
// extHostTypes.ts `InputBoxValidationSeverity`: the severity of an `InputBoxValidationMessage`.
export const InputBoxValidationSeverity = { Info: 1, Warning: 2, Error: 3 };
export const ProgressLocation = { SourceControl: 1, Window: 10, Notification: 15 };

// vscode.d.ts `TerminalExitReason` (extHostTypes.ts): why a terminal's process ended.
export const TerminalExitReason = { Unknown: 0, Shutdown: 1, Process: 2, User: 3, Extension: 4 };

// vscode.d.ts `EnvironmentVariableMutatorType` (extHostTypes.ts): how a collection mutator merges.
export const EnvironmentVariableMutatorType = { Replace: 1, Append: 2, Prepend: 3 };

// vscode.d.ts `TerminalShellExecutionCommandLineConfidence` (extHostTypes.ts): how sure the shell is
// about the command line it detected.
export const TerminalShellExecutionCommandLineConfidence = { Low: 0, Medium: 1, High: 2 };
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

// extHostTypeConverters.FoldingRange.from: an API FoldingRange (0-based) to the parent's 1-based
// `{start, end, kind}` where the kind serializes as `{ value: 'comment'|'imports'|'region' }`.
function foldingRangeToDto(range) {
    const dto = { start: range.start + 1, end: range.end + 1 };
    if (range.kind === FoldingRangeKind.Comment) dto.kind = { value: 'comment' };
    else if (range.kind === FoldingRangeKind.Imports) dto.kind = { value: 'imports' };
    else if (range.kind === FoldingRangeKind.Region) dto.kind = { value: 'region' };
    return dto;
}

// extHostTypeConverters.Range.to: the parent's 1-based IRange to an API Range.
function rangeFromDto(dto) {
    return new Range((dto.startLineNumber || 1) - 1, (dto.startColumn || 1) - 1, (dto.endLineNumber || 1) - 1, (dto.endColumn || 1) - 1);
}

// extHostTypeConverters.DocumentLink.to: a parent `ILink` (`{range, url?, tooltip?}`) to a DocumentLink.
function documentLinkFromDto(dto) {
    const link = new DocumentLink(rangeFromDto(dto.range), dto.url ? Uri.parse(dto.url) : undefined);
    if (dto.tooltip !== undefined) link.tooltip = dto.tooltip;
    return link;
}

// 0-based facade Position to the parent's 1-based IPosition (extHostTypeConverters.Position.from).
function positionToDto(position) {
    return { lineNumber: position.line + 1, column: position.character + 1 };
}

// A `MarkdownString` or a `MarkedString` (a bare string, or `{ language, value }`) to the parent's
// `IMarkdownString` (extHostTypeConverters.MarkdownString.from / MarkedString.from).
function markdownOrStringToDto(content) {
    if (content && typeof content.value === 'string') {
        return { value: content.value, isTrusted: !!content.isTrusted, supportThemeIcons: !!content.supportThemeIcons, supportHtml: !!content.supportHtml };
    }
    if (typeof content === 'string') return { value: content, isTrusted: false };
    if (content && typeof content.language === 'string') return { value: '```' + content.language + '\n' + content.value + '\n```', isTrusted: false };
    return { value: '', isTrusted: false };
}

// extHostTypeConverters.Hover.from: the parent's `IHoverDto` `{ contents, range? }`.
function hoverToDto(hover) {
    const dto = { contents: (hover.contents || []).map(markdownOrStringToDto) };
    if (hover.range) dto.range = rangeToDto(hover.range);
    return dto;
}

// extHostTypeConverters.Location.from: a `Location`/`LocationLink` to the parent's
// `{ uri, range }`, the shape the parent's `links()` revives (`Location::from_dto`).
function locationToDto(location) {
    const uri = location.uri || location.targetUri;
    const range = location.range || location.targetRange;
    return { uri: isUri(uri) ? uri.toString() : String(uri || ''), range: rangeToDto(range) };
}

// extHostTypeConverters.CodeLens.from: `{ range, command? }`.
function codeLensToDto(lens) {
    const dto = { range: rangeToDto(lens.range) };
    if (lens.command) dto.command = { id: lens.command.command, title: lens.command.title, arguments: lens.command.arguments };
    return dto;
}

// extHostTypeConverters.CodeLens.to: the parent's `ICodeLensDto` back to an API `CodeLens`, so a
// `resolveCodeLens` provider receives one it recognises.
function codeLensFromDto(dto) {
    const command = dto.command ? { title: dto.command.title, command: dto.command.id, arguments: dto.command.arguments } : undefined;
    return new CodeLens(rangeFromDto(dto.range), command);
}

// extHostTypeConverters.SignatureHelp.from: the parent's `ISignatureHelpDto` `{ signatures,
// activeSignature?, activeParameter? }` (`SignatureInformation` maps `label`, `documentation` and
// `parameters`).
function signatureHelpToDto(help) {
    const dto = {
        signatures: (help.signatures || []).map(signature => {
            const out = { label: signature.label };
            if (signature.documentation !== undefined) out.documentation = markdownOrStringToDto(signature.documentation);
            if (Array.isArray(signature.parameters)) {
                out.parameters = signature.parameters.map(parameter => {
                    const p = { label: parameter.label };
                    if (parameter.documentation !== undefined) p.documentation = markdownOrStringToDto(parameter.documentation);
                    return p;
                });
            }
            if (signature.activeParameter !== undefined) out.activeParameter = signature.activeParameter;
            return out;
        }),
    };
    if (help.activeSignature !== undefined) dto.activeSignature = help.activeSignature;
    if (help.activeParameter !== undefined) dto.activeParameter = help.activeParameter;
    return dto;
}

// extHostTypeConverters.FoldingRange.to: the parent's 1-based `{start, end, kind?}` (kind a string
// `comment`/`imports`/`region`) to a `FoldingRange`.
function foldingRangeFromDto(dto) {
    let kind;
    const value = dto.kind && typeof dto.kind === 'object' ? dto.kind.value : dto.kind;
    if (value === 'comment') kind = FoldingRangeKind.Comment;
    else if (value === 'imports') kind = FoldingRangeKind.Imports;
    else if (value === 'region') kind = FoldingRangeKind.Region;
    return new FoldingRange((dto.start || 1) - 1, (dto.end || 1) - 1, kind);
}

// extHostTypeConverters.CompletionItem.to: a `_executeCompletionItemProvider` suggestion to an API
// CompletionItem. The parent's `_execute*Provider` commands answer with the workbench item shape
// (`label`/`kind`/`documentation`/`insertText`/`range`/… full names, the `range` an `{insert,
// replace}` pair), unlike the compact `a`..`x` keys the guest sends back through `$provideCompletionItems`.
function completionItemFromDto(dto) {
    const label = dto.label && typeof dto.label === 'object' ? dto.label.label : dto.label;
    const item = new CompletionItem(label !== undefined ? label : '');
    if (dto.label && typeof dto.label === 'object' && dto.label.description !== undefined) item.label = { label: label, description: dto.label.description };
    if (dto.kind !== undefined) item.kind = dto.kind;
    if (dto.detail !== undefined) item.detail = dto.detail;
    if (dto.documentation !== undefined) item.documentation = dto.documentation && typeof dto.documentation === 'object' ? new MarkdownString(dto.documentation.value, dto.documentation.isTrusted) : dto.documentation;
    if (dto.sortText !== undefined) item.sortText = dto.sortText;
    if (dto.filterText !== undefined) item.filterText = dto.filterText;
    if (dto.preselect !== undefined) item.preselect = dto.preselect;
    if (Array.isArray(dto.commitCharacters)) item.commitCharacters = dto.commitCharacters;
    if (Array.isArray(dto.additionalTextEdits)) item.additionalTextEdits = dto.additionalTextEdits.map(edit => new TextEdit(rangeFromDto(edit.range), edit.text));
    if (Array.isArray(dto.tags)) item.tags = dto.tags;
    const rules = dto.insertTextRules;
    if (typeof rules !== 'undefined') item.keepWhitespace = Boolean(rules & CompletionItemInsertTextRule.KeepWhitespace);
    if (rules !== undefined && (rules & CompletionItemInsertTextRule.InsertAsSnippet)) item.insertText = new SnippetString(dto.insertText !== undefined ? dto.insertText : item.label);
    else if (dto.insertText !== undefined) item.insertText = dto.insertText;
    if (dto.range) {
        if (dto.range.insert && dto.range.replace) item.range = { inserting: rangeFromDto(dto.range.insert), replacing: rangeFromDto(dto.range.replace) };
        else if (dto.range.startLineNumber !== undefined) item.range = rangeFromDto(dto.range);
    }
    if (dto.command !== undefined) item.command = { title: dto.command.title || item.label, command: dto.command.id !== undefined ? dto.command.id : dto.command.command, arguments: dto.command.arguments };
    return item;
}

// extHostApiCommands.ts `vscode.executeCodeActionProvider`: a `CustomCodeAction` DTO to an API
// CodeAction (or, for a synthetic action, its command).
function workspaceEditFromDto(dto) {
    const edit = new WorkspaceEdit();
    for (const entry of (dto && dto.edits) || []) {
        const resource = entry.resource ? Uri.from(entry.resource) : undefined;
        const textEdit = entry.edit;
        if (resource && textEdit && textEdit.range) edit.set(resource, [new TextEdit(rangeFromDto(textEdit.range), textEdit.text)]);
    }
    return edit;
}

function codeActionFromDto(dto) {
    if (!dto) return undefined;
    const action = new CodeAction(dto.title || '', dto.kind ? new CodeActionKind(dto.kind) : undefined);
    if (dto.edit) action.edit = workspaceEditFromDto(dto.edit);
    if (dto.command) action.command = { title: dto.command.title || action.title, command: dto.command.id, arguments: dto.command.arguments || [] };
    if (dto.isPreferred !== undefined) action.isPreferred = dto.isPreferred;
    return action;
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

// extHostCommands.ts `_executeContributedCommand`: the handler runs with the arguments spread, in this
// host for a command the extension registered (identity preserved) or for one the parent forwarded.
function invokeCommandHandler(id, args) {
    const fn = commandHandlers.get(id);
    if (!fn) throw new Error(`command '${id}' not found`);
    return fn.apply(undefined, args);
}

registerHostHandler('ExtHostCommands', '$executeContributedCommand', (args) => {
    // extHostCommands.ts `$executeContributedCommand(id, ...args)`: the parent sends the command id
    // first and each argument after it (main_thread_commands.rs folds `[id, ...args]`), so the callback
    // gets the arguments spread, not a single array.
    const [id, ...commandArgs] = args || [];
    return invokeCommandHandler(id, commandArgs);
});

// extHostQuickOpen.ts `$validateInput`: the parent asks the open input box's `validateInput` about a
// value. Returns the string, a `{ content, severity }` message, or nothing when there is no validator.
let activeInputValidate;
registerHostHandler('ExtHostQuickOpen', '$validateInput', ([input]) => {
    if (typeof activeInputValidate !== 'function') return undefined;
    return Promise.resolve(activeInputValidate(input)).then(result => {
        if (!result || typeof result === 'string') return result;
        // extHostQuickOpen.ts maps an `InputBoxValidationMessage` to `{ content, severity }`; the
        // parent's `blocks_accept` reads severity Error (3) to reject the accept.
        const severity = result.severity === InputBoxValidationSeverity.Info ? 1
            : result.severity === InputBoxValidationSeverity.Warning ? 2
            : result.severity === InputBoxValidationSeverity.Error ? 3
            : result.message ? 3 : 0;
        return { content: result.message, severity };
    });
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
        // extHostApiCommands.ts / extHostTypeConverters.ts: `vscode.open` and `vscode.diff` are API
        // commands whose `columnOrOptions` argument the extension host converts (ViewColumn.from +
        // TextEditorOpenOptions.from) before the workbench's `_workbench.open`/`_workbench.diff` run.
        // Upstream registers them at the API boundary, so the validation and the conversion belong
        // here, not in the workbench: route straight to the internal command. A rejected promise is
        // upstream's `Invalid arguments` on a bad arg, and a `void` result crosses the wire as `null`.
        if (command === 'vscode.open') {
            const [resource, columnOrOptions, label] = args;
            if (!(isUri(resource) || (typeof resource === 'string' && /^https?:/i.test(resource)))) {
                return Promise.reject(new Error('Invalid arguments'));
            }
            if (!(columnOrOptions === undefined || columnOrOptions === null || typeof columnOrOptions === 'number' || typeof columnOrOptions === 'object')) {
                return Promise.reject(new Error('Invalid arguments'));
            }
            if (label !== undefined && typeof label !== 'string') return Promise.reject(new Error('Invalid arguments'));
            return rpc('MainThreadCommands', '$executeCommand', '_workbench.open', [resource, apiOpenColumnAndOptions(columnOrOptions, true), label]).then(voidResult);
        }
        if (command === 'vscode.diff') {
            const [left, right, title, columnOrOptions] = args;
            if (!isUri(left) || !isUri(right)) return Promise.reject(new Error('Invalid arguments'));
            if (title !== undefined && typeof title !== 'string') return Promise.reject(new Error('Invalid arguments'));
            if (!(columnOrOptions === undefined || columnOrOptions === null || typeof columnOrOptions === 'object')) {
                return Promise.reject(new Error('Invalid arguments'));
            }
            return rpc('MainThreadCommands', '$executeCommand', '_workbench.diff', [left, right, title, apiOpenColumnAndOptions(columnOrOptions, false), undefined]).then(voidResult);
        }
        // extHostApiCommands.ts registers `vscode.execute*Provider` at the API boundary, mapping to the
        // workbench's internal `_execute*Provider` and converting the arguments and results. The port's
        // workbench has the internal command; the public name must be mapped here or `executeCommand`
        // reaches the parent with a name it never registered (`command '...' not found`).
        if (command === 'vscode.executeLinkProvider') {
            const [uri, linkResolveCount] = args;
            if (!isUri(uri)) return Promise.reject(new Error('Invalid arguments'));
            if (!(linkResolveCount === undefined || typeof linkResolveCount === 'number')) return Promise.reject(new Error('Invalid arguments'));
            return rpc('MainThreadCommands', '$executeCommand', '_executeLinkProvider', [uriComponents(uri), linkResolveCount]).then(list => (list || []).map(documentLinkFromDto));
        }
        if (command === 'vscode.executeCodeActionProvider') {
            const [uri, rangeOrSelection, kind, itemResolveCount] = args;
            if (!isUri(uri) || !rangeOrSelection || !rangeOrSelection.start || !rangeOrSelection.end) return Promise.reject(new Error('Invalid arguments'));
            if (!(kind === undefined || typeof kind === 'string' || (kind && typeof kind.value === 'string'))) return Promise.reject(new Error('Invalid arguments'));
            if (!(itemResolveCount === undefined || typeof itemResolveCount === 'number')) return Promise.reject(new Error('Invalid arguments'));
            const wireKind = kind === undefined ? undefined : (kind && typeof kind === 'object' ? kind.value : kind);
            return rpc('MainThreadCommands', '$executeCommand', '_executeCodeActionProvider', [uriComponents(uri), rangeToDto(rangeOrSelection), wireKind, itemResolveCount]).then(list => (list || []).map(codeActionFromDto));
        }
        if (command === 'vscode.executeCompletionItemProvider') {
            const [uri, position, triggerCharacter, itemResolveCount] = args;
            if (!isUri(uri) || !position) return Promise.reject(new Error('Invalid arguments'));
            if (!(triggerCharacter === undefined || typeof triggerCharacter === 'string')) return Promise.reject(new Error('Invalid arguments'));
            if (!(itemResolveCount === undefined || typeof itemResolveCount === 'number')) return Promise.reject(new Error('Invalid arguments'));
            return rpc('MainThreadCommands', '$executeCommand', '_executeCompletionItemProvider', [uriComponents(uri), positionToDto(position), triggerCharacter, itemResolveCount]).then(value => {
                if (!value) return new CompletionList([], false);
                return new CompletionList((value.suggestions || []).map(completionItemFromDto), value.incomplete);
            });
        }
        if (command === 'vscode.executeFoldingRangeProvider') {
            const [uri] = args;
            if (!isUri(uri)) return Promise.reject(new Error('Invalid arguments'));
            return rpc('MainThreadCommands', '$executeCommand', '_executeFoldingRangeProvider', [uriComponents(uri)]).then(list => list ? list.map(foldingRangeFromDto) : undefined);
        }
        // extHostCommands.ts `_doExecuteCommand`: a command registered in this host (any extension of
        // it) runs here and keeps the arguments exactly as the caller passed them — object identity
        // included — while the parent only records the `onCommand:` activation event, fired without
        // awaiting. Round-tripping such a command through the parent serialized its arguments and lost
        // that identity (`registerTextEditorCommand`'s `args[3] === commands` in commands.test.ts).
        if (commandHandlers.has(command)) {
            rpc('MainThreadCommands', '$fireCommandActivationEvent', command).catch(() => {});
            return Promise.resolve().then(() => invokeCommandHandler(command, args));
        }
        return rpc('MainThreadCommands', '$executeCommand', command, args);
    },

    getCommands(filterInternal) {
        // extHostCommands.ts `getCommands(filterInternal)`: the default lists internal (`_`-prefixed)
        // commands; `filterInternal` hides them.
        return rpc('MainThreadCommands', '$getCommands', !!filterInternal).then(list =>
            (list || []).filter(id => !(filterInternal && typeof id === 'string' && id[0] === '_')));
    },

    registerTextEditorCommand(command, callback, thisArg) {
        // extHost.api.impl.ts `registerTextEditorCommand`: the registered handler takes the active text
        // editor (not from the command's own arguments), runs the callback inside its `edit`, and
        // passes `(textEditor, edit, ...args)`. With no active editor the command does nothing.
        return commands.registerCommand(command, (...args) => {
            const activeTextEditor = window.activeTextEditor;
            if (!activeTextEditor) return undefined;
            return activeTextEditor.edit(edit => {
                callback.apply(thisArg, [activeTextEditor, edit, ...args]);
            });
        });
    },
};

const activeEditorChanged = new EventEmitter();
const visibleEditorsChanged = new EventEmitter();
const activeTerminalChanged = new EventEmitter();
const closedTerminal = new EventEmitter();
const textEditorSelectionChanged = new EventEmitter();
const textEditorViewColumnChanged = new EventEmitter();

// Fires once per document the delta added, with its key. `ensureDocumentData` waits on it when
// `$tryOpenDocument` resolves before `host_sync` flushed the delta for the model it just opened.
const documentAdded = new EventEmitter();

// Fires once per editor the delta added, with its id. `showTextDocument` waits on it when
// `$tryShowTextDocument` answers before `host_sync` flushed the delta for the editor it just opened.
const editorAdded = new EventEmitter();

onFeed('ExtHostDocumentsAndEditors', '$acceptDocumentsAndEditorsDelta', ([delta]) => {
    for (const doc of (delta && delta.addedDocuments) || []) documentAdded.fire(uriKeyOf(doc.uri));
    for (const editor of (delta && delta.addedEditors) || []) editorAdded.fire(editor && editor.id);
    activeEditorChanged.fire(window.activeTextEditor);
    visibleEditorsChanged.fire(window.visibleTextEditors);
});

// extHostTextEditors.ts `$acceptEditorPositionData`: each editor whose group column changed fires
// `onDidChangeTextEditorViewColumn` with the API `ViewColumn` (1-based). The runtime feed handler
// folded the new column into the store and kept the previous one for this comparison.
onFeed('ExtHostEditors', '$acceptEditorPositionData', ([positions]) => {
    if (!positions) return;
    for (const id in positions) {
        const ed = state.editors.get(id);
        if (!ed || ed.viewColumnPrevious === ed.viewColumn) continue;
        const textEditor = makeTextEditor(id);
        if (!textEditor) continue;
        textEditorViewColumnChanged.fire({ textEditor, viewColumn: viewColumnTo(ed.viewColumn) });
    }
});

// extHostTextEditors.ts `$acceptEditorPropertiesChanged`: when the parent changed an editor's
// selections, fire `onDidChangeTextEditorSelection` with the selections and the change kind mapped
// from `data.selections.source` (extHostTypes TextEditorSelectionChangeKind.fromValue).
onFeed('ExtHostEditors', '$acceptEditorPropertiesChanged', ([id, data]) => {
    if (!data || !data.selections) return;
    const ed = state.editors.get(id);
    const textEditor = ed ? makeTextEditor(id) : undefined;
    if (!textEditor) return;
    textEditorSelectionChanged.fire({
        textEditor,
        selections: ed.selections.map(selectionFromWire),
        kind: selectionChangeKindFromValue(data.selections.source),
    });
});

// ---------------------------------------------------------------------------------------------
// Terminal service (MainThreadTerminalService, MainThreadTerminalShellIntegration): upstream
// extHostTerminalService.ts. `createTerminal` mints a facade id the parent maps to its instance
// (`extension_launch_config` keeps it as `ext_host_terminal_id`); the parent's feeds carry the
// instance id, so `terminalEntriesByInstance` reaches the same entry. A terminal the extension did
// not create (a task, a debug session) gets a passive entry so `window.terminals` and the events
// still see it.
// ---------------------------------------------------------------------------------------------
const terminalEntries = new Map();
const terminalEntriesByInstance = new Map();
const onDidOpenTerminal = new EventEmitter();
const onDidChangeTerminalState = new EventEmitter();
// extHostTerminalService.ts `_onDidWriteTerminalData`: the parent only streams a terminal's output
// while a listener exists (`$startSendingDataEvents`/`$stopSendingDataEvents`), which is what makes
// `onDidWriteTerminalData` and the `echo` test's data arrive at all.
const onDidWriteTerminalData = new EventEmitter({
    onWillAddFirstListener: () => rpc('MainThreadTerminalService', '$startSendingDataEvents').catch(() => {}),
    onDidRemoveLastListener: () => rpc('MainThreadTerminalService', '$stopSendingDataEvents').catch(() => {}),
});
const onDidChangeTerminalDimensions = new EventEmitter();
let activeTerminalEntry;
let terminalIdGen = 0;

function makeTerminalValue(entry) {
    return {
        get name() { return entry.name || ''; },
        get processId() { return entry.pidPromise; },
        get creationOptions() { return entry.creationOptions; },
        get exitStatus() { return entry.exitStatus; },
        get state() { return entry.state; },
        get selection() { return entry.selection; },
        get shellIntegration() { return entry.shellIntegration; },
        sendText(text, shouldExecute = true) {
            rpc('MainThreadTerminalService', '$sendText', entry.id, text, shouldExecute !== false).catch(() => {});
        },
        show(preserveFocus) {
            rpc('MainThreadTerminalService', '$show', entry.id, preserveFocus === true).catch(() => {});
        },
        hide() { rpc('MainThreadTerminalService', '$hide', entry.id).catch(() => {}); },
        dispose() { rpc('MainThreadTerminalService', '$dispose', entry.id).catch(() => {}); },
    };
}

// extHostTerminalService.ts `ExtHostTerminal.create`: the parent's `ITerminalOptions` wire shape.
function terminalOptionsDto(options, extensionPty) {
    const dto = {};
    const copy = ['name', 'shellPath', 'shellArgs', 'strictEnv', 'hideFromUser'];
    for (const key of copy) if (options[key] !== undefined) dto[key] = options[key];
    if (options.cwd !== undefined) dto.cwd = isUri(options.cwd) ? uriComponents(options.cwd) : options.cwd;
    if (options.env !== undefined) dto.env = options.env;
    if (options.message !== undefined) dto.initialText = options.message;
    const icon = options.iconPath;
    if (icon) dto.icon = typeof icon === 'object' && icon.id ? { id: icon.id } : icon;
    if (options.color && options.color.id) dto.color = options.color.id;
    if (options.location !== undefined) dto.location = options.location;
    if (extensionPty) dto.isExtensionCustomPtyTerminal = true;
    return dto;
}

function makeTerminalEntry(id, options) {
    const entry = {
        id,
        name: options.name,
        creationOptions: Object.freeze(options),
        state: { isInteractedWith: false, shell: undefined },
        exitStatus: undefined,
        selection: undefined,
        shellIntegration: undefined,
        pty: typeof options.pty === 'object' && options.pty !== null ? options.pty : undefined,
        dimensions: undefined,
        maximumDimensions: undefined,
    };
    entry.pidPromise = new Promise(resolve => { entry.resolvePid = resolve; });
    entry.value = makeTerminalValue(entry);
    terminalEntries.set(id, entry);
    return entry;
}

function createTerminal(nameOrOptions, shellPath, shellArgs) {
    const options = nameOrOptions && typeof nameOrOptions === 'object' ? nameOrOptions : { name: nameOrOptions, shellPath, shellArgs };
    const extensionPty = typeof options.pty === 'object' && options.pty !== null;
    const entry = makeTerminalEntry('ext-terminal-' + (++terminalIdGen), options);
    rpc('MainThreadTerminalService', '$createTerminal', entry.id, terminalOptionsDto(options, extensionPty)).catch(() => {});
    return entry.value;
}

function entryForInstance(instanceId) {
    return terminalEntriesByInstance.get(instanceId) || terminalEntries.get(instanceId);
}

onFeed('ExtHostTerminalService', '$acceptTerminalOpened', ([instanceId, extHostId, title, dto]) => {
    let entry = (typeof extHostId === 'string' && terminalEntries.get(extHostId)) || terminalEntriesByInstance.get(instanceId);
    if (!entry) {
        // A terminal no extension created: a passive entry so the events still see it.
        entry = makeTerminalEntry(typeof extHostId === 'string' ? extHostId : 'ext-terminal-' + (++terminalIdGen), dto || {});
    }
    entry.instanceId = instanceId;
    if (title !== undefined && title !== null) entry.name = title;
    entry.isOpen = true;
    terminalEntriesByInstance.set(instanceId, entry);
    onDidOpenTerminal.fire(entry.value);
});

onFeed('ExtHostTerminalService', '$acceptTerminalClosed', ([instanceId, exitCode, exitReason]) => {
    const entry = entryForInstance(instanceId);
    if (!entry) return;
    entry.isOpen = false;
    entry.exitStatus = { code: exitCode === null || exitCode === undefined ? undefined : exitCode, reason: exitReason };
    terminalEntries.delete(entry.id);
    terminalEntriesByInstance.delete(entry.instanceId !== undefined ? entry.instanceId : instanceId);
    closedTerminal.fire(entry.value);
});

onFeed('ExtHostTerminalService', '$acceptTerminalProcessId', ([instanceId, pid]) => {
    const entry = entryForInstance(instanceId);
    if (entry) entry.resolvePid(pid === null || pid === undefined ? undefined : pid);
});

onFeed('ExtHostTerminalService', '$acceptTerminalTitleChange', ([instanceId, title]) => {
    const entry = entryForInstance(instanceId);
    if (entry) entry.name = title;
});

onFeed('ExtHostTerminalService', '$acceptTerminalDimensions', ([instanceId, columns, rows]) => {
    const entry = entryForInstance(instanceId);
    if (!entry) return;
    entry.dimensions = { columns, rows };
    onDidChangeTerminalDimensions.fire({ terminal: entry.value, dimensions: entry.dimensions });
});

onFeed('ExtHostTerminalService', '$acceptTerminalMaximumDimensions', ([instanceId, columns, rows]) => {
    const entry = entryForInstance(instanceId);
    if (entry) entry.maximumDimensions = { columns, rows };
});

onFeed('ExtHostTerminalService', '$acceptTerminalShellType', ([instanceId, shellType]) => {
    const entry = entryForInstance(instanceId);
    if (!entry) return;
    entry.state = { ...entry.state, shell: shellType };
    onDidChangeTerminalState.fire(entry.value);
});

onFeed('ExtHostTerminalService', '$acceptTerminalSelection', ([instanceId, selection]) => {
    const entry = entryForInstance(instanceId);
    if (entry) entry.selection = selection === null || selection === undefined ? undefined : selection;
});

onFeed('ExtHostTerminalService', '$acceptTerminalInteraction', ([instanceId]) => {
    const entry = entryForInstance(instanceId);
    if (!entry || entry.state.isInteractedWith) return;
    entry.state = { ...entry.state, isInteractedWith: true };
    onDidChangeTerminalState.fire(entry.value);
});

onFeed('ExtHostTerminalService', '$acceptTerminalProcessData', ([instanceId, data]) => {
    const entry = entryForInstance(instanceId);
    if (entry) onDidWriteTerminalData.fire({ terminal: entry.value, data });
});

onFeed('ExtHostTerminalService', '$acceptActiveTerminalChanged', ([instanceId]) => {
    activeTerminalEntry = instanceId === null || instanceId === undefined ? undefined : entryForInstance(instanceId);
    activeTerminalChanged.fire(activeTerminalEntry ? activeTerminalEntry.value : undefined);
});

// An extension pty (`Pseudoterminal`): the parent starts it with the initial dimensions and relays
// input, resize and shutdown; the pty's writes and close go back as `$sendProcessData`/
// `$sendProcessExit` (extHostTerminalService.ts `ExtHostPseudoterminal`). Like upstream, the pty's
// own events are subscribed before `open` runs, because a pty may close synchronously inside `open`
// (the exitStatus tests do exactly that) and the parent must hear the exit. Input and resize reach
// the pty through `$acceptProcessInput`/`$acceptProcessResize`, not through what `open` returns.
registerHostHandler('ExtHostTerminalService', '$startExtensionTerminal', ([instanceId, dimensions]) => {
    const entry = entryForInstance(instanceId);
    if (!entry || !entry.pty) return undefined;
    entry.ptyDimensions = dimensions;
    entry.pty.onDidWrite(data => rpc('MainThreadTerminalService', '$sendProcessData', instanceId, data).catch(() => {}));
    entry.pty.onDidClose(code => rpc('MainThreadTerminalService', '$sendProcessExit', instanceId, code === undefined ? undefined : code).catch(() => {}));
    if (entry.pty.onDidChangeName) {
        entry.pty.onDidChangeName(title => rpc('MainThreadTerminalService', '$sendProcessProperty', instanceId, { type: 'title', value: title }).catch(() => {}));
    }
    if (entry.pty.onDidOverrideDimensions) {
        entry.pty.onDidOverrideDimensions(override => rpc('MainThreadTerminalService', '$sendProcessProperty', instanceId, { type: 'overrideDimensions', value: { cols: override.columns, rows: override.rows } }).catch(() => {}));
    }
    entry.pty.open(dimensions ? dimensions : undefined);
    return undefined;
});

onFeed('ExtHostTerminalService', '$acceptProcessInput', ([instanceId, data]) => {
    const entry = entryForInstance(instanceId);
    if (entry && entry.pty && typeof entry.pty.handleInput === 'function') entry.pty.handleInput(data);
});

onFeed('ExtHostTerminalService', '$acceptProcessResize', ([instanceId, columns, rows]) => {
    const entry = entryForInstance(instanceId);
    if (entry && entry.pty && typeof entry.pty.setDimensions === 'function') entry.pty.setDimensions({ columns, rows });
});

onFeed('ExtHostTerminalService', '$acceptProcessShutdown', ([instanceId]) => {
    const entry = entryForInstance(instanceId);
    if (entry && entry.pty && typeof entry.pty.close === 'function') entry.pty.close();
});

// ---------------------------------------------------------------------------------------------
// Shell integration (MainThreadTerminalShellIntegration): upstream extHostTerminalShellIntegration.ts.
// The parent reports the shell's detected commands and their output (`$shellIntegrationChange`,
// `$cwdChange`, `$shellExecutionStart`/`Data`/`End`, `$closeTerminal`); this builds the
// `TerminalShellIntegration` on the terminal and the `TerminalShellExecution` objects, whose
// `read()` is an async iterable of the execution's output. `executeCommand` sends the line back and
// returns an execution the matching `$shellExecutionStart` will adopt.
// ---------------------------------------------------------------------------------------------
const onDidChangeTerminalShellIntegration = new EventEmitter();
const onDidStartTerminalShellExecution = new EventEmitter();
const onDidEndTerminalShellExecution = new EventEmitter();
const shellIntegrations = new Map();

const SHELL_CONFIDENCE_HIGH = 2;

// A single execution's output stream. Every `read()` gets an iterator that replays the whole buffer
// (so a reader started after the command finished still sees its output) and completes when the
// execution ends; `flush()` resolves once every started reader has drained, so the end event fires
// only after the data events.
function makeExecutionDataStream() {
    const chunks = [];
    let ended = false;
    let readers = 0;
    let flushWaiters = [];
    const pumps = [];
    function maybeFlush() {
        if (ended && readers === 0) {
            const waiters = flushWaiters;
            flushWaiters = [];
            for (const resolve of waiters) resolve();
        }
    }
    return {
        emitData(data) { chunks.push(data); for (const pump of pumps) pump(); },
        endExecution() { ended = true; for (const pump of pumps) pump(); maybeFlush(); },
        createIterable() {
            let index = 0;
            let finished = false;
            let waiters = [];
            function compute() {
                if (index < chunks.length) return { value: chunks[index++], done: false };
                if (ended) return { value: undefined, done: true };
                return null;
            }
            function finish() { if (!finished) { finished = true; readers--; maybeFlush(); } }
            function pump() {
                while (waiters.length) {
                    const result = compute();
                    if (!result) return;
                    const resolve = waiters.shift();
                    if (result.done) finish();
                    resolve(result);
                }
            }
            pumps.push(pump);
            const iterator = {
                next() { const result = compute(); if (result) { if (result.done) finish(); return Promise.resolve(result); } return new Promise(resolve => waiters.push(resolve)); },
                return() { finish(); return Promise.resolve({ value: undefined, done: true }); },
            };
            return { [Symbol.asyncIterator]() { readers++; return iterator; } };
        },
        flush() { if (ended && readers === 0) return Promise.resolve(); return new Promise(resolve => flushWaiters.push(resolve)); },
    };
}

function emptyAsyncIterable() {
    return { [Symbol.asyncIterator]() { return { next() { return Promise.resolve({ value: undefined, done: true }); } }; } };
}

function makeShellExecution(commandLine, cwd) {
    let currentCommandLine = commandLine;
    let dataStream;
    let isEnded = false;
    function ensureStream() { if (!dataStream) dataStream = makeExecutionDataStream(); return dataStream; }
    const value = {
        get commandLine() { return currentCommandLine; },
        get cwd() { return cwd; },
        read() {
            if (isEnded && !dataStream) return emptyAsyncIterable();
            return ensureStream().createIterable();
        },
    };
    return {
        value,
        emitData(data) { if (!isEnded) ensureStream().emitData(data); },
        endExecution(commandLineForEvent) { if (commandLineForEvent) currentCommandLine = commandLineForEvent; if (dataStream) dataStream.endExecution(); isEnded = true; },
        flush() { return dataStream ? dataStream.flush() : Promise.resolve(); },
    };
}

function makeShellIntegration(entry, supportsExecuteCommand) {
    const pendingExecutions = [];
    let currentExecution;
    let cwdUri;
    function fireEnd(execution, exitCode) {
        onDidEndTerminalShellExecution.fire({ terminal: entry.value, shellIntegration: value, execution: execution.value, exitCode });
    }
    const value = {
        get cwd() { return cwdUri; },
        get env() { return undefined; },
        // extHostTerminalShellIntegration.ts `executeCommand`: a line, or an executable plus args
        // (an argument with whitespace and no quotes is quoted). The call is sent to the parent and an
        // execution returned at once; the matching `$shellExecutionStart` adopts it.
        executeCommand(commandLineOrExecutable, args) {
            if (!supportsExecuteCommand) throw new Error('This terminal does not support the executeCommand API.');
            let commandLineValue = commandLineOrExecutable;
            if (args) {
                for (const arg of args) {
                    const wrapInQuotes = !/["'`]/.test(arg) && /\s/.test(arg);
                    commandLineValue += wrapInQuotes ? ' "' + arg + '"' : ' ' + arg;
                }
            }
            rpc('MainThreadTerminalShellIntegration', '$executeCommand', entry.instanceId, commandLineValue).catch(() => {});
            const commandLine = { value: commandLineValue, confidence: SHELL_CONFIDENCE_HIGH, isTrusted: true };
            const execution = makeShellExecution(commandLine, cwdUri);
            pendingExecutions.push(execution);
            return execution.value;
        },
    };
    return {
        value,
        setCwd(cwd) {
            const next = cwd === null || cwd === undefined ? undefined : Uri.file(cwd);
            const changed = cwdUri ? !next || cwdUri.toString() !== next.toString() : cwdUri !== next;
            if (changed) {
                cwdUri = next;
                onDidChangeTerminalShellIntegration.fire({ terminal: entry.value, shellIntegration: value });
            }
        },
        startShellExecution(commandLine, cwd) {
            if (currentExecution) {
                currentExecution.endExecution(undefined);
                const previous = currentExecution;
                currentExecution = undefined;
                previous.flush().then(() => fireEnd(previous, undefined));
            }
            let execution;
            if (commandLine.confidence === SHELL_CONFIDENCE_HIGH) {
                for (let i = 0; i < pendingExecutions.length; i++) {
                    if (pendingExecutions[i].value.commandLine.value === commandLine.value) {
                        execution = pendingExecutions[i];
                        pendingExecutions.splice(i, 1);
                        break;
                    }
                }
            } else {
                execution = pendingExecutions.shift();
            }
            if (!execution) execution = makeShellExecution(commandLine, cwd || cwdUri);
            currentExecution = execution;
            onDidStartTerminalShellExecution.fire({ terminal: entry.value, shellIntegration: value, execution: execution.value });
        },
        emitData(data) { if (currentExecution) currentExecution.emitData(data); },
        endShellExecution(commandLine, exitCode) {
            if (!currentExecution) return;
            currentExecution.endExecution(commandLine);
            const execution = currentExecution;
            currentExecution = undefined;
            execution.flush().then(() => fireEnd(execution, exitCode));
        },
    };
}

function shellIntegrationFor(entry, supportsExecuteCommand) {
    let integration = shellIntegrations.get(entry.instanceId);
    if (!integration) {
        integration = makeShellIntegration(entry, supportsExecuteCommand);
        shellIntegrations.set(entry.instanceId, integration);
        entry.shellIntegration = integration.value;
    }
    return integration;
}

onFeed('ExtHostTerminalShellIntegration', '$shellIntegrationChange', ([instanceId, supportsExecuteCommand]) => {
    const entry = entryForInstance(instanceId);
    if (!entry) return;
    const integration = shellIntegrationFor(entry, supportsExecuteCommand !== false);
    onDidChangeTerminalShellIntegration.fire({ terminal: entry.value, shellIntegration: integration.value });
});

onFeed('ExtHostTerminalShellIntegration', '$cwdChange', ([instanceId, cwd]) => {
    const entry = entryForInstance(instanceId);
    if (entry) shellIntegrationFor(entry, true).setCwd(cwd);
});

onFeed('ExtHostTerminalShellIntegration', '$shellExecutionStart', ([instanceId, supportsExecuteCommand, commandLineValue, confidence, isTrusted, cwd]) => {
    const entry = entryForInstance(instanceId);
    if (!entry) return;
    const integration = shellIntegrationFor(entry, supportsExecuteCommand !== false);
    integration.startShellExecution({ value: commandLineValue, confidence: confidence, isTrusted: isTrusted }, cwd === null || cwd === undefined ? undefined : Uri.file(cwd));
});

onFeed('ExtHostTerminalShellIntegration', '$shellExecutionData', ([instanceId, data]) => {
    const entry = entryForInstance(instanceId);
    if (entry) shellIntegrationFor(entry, true).emitData(data);
});

onFeed('ExtHostTerminalShellIntegration', '$shellExecutionEnd', ([instanceId, commandLineValue, confidence, isTrusted, exitCode]) => {
    const entry = entryForInstance(instanceId);
    if (entry) shellIntegrationFor(entry, true).endShellExecution({ value: commandLineValue, confidence: confidence, isTrusted: isTrusted }, exitCode === null || exitCode === undefined ? undefined : exitCode);
});

onFeed('ExtHostTerminalShellIntegration', '$closeTerminal', ([instanceId]) => {
    shellIntegrations.delete(instanceId);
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
    // Upstream hands out one `ExtHostDocumentData.document` object per open document, so two reads of
    // the same open document are `===`. Cache the api object on the store entry; a close/reopen makes
    // a new entry (and object), while a version bump keeps the entry and the object.
    if (data._apiDocument) return data._apiDocument;
    // The wire document uri is either the UriComponents DTO the parent renders (revived by
    // Uri.from) or, in the unit fixture, the plain string form the feed carried.
    const revivedUri = isUri(data.uri) ? data.uri : typeof data.uri === 'string' ? Uri.parse(data.uri) : Uri.from(data.uri);
    const apiDocument = {
        uri: revivedUri,
        // ExtHostDocumentData.document exposes these as live getters reading the store entry, so the
        // cached object always reports the current language, version, dirty and line count.
        get languageId() { return data.languageId; },
        get version() { return data.version; },
        get isDirty() { return !!data.isDirty; },
        get isClosed() { return false; },
        get isUntitled() { return revivedUri.scheme === 'untitled'; },
        get eol() { return data.eol === '\r\n' ? EndOfLine.CRLF : EndOfLine.LF; },
        get encoding() { return data.encoding || 'utf8'; },
        get fileName() { return revivedUri.fsPath; },
        get lineCount() { return data.lines.length; },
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
        // extHostDocumentData.ts `_validatePosition`/`_validateRange`: an out-of-bounds position is clamped
        // into the document (the caller keeps the original object when nothing moved), a range clamped at both
        // ends and ordered. Used by `TextEditorEdit` before an edit crosses.
        validatePosition(position) {
            if (Position.isPosition(position)) {
                if (data.lines.length === 0) return position.with(0, 0);
                let line = position.line;
                let character = position.character;
                if (line < 0) return new Position(0, 0);
                if (line >= data.lines.length) {
                    const last = data.lines.length - 1;
                    return new Position(last, data.lines[last].length);
                }
                const maxCharacter = data.lines[line].length;
                if (character < 0) return new Position(line, 0);
                if (character > maxCharacter) return new Position(line, maxCharacter);
                return position;
            }
            return position;
        },
        validateRange(range) {
            if (!Range.isRange(range)) throw new Error('Invalid argument');
            const start = this.validatePosition(range.start);
            const end = this.validatePosition(range.end);
            if (start === range.start && end === range.end) return range;
            return new Range(start.line, start.character, end.line, end.character);
        },
        getWordRangeAtPosition(position, regex) {
            let re = regex || /[a-zA-Z0-9_]+/g;
            // extHostDocumentData.ts `getWordRangeAtPosition`: the scan needs a global regex — without
            // the flag `re.exec` returns the same match forever, and a regex that can match the empty
            // string would loop too, so both are handled before the scan.
            if (!re.global) re = new RegExp(re.source, re.flags + 'g');
            if (new RegExp(re.source, re.flags.replace(/g/g, '')).test('')) return undefined;
            re.lastIndex = 0;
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
            // extHostDocumentData.ts `save` -> `MainThreadDocuments.$trySaveDocument`; an untitled
            // document saves to its path through the workbench's save dialog, the reply the result.
            return rpc('MainThreadDocuments', '$trySaveDocument', uriComponents(revivedUri)).then(ok => !!ok);
        },
    };
    data._apiDocument = apiDocument;
    return apiDocument;
}

// extHostDocuments.ts `ensureDocumentData`: an already-open document resolves from the store; otherwise
// `$tryOpenDocument` opens the model and the reply's canonical uri names the document the parent added.
function ensureDocumentData(uri, options) {
    const cached = makeTextDocument(uriKeyOf(uri));
    if (cached && (!options || !options.encoding || cached.encoding === options.encoding)) return Promise.resolve(cached);
    return rpc('MainThreadDocuments', '$tryOpenDocument', uriComponents(uri), options || {}).then(uriData => waitForDocument(uriKeyOf(Uri.revive(uriData))));
}

// `$tryOpenDocument` resolves with the canonical uri, but the delta that carries the document's content
// is a separate message `host_sync` sends: wait for the `addedDocuments` delta when the store is still empty.
function waitForDocument(key) {
    const doc = makeTextDocument(key);
    if (doc) return Promise.resolve(doc);
    return new Promise(resolve => {
        const subscription = documentAdded.event(addedKey => {
            if (addedKey !== key) return;
            const added = makeTextDocument(key);
            if (!added) return;
            subscription.dispose();
            resolve(added);
        });
    });
}

// `$tryShowTextDocument` resolves with the editor's id, but the delta that carries the editor object
// is a separate message `host_sync` sends: fall back to the `addedEditors` delta when the editor the
// id names is not in the store yet.
function waitForEditor(id) {
    const editor = makeTextEditor(id);
    if (editor) return Promise.resolve(editor);
    return new Promise(resolve => {
        const subscription = editorAdded.event(addedId => {
            if (addedId !== id) return;
            const added = makeTextEditor(id);
            if (!added) return;
            subscription.dispose();
            resolve(added);
        });
    });
}

// extHostTextEditor.ts `ExtHostTextEditorOptions`: the API `TextEditorOptions` is a stable object of
// accessor properties backed by the editor's resolved configuration; setting one validates the value
// and, when it changed, pushes a bulk update to `MainThreadTextEditors.$trySetOptions`.
function validateTabSize(value) {
    if (value === 'auto') return 'auto';
    if (typeof value === 'number') { const r = Math.floor(value); return r > 0 ? r : null; }
    if (typeof value === 'string') { const r = parseInt(value, 10); return isNaN(r) ? null : (r > 0 ? r : null); }
    return null;
}

function validateIndentSize(value) {
    if (value === 'tabSize') return 'tabSize';
    if (typeof value === 'number') { const r = Math.floor(value); return r > 0 ? r : null; }
    if (typeof value === 'string') { const r = parseInt(value, 10); return isNaN(r) ? null : (r > 0 ? r : null); }
    return null;
}

function validateInsertSpaces(value) {
    if (value === 'auto') return 'auto';
    return value === 'false' ? false : Boolean(value);
}

function setEditorOption(id, ed, key, raw) {
    let value;
    if (key === 'tabSize') { value = validateTabSize(raw); if (value === null) return; }
    else if (key === 'indentSize') { value = validateIndentSize(raw); if (value === null) return; }
    else if (key === 'insertSpaces') { value = validateInsertSpaces(raw); }
    else { value = raw; }
    const current = ed.options || {};
    if (typeof value !== 'string' && current[key] === value) return;
    if (ed.options) ed.options[key] = value;
    rpc('MainThreadTextEditors', '$trySetOptions', id, { [key]: value }).catch(() => {});
}

function assignEditorOptions(id, ed, next) {
    if (!next || typeof next !== 'object') return;
    const current = ed.options || {};
    const update = {};
    if (typeof next.tabSize !== 'undefined') {
        const tabSize = validateTabSize(next.tabSize);
        if (tabSize === 'auto') update.tabSize = 'auto';
        else if (typeof tabSize === 'number' && current.tabSize !== tabSize) update.tabSize = tabSize;
    }
    if (typeof next.indentSize !== 'undefined') {
        const indentSize = validateIndentSize(next.indentSize);
        if (indentSize === 'tabSize') update.indentSize = 'tabSize';
        else if (typeof indentSize === 'number' && current.indentSize !== indentSize) update.indentSize = indentSize;
    }
    if (typeof next.insertSpaces !== 'undefined') {
        const insertSpaces = validateInsertSpaces(next.insertSpaces);
        if (insertSpaces === 'auto') update.insertSpaces = 'auto';
        else if (current.insertSpaces !== insertSpaces) update.insertSpaces = insertSpaces;
    }
    if (typeof next.cursorStyle !== 'undefined' && current.cursorStyle !== next.cursorStyle) update.cursorStyle = next.cursorStyle;
    if (typeof next.lineNumbers !== 'undefined' && current.lineNumbers !== next.lineNumbers) update.lineNumbers = next.lineNumbers;
    if (Object.keys(update).length === 0) return;
    if (ed.options) Object.assign(ed.options, update);
    rpc('MainThreadTextEditors', '$trySetOptions', id, update).catch(() => {});
}

// The stable `editor.options` view: getters read the live configuration, setters validate and push.
function editorOptionsView(id, ed) {
    if (!ed.optionsView) {
        const view = {};
        const define = (key, setter) => Object.defineProperty(view, key, {
            enumerable: true,
            get() { return (ed.options || {})[key]; },
            set(raw) { setter(raw); },
        });
        define('tabSize', v => setEditorOption(id, ed, 'tabSize', v));
        define('indentSize', v => setEditorOption(id, ed, 'indentSize', v));
        define('insertSpaces', v => setEditorOption(id, ed, 'insertSpaces', v));
        define('cursorStyle', v => setEditorOption(id, ed, 'cursorStyle', v));
        define('lineNumbers', v => setEditorOption(id, ed, 'lineNumbers', v));
        ed.optionsView = view;
    }
    return ed.optionsView;
}

function makeTextEditor(id) {
    const ed = state.editors.get(id);
    if (!ed) { state.editorWrappers.delete(id); return undefined; }
    // Upstream keeps one `ExtHostTextEditor` per id, so `showTextDocument` and the
    // `activeTextEditor`/`visibleTextEditors` getters hand back the same object instance.
    const cached = state.editorWrappers.get(id);
    if (cached) return cached;
    const doc = makeTextDocument(ed.documentKey);
    if (!doc) return undefined;
    const editor = {
        document: doc,
        // extHostTextEditor.ts exposes the selection, options and visible ranges as live getters over
        // the model `_acceptEditorPropertiesChanged` mutates, so an editor object handed out before
        // the parent's selection/options delta still reports them once it lands.
        get selection() { return ed.selections.length ? selectionFromWire(ed.selections[0]) : new Selection(0, 0, 0, 0); },
        set selection(value) {
            // extHostTextEditor.ts `set selection`: reject a non-Selection, store it and push the
            // selections to `$trySetSelections`.
            if (!(value instanceof Selection)) throw new Error('selection must be a Selection');
            ed.selections = [wireSelection(value)];
            rpc('MainThreadTextEditors', '$trySetSelections', id, ed.selections).catch(() => {});
        },
        get selections() { return ed.selections.map(selectionFromWire); },
        set selections(value) {
            if (!Array.isArray(value) || value.some(s => !(s instanceof Selection))) throw new Error('selections must be an array of Selection');
            if (value.length === 0) value = [new Selection(0, 0, 0, 0)];
            ed.selections = value.map(wireSelection);
            rpc('MainThreadTextEditors', '$trySetSelections', id, ed.selections).catch(() => {});
        },
        get options() { return editorOptionsView(id, ed); },
        set options(value) { assignEditorOptions(id, ed, value); },
        // extHostTextEditor.ts stores the parent's `EditorGroupColumn` (0-based) and exposes it as an API
        // `ViewColumn` (1-based): `TypeConverters.ViewColumn.to`, so One is 1, never the group index.
        get viewColumn() { return typeof ed.viewColumn === 'number' ? ed.viewColumn + 1 : undefined; },
        // `VisibleRanges` are the parent's 1-based `IRange`s; each revives through `rangeFromDto`, so
        // the extension sees the real lines instead of the zero-width range the well-formed check left.
        get visibleRanges() { return ed.visibleRanges.map(r => rangeFromDto(r)); },
        edit(callback, options) {
            // extHostTextEditor.ts `edit`: the callback fills a `TextEditorEdit` for this editor's document,
            // then `_applyEdit` sends the collected edits to `MainThreadTextEditors.$tryApplyEdits`. Overlapping
            // ranges are rejected before the edit crosses, as upstream.
            if (ed.disposed) return Promise.reject(new Error('TextEditor#edit not possible on closed editors'));
            const opts = Object.assign({ undoStopBefore: true, undoStopAfter: true }, options || {});
            const edit = new TextEditorEdit(doc, opts);
            callback(edit);
            const editData = edit.finalize();
            if (editData.edits.length === 0 && !editData.setEndOfLine) return Promise.resolve(true);
            const ranges = editData.edits.map(e => e.range);
            ranges.sort((a, b) => a.end.isEqual(b.end) ? a.start.compareTo(b.start) : a.end.compareTo(b.end));
            for (let i = 0, count = ranges.length - 1; i < count; i++) {
                if (ranges[i + 1].start.isBefore(ranges[i].end)) {
                    return Promise.reject(new Error('Overlapping ranges are not allowed!'));
                }
            }
            const edits = editData.edits.map(e => ({ range: wireRange(e.range), text: e.text, forceMoveMarkers: e.forceMoveMarkers }));
            // The setter validated an API `EndOfLine` (LF:1, CRLF:2); the parent's `push_eol` takes the wire
            // `EndOfLineSequence` (LF:0, CRLF:1), like `workspaceEditDto`.
            const setEndOfLine = typeof editData.setEndOfLine === 'number' ? (editData.setEndOfLine === EndOfLine.CRLF ? 1 : 0) : editData.setEndOfLine;
            const options2 = { setEndOfLine, undoStopBefore: editData.undoStopBefore, undoStopAfter: editData.undoStopAfter };
            return rpc('MainThreadTextEditors', '$tryApplyEdits', id, editData.documentVersionId, edits, options2).then(r => !!r);
        },
        // extHostTextEditor.ts insertSnippet: the parent replaces the snippet placeholders in the
        // given ranges (the editor's selections when `where` is absent). `snippet.value` is the
        // SnippetString body; the ranges cross as 1-based wire ranges.
        insertSnippet(snippet, where, options) {
            if (ed.disposed) return Promise.reject(new Error('TextEditor#insertSnippet not possible on closed editors'));
            const value = snippet && typeof snippet.value === 'string' ? snippet.value : String(snippet);
            let ranges;
            if (!where || (Array.isArray(where) && where.length === 0)) {
                ranges = this.selections.map(wireRange);
            } else if (Array.isArray(where)) {
                ranges = where.map(wireRange);
            } else {
                ranges = [wireRange(where)];
            }
            const opts = Object.assign({ undoStopBefore: true, undoStopAfter: true }, options || {});
            return rpc('MainThreadTextEditors', '$tryInsertSnippet', id, doc.version, value, ranges, opts).then(r => !!r);
        },
    };
    state.editorWrappers.set(id, editor);
    return editor;
}

// A vscode `Position` (caret) or `Range`/`Selection` (start/end) as the parent's wire range: 1-based
// line/column, the shape `host_requests::range` reads.
function wireRange(where) {
    const position = where && where.start ? where.start : where;
    const end = where && where.end ? where.end : position;
    return {
        startLineNumber: position.line + 1,
        startColumn: position.character + 1,
        endLineNumber: end.line + 1,
        endColumn: end.character + 1,
    };
}

// extHostTypeConverters.Selection.to: a `Selection` (0-based) as a wire `ISelection` (1-based), the shape
// `MainThreadTextEditors.$trySetSelections` reads (`selectionStartLineNumber`/`positionLineNumber`).
function wireSelection(selection) {
    const anchor = selection.anchor || selection.start;
    const active = selection.active || selection.end;
    return {
        selectionStartLineNumber: anchor.line + 1,
        selectionStartColumn: anchor.character + 1,
        positionLineNumber: active.line + 1,
        positionColumn: active.character + 1,
    };
}

// extHostTypeConverters.Selection.to: a wire `ISelection` (1-based) as a 0-based `Selection`.
function selectionFromWire(selection) {
    if (Selection.isSelection(selection)) return selection;
    if (!selection) return new Selection(0, 0, 0, 0);
    return new Selection(
        (selection.selectionStartLineNumber || 1) - 1,
        (selection.selectionStartColumn || 1) - 1,
        (selection.positionLineNumber || 1) - 1,
        (selection.positionColumn || 1) - 1
    );
}

// extHostTypeConverters.ViewColumn.from: a `ViewColumn` (or column number) as the parent's
// `EditorGroupColumn` (-1 active, -2 side, else zero-based index).
function viewColumnFrom(column) {
    if (typeof column === 'number' && column >= 1) return column - 1;
    if (column === -2) return -2;
    return -1;
}

// extHostTypeConverters.ViewColumn.to: the parent's `EditorGroupColumn` (0-based) as an API `ViewColumn`.
function viewColumnTo(position) {
    if (typeof position === 'number' && position >= 0) return position + 1;
    throw new Error("invalid 'EditorGroupColumn'");
}

// configurationModels.ts `ConfigurationModel.merge`: a deep merge of `contents`. The host's model
// keeps `contents` nested (`ConfigurationModel.to_json`), and the `[lang]` override blocks live as
// literal keys in it, so the API's `lookUp` reaches them directly.
function deepMergeConfiguration(target, source) {
    if (!source || typeof source !== 'object') return target;
    for (const key of Object.keys(source)) {
        const value = source[key];
        if (value && typeof value === 'object' && !Array.isArray(value) && target[key] && typeof target[key] === 'object' && !Array.isArray(target[key])) {
            deepMergeConfiguration(target[key], value);
        } else {
            target[key] = value && typeof value === 'object' ? deepMergeConfiguration(Array.isArray(value) ? [] : {}, value) : value;
        }
    }
    return target;
}

// extHostConfiguration.ts `Configuration.getValue(undefined)`: the resolved configuration tree, the
// merge of every layer `IConfigurationData` carries in resolution order (defaults, policy,
// application, userLocal, userRemote, workspace, folder, layout).
function mergedConfiguration() {
    const data = state.configuration || {};
    const tree = {};
    const layer = (model) => { if (model && typeof model === 'object') deepMergeConfiguration(tree, model.contents || {}); };
    layer(data.defaults);
    layer(data.policy);
    layer(data.application);
    layer(data.userLocal);
    layer(data.userRemote);
    layer(data.workspace);
    for (const entry of data.folders || []) layer(entry && entry[1]);
    layer(data.layout);
    return tree;
}

// extHostConfiguration.ts `lookUp`: a dotted key navigated through the tree.
function lookUpConfiguration(tree, key) {
    if (!key) return undefined;
    const parts = key.split('.');
    let node = tree;
    for (let i = 0; node && i < parts.length; i++) node = node[parts[i]];
    return node;
}

// extHostApiCommands.ts `vscode.open`/`vscode.diff`: the `columnOrOptions` argument becomes the
// `[EditorGroupColumn, ITextEditorOptions]` pair `_workbench.open`/`_workbench.diff` take, through
// `ViewColumn.from` (the facade's viewColumnFrom) and `TextEditorOpenOptions.from`. `allowNumber` is
// true for `vscode.open` (a bare column number) and false for `vscode.diff` (an options object only).
function apiOpenColumnAndOptions(columnOrOptions, allowNumber) {
    if (columnOrOptions === undefined || columnOrOptions === null) return undefined;
    if (typeof columnOrOptions === 'number') {
        return allowNumber ? [viewColumnFrom(columnOrOptions), undefined] : undefined;
    }
    const options = {
        pinned: typeof columnOrOptions.preview === 'boolean' ? !columnOrOptions.preview : undefined,
        inactive: columnOrOptions.background,
        preserveFocus: columnOrOptions.preserveFocus,
        selection: columnOrOptions.selection && typeof columnOrOptions.selection === 'object' ? wireRange(columnOrOptions.selection) : undefined,
        override: typeof columnOrOptions.override === 'boolean' ? 'default' : undefined,
    };
    return [viewColumnFrom(columnOrOptions.viewColumn), options];
}

// extHostApiCommands.ts `ApiCommandResult.Void`: `vscode.open`/`vscode.diff` resolve `undefined`; the
// workbench's `null` reply (JSON's encoding of undefined) folds back to it.
function voidResult(value) {
    return value === null ? undefined : value;
}

// extHostTypes.ts `TextEditorSelectionChangeKind`: Keyboard 1, Mouse 2, Command 3, with
// `fromValue` mapping the parent's `TextEditorSelectionSource` strings.
const TextEditorSelectionChangeKind = { Keyboard: 1, Mouse: 2, Command: 3 };
function selectionChangeKindFromValue(source) {
    switch (source) {
        case 'keyboard': return TextEditorSelectionChangeKind.Keyboard;
        case 'mouse': return TextEditorSelectionChangeKind.Mouse;
        case 'api':
        case 'code.navigation':
        case 'code.jump':
            return TextEditorSelectionChangeKind.Command;
    }
    return undefined;
}

// ---------------------------------------------------------------------------------------------
// Quick input (MainThreadQuickOpen): `window.createQuickPick`/`createInputBox`, upstream
// extHostQuickOpen.ts's `ExtHostQuickPick`/`ExtHostInputBox`. A session sends `$createOrUpdate`
// with the pending properties (upstream batches while visible) and receives the parent's events
// through the `ExtHostQuickOpen` feed (`$onDidAccept`, `$onDidChangeValue`, `$onDidHide`, …).
// ---------------------------------------------------------------------------------------------

const quickInputSessions = new Map();
let nextQuickInputId = 1;

// A `vscode.Uri` as the main thread's `uri_parts`/`main_thread_files::uri` read it: the serialized
// `UriComponents` object (`{$mid, scheme, authority, path, query, fragment}`), never a string.
function uriComponents(uri) {
    const u = Uri.revive(uri);
    return { $mid: 1, scheme: u.scheme, authority: u.authority, path: u.path, query: u.query, fragment: u.fragment };
}

// extHostWorkspace.ts `toEncodeDecodeParameters`: an optional `uri` (as its `UriComponents`) and an optional
// `encoding` string as `{ encoding }`; both `undefined` when absent.
function encodeDecodeParameters(args) {
    const uri = isUri(args && args.uri) ? uriComponents(args.uri) : undefined;
    const encoding = args && typeof args.encoding === 'string' ? args.encoding : undefined;
    return [uri, encoding ? { encoding } : undefined];
}

// extHostTypeConverters.WorkspaceEdit.from: a façade `WorkspaceEdit`'s entries as an `IWorkspaceEditDto`. A
// text edit (replace/insert) carries the resource, the wire range, the text and the document's version at
// conversion; a resource edit (delete/createFile/renameFile/deleteFile) carries `oldResource`/`newResource`
// and the entry's options. Both `applyEdit` and a will-participant's reply use it.
function workspaceEditDto(edit) {
    const versionFor = uri => {
        const doc = state.documents.get(uriKeyOf(Uri.revive(uri)));
        return doc && typeof doc.version === 'number' ? doc.version : undefined;
    };
    const edits = edit.entries().map(([op, first, second, third]) => {
        if (op === 'delete') return { oldResource: uriComponents(first) };
        if (op === 'createFile') return { newResource: uriComponents(first), options: createFileOptionsDto(second) };
        if (op === 'renameFile') return { oldResource: uriComponents(first), newResource: uriComponents(second), options: third || {} };
        if (op === 'deleteFile') return { oldResource: uriComponents(first), options: second || {} };
        if (op === 'text') {
            const source = second;
            const textEdit = { range: wireRange(source.range), text: source.text };
            if (typeof source.eol === 'number') textEdit.eol = source.eol;
            if (source.insertAsSnippet) textEdit.insertAsSnippet = true;
            if (typeof source.keepWhitespace === 'boolean') textEdit.keepWhitespace = source.keepWhitespace;
            return { resource: uriComponents(first), textEdit, versionId: versionFor(first) };
        }
        return { resource: uriComponents(first), textEdit: { range: wireRange(second), text: third }, versionId: versionFor(first) };
    });
    return { edits };
}

// extHostBulkEdits `WorkspaceEdit.createFile` options: a `Uint8Array` `contents` becomes the wire
// `{ type: 'base64', value }` the main thread decodes; every other option passes through unchanged.
function createFileOptionsDto(options) {
    const opts = options || {};
    const out = {};
    for (const key of Object.keys(opts)) out[key] = opts[key];
    if (opts.contents !== undefined && opts.contents !== null) out.contents = { type: 'base64', value: fsBase64(fsToBuffer(opts.contents)) };
    else delete out.contents;
    return out;
}

// `IconPath.from`: a ThemeIcon keeps its id, a string/Uri becomes one file, a `{ light, dark }`
// pair stays a pair. The parent's `icon_file` reads the Uri DTO's scheme/path.
function iconPathDto(iconPath) {
    if (!iconPath) return undefined;
    if (typeof iconPath === 'string') { const d = uriComponents(Uri.file(iconPath)); return { light: d, dark: d }; }
    if (iconPath instanceof ThemeIcon || (typeof iconPath.id === 'string' && !isUri(iconPath))) return { id: iconPath.id };
    if (isUri(iconPath)) { const d = uriComponents(iconPath); return { light: d, dark: d }; }
    if (iconPath.light && iconPath.dark) return { light: uriComponents(iconPath.light), dark: uriComponents(iconPath.dark) };
    return undefined;
}

function quickInputButtonDto(button, handle) {
    return {
        iconPathDto: iconPathDto(button.iconPath),
        tooltip: button.tooltip,
        handle: handle,
        location: typeof button.location === 'number' ? button.location : undefined,
        toggle: button.toggle && typeof button.toggle.checked === 'boolean' ? { checked: button.toggle.checked } : undefined,
    };
}

function quickPickItemDto(item, handle) {
    if (item.kind === QuickPickItemKind.Separator) return { type: 'separator', label: item.label };
    return {
        handle: handle,
        label: item.label,
        iconPathDto: iconPathDto(item.iconPath),
        description: item.description,
        detail: item.detail,
        picked: item.picked,
        alwaysShow: item.alwaysShow,
        resourceUri: item.resourceUri ? uriComponents(item.resourceUri) : undefined,
        buttons: Array.isArray(item.buttons) ? item.buttons.map((button, i) => quickInputButtonDto(button, i)) : undefined,
    };
}

// The shared `QuickInput` body (upstream `ExtHostQuickInput`); `kind` picks the transfer `type`.
function makeQuickInput(kind) {
    const id = nextQuickInputId++;
    const pending = { id: id, type: kind };
    const handlesToButtons = new Map();
    const onDidAccept = new EventEmitter();
    const onDidChangeValue = new EventEmitter();
    const onDidTriggerButton = new EventEmitter();
    const onDidHide = new EventEmitter();
    const onDidDispose = new EventEmitter();
    let updateTimer = null;
    let visible = false;
    let expectingHide = false;
    let disposed = false;

    function dispatch() {
        const params = Object.assign({}, pending);
        for (const key of Object.keys(pending)) if (key !== 'id') delete pending[key];
        globalThis.__rscodeRpc('MainThreadQuickOpen', '$createOrUpdate', params).catch(() => {});
    }
    function update(properties) {
        if (disposed) return;
        for (const key of Object.keys(properties)) pending[key] = properties[key] === undefined ? null : properties[key];
        if ('visible' in properties) {
            if (updateTimer) { clearTimeout(updateTimer); updateTimer = null; }
            dispatch();
        } else if (visible && !updateTimer) {
            updateTimer = setTimeout(() => { updateTimer = null; dispatch(); }, 0);
        }
    }

    const session = {
        onDidAccept: onDidAccept.event,
        onDidChangeValue: onDidChangeValue.event,
        onDidTriggerButton: onDidTriggerButton.event,
        onDidHide: onDidHide.event,
        onDidDispose: onDidDispose.event,
        show() { visible = true; expectingHide = true; update({ visible: true }); },
        hide() { visible = false; update({ visible: false }); },
        dispose() {
            if (disposed) return;
            disposed = true;
            fireDidHide();
            if (updateTimer) { clearTimeout(updateTimer); updateTimer = null; }
            onDidDispose.fire();
            onDidDispose.dispose();
            globalThis.__rscodeRpc('MainThreadQuickOpen', '$dispose', id).catch(() => {});
            quickInputSessions.delete(id);
        },
        _id: id,
        _fireDidAccept() { onDidAccept.fire(); },
        _fireDidChangeValue(value) { value_ = value; onDidChangeValue.fire(value); },
        _fireDidHide() { fireDidHide(); },
        _fireDidTriggerButton(handle, checked) {
            const button = handlesToButtons.get(handle);
            if (button) {
                if (checked !== undefined && button.toggle) button.toggle.checked = checked;
                onDidTriggerButton.fire(button);
            }
        },
        _update: update,
    };

    function fireDidHide() {
        if (expectingHide) {
            expectingHide = visible;
            onDidHide.fire();
        }
    }

    // The value is the only shared field with a backing store (the parent echoes it back).
    let value_ = '';
    Object.defineProperties(session, {
        title: { get: () => session._title, set: (v) => { session._title = v; update({ title: v }); }, enumerable: true },
        step: { get: () => session._step, set: (v) => { session._step = v; update({ step: v }); }, enumerable: true },
        totalSteps: { get: () => session._totalSteps, set: (v) => { session._totalSteps = v; update({ totalSteps: v }); }, enumerable: true },
        enabled: { get: () => session._enabled !== false, set: (v) => { session._enabled = v; update({ enabled: v }); }, enumerable: true },
        busy: { get: () => !!session._busy, set: (v) => { session._busy = v; update({ busy: v }); }, enumerable: true },
        ignoreFocusOut: { get: () => session._ignoreFocusOut !== false, set: (v) => { session._ignoreFocusOut = v; update({ ignoreFocusOut: v }); }, enumerable: true },
        value: { get: () => value_, set: (v) => { value_ = v; update({ value: v }); }, enumerable: true },
        valueSelection: { get: () => session._valueSelection, set: (v) => { session._valueSelection = v; update({ valueSelection: v }); }, enumerable: true },
        placeholder: { get: () => session._placeholder, set: (v) => { session._placeholder = v; update({ placeholder: v }); }, enumerable: true },
        prompt: { get: () => session._prompt, set: (v) => { session._prompt = v; update({ prompt: v }); }, enumerable: true },
        buttons: {
            get: () => session._buttons || [],
            set: (buttons) => {
                session._buttons = buttons.slice();
                handlesToButtons.clear();
                buttons.forEach((button, i) => handlesToButtons.set(button === QuickInputButtons.Back ? -1 : i, button));
                update({ buttons: buttons.map((button, i) => quickInputButtonDto(button, button === QuickInputButtons.Back ? -1 : i)) });
            },
            enumerable: true,
        },
    });
    return session;
}

function makeQuickPick() {
    const session = makeQuickInput('quickPick');
    const handlesToItems = new Map();
    const itemsToHandles = new Map();
    const onDidChangeActive = new EventEmitter();
    const onDidChangeSelection = new EventEmitter();
    const onDidTriggerItemButton = new EventEmitter();
    session.onDidChangeActive = onDidChangeActive.event;
    session.onDidChangeSelection = onDidChangeSelection.event;
    session.onDidTriggerItemButton = onDidTriggerItemButton.event;
    Object.defineProperties(session, {
        items: {
            get: () => session._items || [],
            set: (items) => {
                session._items = items.slice();
                handlesToItems.clear();
                itemsToHandles.clear();
                items.forEach((item, i) => { handlesToItems.set(i, item); itemsToHandles.set(item, i); });
                session._update({ items: items.map((item, i) => quickPickItemDto(item, i)) });
            },
            enumerable: true,
        },
        canSelectMany: { get: () => !!session._canSelectMany, set: (v) => { session._canSelectMany = v; session._update({ canSelectMany: v }); }, enumerable: true },
        matchOnDescription: { get: () => session._matchOnDescription !== false, set: (v) => { session._matchOnDescription = v; session._update({ matchOnDescription: v }); }, enumerable: true },
        matchOnDetail: { get: () => session._matchOnDetail !== false, set: (v) => { session._matchOnDetail = v; session._update({ matchOnDetail: v }); }, enumerable: true },
        sortByLabel: { get: () => session._sortByLabel !== false, set: (v) => { session._sortByLabel = v; session._update({ sortByLabel: v }); }, enumerable: true },
        keepScrollPosition: { get: () => !!session._keepScrollPosition, set: (v) => { session._keepScrollPosition = v; session._update({ keepScrollPosition: v }); }, enumerable: true },
        activeItems: {
            get: () => session._activeItems || [],
            set: (items) => {
                session._activeItems = items.filter(item => itemsToHandles.has(item));
                session._update({ activeItems: session._activeItems.map(item => itemsToHandles.get(item)) });
            },
            enumerable: true,
        },
        selectedItems: {
            get: () => session._selectedItems || [],
            set: (items) => {
                session._selectedItems = items.filter(item => itemsToHandles.has(item));
                session._update({ selectedItems: session._selectedItems.map(item => itemsToHandles.get(item)) });
            },
            enumerable: true,
        },
    });
    session._fireDidChangeActive = (handles) => {
        const items = handles.map(handle => handlesToItems.get(handle)).filter(Boolean);
        session._activeItems = items;
        onDidChangeActive.fire(items);
    };
    session._fireDidChangeSelection = (handles) => {
        const items = handles.map(handle => handlesToItems.get(handle)).filter(Boolean);
        session._selectedItems = items;
        onDidChangeSelection.fire(items);
    };
    session._fireDidTriggerItemButton = (itemHandle, buttonHandle, checked) => {
        const item = handlesToItems.get(itemHandle);
        if (!item || !item.buttons || !item.buttons.length) return;
        const button = item.buttons[buttonHandle];
        if (button) {
            if (checked !== undefined && button.toggle) button.toggle.checked = checked;
            onDidTriggerItemButton.fire({ button: button, item: item });
        }
    };
    return session;
}

function makeInputBox() {
    const session = makeQuickInput('inputBox');
    Object.defineProperties(session, {
        password: { get: () => !!session._password, set: (v) => { session._password = v; session._update({ password: v }); }, enumerable: true },
        validationMessage: {
            get: () => session._validationMessage,
            set: (validationMessage) => {
                session._validationMessage = validationMessage;
                if (!validationMessage) session._update({ validationMessage: undefined, severity: 0 });
                else if (typeof validationMessage === 'string') session._update({ validationMessage: validationMessage, severity: 0 });
                else session._update({ validationMessage: validationMessage.message, severity: validationMessage.severity || 0 });
            },
            enumerable: true,
        },
    });
    return session;
}

// The parent's QuickOpen events land here, keyed by session id (upstream `ExtHostQuickOpen.$on*`).
onFeed('ExtHostQuickOpen', '$onDidChangeActive', ([id, handles]) => { const s = quickInputSessions.get(id); if (s && s._fireDidChangeActive) s._fireDidChangeActive(handles || []); });
onFeed('ExtHostQuickOpen', '$onDidChangeSelection', ([id, handles]) => { const s = quickInputSessions.get(id); if (s && s._fireDidChangeSelection) s._fireDidChangeSelection(handles || []); });
onFeed('ExtHostQuickOpen', '$onDidAccept', ([id]) => { const s = quickInputSessions.get(id); if (s) s._fireDidAccept(); });
onFeed('ExtHostQuickOpen', '$onDidChangeValue', ([id, value]) => { const s = quickInputSessions.get(id); if (s) s._fireDidChangeValue(value); });
onFeed('ExtHostQuickOpen', '$onDidHide', ([id]) => { const s = quickInputSessions.get(id); if (s) s._fireDidHide(); });
onFeed('ExtHostQuickOpen', '$onDidTriggerButton', ([id, handle, checked]) => { const s = quickInputSessions.get(id); if (s) s._fireDidTriggerButton(handle, checked); });
onFeed('ExtHostQuickOpen', '$onDidTriggerItemButton', ([id, itemHandle, buttonHandle, checked]) => { const s = quickInputSessions.get(id); if (s && s._fireDidTriggerItemButton) s._fireDidTriggerItemButton(itemHandle, buttonHandle, checked); });

function createQuickPick() {
    const session = makeQuickPick();
    quickInputSessions.set(session._id, session);
    return session;
}

function createInputBox() {
    const session = makeInputBox();
    quickInputSessions.set(session._id, session);
    return session;
}

// The marker a token-cancelled (or widget-closed) pick/input resolves with, and the promise that
// resolves it once `token` fires. An absent token yields a promise that never settles, so it can
// join a `Promise.race` without effect.
function tokenCancellation(token, marker) {
    return new Promise(resolve => {
        if (!token) return;
        if (token.isCancellationRequested) {
            resolve(marker);
            return;
        }
        if (typeof token.onCancellationRequested === 'function') {
            token.onCancellationRequested(() => resolve(marker));
        }
    });
}

// `window.showQuickPick` (upstream `ExtHostQuickOpenImpl.showQuickPick`): `$show` opens the picker
// (its reply is the picked handle, or the handles when `canPickMany`), `$setItems` brings the items
// once the promise settles, and the parent's `$onItemSelected` feed drives `onDidSelectItem`. A
// `CancellationToken` cancels the pick: upstream passes it to `$show`, whose reply comes back
// `undefined`; the port races the token in the facade instead, so the promise resolves `undefined`
// whether the token fires before the items arrive or after they are shown.
let nextQuickPickInstance = 0;
let quickPickOnDidSelectItem = null;

function showQuickPickImpl(itemsOrItemsPromise, options, token) {
    options = options || {};
    // Cancelled before the picker opens: upstream's `$show` would reply `undefined` immediately; the
    // port skips the round trip so no picker is ever shown.
    if (token && token.isCancellationRequested) return Promise.resolve(undefined);
    const instance = ++nextQuickPickInstance;
    quickPickOnDidSelectItem = null;
    const closed = {};
    const cancelled = tokenCancellation(token, closed);
    const widget = rpc('MainThreadQuickOpen', '$show', instance, {
        title: options.title,
        placeHolder: options.placeHolder,
        prompt: options.prompt,
        matchOnDescription: options.matchOnDescription,
        matchOnDetail: options.matchOnDetail,
        ignoreFocusLost: options.ignoreFocusOut,
        canPickMany: options.canPickMany,
    });
    const itemsPromise = Promise.resolve(itemsOrItemsPromise);
    const widgetClosedPromise = widget.then(() => closed);
    return Promise.race([widgetClosedPromise, itemsPromise, cancelled]).then(result => {
        if (result === closed) return undefined;
        return itemsPromise.then(items => {
            const pickItems = items.map((item, handle) => {
                if (typeof item === 'string') return { label: item, handle: handle };
                if (item.kind === QuickPickItemKind.Separator) return { type: 'separator', label: item.label };
                return {
                    label: item.label,
                    iconPathDto: iconPathDto(item.iconPath),
                    description: item.description,
                    detail: item.detail,
                    picked: item.picked,
                    alwaysShow: item.alwaysShow,
                    resourceUri: item.resourceUri ? uriComponents(item.resourceUri) : undefined,
                    handle: handle,
                };
            });
            if (typeof options.onDidSelectItem === 'function') {
                quickPickOnDidSelectItem = (handle) => options.onDidSelectItem(items[handle]);
            }
            rpc('MainThreadQuickOpen', '$setItems', instance, pickItems).catch(() => {});
            return Promise.race([widget, cancelled]).then(handle => {
                if (handle === closed) return undefined;
                if (typeof handle === 'number') return items[handle];
                if (Array.isArray(handle)) return handle.map(h => items[h]);
                return undefined;
            });
        });
    }, err => {
        rpc('MainThreadQuickOpen', '$setError', instance, err && err.message ? err.message : String(err)).catch(() => {});
        throw err;
    });
}

onFeed('ExtHostQuickOpen', '$onItemSelected', ([handle]) => { if (quickPickOnDidSelectItem) quickPickOnDidSelectItem(handle); });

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
// ext-host side is the missing half (task 42's port.anchor smoke path registers its sidebar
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
        // update their content from exactly this call (port.anchor's sidebar never rendered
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


// ---------------------------------------------------------------------------------------------
// Tab groups (MainThreadEditorTabs): upstream extHostEditorTabs.ts. The facade mirrors the API's
// `TabGroups`/`TabGroup`/`Tab` over the raw tab model the parent feeds (`$acceptEditorTabModel`
// for a full resync, `$acceptTabOperation` per change), reusing the frozen objects by id so a
// `Map`/`WeakMap` an extension keys on a tab or group survives a resync. The `input` values are
// instances of the API's own `TabInput*` classes so `tab.input instanceof TabInputText` holds.
// ---------------------------------------------------------------------------------------------

// The public `TabInput*` classes (extHostTypes.ts, exposed by extHost.api.impl.ts).
class TabInputText { constructor(uri) { this.uri = uri; } }
class TabInputTextDiff { constructor(original, modified) { this.original = original; this.modified = modified; } }
class TabInputTextMerge { constructor(base, input1, input2, result) { this.base = base; this.input1 = input1; this.input2 = input2; this.result = result; } }
class TabInputCustom { constructor(uri, viewType) { this.uri = uri; this.viewType = viewType; } }
class TabInputWebview { constructor(viewType) { this.viewType = viewType; } }
class TabInputNotebook { constructor(uri, notebookType) { this.uri = uri; this.notebookType = notebookType; } }
class TabInputNotebookDiff { constructor(original, modified, notebookType) { this.original = original; this.modified = modified; this.notebookType = notebookType; } }
class TabInputTerminal { constructor() {} }
class TabInputInteractiveWindow { constructor(uri, inputBoxUri) { this.uri = uri; this.inputBoxUri = inputBoxUri; } }
class TabInputChat { constructor() {} }
class TabInputTextMultiDiff { constructor(textDiffs) { this.textDiffs = textDiffs; } }

// TabInputKind (extHost.protocol.ts): a wire `input` as the API's `TabInput*` instance.
function tabInputFromDto(dto) {
    const input = dto && dto.input;
    if (!input) return undefined;
    switch (input.kind) {
        case 1: return new TabInputText(reviveUri(input.uri));
        case 2: return new TabInputTextDiff(reviveUri(input.original), reviveUri(input.modified));
        case 3: return new TabInputTextMerge(reviveUri(input.base), reviveUri(input.input1), reviveUri(input.input2), reviveUri(input.result));
        case 6: return new TabInputCustom(reviveUri(input.uri), input.viewType);
        case 7: return new TabInputWebview(input.viewType);
        case 4: return new TabInputNotebook(reviveUri(input.uri), input.notebookType);
        case 5: return new TabInputNotebookDiff(reviveUri(input.original), reviveUri(input.modified), input.notebookType);
        case 8: return new TabInputTerminal();
        case 9: return new TabInputInteractiveWindow(reviveUri(input.uri), reviveUri(input.inputBoxUri));
        case 10: return new TabInputChat();
        case 11: return new TabInputTextMultiDiff((input.diffEditors || []).map(diff => new TabInputTextDiff(reviveUri(diff.original), reviveUri(diff.modified))));
        default: return undefined;
    }
}

class ExtHostEditorTab {
    constructor(dto, parentGroup, activeTabIdGetter) {
        this._activeTabIdGetter = activeTabIdGetter;
        this._parentGroup = parentGroup;
        this.acceptDtoUpdate(dto);
    }
    get apiObject() {
        if (!this._apiObject) {
            const that = this;
            const obj = {
                // A getter so at most one tab per group is active without iterating.
                get isActive() { return that._dto.id === that._activeTabIdGetter(); },
                get label() { return that._dto.label; },
                get input() { return that._input; },
                get isDirty() { return that._dto.isDirty; },
                get isPinned() { return that._dto.isPinned; },
                get isPreview() { return that._dto.isPreview; },
                get group() { return that._parentGroup.apiObject; },
            };
            this._apiObject = Object.freeze(obj);
        }
        return this._apiObject;
    }
    get tabId() { return this._dto.id; }
    acceptDtoUpdate(dto) {
        this._dto = dto;
        this._input = tabInputFromDto(dto);
    }
}

class ExtHostEditorTabGroup {
    constructor(dto, activeGroupIdGetter) {
        this._dto = dto;
        this._activeGroupIdGetter = activeGroupIdGetter;
        this._tabs = [];
        this._activeTabId = '';
        this._reconcileTabs(dto);
    }
    get apiObject() {
        if (!this._apiObject) {
            const that = this;
            const obj = {
                get isActive() { return that._dto.groupId === that._activeGroupIdGetter(); },
                get viewColumn() { return viewColumnTo(that._dto.viewColumn); },
                get activeTab() { const tab = that._tabs.find(candidate => candidate.tabId === that._activeTabId); return tab && tab.apiObject; },
                get tabs() { return Object.freeze(that._tabs.map(tab => tab.apiObject)); },
            };
            this._apiObject = Object.freeze(obj);
        }
        return this._apiObject;
    }
    get groupId() { return this._dto.groupId; }
    get tabs() { return this._tabs; }
    acceptGroupDtoUpdate(dto) { this._dto = dto; }
    acceptModelUpdate(dto) {
        this._dto = dto;
        this._reconcileTabs(dto);
    }
    _reconcileTabs(dto) {
        const existingTabsById = new Map();
        for (const tab of this._tabs) existingTabsById.set(tab.tabId, tab);
        this._activeTabId = '';
        this._tabs = (dto.tabs || []).map(tabDto => {
            if (tabDto.isActive) this._activeTabId = tabDto.id;
            const existing = existingTabsById.get(tabDto.id);
            if (existing) { existing.acceptDtoUpdate(tabDto); return existing; }
            return new ExtHostEditorTab(tabDto, this, () => this.activeTabId());
        });
    }
    acceptTabOperation(operation) {
        const TAB_OPEN = 0, TAB_CLOSE = 1, TAB_MOVE = 3;
        if (operation.kind === TAB_OPEN) {
            const tab = new ExtHostEditorTab(operation.tabDto, this, () => this.activeTabId());
            this._tabs.splice(operation.index, 0, tab);
            if (operation.tabDto.isActive) this._activeTabId = tab.tabId;
            return tab;
        }
        if (operation.kind === TAB_CLOSE) {
            const tab = this._tabs.splice(operation.index, 1)[0];
            if (tab && tab.tabId === this._activeTabId) this._activeTabId = '';
            return tab;
        }
        if (operation.kind === TAB_MOVE) {
            const tab = this._tabs.splice(operation.oldIndex, 1)[0];
            if (tab) this._tabs.splice(operation.index, 0, tab);
            return tab;
        }
        const tab = this._tabs.find(candidate => candidate.tabId === operation.tabDto.id);
        if (!tab) return undefined;
        if (operation.tabDto.isActive) this._activeTabId = operation.tabDto.id;
        else if (this._activeTabId === operation.tabDto.id) this._activeTabId = '';
        tab.acceptDtoUpdate(operation.tabDto);
        return tab;
    }
    activeTabId() { return this._activeTabId; }
}

function isTabGroup(thing) {
    return !!thing && thing.tabs !== undefined;
}
function findExtHostTabFromApi(apiTab) {
    for (const group of extHostTabGroups) {
        for (const tab of group.tabs) {
            if (tab.apiObject === apiTab) return tab;
        }
    }
    return undefined;
}
function findExtHostTabGroupFromApi(apiTabGroup) {
    return extHostTabGroups.find(candidate => candidate.apiObject === apiTabGroup);
}

const tabsChanged = new EventEmitter();
const tabGroupsChanged = new EventEmitter();
let extHostTabGroups = [];
let extHostActiveGroupId;
// The parent's first `$acceptEditorTabModel` (the handshake's empty group) crosses during the
// session's pre-start, which the runtime's feed handler catches into `state.tabModel` even when the
// facade module has not registered its own listener yet. Seed the groups from it on first use so the
// initial group (and its active id) is never missing, then let the per-operation feeds mutate.
let tabModelSeeded = false;
function ensureTabGroups() {
    if (tabModelSeeded || !state.tabModel) return;
    acceptTabModel(state.tabModel);
}

// extHostEditorTabs.ts `$acceptEditorTabModel`: a full resync reuses the existing group and tab
// objects so their frozen `apiObject` identity holds, then reports opened/closed/changed groups.
function acceptTabModel(tabGroups) {
    tabModelSeeded = true;
    tabGroups = tabGroups || [];
    const groupIdsAfter = new Set(tabGroups.map(dto => dto.groupId));
    const closed = [];
    const opened = [];
    const changed = [];
    for (const group of extHostTabGroups) {
        if (!groupIdsAfter.has(group.groupId)) closed.push(group.apiObject);
    }
    const existingGroupsById = new Map();
    for (const group of extHostTabGroups) existingGroupsById.set(group.groupId, group);
    extHostTabGroups = tabGroups.map(tabGroup => {
        const existing = existingGroupsById.get(tabGroup.groupId);
        if (existing) {
            existing.acceptModelUpdate(tabGroup);
            changed.push(existing.apiObject);
            return existing;
        }
        const group = new ExtHostEditorTabGroup(tabGroup, () => extHostActiveGroupId);
        opened.push(group.apiObject);
        return group;
    });
    const active = tabGroups.find(group => group.isActive === true);
    if (active && extHostActiveGroupId !== active.groupId) extHostActiveGroupId = active.groupId;
    tabGroupsChanged.fire(Object.freeze({ opened, closed, changed }));
}

function acceptTabOperation(operation) {
    const group = extHostTabGroups.find(candidate => candidate.groupId === operation.groupId);
    if (!group) return;
    const tab = group.acceptTabOperation(operation);
    if (!tab) return;
    if (operation.kind === 0) tabsChanged.fire(Object.freeze({ opened: [tab.apiObject], closed: [], changed: [] }));
    else if (operation.kind === 1) tabsChanged.fire(Object.freeze({ opened: [], closed: [tab.apiObject], changed: [] }));
    else tabsChanged.fire(Object.freeze({ opened: [], closed: [], changed: [tab.apiObject] }));
}

onFeed('ExtHostEditorTabs', '$acceptEditorTabModel', ([model]) => acceptTabModel(model));
onFeed('ExtHostEditorTabs', '$acceptTabOperation', ([operation]) => { ensureTabGroups(); if (operation) acceptTabOperation(operation); });

function makeTabGroups() {
    const obj = {
        onDidChangeTabGroups: tabGroupsChanged.event,
        onDidChangeTabs: tabsChanged.event,
        get all() { ensureTabGroups(); return Object.freeze(extHostTabGroups.map(group => group.apiObject)); },
        get activeTabGroup() {
            ensureTabGroups();
            const group = extHostTabGroups.find(candidate => candidate.groupId === extHostActiveGroupId);
            if (!group) throw new Error('No active tab group');
            return group.apiObject;
        },
        // extHostEditorTabs.ts `close`: a group's `tabs` is defined, a tab's is not.
        close(tabOrTabGroup, preserveFocus) {
            const items = Array.isArray(tabOrTabGroup) ? tabOrTabGroup : [tabOrTabGroup];
            if (!items.length) return Promise.resolve(true);
            if (isTabGroup(items[0])) {
                const ids = [];
                for (const group of items) {
                    const extHostGroup = findExtHostTabGroupFromApi(group);
                    if (!extHostGroup) return Promise.reject(new Error('Group close: Invalid group not found!'));
                    ids.push(extHostGroup.groupId);
                }
                return rpc('MainThreadEditorTabs', '$closeGroup', ids, preserveFocus);
            }
            const ids = [];
            for (const tab of items) {
                const extHostTab = findExtHostTabFromApi(tab);
                if (!extHostTab) return Promise.reject(new Error('Tab close: Invalid tab not found!'));
                ids.push(extHostTab.tabId);
            }
            return rpc('MainThreadEditorTabs', '$closeTab', ids, preserveFocus);
        },
    };
    return Object.freeze(obj);
}
const tabGroups = makeTabGroups();

// ---------------------------------------------------------------------------------------------
// Status bar (MainThreadStatusBar): upstream extHostStatusBar.ts `ExtHostStatusBarEntry`. The parent
// folds `contributes.statusBarItems` into `$acceptStaticEntries` once at startup — before this facade
// module loads — so the entries live in the runtime state store (vscode_runtime.js
// `ExtHostStatusBar:$acceptStaticEntries`) and a `createStatusBarItem(id)` whose id matches a
// contribution reflects the contribution's properties.
// ---------------------------------------------------------------------------------------------
function staticStatusItem(entryId) {
    for (const item of state.staticStatusItems || []) {
        if (item && item.entryId === entryId) return item;
    }
    return undefined;
}

let statusBarIdGen = 0;
function makeStatusBarItem(id, alignment, priority) {
    const extension = currentExtension();
    const extensionId = extension.id;
    // extHostStatusBar.ts `validatePriority`: a non-number or NaN priority is undefined; ±Infinity,
    // unsupported on the JSON wire, is clamped to ±Number.MAX_VALUE.
    if (typeof priority !== 'number' || isNaN(priority)) {
        priority = undefined;
    } else if (priority === Infinity) {
        priority = Number.MAX_VALUE;
    } else if (priority === -Infinity) {
        priority = -Number.MAX_VALUE;
    }
    if (typeof alignment !== 'number') alignment = StatusBarAlignment.Left;
    let entryId;
    let visible = false;
    let name;
    let text = '';
    let tooltip;
    let color;
    let command;
    let accessibilityInformation;
    if (typeof id === 'string' && id) {
        entryId = extensionId + '.' + id;
        const item = staticStatusItem(entryId);
        if (item) {
            // A static contribution fixes alignment, priority and the rest; later setters may change text.
            alignment = item.alignLeft ? StatusBarAlignment.Left : StatusBarAlignment.Right;
            priority = item.priority;
            visible = true;
            name = item.name;
            text = item.text;
            tooltip = item.tooltip;
            command = item.command;
            accessibilityInformation = item.accessibilityInformation;
        }
    } else {
        entryId = String(statusBarIdGen++);
    }
    const update = () => {
        if (!visible) return;
        const finalId = typeof id === 'string' && id ? extensionId + '.' + id : extensionId;
        const finalName = name || `${extension.displayName || extension.name || extensionId} (Extension)`;
        let commandDto;
        if (typeof command === 'string') commandDto = { id: command, title: '' };
        else if (command) commandDto = { id: command.command, title: command.title || '', arguments: command.arguments };
        const tooltipValue = tooltip && typeof tooltip === 'object' && typeof tooltip.value === 'string' ? { value: tooltip.value } : tooltip;
        rpc('MainThreadStatusBar', '$setEntry', entryId, finalId, extensionId, finalName, text, tooltipValue, false, commandDto, color, undefined, alignment === StatusBarAlignment.Left, priority, accessibilityInformation).catch(() => {});
    };
    const item = {
        get id() { return typeof id === 'string' && id ? id : extensionId; },
        get alignment() { return alignment; },
        get priority() { return priority; },
        get name() { return name; },
        set name(value) { name = value; update(); },
        get text() { return text; },
        set text(value) { text = value; update(); },
        get tooltip() { return tooltip; },
        set tooltip(value) { tooltip = value; update(); },
        get color() { return color; },
        set color(value) { color = value; update(); },
        get command() { return command; },
        set command(value) { command = value; update(); },
        get accessibilityInformation() { return accessibilityInformation; },
        set accessibilityInformation(value) { accessibilityInformation = value; update(); },
        show() { visible = true; update(); },
        hide() { visible = false; rpc('MainThreadStatusBar', '$disposeEntry', entryId).catch(() => {}); },
        dispose() { visible = false; rpc('MainThreadStatusBar', '$disposeEntry', entryId).catch(() => {}); },
    };
    // A static contribution is visible from the start; push its state so the bar shows it.
    if (visible) update();
    return item;
}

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

    // extHost.api.impl.ts `get tabGroups() { return extHostEditorTabs.tabGroups; }`.
    get tabGroups() {
        return tabGroups;
    },

    // extHost.api.impl.ts `get state() { return extHostWindow.getState(); }` (WindowState).
    get state() {
        return windowState;
    },

    get activeNotebookEditor() {
        return undefined;
    },

    get visibleNotebookEditors() {
        return [];
    },

    showTextDocument(document, columnOrOptions, preserveFocus) {
        const uri = isUri(document) ? document : (document && document.uri);
        // extHostTextEditors.showTextDocument: the API's `columnOrOptions` becomes the parent's
        // `ITextDocumentShowOptions` (`position` an `EditorGroupColumn`, `pinned` the inverse of
        // `preview`, a 1-based `selection`); the reply is the shown editor's id, whose editor object
        // the API returns.
        let options;
        if (typeof columnOrOptions === 'number') {
            options = { position: viewColumnFrom(columnOrOptions), preserveFocus };
        } else if (columnOrOptions && typeof columnOrOptions === 'object') {
            options = {
                position: viewColumnFrom(columnOrOptions.viewColumn),
                preserveFocus: columnOrOptions.preserveFocus,
                selection: columnOrOptions.selection ? wireRange(columnOrOptions.selection) : undefined,
                pinned: typeof columnOrOptions.preview === 'boolean' ? !columnOrOptions.preview : undefined,
            };
        } else {
            options = { preserveFocus: false };
        }
        return rpc('MainThreadTextEditors', '$tryShowTextDocument', uriComponents(uri), options)
            .then(id => waitForEditor(id));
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

    // extHost.api.impl.ts `createStatusBarItem`: the first argument is the id (string) or the
    // alignment (number), the second the alignment or priority.
    createStatusBarItem(alignmentOrId, priorityOrAlignment, priorityArg) {
        let id;
        let alignment;
        let priority;
        if (typeof alignmentOrId === 'string') {
            id = alignmentOrId;
            alignment = priorityOrAlignment;
            priority = priorityArg;
        } else {
            alignment = alignmentOrId;
            priority = priorityOrAlignment;
        }
        return makeStatusBarItem(id, alignment, priority);
    },

    createTerminal(nameOrOptions, shellPath, shellArgs) {
        return createTerminal(nameOrOptions, shellPath, shellArgs);
    },

    // extHost.api.impl.ts `get terminals()` / `get activeTerminal()`: the live extensions' terminals.
    get terminals() {
        return Array.from(terminalEntries.values()).filter(entry => entry.isOpen !== false).map(entry => entry.value);
    },
    get activeTerminal() {
        return activeTerminalEntry ? activeTerminalEntry.value : undefined;
    },

    createTextEditorDecorationType(options) {
        return { key: Math.random().toString(36).slice(2) };
    },

    onDidChangeActiveTextEditor: activeEditorChanged.event,
    onDidChangeVisibleTextEditors: visibleEditorsChanged.event,
    onDidChangeTextEditorSelection: textEditorSelectionChanged.event,
    onDidChangeTextEditorViewColumn: textEditorViewColumnChanged.event,
    onDidChangeActiveTerminal: activeTerminalChanged.event,
    onDidCloseTerminal: closedTerminal.event,
    onDidOpenTerminal: onDidOpenTerminal.event,
    onDidChangeTerminalState: onDidChangeTerminalState.event,
    onDidWriteTerminalData: onDidWriteTerminalData.event,
    onDidChangeTerminalDimensions: onDidChangeTerminalDimensions.event,
    onDidChangeTerminalShellIntegration: onDidChangeTerminalShellIntegration.event,
    onDidStartTerminalShellExecution: onDidStartTerminalShellExecution.event,
    onDidEndTerminalShellExecution: onDidEndTerminalShellExecution.event,

    // Singleton declared next to ColorThemeKind above; event never fires until a theme feed lands.
    get activeColorTheme() {
        return defaultColorTheme;
    },
    onDidChangeActiveColorTheme: new EventEmitter().event,

    showQuickPick(items, options, token) {
        return showQuickPickImpl(items, options, token);
    },

    // extHostQuickOpen.ts `showWorkspaceFolderPick`: run `_workbench.pickWorkspaceFolder`, then return the
    // matching `WorkspaceFolder`. The port's picker answers the picked folder's zero-based index (upstream
    // answers the folder object), so a numeric reply is mapped back through the workspace folders.
    showWorkspaceFolderPick(options) {
        return commands.executeCommand('_workbench.pickWorkspaceFolder', options).then(selected => {
            if (selected === undefined || selected === null) return undefined;
            const folders = facadeWorkspaceFolders();
            if (!folders.length) return undefined;
            if (typeof selected === 'number') return folders[selected];
            const uri = selected.uri;
            return folders.find(folder => folder.uri.toString() === (uri && uri.toString()));
        });
    },

    createQuickPick() {
        return createQuickPick();
    },

    createInputBox() {
        return createInputBox();
    },

    showInputBox(options, token) {
        // Cancelled before the box opens: upstream's `$input` would reply `undefined`; skip the trip.
        if (token && token.isCancellationRequested) return Promise.resolve(undefined);
        const cancelledMarker = {};
        const cancelled = tokenCancellation(token, cancelledMarker);
        // extHostQuickOpen.ts `showInput`: remember the validator and tell the parent whether one exists,
        // so its accept path asks `$validateInput` before finishing.
        const validate = options && typeof options.validateInput === 'function' ? options.validateInput : undefined;
        if (validate) activeInputValidate = validate;
        return Promise.race([rpc('MainThreadQuickOpen', '$input', options || {}, !!validate), cancelled]).then(value => {
            if (validate && activeInputValidate === validate) activeInputValidate = undefined;
            if (value === cancelledMarker) return undefined;
            // Upstream `$input` replies `string | undefined` (mainThreadQuickOpen.ts): Esc and a closed box
            // resolve `undefined`, never `null`. The app's Hide path answers the wire's empty reply, which the
            // guest runtime decodes as JSON `null`; fold it back to `undefined` here (window.test.ts:765/:773).
            return value === null ? undefined : value;
        });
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

// extHostDocuments.ts: a document the delta added fires `onDidOpenTextDocument`, one the delta removed
// fires `onDidCloseTextDocument` with the same (cached) document object `openTextDocument` handed out.
documentAdded.event(key => {
    const doc = makeTextDocument(key);
    if (doc) onDidOpenTextDocument.fire(doc);
});
globalThis.__rscodeDocumentRemoved = key => {
    const doc = makeTextDocument(key);
    if (doc) onDidCloseTextDocument.fire(doc);
};

// extHostDocuments.ts `$acceptModelLanguageChanged`: a language change is a remove + add of the SAME
// document object — `onDidCloseTextDocument` fires with the old language, the object's language
// updates in place, then `onDidOpenTextDocument` fires with the new one (the language-switch test
// asserts the object identity and both languages).
onFeed('ExtHostDocuments', '$acceptModelLanguageChanged', ([uri, languageId]) => {
    const key = uriKeyOf(uri);
    const doc = makeTextDocument(key);
    if (doc) onDidCloseTextDocument.fire(doc);
    const data = state.documents.get(key);
    if (data) data.languageId = languageId;
    if (doc) onDidOpenTextDocument.fire(doc);
});

onFeed('ExtHostWorkspace', '$acceptWorkspaceFoldersData', (folders) => {
    state.workspaceFolders = (folders || []).map(f => ({ uri: Uri.from(f.uri), name: f.name, index: f.index }));
    workspaceFoldersChanged.fire({ added: state.workspaceFolders, removed: [] });
});

// extHostWorkspace.ts `$handleTextSearchResult(result, requestId)`: one file's matches for a `findTextInFiles`
// query, delivered live as the search runs.
onFeed('ExtHostWorkspace', '$handleTextSearchResult', ([result, requestId]) => {
    const sink = activeTextSearchCallbacks.get(requestId);
    if (sink) sink(result);
});

// The section a configuration change reports as affected: a changed key equals the section, sits under
// it, or is one of its parents (a change to `editor` affects `editor.fontSize`).
function configurationKeysAffect(changedKeys, section) {
    for (const key of changedKeys || []) {
        if (key === section || key.startsWith(section + '.') || section.startsWith(key + '.')) return true;
    }
    return false;
}

// The language id of a `ConfigurationScope` (a Uri, a document, or `{ uri, languageId }`), for matching
// a change's `[language]` override (extHostConfiguration.ts `ConfigurationChangeEvent`).
function configurationScopeLanguage(scope) {
    if (!scope || typeof scope !== 'object') return undefined;
    if (typeof scope.languageId === 'string') return scope.languageId;
    const uri = isUri(scope) ? scope : scope.uri;
    const document = uri ? makeTextDocument(uriKeyOf(uri)) : undefined;
    return document && document.languageId;
}

// extHostConfiguration.ts `$acceptConfigurationChanged(data, change)`: the runtime stored the new
// `IConfigurationData`; this fires `onDidChangeConfiguration` with an `affectsConfiguration`. `onFeed`
// hands the args as one array, so the pair must be destructured: naming the parameters positionally
// bound the change to the data slot and blanked the whole configuration after any write (the defaults
// were lost, so `getConfiguration('farboo')` returned nothing after a setting was written).
onFeed('ExtHostConfiguration', '$acceptConfigurationChanged', ([data, change]) => {
    state.configuration = data;
    const keys = (change && change.keys) || [];
    const overrides = (change && change.overrides) || [];
    onDidChangeConfiguration.fire({
        affectsConfiguration(section, scope) {
            if (!section) return true;
            if (configurationKeysAffect(keys, section)) return true;
            const language = configurationScopeLanguage(scope);
            if (!language) return false;
            for (const entry of overrides) {
                const identifier = Array.isArray(entry) ? entry[0] : entry && entry.identifier;
                const overrideKeys = Array.isArray(entry) ? entry[1] : entry && entry.keys;
                if (identifier === language && configurationKeysAffect(overrideKeys, section)) return true;
            }
            return false;
        },
    });
});

// extHostDocuments.ts `$acceptEncodingChanged`: the parent's `onDidChangeEncoding`. Sets the store
// entry's encoding (the api document's `encoding` getter reads it) and fires the change event with no
// content changes, the shape the reopen-with-encoding flow waits on.
onFeed('ExtHostDocuments', '$acceptEncodingChanged', ([uri, encoding]) => {
    const key = uriKeyOf(uri);
    const doc = state.documents.get(key);
    if (!doc) return;
    doc.encoding = encoding;
    onDidChangeTextDocument.fire({
        document: makeTextDocument(key),
        contentChanges: [],
        reason: undefined,
    });
});

// extHostDocumentData.ts `_acceptChanges`: the runtime's own handler already spliced the stored lines
// from the same event; here the api event fires, its changes the wire's (1-based) shape as 0-based.
onFeed('ExtHostDocuments', '$acceptModelChanged', ([uri, event]) => {
    const key = uriKeyOf(uri);
    const doc = state.documents.get(key);
    if (!doc) return;
    const changes = (event && event.changes) || [];
    onDidChangeTextDocument.fire({
        document: makeTextDocument(key),
        contentChanges: changes.map(c => ({
            range: c.range ? new Range(c.range.startLineNumber - 1, c.range.startColumn - 1, c.range.endLineNumber - 1, c.range.endColumn - 1) : new Range(0, 0, 0, 0),
            rangeOffset: 0,
            rangeLength: c.rangeLength || 0,
            text: c.text || '',
        })),
        reason: event && event.detailedReason,
    });
});

onFeed('ExtHostDocuments', '$acceptDirtyStateChanged', ([uri, isDirty]) => {
    const key = uriKeyOf(uri);
    const doc = state.documents.get(key);
    if (doc) doc.isDirty = isDirty;
});

onFeed('ExtHostDocuments', '$acceptModelSaved', ([uri]) => {
    const key = uriKeyOf(uri);
    onDidSaveTextDocument.fire(makeTextDocument(key));
});

// extHostDocumentSaveParticipant.ts `$participateInSave(resource, reason)`: fire `onWillSaveTextDocument`
// for every listener, join the `TextEdit[]` each `waitUntil` yields, and apply them as an
// `IWorkspaceEditDto` through MainThreadBulkEdits. The dto matches the parent converter: each edit carries
// its resource, wire range, `text`, and `eol` as the wire `EndOfLineSequence` (LF:0, CRLF:1). An edit set
// that stayed empty replies without a call, and a document that moved under the listener is dropped.
registerHostHandler('ExtHostDocumentSaveParticipant', '$participateInSave', async ([resource, reason]) => {
    const uri = Uri.revive(resource);
    const doc = makeTextDocument(uriKeyOf(uri));
    if (!doc) return [];
    const waitUntil = [];
    const event = {
        document: doc,
        reason: typeof reason === 'number' ? reason : TextDocumentSaveReason.Manual,
        waitUntil: thenable => { if (thenable) waitUntil.push(Promise.resolve(thenable)); },
    };
    onWillSaveTextDocument.fire(event);
    const values = await Promise.all(waitUntil);
    const edits = [];
    for (const value of values) {
        if (!Array.isArray(value)) continue;
        for (const edit of value) {
            if (!(edit instanceof TextEdit)) continue;
            const textEdit = { range: wireRange(edit.range), text: edit.newText };
            if (typeof edit.newEol === 'number') textEdit.eol = edit.newEol === EndOfLine.CRLF ? 1 : 0;
            edits.push({ resource: uriComponents(uri), versionId: undefined, textEdit });
        }
    }
    if (edits.length === 0) return [];
    return rpc('MainThreadBulkEdits', '$tryApplyWorkspaceEdit', { edits }, undefined, false, undefined, undefined).then(() => [true]);
});

onFeed('ExtHostFileSystemEventService', '$onFileEvent', (events) => {
    if (events.created) onDidCreateFiles.fire({ files: events.created.map(u => isUri(u) ? u : Uri.from(u)) });
    if (events.deleted) onDidDeleteFiles.fire({ files: events.deleted.map(u => isUri(u) ? u : Uri.from(u)) });
    if (events.renamed) onDidRenameFiles.fire({ files: events.renamed.map(r => ({ oldUri: isUri(r.oldUri) ? r.oldUri : Uri.from(r.oldUri), newUri: isUri(r.newUri) ? r.newUri : Uri.from(r.newUri) })) });
});

// ---- File operation participants (upstream extHostFileSystemEventService) ----
// `files.FileOperation`: CREATE, DELETE, MOVE, COPY. A file operation the workspace runs (a `workspace.fs`
// call, an `applyEdit` resource edit, delete/rename) fires the matching `onDid*Files` here, and the `onWill*Files`
// emitter through `$onWillRunFileOperation`, where a listener's `waitUntil(WorkspaceEdit)` feeds a reply the
// parent applies before the operation itself.
const OP_CREATE = 0, OP_DELETE = 1, OP_MOVE = 2, OP_COPY = 3;
const onWillCreateFiles = new EventEmitter();
const onWillDeleteFiles = new EventEmitter();
const onWillRenameFiles = new EventEmitter();

function willEmittersFor(operation) {
    if (operation === OP_MOVE) return { will: onWillRenameFiles, did: onDidRenameFiles };
    if (operation === OP_DELETE) return { will: onWillDeleteFiles, did: onDidDeleteFiles };
    return { will: onWillCreateFiles, did: onDidCreateFiles };
}

// The event data a will-emitter carries: the affected files (a `{ oldUri, newUri }` pair for a move, a Uri
// otherwise) plus `waitUntil`, which collects the listener's thenables so the reply can await them.
function fileOperationEvent(operation, files) {
    const pairs = files || [];
    if (operation === OP_MOVE) return { files: pairs.map(f => ({ oldUri: Uri.from(f.source), newUri: Uri.from(f.target) })) };
    return { files: pairs.map(f => Uri.from(f.target)) };
}

// `$onDidRunFileOperation` is the parent's notification after an operation ran: the same `onDid*Files` events
// the disk's `$onFileEvent` fires, so a `workspace.fs` change and a watched change look alike to a listener.
onFeed('ExtHostFileSystemEventService', '$onDidRunFileOperation', ([operation, files]) => {
    willEmittersFor(operation).did.fire(fileOperationEvent(operation, files));
});

// `$onWillRunFileOperation` is the parent's cancellable request before an operation runs: fire the matching
// `onWill*Files` emitter, await every `waitUntil` thenable and reply with the `WorkspaceEdit`s it collected as
// the parent's `IWillRunFileOperationParticipation`, or `undefined` when none.
registerHostHandler('ExtHostFileSystemEventService', '$onWillRunFileOperation', ([operation, files]) => {
    const emitter = willEmittersFor(operation).will;
    const thenables = [];
    const data = fileOperationEvent(operation, files);
    data.waitUntil = thenable => { if (thenable) thenables.push(Promise.resolve(thenable)); };
    emitter.fire(data);
    if (thenables.length === 0) return undefined;
    return Promise.all(thenables).then(results => {
        const edits = [];
        for (const result of results) {
            if (result instanceof WorkspaceEdit) edits.push(...workspaceEditDto(result).edits);
        }
        if (edits.length === 0) return undefined;
        const extension = currentExtension();
        return { edit: { edits }, extensionNames: [extension.displayName || extension.id || 'unknown'] };
    });
});

// ---- File system providers + workspace.fs (upstream extHostFileSystem + extHostFileSystemConsumer) ----
// Capability bits, matching `native/crates/files` and upstream `files.FileSystemProviderCapabilities`.
const FS_CAP_FILE_READ_WRITE = 2;              // FileReadWrite
const FS_CAP_PATH_CASE_SENSITIVE = 1 << 10;    // PathCaseSensitive
const FS_CAP_PROVIDER_READONLY = 1 << 11;      // Readonly

// scheme → { handle, provider }, registered through `registerFileSystemProvider`.
const fsProviders = new Map();
let nextFsProviderHandle = 1;
// handle → provider, registered through `registerTextDocumentContentProvider` (upstream
// `ExtHostDocumentContentProvider`); the parent asks back through `$provideTextDocumentContent`.
const contentProviders = new Map();
let nextContentProviderHandle = 1;
// The workbench's own schemes (`Schemas`, network.ts); a provider cannot claim one.
const BUILTIN_SCHEMES = new Set([
    'inmemory', 'vscode', 'private', 'walkThrough', 'walkThroughSnippet',
    'vscode-onboarding-sample', 'http', 'https', 'file', 'mailto', 'untitled', 'data',
    'command', 'vscode-remote', 'vscode-remote-resource', 'vscode-managed-remote-resource',
    'vscode-userdata', 'vscode-custom-editor', 'vscode-window-canvas',
    'vscode-notebook-cell', 'vscode-notebook-cell-metadata', 'vscode-notebook-cell-metadata-diff',
    'vscode-notebook-cell-output', 'vscode-notebook-cell-output-diff', 'vscode-notebook-metadata',
    'vscode-interactive-input', 'vscode-settings', 'vscode-layout-settings',
    'vscode-workspace-trust', 'vscode-terminal', 'vscode-image-carousel', 'vscode-chat-code-block',
]);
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

// buffer.ts `VSBuffer.wrap`: in Node the host wraps file bytes as a zero-copy Buffer before handing them to a
// provider, so a provider that reads its own write back (and `.slice()`s it, as `workspace.fs` does) yields a
// Buffer — the shape `assert.deepStrictEqual(actual, Buffer.from(...))` needs. Mirror it for the wire decode.
function vsBufferWrap(bytes) {
    if (bytes instanceof Uint8Array && !Buffer.isBuffer(bytes)) {
        return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    }
    return bytes;
}

// Map a thrown provider or main-thread error to a facade `FileSystemError`, mirroring
// `extHostFileSystemConsumer._handleError`. A facade `FileSystemError` passes through.
// The main thread reports upstream's `FileSystemProviderErrorCode` names (`EntryNotFound` …).
function fsMapError(err) {
    if (err instanceof FileSystemError) throw err;
    const raw = (err && (err.code || err.name)) || '';
    const code = String(raw).replace(/ \(FileSystemError\)$/, '');
    const message = (err && err.message) || String(err);
    if (err && (err.name === 'ENOPRO' || message.includes('ENOPRO'))) throw FileSystemError.Unavailable(message);
    switch (code) {
        case 'EntryExists': throw FileSystemError.FileExists(message);
        case 'EntryNotFound': throw FileSystemError.FileNotFound(message);
        case 'EntryNotADirectory': throw FileSystemError.FileNotADirectory(message);
        case 'EntryIsADirectory': throw FileSystemError.FileIsADirectory(message);
        case 'FileExists': throw FileSystemError.FileExists(message);
        case 'FileNotFound': throw FileSystemError.FileNotFound(message);
        case 'FileNotADirectory': throw FileSystemError.FileNotADirectory(message);
        case 'FileIsADirectory': throw FileSystemError.FileIsADirectory(message);
        case 'NoPermissions': throw FileSystemError.NoPermissions(message);
        case 'Unavailable': throw FileSystemError.Unavailable(message);
        default: throw new FileSystemError(message, code || 'Unknown');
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
            try { return await rpc('MainThreadFileSystem', '$stat', uriComponents(uri)); } catch (e) { fsMapError(e); }
        }
        const entry = fsProviders.get(uri.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${uri.toString()}'`);
        try { return await entry.provider.stat(uri); } catch (e) { fsMapError(e); }
    },
    async readDirectory(uri) {
        if (fsViaShortcut(uri)) {
            try { return await rpc('MainThreadFileSystem', '$readdir', uriComponents(uri)); } catch (e) { fsMapError(e); }
        }
        const entry = fsProviders.get(uri.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${uri.toString()}'`);
        try { return await entry.provider.readDirectory(uri); } catch (e) { fsMapError(e); }
    },
    async createDirectory(uri) {
        fsCheckWritable(uri);
        if (fsViaShortcut(uri)) {
            try { return await rpc('MainThreadFileSystem', '$mkdir', uriComponents(uri)); } catch (e) { fsMapError(e); }
        }
        const entry = fsProviders.get(uri.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${uri.toString()}'`);
        try { return await entry.provider.createDirectory(uri); } catch (e) { fsMapError(e); }
    },
    async readFile(uri) {
        if (fsViaShortcut(uri)) {
            try {
                const r = await rpc('MainThreadFileSystem', '$readFile', uriComponents(uri));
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
            try { return await rpc('MainThreadFileSystem', '$writeFile', uriComponents(uri), { $vsbuffer: fsBase64(fsToBuffer(content)) }); } catch (e) { fsMapError(e); }
        }
        const entry = fsProviders.get(uri.scheme);
        if (!entry) throw FileSystemError.Unavailable(`ENOPRO: No file system provider found for resource '${uri.toString()}'`);
        try { return await entry.provider.writeFile(uri, fsToBuffer(content), { create: true, overwrite: true }); } catch (e) { fsMapError(e); }
    },
    async delete(uri, options) {
        fsCheckWritable(uri);
        const opts = { recursive: !!(options && options.recursive), useTrash: !!(options && options.useTrash) };
        if (fsViaShortcut(uri)) {
            try { return await rpc('MainThreadFileSystem', '$delete', uriComponents(uri), opts); } catch (e) { fsMapError(e); }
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
            try { return await rpc('MainThreadFileSystem', '$rename', uriComponents(source), uriComponents(target), { overwrite }); } catch (e) { fsMapError(e); }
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
            try { return await rpc('MainThreadFileSystem', '$copy', uriComponents(source), uriComponents(target), { overwrite }); } catch (e) { fsMapError(e); }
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

// `workspace.registerTextDocumentContentProvider` (upstream `ExtHostDocumentContentProvider`):
// forward `$registerTextContentProvider` with a handle, answer the parent's `$provideTextDocumentContent`
// from the provider, and forward the provider's `onDidChange` as `$onVirtualDocumentChange`.
function registerTextDocumentContentProviderImpl(scheme, provider) {
    // extHostDocumentContentProviders.ts: a scheme the workbench already owns cannot be shadowed by a
    // provider. Upstream guards on `Object.keys(Schemas)`, whose keys are the scheme strings themselves
    // (network.ts `Schemas`), so the test's 'untitled' and 'file' throw as built-ins.
    if (BUILTIN_SCHEMES.has(scheme)) {
        throw new Error(`scheme '${scheme}' already registered`);
    }
    const handle = nextContentProviderHandle++;
    contentProviders.set(handle, provider);
    rpc('MainThreadDocumentContentProviders', '$registerTextContentProvider', handle, scheme).catch(e => console.error(e));

    let changeSub = null;
    if (provider && typeof provider.onDidChange === 'function') {
        changeSub = provider.onDidChange(uri => {
            Promise.resolve(provider.provideTextDocumentContent(Uri.revive(uri))).then(value => {
                if (typeof value === 'string') rpc('MainThreadDocumentContentProviders', '$onVirtualDocumentChange', uriComponents(uri), value).catch(e => console.error(e));
            }, err => console.error(err));
        });
    }

    return new Disposable(() => {
        contentProviders.delete(handle);
        if (changeSub && typeof changeSub.dispose === 'function') changeSub.dispose();
        rpc('MainThreadDocumentContentProviders', '$unregisterTextContentProvider', handle).catch(e => console.error(e));
    });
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
    return provider ? provider.stat(Uri.revive(resource)) : fsNoProvider(handle);
});

registerHostHandler('ExtHostFileSystem', '$readdir', ([handle, resource]) => {
    const provider = fsProviderByHandle(handle);
    return provider ? provider.readDirectory(Uri.revive(resource)) : fsNoProvider(handle);
});

registerHostHandler('ExtHostFileSystem', '$readFile', ([handle, resource]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    return Promise.resolve(provider.readFile(Uri.revive(resource))).then(c => ({ $vsbuffer: fsBase64(fsToBuffer(c)) }));
});

registerHostHandler('ExtHostFileSystem', '$writeFile', ([handle, resource, content, opts]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    const bytes = vsBufferWrap(content && typeof content.$vsbuffer === 'string' ? fsFromBase64(content.$vsbuffer) : fsToBuffer(content));
    return Promise.resolve(provider.writeFile(Uri.revive(resource), bytes, opts || {})).then(() => undefined);
});

registerHostHandler('ExtHostFileSystem', '$delete', ([handle, resource, opts]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    return Promise.resolve(provider.delete(Uri.revive(resource), opts || {})).then(() => undefined);
});

registerHostHandler('ExtHostFileSystem', '$rename', ([handle, source, target, opts]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    return Promise.resolve(provider.rename(Uri.revive(source), Uri.revive(target), opts || {})).then(() => undefined);
});

registerHostHandler('ExtHostFileSystem', '$copy', ([handle, source, target, opts]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    if (typeof provider.copy !== 'function') return Promise.reject(FileSystemError.NoPermissions('Provider does not implement copy'));
    return Promise.resolve(provider.copy(Uri.revive(source), Uri.revive(target), opts || {})).then(() => undefined);
});

registerHostHandler('ExtHostFileSystem', '$mkdir', ([handle, resource]) => {
    const provider = fsProviderByHandle(handle);
    if (!provider) return fsNoProvider(handle);
    return Promise.resolve(provider.createDirectory(Uri.revive(resource))).then(() => undefined);
});

onFeed('ExtHostFileSystem', '$watch', () => undefined);

// Host → content provider (upstream `ExtHostDocumentContentProvider.$provideTextDocumentContent`): the
// parent asks a scheme's provider for a resource's text; the reply is the string `main_thread.rs`
// `provide_text_content` reads, or a rejection carrying the provider's error.
registerHostHandler('ExtHostDocumentContentProviders', '$provideTextDocumentContent', ([handle, uri]) => {
    const provider = contentProviders.get(handle);
    if (!provider) return Promise.reject(new Error(`No text document content provider for handle ${handle}`));
    return Promise.resolve(provider.provideTextDocumentContent(Uri.revive(uri)));
});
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

// extHostTypeConverters.ts `GlobPattern.from`: a string stays a string, a `RelativePattern` (or an object of
// its shape) becomes `{ pattern, folder }`, where `folder` is the `baseUri` the search anchors on. `undefined`
// and `null` are preserved so `findFiles` can tell an unset exclude from a null one.
function parseGlobPattern(pattern) {
    if (pattern === null || pattern === undefined) return pattern;
    if (typeof pattern === 'string') return { pattern, folder: undefined };
    if (pattern && typeof pattern === 'object') {
        const folder = pattern.baseUri !== undefined ? pattern.baseUri : pattern.base;
        return { pattern: pattern.pattern, folder: folder === undefined ? undefined : Uri.revive(folder) };
    }
    return pattern;
}

// extHostWorkspace.ts `globsToISearchPatternBuilder`: each exclude as a `{ pattern, uri }` builder; an empty
// string and a malformed entry are dropped.
function excludePatternBuilders(excludes) {
    return (excludes || []).map(exclude => {
        const parsed = parseGlobPattern(exclude);
        if (parsed === undefined || parsed === null || parsed.pattern === '') return undefined;
        return { pattern: parsed.pattern, uri: parsed.folder ? uriComponents(parsed.folder) : undefined };
    }).filter(builder => builder !== undefined);
}

// extHostWorkspace.ts `_findFilesImpl`: one file query per file pattern, each spanning the exclude patterns,
// the exclude settings and the ignore-file flags, merged and de-duplicated by comparison key. `findFiles`
// passes a single `include` with the legacy `useIgnoreFiles.local = false`; `findFiles2` passes its patterns
// and options through.
function findFilesImpl(queryType, value, options, token) {
    options = options || {};
    if (token && token.isCancellationRequested) return Promise.resolve([]);
    const patterns = queryType === 'include' ? [value] : (value || []);
    const useExcludeSettings = options.useExcludeSettings;
    const queries = patterns.map(pattern => {
        const parsed = parseGlobPattern(pattern);
        const folder = parsed && parsed.folder ? uriComponents(parsed.folder) : null;
        const queryOptions = {
            excludePattern: excludePatternBuilders(options.exclude),
            maxResults: options.maxResults,
            ignoreGlobCase: options.caseInsensitive,
            disregardIgnoreFiles: typeof options.useIgnoreFiles?.local === 'boolean' ? !options.useIgnoreFiles.local : undefined,
            disregardGlobalIgnoreFiles: typeof options.useIgnoreFiles?.global === 'boolean' ? !options.useIgnoreFiles.global : undefined,
            disregardParentIgnoreFiles: typeof options.useIgnoreFiles?.parent === 'boolean' ? !options.useIgnoreFiles.parent : undefined,
            disregardExcludeSettings: useExcludeSettings !== undefined && useExcludeSettings === ExcludeSettingOptions.None,
            disregardSearchExcludeSettings: useExcludeSettings !== undefined && useExcludeSettings !== ExcludeSettingOptions.SearchAndFilesExclude,
            ignoreSymlinks: typeof options.followSymlinks === 'boolean' ? !options.followSymlinks : undefined,
        };
        if (queryType === 'include') queryOptions.includePattern = parsed ? parsed.pattern : undefined;
        else {
            queryOptions.filePattern = parsed ? parsed.pattern : undefined;
            queryOptions.shouldGlobSearch = true;
        }
        return rpc('MainThreadWorkspace', '$startFileSearch', folder, queryOptions).then(result => Array.isArray(result) ? result.map(Uri.revive) : []);
    });
    return Promise.all(queries).then(results => {
        const seen = new Map();
        for (const uri of results.flat()) {
            const key = uri.toString();
            if (!seen.has(key)) seen.set(key, uri);
        }
        return Array.from(seen.values());
    });
}

// extHostWorkspace.ts `findFiles`: `undefined`/`null` on `exclude` mean different things. `null` searches the
// `files.exclude` folders too; an unset exclude honors `files.exclude` (`ExcludeSettingOptions.FilesExclude`)
// but not `search.exclude`. The legacy caller never respects `.gitignore` (`useIgnoreFiles.local = false`).
function findFilesLegacy(include, exclude, maxResults, token) {
    let excludePattern = '';
    let useFileExcludes = true;
    if (exclude === null) {
        useFileExcludes = false;
    } else if (exclude !== undefined) {
        excludePattern = typeof exclude === 'string' ? exclude : parseGlobPattern(exclude).pattern;
    }
    const options = {
        exclude: excludePattern === '' ? [] : [excludePattern],
        maxResults,
        useExcludeSettings: useFileExcludes ? ExcludeSettingOptions.FilesExclude : ExcludeSettingOptions.None,
        useIgnoreFiles: { local: false },
    };
    return findFilesImpl('include', include, options, token);
}

// extHostWorkspace.ts `_activeSearchCallbacks`: the `findTextInFiles` progress sinks, keyed by the request
// id the query carries. The host pushes each file match at `$handleTextSearchResult [match, requestId]`.
const activeTextSearchCallbacks = new Map();
let nextTextSearchRequestId = 1;

// extHostWorkspace.ts `findTextInFiles`: one text query over the include's folder, the options mapped to an
// `ITextQueryBuilderOptions`, and each match sent to the caller as a `TextSearchMatch`/`TextSearchContext`.
function findTextInFilesBase(query, options, callback, token) {
    if (token && token.isCancellationRequested) return Promise.resolve({ limitHit: false });
    const requestId = nextTextSearchRequestId++;
    let isCanceled = false;
    if (token && typeof token.onCancellationRequested === 'function') {
        token.onCancellationRequested(() => { isCanceled = true; });
    }
    activeTextSearchCallbacks.set(requestId, payload => {
        if (isCanceled) return;
        const uri = Uri.revive(payload.resource);
        for (const raw of payload.results || []) {
            callback(textSearchProgress(raw, uri));
        }
    });
    const include = options.include !== undefined ? parseGlobPattern(options.include) : undefined;
    const excludePattern = typeof options.exclude === 'string' ? options.exclude : (options.exclude ? parseGlobPattern(options.exclude).pattern : undefined);
    const queryOptions = {
        ignoreSymlinks: typeof options.followSymlinks === 'boolean' ? !options.followSymlinks : undefined,
        disregardIgnoreFiles: typeof options.useIgnoreFiles === 'boolean' ? !options.useIgnoreFiles : undefined,
        disregardGlobalIgnoreFiles: typeof options.useGlobalIgnoreFiles === 'boolean' ? !options.useGlobalIgnoreFiles : undefined,
        disregardParentIgnoreFiles: typeof options.useParentIgnoreFiles === 'boolean' ? !options.useParentIgnoreFiles : undefined,
        disregardExcludeSettings: typeof options.useDefaultExcludes === 'boolean' ? !options.useDefaultExcludes : true,
        disregardSearchExcludeSettings: typeof options.useSearchExclude === 'boolean' ? !options.useSearchExclude : true,
        fileEncoding: options.encoding,
        maxResults: options.maxResults,
        previewOptions: options.previewOptions || { matchLines: 100, charsPerLine: 10000 },
        surroundingContext: options.afterContext,
        includePattern: include ? include.pattern : undefined,
        excludePattern: excludePattern ? [{ pattern: excludePattern }] : undefined,
    };
    const folder = include && include.folder ? uriComponents(include.folder) : null;
    const settle = () => activeTextSearchCallbacks.delete(requestId);
    return rpc('MainThreadWorkspace', '$startTextSearch', query, folder, queryOptions, requestId).then(result => {
        settle();
        return { limitHit: !isCanceled && !!(result && result.limitHit) };
    }, error => {
        settle();
        throw error;
    });
}

// extHostWorkspace.ts `findTextInFiles`'s progress callback: a match carries the preview text and the ranges
// (source and preview), a context line its text and line number.
function textSearchProgress(raw, uri) {
    const locations = Array.isArray(raw.rangeLocations) ? raw.rangeLocations : (raw.rangeLocations ? [raw.rangeLocations] : []);
    // search.ts `resultIsMatch`: both a truthy `rangeLocations` and a truthy `previewText` mark a match;
    // anything else is a context line.
    if (raw.rangeLocations && raw.previewText) {
        return {
            uri,
            preview: { text: raw.previewText, matches: locations.map(m => new Range(m.preview.startLineNumber, m.preview.startColumn, m.preview.endLineNumber, m.preview.endColumn)) },
            ranges: locations.map(location => new Range(location.source.startLineNumber, location.source.startColumn, location.source.endLineNumber, location.source.endColumn)),
        };
    }
    return { uri, text: raw.text, lineNumber: raw.lineNumber };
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

    // extHost.api.impl.ts `workspaceFile`: the `.code-workspace` file of a workspace window, from the
    // workspace data's `configuration` (undefined for a single folder or an empty window).
    get workspaceFile() {
        const configuration = state.workspace && state.workspace.configuration;
        return configuration ? Uri.revive(configuration) : undefined;
    },

    get name() {
        return state.workspaceName || undefined;
    },

    // extHost.api.impl.ts `isAgentManaged`: `!!initData.environment.isSessionsWindow`, false on a normal
    // (non-agent) window — the api-tests single-folder run reads it as `false`.
    get isAgentManaged() {
        const environment = state.session && state.session.environment;
        return !!(environment && environment.isSessionsWindow);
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
        // extHostConfiguration.ts `getConfiguration`: the API's configuration is the merge of every
        // layer MainThreadConfiguration's `IConfigurationData` carries, not one raw layer. The old code
        // walked `state.configuration` (the `{defaults, policy, application, userLocal, userRemote,
        // workspace, folders, layout}` envelope) as if it were the resolved values, so a setting read
        // through `getConfiguration('farboo')` found nothing (`config0`, `nested.config1` came back
        // undefined) and the `[lang]` override block was never reachable. Merge the layers' `contents`
        // (each nested; the host's `ConfigurationModel.to_json` keeps it so), in resolution order.
        const tree = mergedConfiguration();
        const selected = section ? lookUpConfiguration(tree, section) : tree;
        const result = {
            has(key) {
                return typeof lookUpConfiguration(selected, key) !== 'undefined';
            },
            get(key, defaultValue) {
                const value = lookUpConfiguration(selected, key);
                return typeof value === 'undefined' ? defaultValue : value;
            },
            inspect(key) {
                const full = section ? `${section}.${key}` : key;
                const value = lookUpConfiguration(tree, full);
                return { key: full, defaultValue: value, globalValue: undefined, workspaceValue: undefined, workspaceFolderValue: undefined };
            },
            update(key, value, target) {
                const full = section ? `${section}.${key}` : key;
                return rpc('MainThreadConfiguration', '$updateConfigurationOption', target || ConfigurationTarget.Global, full, value, { resource });
            },
        };
        // extHostConfiguration.ts `mixin(result, config, false)`: the section's resolved values become
        // the object's own properties (so `config['config0']` reads the value), without shadowing the
        // methods. `Object.freeze` is upstream's freeze: assigning a property throws in strict mode.
        if (selected && typeof selected === 'object') {
            for (const key of Object.keys(selected)) {
                if (!(key in result)) result[key] = selected[key];
            }
        }
        return Object.freeze(result);
    },

    // extHost.api.impl.ts `openTextDocument`: a string becomes a file uri, a Uri is used as is, an
    // options object (or no argument) creates a new untitled document (`$tryCreateDocument`), anything
    // else is an illegal argument. The uri is then opened through `ensureDocumentData`.
    openTextDocument(uriOrFileNameOrOptions, options) {
        options = options !== undefined ? options : uriOrFileNameOrOptions;
        let uriPromise;
        if (typeof uriOrFileNameOrOptions === 'string') {
            uriPromise = Promise.resolve(Uri.file(uriOrFileNameOrOptions));
        } else if (isUri(uriOrFileNameOrOptions)) {
            uriPromise = Promise.resolve(uriOrFileNameOrOptions);
        } else if (!options || typeof options === 'object') {
            uriPromise = rpc('MainThreadDocuments', '$tryCreateDocument', options || {}).then(data => Uri.revive(data));
        } else {
            return Promise.reject(new Error('illegal argument - uriOrFileNameOrOptions'));
        }
        return uriPromise.then(uri => ensureDocumentData(uri, options));
    },

    applyEdit(edit, options) {
        // extHostBulkEdits.ts `applyWorkspaceEdit`: the façade's `WorkspaceEdit` entries convert to the
        // parent's `IWorkspaceEditDto` (`extHostTypeConverters.WorkspaceEdit.from`). The parent's
        // MainThreadBulkEdits serves `$tryApplyWorkspaceEdit(dto, undoRedoGroupId?, isRefactoring?,
        // undoStopBefore?, undoStopAfter?)` and answers whether the edit applied.
        const metadata = options || {};
        return rpc('MainThreadBulkEdits', '$tryApplyWorkspaceEdit', workspaceEditDto(edit), undefined, false, metadata.undoStopBefore, metadata.undoStopAfter).then(r => r);
    },

    // extHostWorkspace.ts `save(uri)`: saves a resource and answers the saved Uri, or undefined when
    // the parent saved nothing. The parent's MainThreadWorkspace `$save` returns the saved Uri DTO.
    save(uri) {
        return rpc('MainThreadWorkspace', '$save', uriComponents(uri)).then(r => r ? Uri.revive(r) : undefined);
    },

    saveAll(includeUntitled) {
        // extHostWorkspace.ts `saveAll`: the parent's boolean is the result — a cancelled or failed
        // save must stay `false` for the caller.
        return rpc('MainThreadWorkspace', '$saveAll', includeUntitled).then(ok => !!ok);
    },

    getWorkspaceFolder(uri) {
        const folders = facadeWorkspaceFolders();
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

    // extHostWorkspace.ts `createFileSystemWatcher`: the returned object's `onDidCreate`/`onDidChange`/
    // `onDidDelete` are event subscriptions (functions), and a flag that asks to ignore an event yields
    // one that never fires. Returning the `EventEmitter` itself instead of its `.event` made
    // `watcher.onDidCreate(fn)` throw `not a function` (extension-editing did exactly that).
    createFileSystemWatcher(globPattern, ignoreCreateEvents, ignoreChangeEvents, ignoreDeleteEvents) {
        const never = () => new Disposable();
        return {
            ignoreCreateEvents: !!ignoreCreateEvents,
            ignoreChangeEvents: !!ignoreChangeEvents,
            ignoreDeleteEvents: !!ignoreDeleteEvents,
            onDidCreate: ignoreCreateEvents ? never : onDidCreateFiles.event,
            onDidChange: never,
            onDidDelete: ignoreDeleteEvents ? never : onDidDeleteFiles.event,
            dispose() {},
        };
    },

    findFiles(include, exclude, maxResults, token) {
        return findFilesLegacy(include, exclude, maxResults, token);
    },

    // extHostWorkspace.ts `findFiles2`: the proposed twin of `findFiles`; the file patterns and the options
    // (exclude, exclude settings, ignore files, follow-symlinks, case) drive the same `_findFilesImpl`.
    findFiles2(filePatterns, options, token) {
        return findFilesImpl('filePatterns', filePatterns, options, token);
    },

    // extHost.api.impl.ts `findTextInFiles`: the options are optional — a function in their place is the
    // callback, with the token shifted right. Each match streams through the callback.
    findTextInFiles(query, optionsOrCallback, callbackOrToken, token) {
        let options;
        let callback;
        if (optionsOrCallback && typeof optionsOrCallback === 'object') {
            options = optionsOrCallback;
            callback = callbackOrToken;
        } else {
            options = {};
            callback = optionsOrCallback;
            token = callbackOrToken;
        }
        return findTextInFilesBase(query, options || {}, callback, token);
    },

    findTextDocument(uri) {
        const key = isUri(uri) ? uri.toString() : String(uri);
        return makeTextDocument(key);
    },

    updateWorkspaceFolders(start, deleteCount, ...workspaceFoldersToAdd) {
        return rpc('MainThreadWorkspace', '$updateWorkspaceFolders', start, deleteCount, workspaceFoldersToAdd).then(r => r);
    },

    // extHostWorkspace.ts `decode`/`encode` with `toEncodeDecodeParameters`: `args` carries an optional `uri`
    // (as its `UriComponents`) and an optional `encoding` string. The host detects, resolves and converts the
    // bytes itself (`$decodeText`/`$encodeText`), so the guest never needs the full encoding set: the buffer goes
    // out as `{"$vsbuffer": base64}` and an encode comes back as bytes (the wire reply lands as a `Uint8Array`).
    decode(content, args) {
        const [uri, options] = encodeDecodeParameters(args);
        return rpc('MainThreadWorkspace', '$decodeText', uri, options, { $vsbuffer: fsBase64(fsToBuffer(content)) });
    },

    encode(content, args) {
        const [uri, options] = encodeDecodeParameters(args);
        // Upstream `extHostWorkspace.encode` answers `VSBuffer.fromString(...).buffer`, which is a Node `Buffer`
        // on the Node host; its `toString()` is the decoded text, and the API test asserts exactly that.
        return rpc('MainThreadWorkspace', '$encodeText', uri, options, String(content)).then(bytes => Buffer.from(bytes));
    },

    onDidChangeWorkspaceFolders: workspaceFoldersChanged.event,
    onDidChangeConfiguration: onDidChangeConfiguration.event,
    onDidOpenTextDocument: onDidOpenTextDocument.event,
    onDidCloseTextDocument: onDidCloseTextDocument.event,
    onDidChangeTextDocument: onDidChangeTextDocument.event,
    onDidSaveTextDocument: onDidSaveTextDocument.event,
    onWillSaveTextDocument: onWillSaveTextDocument.event,
    onDidCreateFiles: onDidCreateFiles.event,
    onWillCreateFiles: onWillCreateFiles.event,
    onWillDeleteFiles: onWillDeleteFiles.event,
    onWillRenameFiles: onWillRenameFiles.event,
    onDidDeleteFiles: onDidDeleteFiles.event,
    onDidRenameFiles: onDidRenameFiles.event,
    onDidGrantWorkspaceTrust: onDidGrantWorkspaceTrust.event,

    get fs() {
        return fsFacade;
    },

    registerTextDocumentContentProvider(scheme, provider) {
        return registerTextDocumentContentProviderImpl(scheme, provider);
    },

    registerFileSystemProvider(scheme, provider, options) {
        return registerFileSystemProviderImpl(scheme, provider, options);
    },
};

const diagnosticsMap = new Map();
let diagnosticCollectionIdPool = 0;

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
const hoverProviders = new Map();
const referenceProviders = new Map();
const codeLensProviders = new Map();
const signatureHelpProviders = new Map();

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
    // extHostTypeConverters.CodeAction.from: a facade `WorkspaceEdit` is converted by `workspaceEditDto`
    // (a plain `{ edits }` object is not a WorkspaceEdit, so it never matched the old shape check and
    // quick fixes with an `edit` but no command could not change the document).
    if (action.edit) {
        const edit = workspaceEditDto(action.edit);
        if (edit && Array.isArray(edit.edits)) dto.edit = { edits: edit.edits };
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
    // extHostLanguageFeatures.ts `provideCodeActions`: the context's diagnostics are the extension's
    // own markers for the resource that the requested range intersects, not anything the parent sent.
    // The lookup uses `Uri.toString()`, the key `createDiagnosticCollection().set` stores under (which
    // differs from `uriKeyOf` for a scheme-only URI like `ttt:path.far`).
    const diagnosticsKey = Uri.revive(uri).toString();
    const diagnostics = [];
    for (const perUri of diagnosticsMap.values()) {
        const list = perUri.get(diagnosticsKey);
        if (!list) continue;
        for (const diagnostic of list) {
            if (range.intersection(diagnostic.range)) diagnostics.push(diagnostic);
        }
    }
    const ctx = {
        diagnostics,
        trigger: (context && context.trigger) || 1,
        only: context && typeof context.only === 'string' && context.only !== '@@none@@' ? new CodeActionKind(context.only) : undefined,
    };
    const finish = (actions) => {
        const list = (actions || []).filter(a => a && typeof a.title === 'string' || (a && typeof a.command === 'string'));
        if (list.length === 0) return { cacheId: 0, actions: [] };
        const cacheId = nextCodeActionCacheId++;
        codeActionCaches.set(cacheId, list);
        return { cacheId, actions: list.map((a, i) => codeActionToDto(typeof a === 'string' ? { title: a, command: a } : a, cacheId, i)) };
    };
    // A synchronous provider answers inside the call; a promise-returning provider is awaited. Both
    // reach the parent (extHostLanguageFeatures.ts awaits `provideCodeActions`).
    const result = provider.provideCodeActions(document, range, ctx, staticCancellationToken);
    return result && typeof result.then === 'function' ? result.then(finish) : finish(result);
});

registerHostHandler('ExtHostLanguageFeatures', '$releaseCodeActions', ([handle, cacheId]) => {
    codeActionCaches.delete(cacheId);
});

// MainThreadLanguageFeatures `$provideFoldingRanges`: the folding range providers of a document, as
// the parent's `%provideFoldingRanges(handle, uri, context)` asks (extHostLanguageFeatures.ts), the
// result feeding `folding.ts`'s syntax-region folding and the `vscode.executeFoldingRangeProvider`
// command. A provider that returns `null` contributes nothing.
registerHostHandler('ExtHostLanguageFeatures', '$provideFoldingRanges', async ([handle, uri, context]) => {
    const provider = foldingRangeProviders.get(handle);
    const document = makeTextDocument(uriKeyOf(uri));
    if (!provider || !document || typeof provider.provideFoldingRanges !== 'function') return undefined;
    const ranges = await provider.provideFoldingRanges(document, context || {}, staticCancellationToken);
    if (!ranges) return undefined;
    return ranges.map(foldingRangeToDto);
});

// MainThreadLanguageFeatures `$provideHover`: a hover provider's `IHoverDto[]` (extHostLanguageFeatures
// `HoverAdapter.provideHover`), the result the parent's content hover renders.
registerHostHandler('ExtHostLanguageFeatures', '$provideHover', async ([handle, uri, position]) => {
    const provider = hoverProviders.get(handle);
    const document = makeTextDocument(uriKeyOf(uri));
    if (!provider || !document || typeof provider.provideHover !== 'function') return undefined;
    const result = await provider.provideHover(document, positionFromDto(position), staticCancellationToken);
    if (!result) return undefined;
    const hovers = Array.isArray(result) ? result : [result];
    return hovers.map(hoverToDto);
});

// MainThreadLanguageFeatures `$provideReferences`: a reference provider's `ILocationDto[]`
// (extHostLanguageFeatures `ReferenceAdapter.provideReferences`).
registerHostHandler('ExtHostLanguageFeatures', '$provideReferences', async ([handle, uri, position, context]) => {
    const provider = referenceProviders.get(handle);
    const document = makeTextDocument(uriKeyOf(uri));
    if (!provider || !document || typeof provider.provideReferences !== 'function') return undefined;
    const result = await provider.provideReferences(document, positionFromDto(position), context || {}, staticCancellationToken);
    if (!result) return undefined;
    const locations = Array.isArray(result) ? result : [result];
    return locations.map(locationToDto);
});

// MainThreadLanguageFeatures `$provideCodeLenses`/`$resolveCodeLens`: a code lens provider's
// `{ cacheId?, lenses }` (extHostLanguageFeatures `CodeLensAdapter`), and the resolve the parent asks
// when a lens carries no command.
registerHostHandler('ExtHostLanguageFeatures', '$provideCodeLenses', async ([handle, uri]) => {
    const provider = codeLensProviders.get(handle);
    const document = makeTextDocument(uriKeyOf(uri));
    if (!provider || !document || typeof provider.provideCodeLenses !== 'function') return undefined;
    const result = await provider.provideCodeLenses(document, staticCancellationToken);
    if (!result || !Array.isArray(result.lenses) || result.lenses.length === 0) return undefined;
    return { lenses: result.lenses.map(codeLensToDto) };
});

registerHostHandler('ExtHostLanguageFeatures', '$resolveCodeLens', async ([handle, lens]) => {
    const provider = codeLensProviders.get(handle);
    if (!provider || typeof provider.resolveCodeLens !== 'function') return lens;
    const resolved = await provider.resolveCodeLens(codeLensFromDto(lens), staticCancellationToken);
    return resolved ? codeLensToDto(resolved) : lens;
});

// MainThreadLanguageFeatures `$provideSignatureHelp`: a signature help provider's `ISignatureHelpDto`
// (extHostLanguageFeatures `SignatureHelpAdapter`), the first provider with an answer that the parent's
// parameter hints render.
registerHostHandler('ExtHostLanguageFeatures', '$provideSignatureHelp', async ([handle, uri, position, context]) => {
    const provider = signatureHelpProviders.get(handle);
    const document = makeTextDocument(uriKeyOf(uri));
    if (!provider || !document || typeof provider.provideSignatureHelp !== 'function') return undefined;
    const result = await provider.provideSignatureHelp(document, positionFromDto(position), context || {}, staticCancellationToken);
    if (!result) return undefined;
    return signatureHelpToDto(result);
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
    // extHostDocuments.ts `setTextDocumentLanguage`: `$changeLanguage` on the parent, which fires
    // `$acceptModelLanguageChanged` (the facade's close/open around the language update). The
    // document the promise resolves with is the same api object, already carrying the new language.
    setTextDocumentLanguage(document, languageId) {
        return rpc('MainThreadLanguages', '$changeLanguage', uriComponents(document.uri), languageId).then(() => document);
    },

    createDiagnosticCollection(name) {
        // extHostDiagnostics.ts `createDiagnosticCollection`: an unnamed collection gets a generated
        // unique owner (`_generated_diagnostic_collection_name_#<n>`), so two unnamed collections of one
        // extension never collide (keying by the extension id made the second overwrite the first).
        const owner = name || ('_generated_diagnostic_collection_name_#' + diagnosticCollectionIdPool++);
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
        const handle = nextProviderHandle++;
        codeLensProviders.set(handle, provider);
        rpc('MainThreadLanguageFeatures', '$registerCodeLensSupport', handle, selectorToDto(selector));
        return new Disposable(() => {
            codeLensProviders.delete(handle);
            rpc('MainThreadLanguageFeatures', '$unregister', handle).catch(() => {});
        });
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
        const handle = nextProviderHandle++;
        hoverProviders.set(handle, provider);
        rpc('MainThreadLanguageFeatures', '$registerHoverProvider', handle, selectorToDto(selector));
        return new Disposable(() => {
            hoverProviders.delete(handle);
            rpc('MainThreadLanguageFeatures', '$unregister', handle).catch(() => {});
        });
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
        const handle = nextProviderHandle++;
        referenceProviders.set(handle, provider);
        rpc('MainThreadLanguageFeatures', '$registerReferenceSupport', handle, selectorToDto(selector));
        return new Disposable(() => {
            referenceProviders.delete(handle);
            rpc('MainThreadLanguageFeatures', '$unregister', handle).catch(() => {});
        });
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

    // extHost.api.impl.ts: the third argument is either a metadata object or the trigger characters
    // spread as separate strings; both reach the parent as one metadata object under
    // `$registerSignatureHelpProvider(handle, selector, metadata)`.
    registerSignatureHelpProvider(selector, provider, ...signatureHelpMetadata) {
        const handle = nextProviderHandle++;
        signatureHelpProviders.set(handle, provider);
        const metadata = signatureHelpMetadata.length === 1 && signatureHelpMetadata[0] && typeof signatureHelpMetadata[0] === 'object'
            ? signatureHelpMetadata[0]
            : { triggerCharacters: signatureHelpMetadata.flat() };
        rpc('MainThreadLanguageFeatures', '$registerSignatureHelpProvider', handle, selectorToDto(selector), metadata);
        return new Disposable(() => {
            signatureHelpProviders.delete(handle);
            rpc('MainThreadLanguageFeatures', '$unregister', handle).catch(() => {});
        });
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

// ---------------------------------------------------------------------------------------------
// Debug breakpoints (MainThreadDebugService): upstream `extHostDebugService.ts`. `addBreakpoints`/
// `removeBreakpoints` keep the API list in the extension host and fire `onDidChangeBreakpoints`
// locally (synchronously, before the DTOs reach the parent); `$acceptBreakpointsDelta` folds in
// breakpoints the debug UI or another extension changed and fires the event again for those.
// ---------------------------------------------------------------------------------------------

let breakpointIdGen = 0;
const breakpointIds = new WeakMap();

class Breakpoint {
    constructor(enabled = true, condition, hitCondition, logMessage, mode) {
        this.enabled = enabled;
        this.condition = condition;
        this.hitCondition = hitCondition;
        this.logMessage = logMessage;
        this.mode = mode;
    }
    // extHostTypes.ts `Breakpoint.id`: a stable id, generated once per breakpoint.
    get id() {
        let id = breakpointIds.get(this);
        if (!id) {
            id = 'rscode-bp-' + (++breakpointIdGen);
            breakpointIds.set(this, id);
        }
        return id;
    }
}

export class SourceBreakpoint extends Breakpoint {
    constructor(location, enabled, condition, hitCondition, logMessage, mode) {
        super(enabled, condition, hitCondition, logMessage, mode);
        if (location === null || location === undefined) throw new Error('location');
        this.location = location;
    }
}

export class FunctionBreakpoint extends Breakpoint {
    constructor(functionName, enabled, condition, hitCondition, logMessage, mode) {
        super(enabled, condition, hitCondition, logMessage, mode);
        this.functionName = functionName;
    }
}

export class DataBreakpoint extends Breakpoint {
    constructor(label, dataId, canPersist = false, enabled, condition, hitCondition, logMessage, mode) {
        super(enabled, condition, hitCondition, logMessage, mode);
        this.label = label;
        this.dataId = dataId;
        this.canPersist = canPersist;
    }
}

const breakpointMap = new Map();
const breakpointsChanged = new EventEmitter();
function fireBreakpointChanges(added, removed, changed) {
    breakpointsChanged.fire(Object.freeze({ added, removed, changed }));
}
function setBreakpointId(bp, id) {
    breakpointIds.set(bp, id);
    return bp;
}

// extHostDebugService.ts `$acceptBreakpointsDelta`: the API object a delta entry describes. The id is
// the one the parent knows the breakpoint by, so `breakpointMap` keys stay aligned with the parent.
function breakpointFromDto(bpd) {
    let bp;
    if (bpd.type === 'function') {
        bp = new FunctionBreakpoint(bpd.functionName, bpd.enabled, bpd.condition, bpd.hitCondition, bpd.logMessage, bpd.mode);
    } else if (bpd.type === 'data') {
        bp = new DataBreakpoint(bpd.label, bpd.dataId, bpd.canPersist, bpd.enabled, bpd.condition, bpd.hitCondition, bpd.logMessage, bpd.mode);
    } else {
        bp = new SourceBreakpoint(new Location(Uri.revive(bpd.uri), new Range(bpd.line, bpd.character, bpd.line, bpd.character)), bpd.enabled, bpd.condition, bpd.hitCondition, bpd.logMessage, bpd.mode);
    }
    return setBreakpointId(bp, bpd.id);
}

registerHostHandler('ExtHostDebugService', '$acceptBreakpointsDelta', (delta) => {
    const added = [];
    const removed = [];
    const changed = [];
    for (const bpd of (delta && delta.added) || []) {
        const id = bpd.id;
        if (id && !breakpointMap.has(id)) {
            const bp = breakpointFromDto(bpd);
            breakpointMap.set(id, bp);
            added.push(bp);
        }
    }
    for (const id of (delta && delta.removed) || []) {
        const bp = breakpointMap.get(id);
        if (bp) {
            breakpointMap.delete(id);
            removed.push(bp);
        }
    }
    for (const bpd of (delta && delta.changed) || []) {
        const bp = bpd.id ? breakpointMap.get(bpd.id) : undefined;
        if (!bp) continue;
        if (bp instanceof FunctionBreakpoint && bpd.type === 'function') {
            bp.enabled = bpd.enabled;
            bp.condition = bpd.condition;
            bp.hitCondition = bpd.hitCondition;
            bp.logMessage = bpd.logMessage;
            bp.functionName = bpd.functionName;
        } else if (bp instanceof SourceBreakpoint && bpd.type !== 'function' && bpd.type !== 'data') {
            bp.enabled = bpd.enabled;
            bp.condition = bpd.condition;
            bp.hitCondition = bpd.hitCondition;
            bp.logMessage = bpd.logMessage;
            if (bpd.line !== undefined) bp.location = new Location(Uri.revive(bpd.uri), new Range(bpd.line, bpd.character, bpd.line, bpd.character));
        }
        changed.push(bp);
    }
    if (added.length || removed.length || changed.length) fireBreakpointChanges(added, removed, changed);
});

// extHostDebugService.ts `addBreakpoints`: filter the new ones, fire the local change, then the DTOs.
function addBreakpoints(breakpoints0) {
    const breakpoints = (breakpoints0 || []).filter(bp => {
        const id = bp.id;
        if (!breakpointMap.has(id)) {
            breakpointMap.set(id, bp);
            return true;
        }
        return false;
    });
    fireBreakpointChanges(breakpoints, [], []);
    const dtos = [];
    const byUri = new Map();
    for (const bp of breakpoints) {
        if (bp instanceof SourceBreakpoint) {
            const key = bp.location.uri.toString();
            let dto = byUri.get(key);
            if (!dto) {
                dto = { type: 'sourceMulti', uri: bp.location.uri, lines: [] };
                byUri.set(key, dto);
                dtos.push(dto);
            }
            dto.lines.push({ id: bp.id, enabled: bp.enabled, condition: bp.condition, hitCondition: bp.hitCondition, logMessage: bp.logMessage, line: bp.location.range.start.line, character: bp.location.range.start.character, mode: bp.mode });
        } else if (bp instanceof FunctionBreakpoint) {
            dtos.push({ type: 'function', id: bp.id, enabled: bp.enabled, hitCondition: bp.hitCondition, logMessage: bp.logMessage, condition: bp.condition, functionName: bp.functionName, mode: bp.mode });
        } else if (bp instanceof DataBreakpoint) {
            dtos.push({ type: 'data', id: bp.id, label: bp.label, dataId: bp.dataId, canPersist: bp.canPersist, enabled: bp.enabled, hitCondition: bp.hitCondition, condition: bp.condition, logMessage: bp.logMessage, mode: bp.mode });
        }
    }
    return rpc('MainThreadDebugService', '$registerBreakpoints', dtos).then(() => undefined);
}

// extHostDebugService.ts `removeBreakpoints`: drop the tracked ones, fire the local change, unregister.
function removeBreakpoints(breakpoints0) {
    const breakpoints = (breakpoints0 || []).filter(bp => breakpointMap.delete(bp.id));
    fireBreakpointChanges([], breakpoints, []);
    const ids = (type) => breakpoints.filter(bp => bp instanceof type).map(bp => bp.id);
    return rpc('MainThreadDebugService', '$unregisterBreakpoints', ids(SourceBreakpoint), ids(FunctionBreakpoint), ids(DataBreakpoint)).then(() => undefined);
}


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
    get breakpoints() { return Array.from(breakpointMap.values()); },
    addBreakpoints(breakpoints) { return addBreakpoints(breakpoints); },
    removeBreakpoints(breakpoints) { return removeBreakpoints(breakpoints); },
    onDidChangeActiveDebugSession: new EventEmitter().event,
    onDidStartDebugSession: debugSessionsStarted.event,
    onDidTerminateDebugSession: debugSessionsTerminated.event,
    onDidReceiveDebugSessionCustomEvent: new EventEmitter().event,
    onDidChangeBreakpoints: breakpointsChanged.event,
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
                // extHostExtensionService.ts `Extension.activate`: `activateByIdWithErrors(identifier, { startup:
                // false, extensionId: origin, activationEvent: 'api' })`. The wire carries the `{ value, _lower }`
                // identifier the guest registry parses; the reason's shape matches the one upstream sends.
                const identifier = { value: data.id, _lower: String(data.id).toLowerCase() };
                const reason = { startup: false, extensionId: identifier, activationEvent: 'api' };
                return rpc('MainThreadExtensionService', '$activateExtension', identifier, reason).then(() => undefined);
            },
        };
    },

    get all() {
        return Object.keys(state.extensions || {}).map(id => extensions.getExtension(id));
    },

    onDidChange: new EventEmitter().event,
};

const telemetryEnabledChanged = new EventEmitter();

const powerSuspend = new EventEmitter();
const powerResume = new EventEmitter();
const powerBattery = new EventEmitter();
const powerThermal = new EventEmitter();
const powerSpeedLimit = new EventEmitter();
const powerShutdown = new EventEmitter();
const powerLockScreen = new EventEmitter();
const powerUnlockScreen = new EventEmitter();

// MainThreadPower's events reach the host as `ExtHostPower.$on*` (extHostPower.ts's proxy callbacks;
// port/tools ... workbench/power.rs forwards powerMonitor's). The names and payloads are the ones
// nativeHostMainService.ts sends, so the facade fires them straight into the matching emitter.
registerHostHandler('ExtHostPower', '$onDidSuspend', () => { powerSuspend.fire(undefined); });
registerHostHandler('ExtHostPower', '$onDidResume', () => { powerResume.fire(undefined); });
registerHostHandler('ExtHostPower', '$onDidChangeOnBatteryPower', ([isOnBattery]) => { powerBattery.fire(isOnBattery); });
registerHostHandler('ExtHostPower', '$onDidChangeThermalState', ([state]) => { powerThermal.fire(state); });
registerHostHandler('ExtHostPower', '$onDidChangeSpeedLimit', ([limit]) => { powerSpeedLimit.fire(limit); });
registerHostHandler('ExtHostPower', '$onWillShutdown', () => { powerShutdown.fire(undefined); });
registerHostHandler('ExtHostPower', '$onDidLockScreen', () => { powerLockScreen.fire(undefined); });
registerHostHandler('ExtHostPower', '$onDidUnlockScreen', () => { powerUnlockScreen.fire(undefined); });

// extHost.api.impl.ts `env.power` over ExtHostPower: the queries proxy MainThreadPower, and
// startPowerSaveBlocker returns the {id, isStarted, dispose} shape whose dispose stops by id.
const envPower = {
    get onDidSuspend() { return powerSuspend.event; },
    get onDidResume() { return powerResume.event; },
    get onDidChangeOnBatteryPower() { return powerBattery.event; },
    get onDidChangeThermalState() { return powerThermal.event; },
    get onDidChangeSpeedLimit() { return powerSpeedLimit.event; },
    get onWillShutdown() { return powerShutdown.event; },
    get onDidLockScreen() { return powerLockScreen.event; },
    get onDidUnlockScreen() { return powerUnlockScreen.event; },
    getSystemIdleState(idleThresholdSeconds) {
        return rpc('MainThreadPower', '$getSystemIdleState', idleThresholdSeconds);
    },
    getSystemIdleTime() { return rpc('MainThreadPower', '$getSystemIdleTime'); },
    getCurrentThermalState() { return rpc('MainThreadPower', '$getCurrentThermalState'); },
    isOnBatteryPower() { return rpc('MainThreadPower', '$isOnBatteryPower'); },
    async startPowerSaveBlocker(type) {
        const id = await rpc('MainThreadPower', '$startPowerSaveBlocker', type);
        const isSupported = id >= 0;
        let disposed = false;
        return {
            id,
            get isStarted() { return isSupported && !disposed; },
            dispose() {
                if (isSupported && !disposed) {
                    disposed = true;
                    rpc('MainThreadPower', '$stopPowerSaveBlocker', id);
                }
            },
        };
    },
};

// extHostTypes.ts `TelemetryLogger` behind `env.createTelemetryLogger` (extHostTelemetry.ts). The
// port keeps telemetry inert, so the logger reports both usage and errors disabled and the sender is
// never called; the built-in extensions' bundled `@vscode/extension-telemetry` builds one in its
// constructor, so its absence made them fail to activate with `not a function`.
function makeTelemetryLogger() {
    const onDidChangeEnableStates = new EventEmitter();
    return {
        get isUsageEnabled() { return false; },
        get isErrorsEnabled() { return false; },
        logUsage(_eventName, _data) {},
        logError(_eventOrError, _data) {},
        onDidChangeEnableStates: onDidChangeEnableStates.event,
        dispose() {},
    };
}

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
    // (port.anchor subscribes to onDidChangeTelemetryEnabled at activation scope and crashed
    // on the missing function; a never-firing event keeps the subscription honest).
    get isTelemetryEnabled() { return false; },
    get onDidChangeTelemetryEnabled() { return telemetryEnabledChanged.event; },
    get logLevel() { return 2; },
    get onDidChangeLogLevel() { return new EventEmitter().event; },
    createTelemetryLogger(sender, options) {
        return makeTelemetryLogger(sender, options);
    },
    openExternal(target) {
        return rpc('MainThreadWindow', '$openUri', isUri(target) ? target.toString() : String(target)).then(r => !!r);
    },
    asExternalUri(target) {
        return Promise.resolve(Uri.revive(target));
    },
    // extHost.api.impl.ts gates `env.power` on the `environmentPower` proposal; the descriptor it
    // reads is the activating extension's, same as the rest of the facade's proposal gates.
    get power() {
        proposed('environmentPower');
        return envPower;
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
    OverviewRulerLane,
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
    SourceBreakpoint,
    FunctionBreakpoint,
    DataBreakpoint,
    DocumentDropOrPasteEditKind,
    TerminalCompletionItemKind,
    ExternalUriOpenerPriority,
    CompletionItem,
    MarkdownString,
    SnippetString,
    SnippetTextEdit,
    FileType,
    FileChangeType,
    FileSystemError,
    ViewColumn,
    EndOfLine,
    TextDocumentSaveReason,
    ExcludeSettingOptions,
    RelativePattern,
    ConfigurationTarget,
    TreeItemCollapsibleState,
    TreeItem,
    QuickPickItemKind,
    QuickInputButtons,
    StatusBarAlignment,
    InputBoxValidationSeverity,
    ProgressLocation,
    TerminalExitReason,
    EnvironmentVariableMutatorType,
    TerminalShellExecutionCommandLineConfidence,
    UIKind,
    ExtensionMode,
    ExtensionKind,
    LogLevel,
    TextEditorSelectionChangeKind,
    TabInputText,
    TabInputTextDiff,
    TabInputTextMerge,
    TabInputCustom,
    TabInputWebview,
    TabInputNotebook,
    TabInputNotebookDiff,
    TabInputTerminal,
    TabInputInteractiveWindow,
    TabInputChat,
    TabInputTextMultiDiff,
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
