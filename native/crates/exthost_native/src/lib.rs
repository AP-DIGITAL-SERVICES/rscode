//! Native guest runtime: trust-gated `cdylib` loader over the versioned C-ABI vtable generated from `vscode.wit` (design §3.2).
//!
//! Three pieces, one file each:
//! - [`vtable`] — the hand-maintained `HostVTable` rendering of `vscode.wit`, the
//!   `rscode_extension_v1` descriptor a native guest exports, and the build lock
//!   ([`vtable::HOST_BUILD_ID`]) that turns vtable drift into a loud refusal (R7).
//! - [`trust`] — the D4 trust gate: `trustedNativeExtensionPublishers` from `port/product.json`
//!   plus the `rscode.trustedNativeExtensions` per-id user setting; refusal is the named error
//!   [`trust::NativeTierNotTrusted`].
//! - [`loader`] — the `dlopen` path that checks the gate, the ABI version and the build lock
//!   before calling `activate`, recording every load and refusal in the Window log.

pub mod loader;
pub mod trust;
pub mod vtable;

/// The `vscode.wit` contract version the C-ABI vtable is generated from (design §8.1). Native `cdylib`
/// extensions are refused with `vscode_wit::WitVersionMismatch` when their built-against major differs.
pub const VSCODE_WIT_VERSION: &str = vscode_wit::WIT_VERSION;
