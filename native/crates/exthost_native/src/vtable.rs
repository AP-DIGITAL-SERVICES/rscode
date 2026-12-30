//! The hand-maintained `HostVTable` rendering of `vscode.wit` (design §8.1) and the
//! `rscode_extension_v1` descriptor every native `cdylib` guest exports (design §8.3).
//!
//! The vtable is the host-side call surface a native guest receives in `activate`. It is a plain
//! `repr(C)` struct of optional entry points: an entry that is `None` is a `vscode.wit` function
//! the host does not render for native guests yet, and the SDK maps a null entry to the same
//! `error.not-implemented` a WASM guest gets from an unwired import. Entries are appended only —
//! reordering or removing one changes the ABI and must bump [`HOST_ABI_VERSION`] and regenerate
//! [`HOST_BUILD_ID`].

use std::os::raw::c_char;

/// Vtable ABI version, the major of [`crate::VSCODE_WIT_VERSION`] as a number. A guest whose
/// descriptor `abi_version` differs is refused with `vscode_wit::WitVersionMismatch` before its
/// build id is even read.
pub const HOST_ABI_VERSION: u32 = 0;

/// Build lock (FR-025, R7): the byte tag both sides of the C-ABI are compiled against. Any change
/// to [`HostVTable`] or [`RscodeExtensionDescriptor`] — a new entry, a repack, a signature change —
/// must regenerate this tag; a guest whose descriptor carries a different tag is refused with
/// `NativeBuildMismatch` so vtable drift can never become a silent memory corruption.
///
/// The tag is the crate version of this crate at the time of the last vtable change, hashed with
/// the vtable's field list by `port/tools/exthost/native-build-id` (task 37); until that tool
/// lands the tag is a fixed placeholder the fixture shares.
pub const HOST_BUILD_ID: [u8; 32] = *b"rscode-native-vtable-v0.1.0\0\0\0\0\0";

/// Host call surface handed to a native guest's `activate` (design §8.3). Every pointer is an
/// optional entry point; `None` means "not rendered for native guests yet" and the guest-side SDK
/// turns a null call into `error.not-implemented`.
///
/// String arguments are borrowed UTF-8 slices valid for the duration of the call; results follow
/// the WIT `result<_, error>` shape as `i32` status codes (`0` ok, non-zero a `types.error`
/// variant index) until the SDK's rich error channel lands with task 37.
#[repr(C)]
pub struct HostVTable {
    /// `output.append(channel, text)` — append to the extension's output channel.
    pub output_append: Option<unsafe extern "C" fn(channel: *const c_char, text: *const c_char) -> i32>,
    /// `window.set-status-bar-message(text)` — transient status bar text for this extension.
    pub window_set_status_bar_message: Option<unsafe extern "C" fn(text: *const c_char) -> i32>,
}

/// The static `HostVTable` the host hands to every native guest. Entries are filled as the SDK's
/// native backend grows (task 37); a `None` is the documented not-implemented signal.
pub static HOST_VTABLE: HostVTable = HostVTable {
    output_append: None,
    window_set_status_bar_message: None,
};

/// The descriptor a native `cdylib` guest exports under the symbol `rscode_extension_v1`
/// (design §8.3). The loader reads `abi_version` and `build_id` before calling `activate`, so a
/// stale artifact is refused by name instead of calling through a drifted vtable.
#[repr(C)]
#[derive(Debug)]
pub struct RscodeExtensionDescriptor {
    /// The [`HOST_ABI_VERSION`] the guest was built against.
    pub abi_version: u32,
    /// The [`HOST_BUILD_ID`] the guest was built against; exact match required.
    pub build_id: [u8; 32],
    /// Extension entry point; called with a pointer to the host's [`HostVTable`]. Returns 0 on
    /// success, non-zero on activation failure (reported like a trapping WASM `activate`).
    pub activate: Option<unsafe extern "C" fn(vtable: *const HostVTable) -> i32>,
    /// Optional shutdown hook, run on host deactivation before the library is unloaded.
    pub deactivate: Option<unsafe extern "C" fn()>,
}

/// The exported symbol name the loader resolves (design §8.3).
pub const DESCRIPTOR_SYMBOL: &[u8] = b"rscode_extension_v1";
