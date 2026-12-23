//! Dynamic loader for `.node` N-API addons.
//!
//! The loader opens a platform dynamic library, resolves `napi_register_module_v1`, and invokes it
//! with the host's existing `napi_env`. All JS extensions share one engine context (design §7.1),
//! so the loader never creates a fresh runtime per addon: the caller hands in the shared env and
//! the addon's values land in the same context as every other extension.
//!
//! This is the macOS/Linux path; Windows uses a forwarding `node.exe` DLL (design §7.3) and is
//! deferred per NFR-004.

use std::path::Path;

use libloading::{Library, Symbol};

use crate::types::{napi_env, napi_value};

/// A loaded `.node` addon and its dynamic library handle.
pub struct LoadedAddon {
    /// Keep the library loaded for the lifetime of the addon.
    #[allow(dead_code, reason = "the handle must stay alive or the addon's code is unmapped")]
    library: Library,
    /// The shared `napi_env` the addon was registered against. Borrowed from the host; the loader
    /// does not own or free it.
    pub env: napi_env,
    /// The module exports object the register function returned.
    pub exports: napi_value,
}

/// Load a `.node` addon at `path` and register it against the shared `env`.
///
/// On macOS the library is opened with `RTLD_NOW | RTLD_LOCAL`; the host binary exports the
/// N-API shim symbols via an exported-symbols list. On Linux `-Wl,--export-dynamic` is used
/// (design §7.3).
///
/// # Safety
/// `path` must point to a valid N-API addon built for the current platform and architecture, and
/// `env` must be the live host `napi_env`. The returned `LoadedAddon` borrows `env`; it must not
/// outlive the host env.
pub unsafe fn load_addon(path: &Path, env: napi_env) -> Result<LoadedAddon, LoadError> {
    // SAFETY: caller guarantees `path` is a valid platform dynamic library.
    let library = unsafe { Library::new(path).map_err(LoadError::Open)? };

    // SAFETY: a N-API addon is required to export `napi_register_module_v1` with this signature.
    let register: Symbol<unsafe extern "C" fn(env: napi_env, exports: napi_value) -> napi_value> =
        unsafe { library.get(b"napi_register_module_v1\0").map_err(LoadError::Symbol)? };

    // The register function expects the module exports object as its second argument. Create a
    // fresh object on the shared engine context and pass it in.
    // SAFETY: `env` is a live `NapiEnv`; the object handle is created inside the call.
    let mut exports: napi_value = std::ptr::null_mut();
    let status = crate::shim::napi_create_object(env, &mut exports);
    if status != crate::types::napi_ok {
        return Err(LoadError::CreateObject(status));
    }

    // SAFETY: `env` is the live host env and `register` is a valid addon entry point.
    let result = unsafe { register(env, exports) };
    // A register function may return the exports object or NULL on failure; treat NULL as the
    // addon's error signal, otherwise prefer the returned object (CommonJS-style assignment).
    if result.is_null() {
        return Err(LoadError::RegisterNull);
    }

    Ok(LoadedAddon {
        library,
        env,
        exports: result,
    })
}

/// Errors that can occur while loading an addon.
#[derive(Debug)]
pub enum LoadError {
    Open(libloading::Error),
    Symbol(libloading::Error),
    CreateObject(crate::types::napi_status),
    RegisterNull,
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Open(e) => write!(f, "failed to open addon: {e}"),
            LoadError::Symbol(e) => write!(f, "missing napi_register_module_v1: {e}"),
            LoadError::CreateObject(s) => write!(f, "failed to create exports object: status {s}"),
            LoadError::RegisterNull => write!(f, "addon register function returned null"),
        }
    }
}

impl std::error::Error for LoadError {}
