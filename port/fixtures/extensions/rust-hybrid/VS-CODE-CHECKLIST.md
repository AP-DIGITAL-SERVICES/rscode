# SC-005 manual checklist: the hybrid `.vsix` in Microsoft VS Code

The automated half of SC-005 is `native/crates/exthost_rt/tests/hybrid_vsix.rs`: it packs this fixture, installs it through RSCode's untouched `install_vsix` path, routes it on the Rust host, and activates the WASM artifact. NFR-005 keeps the VS Code half a manual pass; run it once per routing/manifest-schema change.

## Pack

The `.vsix` is a zip whose entries sit under an `extension/` prefix. The WASM component is build-time output, not checked in: the Rust test encodes `native/hybrid.wasm` inline (the same `activate: func() -> result` component shape `exthost_wasm`'s fixtures use), so for the manual pass any component that exports `activate`/`deactivate` with that signature works — the test's encoding is the reference.

1. From the repo root: `cd port/fixtures/extensions/rust-hybrid`.
2. Drop a built component at `native/hybrid.wasm` (see above).
3. `mkdir -p /tmp/rust-hybrid-pack/extension && cp -R package.json main.js native /tmp/rust-hybrid-pack/extension/ && (cd /tmp/rust-hybrid-pack && zip -qr /tmp/rust-hybrid-1.0.0.vsix extension)`.

## Install and verify in VS Code (1.151.0 or the pinned upstream)

1. `code --install-extension /tmp/rust-hybrid-1.0.0.vsix` — installation must succeed with no manifest validation error: the unknown top-level `rscode` section keeps the package a valid VS Code extension (D5/C7b).
2. Launch VS Code, open the Command Palette, run **Rust Hybrid: Hello** — the command the manifest's `contributes.commands` declares.
3. Expect the information message "rust-hybrid hello from the JS main": VS Code routed to the JS `main`, having ignored `rscode` entirely.
4. Open the Extensions view, find "rust-hybrid": no error badge, activation event `onCommand:rscode-fixtures.rust-hybrid.hello` honored (the extension activates only on the command).
5. `code --uninstall-extension rscode-fixtures.rust-hybrid` removes it cleanly.

## What this proves

The same `.vsix` RSCode's Rust host activates through `rscode.native.artifact` runs in VS Code as a plain JS extension with the identical contributed command — the publisher scenario of SC-005: one package, both editors, no VS Code-side change.
