//! Author-facing SDK for Rust-native extensions: WIT bindings and `vscode` API client building to `wasm32-wasip2` and native from one source (design §3.2).
//!
//! # Crash behavior (FR-005)
//!
//! A WASM guest traps into its own `Store`: the host survives and reports an activation error,
//! exactly like an uncaught exception in a JS extension. A **native** `cdylib` guest is different:
//! it runs its own machine code in the host process, so a crash may take the whole extension host
//! down. That is the documented exception to host fault isolation (FR-005): the workbench's
//! existing host-exit path restarts the host exactly as it does for a crashed Bun host today, and
//! the D4 trust gate (`trustedNativeExtensionPublishers` / `rscode.trustedNativeExtensions`) is
//! the mitigation — ship native artifacts only from publishers users have explicitly trusted.
//!
//! # One source, two tiers (FR-020)
//!
//! Implement [`Extension`] once and register it with [`register!`]. The same crate then builds as
//! a `wasm32-wasip2` component (the WIT `activate`/`deactivate` exports) and as a native
//! `cdylib` (the `rscode_extension_v1` descriptor getter of design §8.3) — the build system picks
//! the target, the extension's code does not change.
//!
//! ```
//! use rscode_sdk::{register, ActivationResult, Extension};
//!
//! #[derive(Default)]
//! struct Hello;
//!
//! impl Extension for Hello {
//!     fn activate(&mut self) -> ActivationResult {
//!         Ok(())
//!     }
//! }
//!
//! register!(Hello);
//! ```

#![forbid(unsafe_code)]

pub mod extension;
pub mod native;

pub use extension::{ActivationResult, Extension};

/// The `register!` macro's expansion refers to the generated bindings through the crate so the
/// author's crate needs no direct `vscode_wit` dependency.
#[doc(hidden)]
pub use vscode_wit;

/// The `vscode.wit` contract version the SDK's bindings were generated from (design §8.1). Extension
/// artifacts record this so the host's load-time check can refuse a major mismatch.
pub const VSCODE_WIT_VERSION: &str = vscode_wit::WIT_VERSION;
