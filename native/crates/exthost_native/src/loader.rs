//! The `dlopen` path for trust-gated native guests (design §8.3, FR-016, FR-025).
//!
//! Order matters: the trust gate is checked *before* the library is opened, so an untrusted
//! artifact's code — including its constructors — never runs. A trusted artifact is then opened,
//! its `rscode_extension_v1` descriptor resolved, and the build lock compared; only a descriptor
//! whose ABI version and build id match the host's is activated. Every decision, load and refusal
//! alike, is recorded as a line in the Window log the caller drains into the real log.

use std::fmt;
use std::path::Path;

use libloading::{Library, Symbol};

use crate::trust::{NativeTierNotTrusted, TrustGate, TrustGrant};
use crate::vtable::{DESCRIPTOR_SYMBOL, HOST_ABI_VERSION, HOST_BUILD_ID, RscodeExtensionDescriptor};

/// The named build-lock refusal (FR-025): the artifact was compiled against a different
/// `HostVTable` than the host's. Displayed as `NativeBuildMismatch(<extension-id>)` so the
/// routing table can match on the string; the detail line carries both ids for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeBuildMismatch {
    /// The extension whose artifact mismatched.
    pub extension_id: String,
    /// The host's build id (hex, for the log line).
    pub expected: String,
    /// The artifact's build id (hex, for the log line).
    pub found: String,
}

impl fmt::Display for NativeBuildMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NativeBuildMismatch({})", self.extension_id)
    }
}

impl std::error::Error for NativeBuildMismatch {}

/// Why a native load did not produce a running guest.
#[derive(Debug)]
pub enum NativeLoadError {
    /// The D4 trust gate refused before `dlopen` (NFR-008).
    NotTrusted(NativeTierNotTrusted),
    /// The platform loader could not open the library.
    Open(String),
    /// The library exports no usable `rscode_extension_v1` descriptor.
    MissingDescriptor(String),
    /// The descriptor's ABI major differs from the host's (design §8.1).
    VersionMismatch(vscode_wit::WitVersionMismatch),
    /// The build lock refused the artifact (FR-025).
    BuildMismatch(NativeBuildMismatch),
    /// The descriptor has no `activate` entry point.
    MissingActivate,
    /// `activate` returned non-zero.
    ActivationFailed(i32),
}

impl fmt::Display for NativeLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NativeLoadError::NotTrusted(e) => write!(f, "{e}"),
            NativeLoadError::Open(e) => write!(f, "native library failed to load: {e}"),
            NativeLoadError::MissingDescriptor(e) => write!(f, "native library has no rscode_extension_v1 descriptor: {e}"),
            NativeLoadError::VersionMismatch(e) => write!(f, "{e}"),
            NativeLoadError::BuildMismatch(e) => write!(f, "{e}"),
            NativeLoadError::MissingActivate => write!(f, "native descriptor has no activate entry point"),
            NativeLoadError::ActivationFailed(code) => write!(f, "native activate returned {code}"),
        }
    }
}

impl std::error::Error for NativeLoadError {}

/// What the host does with a refused or failed native load (design §9.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// The extension ships a JS `main`: the refusal is logged and activation continues under the
    /// QuickJS guest (§9.2 rows "untrusted, JS `main` present" and "missing/incompatible, JS
    /// `main` present").
    JsMain,
    /// No JS `main` to fall back to: this error is the extension's activation error, by name
    /// (§9.2 rows "untrusted, no JS `main`" and "missing/incompatible, no JS `main`").
    ActivationError,
}

impl NativeLoadError {
    /// The §9.2 route for this failure given whether the extension's manifest names a JS `main`.
    /// Every native-tier failure routes the same way: log the named error, then fall back when a
    /// JS `main` exists, else fail activation with that same named error.
    pub fn fallback(&self, has_js_main: bool) -> Fallback {
        if has_js_main {
            Fallback::JsMain
        } else {
            Fallback::ActivationError
        }
    }
}

/// A running native guest: the loaded library plus its descriptor. `Drop` runs the guest's
/// `deactivate` before the library handle is released, so the guest's code is still mapped when
/// its shutdown hook executes.
#[derive(Debug)]
pub struct NativeGuest {
    /// The extension this guest runs, for log lines.
    pub extension_id: String,
    descriptor: RscodeExtensionDescriptor,
    // Kept last so it drops last: the library must stay mapped while `deactivate` runs.
    #[allow(dead_code, reason = "the handle keeps the guest's code mapped for deactivate on Drop")]
    library: Library,
}

impl NativeGuest {
    /// The guest's library handle, for tests that read back guest state through the same mapping.
    pub fn library(&self) -> &Library {
        &self.library
    }

    /// Run the guest's `deactivate` hook if it has one. Idempotent: a second call is a no-op.
    pub fn deactivate(&mut self) {
        if let Some(deactivate) = self.descriptor.deactivate.take() {
            // SAFETY: `deactivate` comes from a descriptor whose build id matched the host's, so
            // its signature is the agreed one; the library is still mapped (it drops after this
            // field) and the hook is called at most once thanks to `take`.
            unsafe { deactivate() };
        }
    }
}

impl Drop for NativeGuest {
    fn drop(&mut self) {
        self.deactivate();
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Load and activate the native guest at `path` for `extension_id` (published by `publisher`),
/// under `gate`. Every outcome — grant, refusal, mismatch, success — is pushed to `window_log`
/// as one line; the caller drains those into the real Window log.
///
/// The trust gate runs before `dlopen`; the ABI version and build lock run before `activate`.
pub fn load_native(
    path: &Path,
    extension_id: &str,
    publisher: &str,
    gate: &TrustGate,
    window_log: &mut Vec<String>,
) -> Result<NativeGuest, NativeLoadError> {
    let grant: TrustGrant = match gate.decide(extension_id, publisher) {
        Ok(grant) => grant,
        Err(refusal) => {
            window_log.push(format!(
                "Native extension '{extension_id}' refused: {refusal} (add the publisher to trustedNativeExtensionPublishers or the id to rscode.trustedNativeExtensions)"
            ));
            return Err(NativeLoadError::NotTrusted(refusal));
        }
    };

    // SAFETY: the trust gate admitted this artifact, so its code may run in this process. The
    // path comes from the extension's installed location, resolved by the caller.
    let library = unsafe { Library::new(path) }.map_err(|e| {
        let err = NativeLoadError::Open(e.to_string());
        window_log.push(format!("Native extension '{extension_id}' failed to load: {err}"));
        err
    })?;

    // The descriptor is exported as a getter function rather than a bare static: a function
    // symbol is the one shape `dlsym` resolves identically on every platform, and the Rust SDK
    // can emit it without a `#[no_mangle]` static.
    type DescriptorGetter = unsafe extern "C" fn() -> *const RscodeExtensionDescriptor;

    // SAFETY: resolves the descriptor getter in the just-loaded library. The symbol is only
    // called, never transmuted; a wrong signature is caught by the build lock before `activate`.
    let getter: Symbol<DescriptorGetter> = unsafe { library.get(DESCRIPTOR_SYMBOL) }.map_err(|e| {
        let err = NativeLoadError::MissingDescriptor(e.to_string());
        window_log.push(format!("Native extension '{extension_id}' failed to load: {err}"));
        err
    })?;

    // SAFETY: calling the getter of a trusted artifact yields a pointer to its static descriptor;
    // the pointer is valid for the library's lifetime and only the version and build-id fields
    // are read before any other guest code runs.
    let descriptor: RscodeExtensionDescriptor = unsafe { std::ptr::read(getter()) };

    if descriptor.abi_version != HOST_ABI_VERSION {
        let mismatch = vscode_wit::WitVersionMismatch {
            expected: crate::VSCODE_WIT_VERSION.to_owned(),
            found: descriptor.abi_version.to_string(),
        };
        window_log.push(format!("Native extension '{extension_id}' refused: {mismatch}"));
        return Err(NativeLoadError::VersionMismatch(mismatch));
    }

    if descriptor.build_id != HOST_BUILD_ID {
        let mismatch = NativeBuildMismatch {
            extension_id: extension_id.to_owned(),
            expected: hex(&HOST_BUILD_ID),
            found: hex(&descriptor.build_id),
        };
        window_log.push(format!(
            "Native extension '{extension_id}' refused: {mismatch} (expected build {}, found {})",
            mismatch.expected, mismatch.found
        ));
        return Err(NativeLoadError::BuildMismatch(mismatch));
    }

    let Some(activate) = descriptor.activate else {
        window_log.push(format!(
            "Native extension '{extension_id}' failed to load: {}",
            NativeLoadError::MissingActivate
        ));
        return Err(NativeLoadError::MissingActivate);
    };

    // SAFETY: `activate` comes from a descriptor whose ABI version and build id both matched, so
    // its signature is the agreed one. The vtable pointer is to a host static that outlives the
    // guest. A non-zero return is the guest reporting activation failure; the guest's code stays
    // contained because the trust gate admitted it.
    let code = unsafe { activate(&crate::vtable::HOST_VTABLE) };
    if code != 0 {
        let err = NativeLoadError::ActivationFailed(code);
        window_log.push(format!("Native extension '{extension_id}' failed to activate: {err}"));
        return Err(err);
    }

    window_log.push(format!(
        "Native extension '{extension_id}' loaded from {} (trusted via {})",
        path.display(),
        grant.source()
    ));

    Ok(NativeGuest {
        extension_id: extension_id.to_owned(),
        descriptor,
        library,
    })
}
