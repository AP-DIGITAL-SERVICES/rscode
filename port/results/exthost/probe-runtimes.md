# exthost-probe across the runtimes (bun | node | rust)

`native/crates/exthost/src/bin/exthost-probe.rs` starts a real host with no window, completes the handshake, round-trips one call each way and activates every built-in extension that carries code. Run for each runtime on one build:

```
native/target/debug/exthost-probe --runtime <bun|node|rust> --extensions "$HOME/Developer/vscode-ref-1.151.0/extensions"
```

Build `8118dbe7bc3-dirty` (feat/exthost-upstream), 2026-12-24, arm64 macOS 26.5.2. Built-ins and their code from the untouched 1.151.0 reference checkout (`$HOME/Developer/vscode-ref-1.151.0/extensions`); the Rust host is `rscode-exthost` from the same build.

For the Bun and Node rows the reference checkout's `@vscode/fs-copyfile` was built (`node-gyp rebuild`), the addon the package's own macOS code path loads; the reference ships it unbuilt, and the port's packaging (`app-files.ts`) builds it for the app. Without it `vscode.git` fails on every runtime with `Cannot find module '../build/Release/vscode_fs.node'`.

| runtime | code extensions | handshake | main→host | host→main | activation errors |
|---------|-----------------|-----------|-----------|-----------|-------------------|
| Bun | 27 | 203 ms | true | true | 0 |
| Node | 27 | 441 ms | true | true | 0 |
| Rust (`rscode-exthost`) | 27 | 37 ms | true | true | 14 |

All three complete the handshake and both round trips over the same protocol; Bun and Node activate every code built-in, and the Rust host's handshake is the fastest of the three.

## The activation errors

Bun and Node are clean once the reference's `@vscode/fs-copyfile` addon is built — its absence is the reference checkout's, not the host's, and is the one error both reported before.

The Rust host's 14 are the named FR-011 gaps (the class-3 builtins and facade surfaces the Rust host defers), grouped by cause:

| cause | extensions |
|-------|------------|
| `not a function` (facade surface not yet ported) | json-language-features, merge-conflict, mermaid-markdown-features, pdf-preview, typescript-language-features |
| `Error resolving module '@vscode/internal-github'` | configuration-editing, github |
| `parent class must be constructor` | html-language-features, markdown-language-features |
| native addon load (`@vscode/fs-copyfile` / `onnxruntime`) | git, ipynb |
| `module 'readline' is not available` (FR-011) | css-language-features |
| `The "path" argument must be of type string` | extension-editing |
| `NotImplemented: languages.registerHoverProvider` (provider kind) | php-language-features |

These are the gaps the ledger's `seam/rust-runtime` row and `port/results/extensions/api-tests-rust.md` carry; Bun is the default (SC-009) because the Rust host does not yet resolve the bundled extensions' pnpm-symlinked dependencies or provide every builtin, so the Rust host stays opt-in. The probe is the SC-001 check: handshake complete, both round trips true, activation across the built-ins with the named gaps above.

## Re-run on the 2026-12-28 build (both hosts, one build)

Build `8614fd6bec1-dirty` (feat/exthost-upstream), 2026-12-28, arm64 macOS 26.5.2, the same reference checkout's built-ins. `exthost-probe --runtime bun|rust`:

| runtime | code extensions | handshake | main→host | host→main | activated | activation errors |
|---------|-----------------|-----------|-----------|-----------|-----------|-------------------|
| Bun | 27 | true | true | true | 27 | 0 |
| Rust (`rscode-exthost`) | 27 | true | true | true | 21 | 6 |

The Rust host gained five built-ins (14 → 6 errors) as the facade grew the surface the bundled code needs at load and activation: the base classes the extensions subclass (`TimelineItem`, `ThemeColor`, `CodeLens`, `InlayHint`, `TypeHierarchyItem`, `CallHierarchyItem`), the `env.createTelemetryLogger` the extensions' bundled `@vscode/extension-telemetry` builds in its constructor, the `OverviewRulerLane` enum, the hover, references, code lens and signature help provider kinds, and a `createFileSystemWatcher` that returns event subscriptions (it returned the `EventEmitter`s themselves). `vscode.git`, `vscode.typescript-language-features`, `vscode.merge-conflict`, `vscode.php-language-features` and `vscode.extension-editing` activate now.

The remaining 6 are named gaps: `@vscode/internal-github` (configuration-editing, github — removed sign-in), `module 'readline'` (css-language-features — FR-011), the `ipynb` native addon, `registerChatSupport` (mermaid-markdown-features — removed chat), and `registerCustomEditorProvider` (pdf-preview — custom editors, not ported). Bun activates all 27.

