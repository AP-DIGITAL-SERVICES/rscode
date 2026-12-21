//! The native-addon load ledger of design §7 (rust-exthost task 26, NFR-008): every `.node` an
//! extension loads is recorded with its owning extension id, and the session drains the queue into
//! the Window log so the load is visible with its addon path (`take_native_loads`).
//!
//! Process-wide for the same reason the RPC queues are (`rpc.rs`): llrt's `with_global` takes plain
//! `fn` pointers, so the `__rscodeLoadNativeModule` bridge cannot capture per-engine state. One Vm
//! serves every extension of the process (§5.2) and one host process owns one session, so the queue
//! matches the architecture. Compiled unconditionally (no engine feature gate) so `exthost_rt`'s
//! surface can name `NativeLoad` in any build.

use std::sync::Mutex;

/// One native addon load: the extension whose activation required it and the resolved absolute
/// `.node` path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeLoad {
    /// The stamped activating extension id (`__rscodeCurrentExtension.id`), or `<unknown>` when a
    /// load happens outside an activation window (a bare eval, say).
    pub extension_id: String,
    /// The absolute path of the loaded `.node` bundle.
    pub path: String,
}

/// The queued loads. Drained by the session after every eval, like the guest-call queue.
static LOADS: Mutex<Vec<NativeLoad>> = Mutex::new(Vec::new());

/// Record one load; the `__rscodeLoadNativeModule` bridge calls this after the loader answers.
pub fn record(extension_id: String, path: String) {
    LOADS
        .lock()
        .expect("native load queue locks")
        .push(NativeLoad { extension_id, path });
}

/// Drains the queued loads; the session writes each into the Window log (NFR-008).
pub fn take_native_loads() -> Vec<NativeLoad> {
    std::mem::take(&mut LOADS.lock().expect("native load queue locks"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loads queue and drain in FIFO order, and a drained queue stays drained.
    #[test]
    fn loads_queue_and_drain() {
        record("acme.first".into(), "/ext/first/addon.node".into());
        record("acme.second".into(), "/ext/second/addon.node".into());
        let drained = take_native_loads();
        let tail = &drained[drained.len() - 2..];
        assert_eq!(tail[0].extension_id, "acme.first");
        assert_eq!(tail[0].path, "/ext/first/addon.node");
        assert_eq!(tail[1].extension_id, "acme.second");
        assert!(take_native_loads().is_empty(), "drained queue stays drained");
    }
}
