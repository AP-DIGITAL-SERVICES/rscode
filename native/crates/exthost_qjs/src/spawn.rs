//! The attributed-spawn sink (design §10.2, FR-021, task 21): the engine-side half of the
//! attributed-spawn registry. Every `child_process.spawn` a guest makes is reported here — pid,
//! owning extension id, command — by the `child_process` shim (`polyfills/child_process_shim.js`),
//! and reported again when the child exits, so the host's registry (exthost_rt's `spawn_registry`,
//! W7's consumption point for kill-tree-on-deactivate and crash reaping) always reflects live
//! extension children.
//!
//! The sink is a process-wide slot rather than an engine parameter because the reporting call sites
//! are JS→Rust `Func` bridges installed on the Vm's globals at attach time: llrt's `with_global`
//! takes plain `fn(&Ctx)` pointers, so no per-engine state can be captured — the bridge functions
//! reach the registry through this slot. One Vm serves every extension of the process (§5.2) and
//! one host process owns one registry, so a process-wide slot matches the architecture. The engine
//! crate owns only the trait and the slot; the registry itself lives in `exthost_rt` so W7's reaper
//! (tasks 27–29) consumes it without a dependency inversion.

use std::sync::{Arc, Mutex};

/// The host-side consumer of attributed-spawn notifications. Implementations must be cheap and
/// non-blocking: notifications arrive on the Vm's thread, inside the eval that drove the spawn or
/// the exit event, so a blocking sink stalls every extension.
pub trait SpawnSink: Send + Sync {
    /// A guest `child_process.spawn` produced a live child: `pid` is the child's process id,
    /// `extension_id` the extension stamped as current at spawn time (`"unknown"` when no extension
    /// has activated yet — the same fallback the `vscode` facade uses), `command` the spawned
    /// executable as the guest passed it.
    fn spawned(&self, pid: u32, extension_id: &str, command: &str);
    /// The child with `pid` emitted its `exit` event. Unregistering is idempotent: an unknown pid
    /// (a child the host already reaped, or one whose spawn predates the sink) is ignored.
    fn exited(&self, pid: u32);
}

/// The process-wide sink slot. A `Mutex<Option<..>>` (not a `OnceLock`) so tests can install a
/// recording sink and clear it afterwards; production installs once per engine creation and never
/// clears.
static SINK: Mutex<Option<Arc<dyn SpawnSink>>> = Mutex::new(None);

/// Installs the attributed-spawn sink, replacing any previous one. Called by `exthost_rt` when the
/// guest engine is created; idempotent.
pub fn set_spawn_sink(sink: Arc<dyn SpawnSink>) {
    *SINK.lock().expect("spawn sink slot locks") = Some(sink);
}

/// Drops the installed sink (test cleanup: a recording sink must not leak into the next test's
/// engine in the same process).
pub fn clear_spawn_sink() {
    *SINK.lock().expect("spawn sink slot locks") = None;
}

/// The `__rscodeSpawnRegister` bridge's forwarder. Missing sink is a no-op (the rquickjs fallback
/// engine has no spawn interception, and a featureless host has no registry to notify).
#[cfg(feature = "engine-llrt")]
pub(crate) fn notify_spawned(pid: u32, extension_id: &str, command: &str) {
    let sink = SINK.lock().expect("spawn sink slot locks").clone();
    if let Some(sink) = sink {
        sink.spawned(pid, extension_id, command);
    }
}

/// The `__rscodeSpawnUnregister` bridge's forwarder.
#[cfg(feature = "engine-llrt")]
pub(crate) fn notify_exited(pid: u32) {
    let sink = SINK.lock().expect("spawn sink slot locks").clone();
    if let Some(sink) = sink {
        sink.exited(pid);
    }
}
