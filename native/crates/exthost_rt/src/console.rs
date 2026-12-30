//! Console mirroring and extension error attribution — the observability surface of design §5.2
//! (FR-003, NFR-008), ported from `extHostConsoleForwarder.ts` and `extensionHostMain.ts`'s
//! `prepareStackTrace` accessor.
//!
//! Two halves share this file because both observe extension code from the same seat: the engine
//! facade (W5) drives both, and both must keep working when an extension pokes at them. Upstream
//! wraps the console methods as accessors whose set is a no-op, so an extension's own
//! `console.log = …` silently keeps the forwarder; and it defines `Error.prepareStackTrace` as a
//! configurable:false accessor, so an extension's own handler composes with error attribution.
//!
//! The console half (`ConsoleForwarder`): one `console.*` call → one
//! `MainThreadConsole.$logExtensionHostMessage` entry on the `Path::Observed` path, so the Window
//! log shows the same lines as today's Bun host, plus the original-arguments mirror to stderr when
//! `consoleForward.logNative`. The entry is exactly `IRemoteConsoleLog` — what the parent's
//! `exthost::console::format_console_entry` and the app's `console_log_line` consume.
//!
//! The attribution half (`ErrorAttribution`): upstream's PART 1 formats
//! `${name}: ${message}\n\tat …` and records which extension's location prefixes the first matching
//! callsite file; an extension-installed handler wraps so attribution always runs first and the
//! extension's string wins. Bun's plain-property semantics lose the attribution while any handler
//! is installed — source-map-support keeps one for the whole session (P4 item 4) — so this port
//! restores the accessor semantics deliberately (the FR-029 decision entry).

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::registry::{Identifier, Registry};

/// The severity one console method forwards as (`AbstractExtHostConsoleForwarder`'s constructor
/// wiring): `info` and `log` forward as severity `log`; `warn`, `error` and `debug` keep their
/// names. A `debug` entry crosses the wire and the main side drops it (`logRemoteEntry` has no
/// `debug` case) — faithful, not a bug.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Log,
    Warn,
    Error,
    Debug,
}

impl Severity {
    /// The method → severity map of `_wrapConsoleMethod`; `None` for a method upstream never wraps
    /// (`console.trace`, `console.dir`, … stay engine-local until the facade grows them).
    pub fn of(method: &str) -> Option<Self> {
        Some(match method {
            "info" | "log" => Severity::Log,
            "warn" => Severity::Warn,
            "error" => Severity::Error,
            "debug" => Severity::Debug,
            _ => return None,
        })
    }

    /// The wire spelling (`IRemoteConsoleLog.severity`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Severity::Log => "log",
            Severity::Warn => "warn",
            Severity::Error => "error",
            Severity::Debug => "debug",
        }
    }
}

/// `safeStringifyArgumentsToArray`'s cap: a larger payload forwards as [`OUTPUT_OMITTED_LARGE`]
/// instead of the arguments string. The cap counts UTF-16 units, as upstream's JS string `length`.
pub const MAX_LENGTH: usize = 100_000;

/// The literal `arguments` of an oversized entry. It is deliberately not valid JSON: the main
/// side's `parse` fallback then shows the omission message as the line's content, as upstream's
/// does.
pub const OUTPUT_OMITTED_LARGE: &str = "Output omitted for a large object that exceeds the limits";

/// One `$logExtensionHostMessage` argument (`IRemoteConsoleLog`): `arguments` is the args array as
/// ONE JSON string, with `{ "__$stack": … }` appended when the facade captured a stack and
/// `includeStack` is on.
///
/// The args arrive already massaged by the engine facade — `safeStringifyArgumentsToArray`'s JS
/// half: `undefined` became the string `"undefined"`, an `Error` its stack (or `toString()`), a
/// circular reference the string `"[Circular]"`, a bigint `"[BigInt N]"`. At this JSON boundary the
/// stringify cannot fail and has no circularity left to resolve, so upstream's try/catch fallback
/// is unreachable here by construction; the length cap is the one remaining failure mode.
pub fn entry(severity: Severity, args: &[Value], stack: Option<&str>) -> Value {
    let mut args = args.to_vec();
    if let Some(stack) = stack {
        args.push(json!({ "__$stack": stack }));
    }
    let arguments = match serde_json::to_string(&args) {
        // Upstream `safeStringifyArgumentsToArray` compares the JS string's `length`, which counts
        // UTF-16 units, not UTF-8 bytes: a 40k-CJK-char payload is 120,004 bytes but only 40,004
        // units, so a byte check omitted it when upstream keeps it.
        Ok(arguments) if crate::documents::utf16_len(&arguments) <= MAX_LENGTH => arguments,
        _ => OUTPUT_OMITTED_LARGE.to_owned(),
    };
    json!({ "type": "__$console", "severity": severity.as_str(), "arguments": arguments })
}

/// What the original console method would have printed: the args formatted like Node's
/// `util.format`, exactly as `exthost::console::format_console_entry` renders the forwarded entry
/// (this crate duplicates the algorithm the way it duplicates the protocol files; the tests assert
/// the parity against the parent's copy). The stack argument is the forwarder's payload, never
/// part of the native call, so it is not dropped here but simply never passed in.
fn format_native(args: &[Value]) -> String {
    let mut rest = args.iter();
    let mut out = String::new();
    if let Some(Value::String(format)) = args.first() {
        rest.next();
        let mut chars = format.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match chars.peek().copied() {
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                // %c takes a CSS argument and prints nothing.
                Some('c') => {
                    chars.next();
                    rest.next();
                }
                Some(spec @ ('s' | 'd' | 'i' | 'f' | 'j' | 'o' | 'O')) => match rest.next() {
                    Some(arg) => {
                        chars.next();
                        out.push_str(&format_value(arg, spec));
                    }
                    None => out.push('%'),
                },
                _ => out.push('%'),
            }
        }
    }
    for arg in rest {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&format_value(arg, 's'));
    }
    out
}

fn format_value(value: &Value, spec: char) -> String {
    match (value, spec) {
        (Value::Number(number), 'i') => number
            .as_f64()
            .map(|n| n.trunc().to_string())
            .unwrap_or_else(|| number.to_string()),
        (Value::String(text), _) => text.clone(),
        _ => value.to_string(),
    }
}

/// The session-owned forwarder (`AbstractExtHostConsoleForwarder`'s Rust half): the flags of the
/// init data's `consoleForward` and the native mirror's sink. The facade (W5) wraps the engine's
/// console methods as accessors with a no-op set, exactly like `_wrapConsoleMethod`, and routes
/// every call here.
pub struct ConsoleForwarder {
    include_stack: bool,
    log_native: bool,
    /// One formatted line per mirrored call; `eprintln!` in the process, a capture Vec in the
    /// tests (a test cannot read its own process's stderr).
    native: Box<dyn FnMut(&str) + Send>,
}

impl ConsoleForwarder {
    /// The forwarder as construction leaves it: no stack, no native mirror, the stderr sink — the
    /// init data's `consoleForward` arrives after Ready, so `configure` applies it later.
    pub fn new() -> Self {
        Self::with_sink(Box::new(|line| eprintln!("{line}")))
    }

    /// A forwarder whose native mirror goes to `native` instead of stderr (the tests' seam).
    pub fn with_sink(native: Box<dyn FnMut(&str) + Send>) -> Self {
        ConsoleForwarder {
            include_stack: false,
            log_native: false,
            native,
        }
    }

    /// `consoleForward` of `IExtensionHostInitData` (`localProcessExtensionHost.ts`): `includeStack`
    /// on for development builds, `logNative` for the CLI's console forwarding; absent means both
    /// off.
    pub fn configure(&mut self, console_forward: &Value) {
        self.include_stack = console_forward["includeStack"].as_bool().unwrap_or(false);
        self.log_native = console_forward["logNative"].as_bool().unwrap_or(false);
    }

    pub fn include_stack(&self) -> bool {
        self.include_stack
    }

    pub fn log_native(&self) -> bool {
        self.log_native
    }

    /// One console call → the `$logExtensionHostMessage` entry for the wire, plus the native mirror
    /// when `logNative`. `stack` is the facade-captured `new Error().stack` with the message and
    /// the forwarder's own two frames sliced off (upstream slices three lines); it joins the entry
    /// only when `includeStack` is on, matching upstream's `if (stack)`. A method upstream never
    /// wraps forwards nothing (`None`).
    pub fn log(&mut self, method: &str, args: &[Value], stack: Option<&str>) -> Option<Value> {
        let severity = Severity::of(method)?;
        let entry = entry(severity, args, stack.filter(|_| self.include_stack));
        if self.log_native {
            (self.native)(&format_native(args));
        }
        Some(entry)
    }
}

impl Default for ConsoleForwarder {
    fn default() -> Self {
        Self::new()
    }
}

/// One stack callsite as the engine reports it: `display` is V8's `CallSite.toString()`
/// (`at foo (/ext/out/main.js:3:7)`), `file` its `getFileName()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallSite {
    pub display: String,
    pub file: Option<String>,
}

/// The error the engine computes a stack for, identified by the opaque handle the facade assigns
/// the JS object — the WeakMap key of upstream's `extensionErrors`. `name` and `message` snapshot
/// the error at stack-computation time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorView {
    pub handle: u64,
    pub name: String,
    pub message: String,
}

/// An extension-installed `Error.prepareStackTrace`: it runs after attribution and its string is
/// the error's stack (upstream's `v.call(Error, error, stackTrace)`).
pub type ExtensionHandler = Box<dyn FnMut(&ErrorView, &[CallSite]) -> String + Send>;

/// The current effective handler.
enum Handler {
    /// `prepareStackTraceAndFindExtension` itself.
    BuiltIn,
    /// An extension's formatter over the built-in: attribution ran first, this string wins.
    Composed(ExtensionHandler),
}

/// `extensionHostMain.ts` PART 1, restored (design §5.2, the FR-029 decision entry):
/// `Error.prepareStackTrace` as a configurable:false accessor. The built-in handler formats the
/// stack AND attributes the error to the extension whose location prefixes the first matching
/// callsite file (`extensionsMap.findSubstr`), cached per error handle. Setting an extension
/// handler composes — attribution runs first, the extension's string wins — so a session-long
/// handler never blinds attribution, the case Bun loses (P4 item 4). There is no delete:
/// configurable:false means the accessor outlives every guest of the process.
pub struct ErrorAttribution {
    /// Error handle → (attributed extension, built-in stack), filled on the first `prepare`.
    cache: HashMap<u64, (Option<Identifier>, String)>,
    handler: Handler,
}

impl ErrorAttribution {
    pub fn new() -> Self {
        ErrorAttribution {
            cache: HashMap::new(),
            handler: Handler::BuiltIn,
        }
    }

    /// The accessor's set. `None` resets to the built-in (upstream's falsy-set, and an extension
    /// setting the built-in back). `Some` installs a fresh composition over the built-in; because
    /// each set replaces rather than nests, a guest that re-sets the handler it read (upstream's
    /// `_wasWrapped` case) never stacks wrappers.
    pub fn set_handler(&mut self, handler: Option<ExtensionHandler>) {
        self.handler = match handler {
            None => Handler::BuiltIn,
            Some(handler) => Handler::Composed(handler),
        };
    }

    /// The accessor's get for the engine's stack computation: runs the current handler against the
    /// registry's path index, caching the attribution and the built-in's stack on the way (PART 2
    /// reads them back). A composed handler's string is returned but never cached as the stack —
    /// upstream caches only the built-in's.
    pub fn prepare(
        &mut self,
        error: &ErrorView,
        callsites: &[CallSite],
        registry: &Registry,
    ) -> String {
        let (stack, _) = self.built_in(error, callsites, registry);
        match &mut self.handler {
            Handler::BuiltIn => stack,
            Handler::Composed(handler) => handler(error, callsites),
        }
    }

    /// PART 2's lookup: the extension an already-prepared error is attributed to. `None` before the
    /// first `prepare` of that error, as upstream's WeakMap has no entry until something reads the
    /// stack.
    pub fn attributed_extension(&self, handle: u64) -> Option<&Identifier> {
        self.cache.get(&handle).and_then(|(id, _)| id.as_ref())
    }

    /// `prepareStackTraceAndFindExtension`: cached per error; formats
    /// `${name}: ${message}\n\tat …` and finds the first callsite file under an extension location.
    fn built_in(
        &mut self,
        error: &ErrorView,
        callsites: &[CallSite],
        registry: &Registry,
    ) -> (String, Option<Identifier>) {
        if let Some((id, stack)) = self.cache.get(&error.handle) {
            return (stack.clone(), id.clone());
        }
        let mut frames = String::new();
        let mut extension = None;
        for call in callsites {
            frames.push_str("\n\tat ");
            frames.push_str(&call.display);
            if extension.is_none() {
                if let Some(file) = &call.file {
                    extension = find_substr(registry, file);
                }
            }
        }
        let name = if error.name.is_empty() {
            "Error"
        } else {
            error.name.as_str()
        };
        let stack = format!("{name}: {}{frames}", error.message);
        self.cache
            .insert(error.handle, (extension.clone(), stack.clone()));
        (stack, extension)
    }
}

impl Default for ErrorAttribution {
    fn default() -> Self {
        Self::new()
    }
}

/// `ExtensionPathIndex.findSubstr`: the extension whose location is the longest path prefix of
/// `file` (a callsite inside the extension's folder attributes the error to it).
fn find_substr(registry: &Registry, file: &str) -> Option<Identifier> {
    registry
        .entries()
        .iter()
        .filter_map(|entry| {
            let location = entry.description["extensionLocation"]["path"].as_str()?;
            let inside = file.len() > location.len()
                && file.starts_with(location)
                && file.as_bytes().get(location.len()) == Some(&b'/');
            inside.then(|| (location.len(), entry.id.clone()))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(json: Value) -> Vec<Value> {
        json.as_array().expect("an args array").clone()
    }

    /// The wrapped methods map as upstream's constructor wires them; anything else stays local.
    #[test]
    fn the_severity_map_matches_the_forwarder() {
        assert_eq!(Severity::of("info"), Some(Severity::Log));
        assert_eq!(Severity::of("log"), Some(Severity::Log));
        assert_eq!(Severity::of("warn"), Some(Severity::Warn));
        assert_eq!(Severity::of("error"), Some(Severity::Error));
        assert_eq!(Severity::of("debug"), Some(Severity::Debug));
        assert_eq!(Severity::of("trace"), None);
        assert_eq!(Severity::of("dir"), None);
    }

    /// `IRemoteConsoleLog` on the wire: the args array as ONE JSON string, the stack as the last
    /// element when captured, the cap forwarding the omission literal.
    #[test]
    fn the_entry_is_a_remote_console_log() {
        let plain = entry(Severity::Log, &args(json!(["%s %d", "x", 3])), None);
        assert_eq!(plain["type"], "__$console");
        assert_eq!(plain["severity"], "log");
        assert_eq!(plain["arguments"], json!(["%s %d", "x", 3]).to_string());

        let with_stack = entry(
            Severity::Error,
            &args(json!(["boom"])),
            Some("at foo (/ext/main.js:3:7)"),
        );
        assert_eq!(with_stack["severity"], "error");
        let parsed: Value =
            serde_json::from_str(with_stack["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(
            parsed,
            json!(["boom", { "__$stack": "at foo (/ext/main.js:3:7)" }])
        );

        let large = entry(
            Severity::Log,
            &[Value::String("x".repeat(MAX_LENGTH))],
            None,
        );
        assert_eq!(large["arguments"], OUTPUT_OMITTED_LARGE);

        // The cap counts UTF-16 units, not UTF-8 bytes (upstream compares the JS string's `length`):
        // 40,000 `中` characters are 120,004 UTF-8 bytes but only 40,004 UTF-16 units, so a
        // byte-length check omits them while upstream keeps them. This payload must survive — the
        // assertion fails if the cap reverts to a byte count.
        let cjk = entry(Severity::Log, &[Value::String("中".repeat(40_000))], None);
        assert_ne!(
            cjk["arguments"], OUTPUT_OMITTED_LARGE,
            "a 40k-CJK payload is under the UTF-16 cap"
        );
        let parsed: Value = serde_json::from_str(cjk["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(
            parsed.as_array().unwrap()[0].as_str().unwrap().chars().count(),
            40_000
        );
    }

    /// The native mirror's formatter is the parent's `format_console_entry` on the same entry
    /// (duplicated the way the protocol files are): mocha's reporter, CSS colors, %i truncation and
    /// the non-format first argument all render identically.
    #[test]
    fn the_native_line_matches_the_parents_formatting() {
        for args in [
            args(json!(["%s  %d passing", "\u{1b}[32m", 12, { "a": 1 }])),
            args(json!(["100%% %c done %s", "color: blue"])),
            args(json!(["%i of %d", 2.7, 2.7])),
            args(json!([3, "x", null])),
            args(json!(["boom"])),
        ] {
            let rendered =
                exthost::console::format_console_entry(&entry(Severity::Log, &args, None));
            assert_eq!(format_native(&args), rendered);
        }
    }

    /// `includeStack` gates the stack argument; `logNative` gates the stderr mirror; a method
    /// upstream never wraps forwards nothing.
    #[test]
    fn the_forwarder_honours_the_init_data_flags() {
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let capture = {
            let lines = lines.clone();
            Box::new(move |line: &str| lines.lock().unwrap().push(line.to_owned()))
        };
        let mut forwarder = ConsoleForwarder::with_sink(capture);

        // Before configure: no stack, no native mirror.
        let early = forwarder
            .log("log", &args(json!(["early"])), Some("at boot"))
            .unwrap();
        assert_eq!(early["arguments"], json!(["early"]).to_string());
        assert!(lines.lock().unwrap().is_empty());

        forwarder.configure(&json!({ "includeStack": true, "logNative": true }));
        assert!(forwarder.include_stack());
        assert!(forwarder.log_native());
        let warned = forwarder
            .log("warn", &args(json!(["careful %s", 1])), Some("at warn"))
            .unwrap();
        let parsed: Value = serde_json::from_str(warned["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(parsed, json!(["careful %s", 1, { "__$stack": "at warn" }]));
        assert_eq!(lines.lock().unwrap().as_slice(), ["careful 1"]);

        assert!(forwarder.log("table", &args(json!(["x"])), None).is_none());
    }

    /// A registry of two extensions whose locations prefix callsite files.
    fn registry() -> Registry {
        Registry::from_init(&json!({
            "extensions": {
                "allExtensions": [
                    {
                        "identifier": { "value": "acme.one", "_lower": "acme.one" },
                        "extensionLocation": { "$mid": 1, "scheme": "file", "path": "/ext/one" },
                        "name": "one", "publisher": "acme", "version": "1.0.0",
                    },
                    {
                        "identifier": { "value": "acme.Two", "_lower": "acme.two" },
                        "extensionLocation": { "$mid": 1, "scheme": "file", "path": "/ext/one/nested" },
                        "name": "Two", "publisher": "acme", "version": "1.0.0",
                    },
                ],
                "myExtensions": [{ "value": "acme.one", "_lower": "acme.one" }, { "value": "acme.Two", "_lower": "acme.two" }],
                "activationEvents": {},
            },
        }))
    }

    fn site(display: &str, file: Option<&str>) -> CallSite {
        CallSite {
            display: display.to_owned(),
            file: file.map(str::to_owned),
        }
    }

    /// The built-in handler formats `Name: message\n\tat …` and attributes the error to the
    /// extension of the first callsite inside an extension location — the LONGEST prefix wins
    /// (`findSubstr`), and the identifier keeps its wire casing.
    #[test]
    fn the_built_in_handler_formats_and_attributes() {
        let registry = registry();
        let mut attribution = ErrorAttribution::new();
        let error = ErrorView {
            handle: 1,
            name: "TypeError".into(),
            message: "boom".into(),
        };
        let callsites = [
            site(
                "foo (/ext/one/nested/out/main.js:3:7)",
                Some("/ext/one/nested/out/main.js"),
            ),
            site(
                "bar (/ext/one/out/main.js:9:1)",
                Some("/ext/one/out/main.js"),
            ),
        ];
        let stack = attribution.prepare(&error, &callsites, &registry);
        assert_eq!(
            stack,
            "TypeError: boom\n\tat foo (/ext/one/nested/out/main.js:3:7)\n\tat bar (/ext/one/out/main.js:9:1)"
        );
        let id = attribution.attributed_extension(1).expect("attributed");
        assert_eq!(
            (id.value.as_str(), id.lower.as_str()),
            ("acme.Two", "acme.two")
        );

        // A file outside every location attributes nothing; an unknown handle reads back nothing.
        let orphan = ErrorView {
            handle: 2,
            name: String::new(),
            message: "lost".into(),
        };
        let stack = attribution.prepare(
            &orphan,
            &[site(
                "x (/usr/lib/node_modules/mocha.js:1:1)",
                Some("/usr/lib/node_modules/mocha.js"),
            )],
            &registry,
        );
        assert_eq!(
            stack,
            "Error: lost\n\tat x (/usr/lib/node_modules/mocha.js:1:1)"
        );
        assert_eq!(attribution.attributed_extension(2), None);
        assert_eq!(attribution.attributed_extension(99), None);

        // The second prepare of one error serves the cache, even against different callsites.
        let again = attribution.prepare(
            &error,
            &[site("elsewhere (/x/y.js:1:1)", Some("/x/y.js"))],
            &registry,
        );
        assert!(again.starts_with("TypeError: boom"));
        assert_eq!(
            attribution.attributed_extension(1).unwrap().lower,
            "acme.two"
        );
    }

    /// The Bun trap, retired (P4 item 4): an extension's own handler composes — its string is the
    /// error's stack and attribution still runs, so source-map-support's session-long handler
    /// blinds nothing. Re-setting replaces instead of nesting; resetting restores the built-in.
    #[test]
    fn an_extensions_handler_composes_with_attribution() {
        let registry = registry();
        let mut attribution = ErrorAttribution::new();
        let error = ErrorView {
            handle: 7,
            name: "Error".into(),
            message: "mapped".into(),
        };
        let callsites = [site(
            "run (/ext/one/out/main.js:5:3)",
            Some("/ext/one/out/main.js"),
        )];

        attribution.set_handler(Some(Box::new(
            |error: &ErrorView, callsites: &[CallSite]| {
                format!(
                    "sourcemapped({}):{} callsites",
                    error.message,
                    callsites.len()
                )
            },
        )));
        assert_eq!(
            attribution.prepare(&error, &callsites, &registry),
            "sourcemapped(mapped):1 callsites"
        );
        assert_eq!(
            attribution.attributed_extension(7).unwrap().lower,
            "acme.one"
        );

        // Re-setting installs one fresh composition (the _wasWrapped case): only the latest runs.
        attribution.set_handler(Some(Box::new(|error: &ErrorView, _| {
            format!("second({})", error.message)
        })));
        let error2 = ErrorView {
            handle: 8,
            name: "Error".into(),
            message: "again".into(),
        };
        assert_eq!(
            attribution.prepare(&error2, &callsites, &registry),
            "second(again)"
        );
        assert_eq!(
            attribution.attributed_extension(8).unwrap().lower,
            "acme.one"
        );

        // A falsy set restores the built-in formatting.
        attribution.set_handler(None);
        let error3 = ErrorView {
            handle: 9,
            name: "Error".into(),
            message: "plain".into(),
        };
        assert_eq!(
            attribution.prepare(&error3, &callsites, &registry),
            "Error: plain\n\tat run (/ext/one/out/main.js:5:3)"
        );
        assert_eq!(
            attribution.attributed_extension(9).unwrap().lower,
            "acme.one"
        );
    }
}
