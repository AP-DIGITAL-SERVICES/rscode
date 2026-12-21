//! The native-tier backend: the `rscode_extension_v1` descriptor a `cdylib` extension exports
//! (design §8.3), emitted by [`export_native_descriptor!`].
//!
//! The descriptor mirrors `exthost_native`'s `RscodeExtensionDescriptor` field for field — the
//! two crates cannot share the type (`rscode_sdk` → `vscode_wit` only, per design §3.2), and the
//! build lock is what makes a drift between them a loud refusal instead of a silent corruption:
//! a guest built against a different `HostVTable` layout carries a different build id and is
//! refused with `NativeBuildMismatch` (FR-025).

/// The vtable ABI version, the major of the contract version as a number. Matches
/// `exthost_native::HOST_ABI_VERSION`; a guest whose descriptor differs is refused with
/// `WitVersionMismatch`.
pub const NATIVE_ABI_VERSION: u32 = 0;

/// The build lock tag, byte for byte `exthost_native::HOST_BUILD_ID`. A guest built from an SDK
/// whose tag differs from the host's is refused with `NativeBuildMismatch` before `activate`
/// runs — the vtable layout it was compiled against is not the host's.
pub const NATIVE_BUILD_ID: [u8; 32] = *b"rscode-native-vtable-v0.1.0\0\0\0\0\0";

/// The `HostVTable` layout, byte-compatible with `exthost_native::HostVTable`. The SDK only ever
/// *reads* it (the host hands a pointer to `activate`); it is `repr(C)` and the build lock is the
/// drift guard.
#[repr(C)]
pub struct HostVTable {
    /// `output.append(channel, text)` — append to the extension's output channel; `None` when the
    /// host does not render it for native guests yet.
    pub output_append: Option<unsafe extern "C" fn(
        channel: *const std::ffi::c_char,
        text: *const std::ffi::c_char,
    ) -> i32>,
    /// `window.set-status-bar-message(text)`; `None` when not rendered.
    pub window_set_status_bar_message: Option<unsafe extern "C" fn(text: *const std::ffi::c_char) -> i32>,
}

/// The descriptor layout, byte-compatible with `exthost_native::RscodeExtensionDescriptor`.
#[repr(C)]
pub struct RscodeExtensionDescriptor {
    /// The [`NATIVE_ABI_VERSION`] the guest was built against.
    pub abi_version: u32,
    /// The [`NATIVE_BUILD_ID`] the guest was built against.
    pub build_id: [u8; 32],
    /// The guest's activation entry point; the host calls it with a live `HostVTable`.
    pub activate: Option<unsafe extern "C" fn(vtable: *const HostVTable) -> i32>,
    /// The guest's shutdown hook; optional.
    pub deactivate: Option<unsafe extern "C" fn()>,
}

/// Emit the `rscode_extension_v1` descriptor getter for a native `cdylib` extension.
///
/// The argument is an expression that constructs the extension (usually `<Type>::default`); the
/// generated `activate` calls it, runs `Extension::activate` and maps the result to the C status
/// (`0` ok, non-zero failure). The getter is `#[unsafe(no_mangle)]` + `extern "C"` — the one
/// `unsafe` attribute in the SDK, contained in the macro expansion so the crate keeps
/// `#![forbid(unsafe_code)]` and authors never write it.
///
/// The macro is invoked by [`crate::register!`] on native targets; authors never call it directly.
#[doc(hidden)]
#[macro_export]
macro_rules! export_native_descriptor {
    ($construct:expr) => {
        #[unsafe(no_mangle)]
        extern "C" fn rscode_extension_v1() -> *const $crate::native::RscodeExtensionDescriptor {
            unsafe extern "C" fn __rscode_activate(vtable: *const $crate::native::HostVTable) -> i32 {
                let _ = vtable;
                let mut extension = ($construct)();
                match $crate::extension::Extension::activate(&mut extension) {
                    Ok(()) => 0,
                    Err(_) => 1,
                }
            }

            unsafe extern "C" fn __rscode_deactivate() {
                let mut extension = ($construct)();
                $crate::extension::Extension::deactivate(&mut extension);
            }

            static DESCRIPTOR: $crate::native::RscodeExtensionDescriptor =
                $crate::native::RscodeExtensionDescriptor {
                    abi_version: $crate::native::NATIVE_ABI_VERSION,
                    build_id: $crate::native::NATIVE_BUILD_ID,
                    activate: Some(__rscode_activate),
                    deactivate: Some(__rscode_deactivate),
                };
            &raw const DESCRIPTOR
        }
    };
}

pub use export_native_descriptor;
