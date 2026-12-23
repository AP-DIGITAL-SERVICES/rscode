//! WASM guest runtime: the wasmtime component-model embedder with the manifest-driven capability
//! gate over the `vscode.wit` imports (design §3.2, §8).
//!
//! Task 32 (FR-014, NFR-007): each activated extension gets one `Store` + component instance on a
//! dedicated thread, with epoch-based interruption (deadlines + cancellation) and store memory
//! limits. A trapping guest is contained to its activation and reported as the FR-005 activation
//! error — host and peers keep running.
//!
//! Task 33 (FR-018, FR-006): the capability layer of design §8.2. The sandbox boundary is
//! wasmtime plus this wiring: the component's `Linker` contains exactly the functions the
//! manifest's `rscode.capabilities` grant, so an undeclared call is an unsatisfied import at
//! instantiation and surfaces as the named `CapabilityDenied("<capability>")` — never a trap of
//! the host or another guest.
//!
//! ## R1 pin finding (task 32, recorded here and in `port/notes.md`)
//!
//! The tree-wide pin (P9) is wasmtime **48.0.11**. Verified against this design's imports before
//! the crate landed:
//!
//! - `component-model` feature — present at 48 (`wasmtime/Cargo.toml` `[features]`), pulls in
//!   `wasmtime-component-macro`/`component-util`; the component `Linker`/`Component`/`Instance`
//!   API used below is the 48 surface.
//! - `Config::epoch_interruption` — present at 48 (`config.rs`); deadline + cancellation below
//!   use `Store::epoch_deadline_trap` with an engine epoch ticker.
//! - Store memory limits — `Store::limiter` (`ResourceLimiter`) is in the 48 envelope; the
//!   per-guest memory cap below goes through it.
//!
//! Conclusion: the 48 envelope is sufficient — the tier ships **on the pin**, no cargo-feature
//! carve-out, no tree-sitter fork (C1). WASI host support is the sibling `wasmtime-wasi` crate at
//! the same version (the 48-era rebrand of `wasi-common`).

pub mod capability;
pub mod embedder;

pub use capability::{Capability, CapabilityDenied, CapabilitySet, UnknownCapability};
pub use embedder::{ActivationError, GuestHandle, WasmGuest};

/// The `vscode.wit` contract this embedder instantiates (design §8.1). The canonical source is
/// re-exported so the linker and the capability gate read exactly the WIT the SDK compiled
/// against.
pub const VSCODE_WIT_VERSION: &str = vscode_wit::WIT_VERSION;

/// Canonical WIT contract source for linker construction and capability gating (design §8.2).
pub const VSCODE_WIT_SOURCE: &str = vscode_wit::WIT_SOURCE;
