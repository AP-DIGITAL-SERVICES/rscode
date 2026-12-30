# `vscode.wit` governance (FR-017)

`vscode.wit` is the single source of truth for the contract between RSCode's
extension host and Rust-native extensions (design §8.1). The wasm host's
(`exthost_wasm`) and the SDK's (`rscode_sdk`) bindings are generated from this
file. The **native** ABI is the exception: the layout `rscode_sdk/src/native.rs`
declares and its host counterpart in `exthost_native/src/vtable.rs` are
hand-written mirrors, not generated, so a contract change must update both in
lockstep together with the build ID.

## Versioning

The contract version is the WIT package version (`package rscode:vscode@X.Y.Z`),
mirrored by `vscode_wit::WIT_VERSION`. A test in `vscode_wit` keeps the two in
lockstep; bumping one without the other fails `cargo-test -p vscode_wit`.

| Bump | Meaning | Effect on existing artifacts |
|---|---|---|
| Patch (`Z`) | No surface change: doc comments, comment fixes | None |
| Minor (`Y`) | Additive only: new interfaces, new functions on existing import interfaces, new variant payloads are NOT additive — see below | Artifacts built against `X.Y'.Z'` with `Y' <= Y` keep working |
| Major (`X`) | May remove or change anything | Host refuses artifacts built against a different major with the named error `WitVersionMismatch(expected, found)` |

Additive in the minor sense means precisely:

- A new interface in the package, imported or not.
- A new function on an existing **imported** interface (old guests never
  reference it; capability gating links only declared functions).
- A new function on an exported event/provider interface, because the host
  treats every exported event/provider function as optional (a guest that
  does not export it is not subscribed).
- A new case on a variant the **guest** sends to the host is NOT additive
  (the host must understand every case it receives) — that is a major change.
  A new case on a variant the **host** sends to the guest is also a major
  change (old guests cannot match it). Variants are frozen within a major
  version; extend by adding new functions or interfaces instead.
- Changing the type of any existing function parameter or result, renaming,
  or reordering is a major change.

## Version check at load

The host checks an artifact's declared WIT version before instantiation /
`dlopen`:

- Accept when `found.major == expected.major && found.minor <= expected.minor`
  (patch ignored).
- Refuse otherwise with the named error `WitVersionMismatch(expected, found)`
  (FR-006), surfaced through the same activation-error path as any guest
  failure. An artifact built against a **newer** minor is refused: it may
  reference imports this host does not serve.

The check lives in `vscode_wit::check_version`.

## Change process

1. Edit `vscode.wit` and bump the package version per the rules above.
2. Update `WIT_VERSION` in `vscode_wit/src/lib.rs` to match.
3. The PR names the version bump in its title and gets a review checkpoint
   from a contract owner.
4. Add a `port/notes.md` entry describing the change and its compatibility
   class (minor-additive / major-breaking).
5. Regenerated bindings ride along automatically: `vscode_wit::generated`
   expands `wit_bindgen::generate!` from this file at compile time, and rustc
   tracks the file, so any edit rebuilds the bindings.

## Capability gating (design §8.2)

The world imports ARE the capabilities. Functions annotated
`// capability: <name>` are linked by the host only when the extension
manifest's `rscode.capabilities` names that capability; anything undeclared is
structurally absent and the guest's call fails as
`CapabilityDenied("<capability>")`. New gated surface is added as new annotated
functions or interfaces, never by weakening an existing annotation.
