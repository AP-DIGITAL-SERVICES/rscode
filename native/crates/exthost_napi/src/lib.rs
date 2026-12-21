#![allow(
    unsafe_op_in_unsafe_fn,
    reason = "N-API C entry points are unsafe as a whole; per-operation safety is documented on each function."
)]

pub mod async_work;
pub mod exports;
pub mod helpers;
pub mod loader;
pub mod shim;
pub mod state;
pub mod types;

pub use exports::{is_deferred, is_supported, DEFERRED, SUPPORTED};
pub use loader::{load_addon, LoadError, LoadedAddon};
pub use state::{free_env, NapiEnv};
pub use types::*;
