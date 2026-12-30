// Node `path` builtin, v1 subset (design §6.3, FR-009): the posix path surface, ported from Node's
// lib/path.js. llrt's native `path` module has the core functions but no `posix`/`win32` objects,
// and `which` (a vscode.git dependency) reads `path.posix.sep` at module scope, so this shim
// shadows the native module. `posix` is the module object itself, as upstream. `win32` is the same
// functions with win32 separators: the win32 path SEMANTICS (drive letters, UNC roots) are not
// implemented — that delta is recorded in port/notes.md; nothing on darwin/Linux consumes
// `path.win32` beyond constants. Evaluated as a plain script by the `path` JsBuiltin ModuleDef;
// the returned object becomes the module's exports.
(function () {
    'use strict';

    function validateString(value, name) {
        if (typeof value !== 'string') {
            throw new TypeError('The "' + name + '" argument must be of type string. Received type ' + typeof value);
        }
    }

    function isPathSeparator(code) {
        return code === '/';
    }

    // Node lib/path.js normalizeStringPosix: resolves . and .. segments; allowAboveRoot keeps
    // leading .. segments for relative paths.
    function normalizeString(path, allowAboveRoot) {
        let res = '';
        let lastSegmentLength = 0;
        let lastSlash = -1;
        let dots = 0;
        let code = '\0';
        for (let i = 0; i <= path.length; ++i) {
            if (i < path.length) {
                code = path[i];
            } else if (isPathSeparator(code)) {
                break;
            } else {
                code = '/';
            }

            if (isPathSeparator(code)) {
                if (lastSlash === i - 1 || dots === 1) {
                    // NOOP
                } else if (dots === 2) {
                    if (
                        res.length < 2 ||
                        lastSegmentLength !== 2 ||
                        res[res.length - 1] !== '.' ||
                        res[res.length - 2] !== '.'
                    ) {
                        if (res.length > 2) {
                            const lastSlashIndex = res.lastIndexOf('/');
                            if (lastSlashIndex === -1) {
                                res = '';
                                lastSegmentLength = 0;
                            } else {
                                res = res.slice(0, lastSlashIndex);
                                lastSegmentLength = res.length - 1 - res.lastIndexOf('/');
                            }
                            lastSlash = i;
                            dots = 0;
                            continue;
                        } else if (res.length !== 0) {
                            res = '';
                            lastSegmentLength = 0;
                            lastSlash = i;
                            dots = 0;
                            continue;
                        }
                    }
                    if (allowAboveRoot) {
                        res += res.length > 0 ? '/..' : '..';
                        lastSegmentLength = 2;
                    }
                } else {
                    if (res.length > 0) {
                        res += '/' + path.slice(lastSlash + 1, i);
                    } else {
                        res = path.slice(lastSlash + 1, i);
                    }
                    lastSegmentLength = i - lastSlash - 1;
                }
                lastSlash = i;
                dots = 0;
            } else if (code === '.' && dots !== -1) {
                ++dots;
            } else {
                dots = -1;
            }
        }
        return res;
    }

    function normalize(path) {
        validateString(path, 'path');

        if (path.length === 0) {
            return '.';
        }

        const isAbsolute = path[0] === '/';
        const trailingSeparator = path[path.length - 1] === '/';

        path = normalizeString(path, !isAbsolute);

        if (path.length === 0) {
            if (isAbsolute) {
                return '/';
            }
            return trailingSeparator ? './' : '.';
        }
        if (trailingSeparator) {
            path += '/';
        }

        return isAbsolute ? '/' + path : path;
    }

    function isAbsolute(path) {
        validateString(path, 'path');
        return path.length > 0 && path[0] === '/';
    }

    function join() {
        if (arguments.length === 0) {
            return '.';
        }
        let joined;
        for (let i = 0; i < arguments.length; ++i) {
            const arg = arguments[i];
            validateString(arg, 'path');
            if (arg.length > 0) {
                if (joined === undefined) {
                    joined = arg;
                } else {
                    joined += '/' + arg;
                }
            }
        }
        if (joined === undefined) {
            return '.';
        }
        return normalize(joined);
    }

    function resolve() {
        let resolvedPath = '';
        let resolvedAbsolute = false;

        for (let i = arguments.length - 1; i >= -1 && !resolvedAbsolute; i--) {
            const path = i >= 0 ? arguments[i] : process.cwd();
            validateString(path, 'path');

            if (path.length === 0) {
                continue;
            }

            resolvedPath = path + '/' + resolvedPath;
            resolvedAbsolute = path[0] === '/';
        }

        resolvedPath = normalizeString(resolvedPath, !resolvedAbsolute);

        if (resolvedAbsolute) {
            return resolvedPath.length > 0 ? '/' + resolvedPath : '/';
        }
        return resolvedPath.length > 0 ? resolvedPath : '.';
    }

    function relative(from, to) {
        validateString(from, 'from');
        validateString(to, 'to');

        if (from === to) {
            return '';
        }

        // Trim leading and trailing separators, resolving both to absolute paths.
        from = resolve(from);
        to = resolve(to);

        if (from === to) {
            return '';
        }

        const fromStart = 1;
        const fromEnd = from.length;
        const fromLen = fromEnd - fromStart;
        const toStart = 1;
        const toLen = to.length - toStart;

        // Compare paths to find the longest common base.
        const length = fromLen < toLen ? fromLen : toLen;
        let lastCommonSep = -1;
        let i = 0;
        for (; i < length; i++) {
            const fromCode = from[fromStart + i];
            if (fromCode !== to[toStart + i]) {
                break;
            } else if (fromCode === '/') {
                lastCommonSep = i;
            }
        }
        if (i === length) {
            if (toLen > length) {
                if (to[toStart + i] === '/') {
                    // from is a prefix of to (including the trailing separator).
                    return to.slice(toStart + i + 1);
                }
                if (i === 0) {
                    // from is the root: to is relative to it.
                    return to.slice(toStart + i);
                }
            } else if (fromLen > length) {
                if (from[fromStart + i] === '/') {
                    lastCommonSep = i;
                } else if (i === 0) {
                    lastCommonSep = 0;
                }
            }
        }

        let out = '';
        // Back up over from's remaining segments.
        for (i = fromStart + lastCommonSep + 1; i <= fromEnd; ++i) {
            if (i === fromEnd || from[i] === '/') {
                out += out.length === 0 ? '..' : '/..';
            }
        }

        return out + to.slice(toStart + lastCommonSep);
    }

    function dirname(path) {
        validateString(path, 'path');
        if (path.length === 0) {
            return '.';
        }
        const hasRoot = path[0] === '/';
        let end = -1;
        let matchedSlash = true;
        for (let i = path.length - 1; i >= 1; --i) {
            if (isPathSeparator(path[i])) {
                if (!matchedSlash) {
                    end = i;
                    break;
                }
            } else {
                // First non-separator seen: the next separator ends the dirname scan.
                matchedSlash = false;
            }
        }

        if (end === -1) {
            return hasRoot ? '/' : '.';
        }
        if (hasRoot && end === 1) {
            return '//';
        }
        return path.slice(0, end);
    }

    function basename(path, suffix) {
        if (suffix !== undefined) {
            validateString(suffix, 'suffix');
        }
        validateString(path, 'path');
        let start = 0;
        let end = -1;
        let matchedSlash = true;

        if (suffix !== undefined && suffix.length > 0 && suffix.length <= path.length) {
            if (suffix === path) {
                return '';
            }
            let extIdx = suffix.length - 1;
            let firstNonSlashEnd = -1;
            for (let i = path.length - 1; i >= 0; --i) {
                const code = path[i];
                if (isPathSeparator(code)) {
                    if (!matchedSlash) {
                        start = i + 1;
                        break;
                    }
                } else {
                    if (firstNonSlashEnd === -1) {
                        matchedSlash = false;
                        firstNonSlashEnd = i + 1;
                    }
                    if (extIdx >= 0) {
                        if (code === suffix[extIdx]) {
                            if (--extIdx === -1) {
                                end = i;
                            }
                        } else {
                            // The suffix does not match: the first non-slash from the right ends it.
                            extIdx = -1;
                            end = firstNonSlashEnd;
                        }
                    }
                }
            }

            if (start === end) {
                end = firstNonSlashEnd;
            } else if (end === -1) {
                end = path.length;
            }
            return path.slice(start, end);
        }
        for (let i = path.length - 1; i >= 0; --i) {
            if (isPathSeparator(path[i])) {
                if (!matchedSlash) {
                    start = i + 1;
                    break;
                }
            } else if (end === -1) {
                matchedSlash = false;
                end = i + 1;
            }
        }

        if (end === -1) {
            return '';
        }
        return path.slice(start, end);
    }

    function extname(path) {
        validateString(path, 'path');
        let startDot = -1;
        let startPart = 0;
        let end = -1;
        let matchedSlash = true;
        // Track the state of characters after a dot: 0 before any dot, 1 right after one.
        let preDotState = 0;
        for (let i = path.length - 1; i >= 0; --i) {
            const code = path[i];
            if (isPathSeparator(code)) {
                if (!matchedSlash) {
                    startPart = i + 1;
                    break;
                }
                continue;
            }
            if (end === -1) {
                matchedSlash = false;
                end = i + 1;
            }
            if (code === '.') {
                if (startDot === -1) {
                    startDot = i;
                } else if (preDotState !== 1) {
                    preDotState = 1;
                }
            } else if (startDot !== -1) {
                preDotState = -1;
            }
        }

        if (
            startDot === -1 ||
            end === -1 ||
            preDotState === 0 ||
            // The dot is the last character, or the filename is only dots (".", "..", ".profile").
            (preDotState === 1 && startDot === end - 1 && startDot === startPart + 1)
        ) {
            return '';
        }
        return path.slice(startDot, end);
    }

    function parse(path) {
        validateString(path, 'path');

        const ret = { root: '', dir: '', base: '', ext: '', name: '' };
        if (path.length === 0) {
            return ret;
        }
        const isAbs = path[0] === '/';
        let start;
        if (isAbs) {
            ret.root = '/';
            start = 1;
        } else {
            start = 0;
        }
        let startDot = -1;
        let startPart = 0;
        let end = -1;
        let matchedSlash = true;
        let i = path.length - 1;

        let preDotState = 0;
        for (; i >= start; --i) {
            const code = path[i];
            if (isPathSeparator(code)) {
                if (!matchedSlash) {
                    startPart = i + 1;
                    break;
                }
                continue;
            }
            if (end === -1) {
                matchedSlash = false;
                end = i + 1;
            }
            if (code === '.') {
                if (startDot === -1) {
                    startDot = i;
                } else if (preDotState !== 1) {
                    preDotState = 1;
                }
            } else if (startDot !== -1) {
                preDotState = -1;
            }
        }

        if (end !== -1) {
            const start2 = startPart === 0 && isAbs ? 1 : startPart;
            if (
                startDot === -1 ||
                preDotState === 0 ||
                (preDotState === 1 && startDot === end - 1 && startDot === startPart + 1)
            ) {
                ret.base = ret.name = path.slice(start2, end);
            } else {
                ret.name = path.slice(start2, startDot);
                ret.base = path.slice(start2, end);
                ret.ext = path.slice(startDot, end);
            }
        }

        if (startPart > 0) {
            ret.dir = path.slice(0, startPart - 1);
        } else if (isAbs) {
            ret.dir = '/';
        }

        return ret;
    }

    function format(pathObject) {
        if (pathObject === null || typeof pathObject !== 'object') {
            throw new TypeError('The "pathObject" argument must be of type object. Received type ' + typeof pathObject);
        }
        const dir = pathObject.dir || pathObject.root;
        // `name` + `ext` join as `name` + `ext` where a nonempty `ext` carries its leading dot
        // (`format({name:'a',ext:'txt'})` is `a.txt`, as `ext:'.txt'` is).
        const ext = pathObject.ext || '';
        const base = pathObject.base || (pathObject.name || '') + (ext && ext.charAt(0) !== '.' ? '.' + ext : ext);
        if (!dir) {
            return base;
        }
        return dir === pathObject.root ? dir + base : dir + '/' + base;
    }

    function toNamespacedPath(path) {
        // No-op on posix, matching Node.
        return path;
    }

    const path = {
        basename: basename,
        delimiter: ':',
        dirname: dirname,
        extname: extname,
        format: format,
        isAbsolute: isAbsolute,
        join: join,
        normalize: normalize,
        parse: parse,
        relative: relative,
        resolve: resolve,
        sep: '/',
        toNamespacedPath: toNamespacedPath,
    };
    path.posix = path;
    // Documented delta: win32 constants with posix function behavior (no drive-letter/UNC logic).
    path.win32 = {
        basename: basename,
        delimiter: ';',
        dirname: dirname,
        extname: extname,
        format: format,
        isAbsolute: function (p) {
            validateString(p, 'path');
            return p.length > 0 && (p[0] === '/' || p[0] === '\\' || /^[A-Za-z]:[\\/]/.test(p));
        },
        join: join,
        normalize: normalize,
        parse: parse,
        relative: relative,
        resolve: resolve,
        sep: '\\',
        toNamespacedPath: toNamespacedPath,
    };
    path.default = path;

    return path;
})()
