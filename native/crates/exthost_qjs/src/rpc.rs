//! The guest↔host RPC plumbing of design §6.4 (task 22, FR-008): the transport half of the `vscode`
//! facade. The facade's async APIs send requests to the parent's MainThread proxies, and the parent
//! calls back into the facade for the proxies it serves (contributed-command execution, language
//! provider invocation).
//!
//! Two process-wide queues bridge the synchronous engine to the session's socket loop:
//!
//! - **Outgoing** (`__rscodeRpcSend`): the facade calls the bridge with proxy, method and a JSON
//!   argument array and gets a local id; the promise it wraps stays pending in JS. The session drains
//!   the queue after every eval (`take_guest_calls`), issues each call on its `Client`, and settles
//!   the JS promise from the wire reply through `LlrtEngine::settle_guest_call`.
//! - **Host-call settlements** (`__rscodeHostCallSettled`): a parent→guest request whose facade
//!   handler returned a real promise (a provider that awaits, a command that awaits its own RPC)
//!   cannot reply synchronously. The facade hands the session a call id, and when the promise
//!   settles the bridge queues the outcome here; the session drains it (`take_host_settlements`)
//!   and answers the wire request it parked.
//!
//! The slots are process-wide for the same reason the spawn sink is (`spawn.rs`): llrt's
//! `with_global` takes plain `fn` pointers, so the bridge functions cannot capture per-engine state.
//! One Vm serves every extension of the process (§5.2) and one host process owns one session, so the
//! queues match the architecture. Compiled unconditionally (no engine feature gate) so `exthost_rt`'s
//! `GuestRuntime` surface can name `GuestCall` in any build.

use std::sync::Mutex;

/// One facade→parent call the session must issue on its `Client`. `args` is the JSON-serialized
/// argument array the facade produced (`JSON.stringify` with the facade's Uri/Range replacers);
/// `local_id` correlates the wire reply back to the JS promise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestCall {
    /// The facade-local correlation id, unique per engine process run.
    pub local_id: u32,
    /// The MainThread proxy name as the parent serves it (`MainThreadCommands`, ...).
    pub proxy: String,
    /// The proxy method (`$executeCommand`, ...).
    pub method: String,
    /// The JSON argument array.
    pub args: String,
}

/// Local id counter and the queued outgoing calls. Ids start at 1 so 0 can never alias an
/// uninitialized slot.
static OUTGOING: Mutex<(u32, Vec<GuestCall>)> = Mutex::new((1, Vec::new()));

/// Settlements of async host→guest calls: `(call_id, ok, payload_json)`.
static HOST_SETTLED: Mutex<Vec<(u32, bool, String)>> = Mutex::new(Vec::new());

/// The `__rscodeRpcSend` bridge: queue one facade→parent call and answer its local id.
pub fn send_guest_call(proxy: String, method: String, args: String) -> u32 {
    let mut guard = OUTGOING.lock().expect("guest call queue locks");
    let local_id = guard.0;
    guard.0 += 1;
    guard.1.push(GuestCall {
        local_id,
        proxy,
        method,
        args,
    });
    local_id
}

/// Drains the queued facade→parent calls; the session issues each on its `Client` and remembers the
/// wire req → local id mapping.
pub fn take_guest_calls() -> Vec<GuestCall> {
    std::mem::take(&mut OUTGOING.lock().expect("guest call queue locks").1)
}

/// The `__rscodeHostCallSettled` bridge: queue the outcome of an async host→guest call.
pub fn host_call_settled(call_id: u32, ok: bool, payload: String) {
    HOST_SETTLED
        .lock()
        .expect("host settlement queue locks")
        .push((call_id, ok, payload));
}

/// Drains the queued host→guest settlements; the session answers the parked wire requests.
pub fn take_host_settlements() -> Vec<(u32, bool, String)> {
    std::mem::take(&mut HOST_SETTLED.lock().expect("host settlement queue locks"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The queue hands out increasing local ids and drains in FIFO order.
    #[test]
    fn outgoing_calls_queue_and_drain() {
        let _guard = crate::test_support::lock();
        let first = send_guest_call(
            "MainThreadCommands".into(),
            "$getCommands".into(),
            "[]".into(),
        );
        let second = send_guest_call(
            "MainThreadStorage".into(),
            "$setValue".into(),
            "[true,\"k\",1]".into(),
        );
        assert!(second > first);
        let calls = take_guest_calls();
        assert!(calls.len() >= 2);
        let tail = &calls[calls.len() - 2..];
        assert_eq!(tail[0].local_id, first);
        assert_eq!(tail[0].proxy, "MainThreadCommands");
        assert_eq!(tail[1].args, "[true,\"k\",1]");
        assert!(take_guest_calls().is_empty(), "drained queue stays drained");
    }

    /// Host-call settlements queue and drain the same way.
    #[test]
    fn host_settlements_queue_and_drain() {
        let _guard = crate::test_support::lock();
        host_call_settled(7, true, "{\"x\":1}".into());
        host_call_settled(8, false, "{\"message\":\"boom\"}".into());
        let drained = take_host_settlements();
        assert!(drained.contains(&(7, true, "{\"x\":1}".to_string())));
        assert!(drained.contains(&(8, false, "{\"message\":\"boom\"}".to_string())));
        assert!(take_host_settlements().is_empty());
    }
}
