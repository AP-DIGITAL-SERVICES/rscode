//! The cancellation registry of design §5.4 (task 15; FR-003, FR-005, C4): inbound `Cancel` frames against
//! in-flight token-backed requests, keyed by request id as upstream's `_cancelInvokedHandlers` is keyed by
//! `callId` (rpcProtocol.ts). A cancel for a pending request drives the guest kind's cancellation route
//! through `GuestRuntime::cancel` — the JS engine's interrupt handle today; the WASM epoch bump and the
//! native tier's cooperative call-context flag when W8 lands those guests — and the request's settle then
//! answers upstream's cancellation shape: `ReplyErrError` carrying the serialized `CancellationError` of
//! errors.ts, so the main side's cancellation path (`raceCancellation`) resolves exactly as it does against
//! the Bun host. A cancel for an unknown or already-settled id is upstream's no-op (`_receiveCancel` on an
//! absent handler).
//!
//! Cancellation is cooperative on the native tier by contract, not by mechanism: native guests are
//! full-trust code (FR-005's documented exception), so their flag is one they poll, documented at
//! `GuestRuntime::cancel` and pinned by the routing test below until the W8 SDK docs land.
//!
//! Today's dispatch is synchronous (design §5.1's single queue), so a cancel physically lands mid-flight
//! only once W5's nested pump lets guest code wait on the socket. The registry is that pump's hook; the
//! session already routes every cancel and every settle through it so the semantics are pinned now.

use std::collections::HashMap;

use serde_json::Value;
use serde_json::json;

use crate::guest::GuestRuntime;

/// Upstream's serialized `CancellationError` (errors.ts `transformErrorForSerialization` of
/// `new CancellationError()`): `name` and `message` are both `Canceled`, which is exactly what the far
/// side's `isCancellationError` recognizes (`error.name === canceledName && error.message ===
/// canceledName`). The stack mirrors the parent's `serialized_error` helper shape.
pub fn cancellation_error() -> Value {
    json!({ "$isError": true, "name": "Canceled", "message": "Canceled", "stack": "Error: Canceled" })
}

/// What `settle` found for a request leaving the in-flight set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    /// No cancel landed (or the request was never token-tracked): reply as computed.
    Normal,
    /// A cancel landed while the request was in flight: the reply is upstream's cancellation shape — the
    /// guest was interrupted, so the value it would have produced is gone.
    Cancelled,
}

impl Settled {
    pub fn is_cancelled(self) -> bool {
        matches!(self, Settled::Cancelled)
    }
}

/// The in-flight token-backed (cancellable) guest-bound requests and whether a cancel frame caught them.
/// Non-cancellable requests never register: upstream stores a cancel handler only when the request carries
/// a token (`_receiveRequest`'s `usesCancellationToken`).
#[derive(Default)]
pub struct Cancels {
    pending: HashMap<u32, bool>,
}

impl Cancels {
    /// A cancellable request entered dispatch.
    pub fn begin(&mut self, req: u32) {
        self.pending.insert(req, false);
    }

    /// A `Cancel` frame arrived: a pending request is marked and its guest driven through its kind's
    /// cancellation route (`GuestRuntime::cancel`); returns true when a pending request took the cancel.
    /// An unknown or already-settled id is the no-op, as is a second cancel for the same request —
    /// upstream deletes the handler when it fires.
    pub fn cancel(&mut self, req: u32, guest: &mut dyn GuestRuntime) -> bool {
        let Some(cancelled) = self.pending.get_mut(&req) else {
            return false;
        };
        if *cancelled {
            return false;
        }
        *cancelled = true;
        guest.cancel(req);
        true
    }

    /// The request left the in-flight set: what its reply must be. The id is forgotten, so a late cancel
    /// is the unknown-id no-op (the parent's `cancel` doc: the host still answers, with a cancellation
    /// error — the answer is what settles here).
    pub fn settle(&mut self, req: u32) -> Settled {
        match self.pending.remove(&req) {
            Some(true) => Settled::Cancelled,
            _ => Settled::Normal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest::{ExtensionDescription, FakeGuest};

    /// W8's WASM/native route double: overrides the trait hook the way those guests will (an epoch bump on
    /// the guest's `Store`; the cooperative flag in the native call context) and records the request ids it
    /// was handed. Its `interrupt` must stay silent — the JS route is the default the override replaces,
    /// not an addition to it.
    #[derive(Default)]
    struct EpochGuest {
        cancelled: Vec<u32>,
        interrupted: usize,
    }

    impl GuestRuntime for EpochGuest {
        fn activate(
            &mut self,
            _extension: &ExtensionDescription,
            _event: &str,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        fn deactivate(&mut self, _id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        fn interrupt(&mut self) {
            self.interrupted += 1;
        }

        fn cancel(&mut self, request_id: u32) {
            self.cancelled.push(request_id);
        }
    }

    /// The JS route (task 15's acceptance, JS kind): a pending request's cancel fires the engine interrupt
    /// through the trait's default, and the settle reports Cancelled; once settled, the id is forgotten.
    #[test]
    fn the_js_route_interrupts_the_engine_and_settles_cancelled() {
        let mut cancels = Cancels::default();
        let mut guest = FakeGuest::default();
        cancels.begin(1);
        assert!(cancels.cancel(1, &mut guest));
        assert_eq!(
            guest.interrupted(),
            1,
            "the default hook drives the engine's interrupt handle"
        );
        assert_eq!(cancels.settle(1), Settled::Cancelled);
        assert!(!cancels.cancel(1, &mut guest), "a settled id is forgotten");
        assert_eq!(guest.interrupted(), 1);
    }

    /// The WASM/native route (task 15's acceptance, the W8 kinds): the registry hands the guest the request
    /// id through the trait hook, and the guest's own mechanism — epoch bump, cooperative flag — is what
    /// runs; the JS interrupt stays out of it.
    #[test]
    fn a_guest_kind_with_its_own_route_gets_the_request_id() {
        let mut cancels = Cancels::default();
        let mut guest = EpochGuest::default();
        cancels.begin(7);
        assert!(cancels.cancel(7, &mut guest));
        assert_eq!(guest.cancelled, [7]);
        assert_eq!(guest.interrupted, 0, "the override replaces the JS route");
        assert_eq!(cancels.settle(7), Settled::Cancelled);
    }

    /// Upstream's no-ops: a cancel nobody is waiting on, a second cancel for the same request (the handler
    /// was deleted when it fired), and a settle nobody began.
    #[test]
    fn unknown_and_repeated_cancels_are_no_ops() {
        let mut cancels = Cancels::default();
        let mut guest = FakeGuest::default();
        assert!(!cancels.cancel(42, &mut guest));
        cancels.begin(3);
        assert!(cancels.cancel(3, &mut guest));
        assert!(!cancels.cancel(3, &mut guest), "the handler fired once");
        assert_eq!(guest.interrupted(), 1);
        assert_eq!(cancels.settle(3), Settled::Cancelled);
        assert_eq!(
            cancels.settle(99),
            Settled::Normal,
            "a request nobody began settles Normal"
        );
    }

    /// A request that replies before any cancel settles Normal, and the late cancel that follows is the
    /// unknown-id no-op (upstream's order: the reply removed the handler first).
    #[test]
    fn a_settled_request_forgets_its_cancel() {
        let mut cancels = Cancels::default();
        let mut guest = FakeGuest::default();
        cancels.begin(4);
        assert_eq!(cancels.settle(4), Settled::Normal);
        assert!(!cancels.cancel(4, &mut guest));
        assert_eq!(guest.interrupted(), 0);
    }

    /// The wire shape (task 15's acceptance): the serialized error is what errors.ts
    /// `isCancellationError` recognizes on the far side — name and message both `Canceled`.
    #[test]
    fn the_cancellation_shape_is_what_the_far_side_recognizes() {
        let error = cancellation_error();
        assert_eq!(error["$isError"], true);
        assert_eq!(error["name"], "Canceled");
        assert_eq!(
            error["message"], "Canceled",
            "isCancellationError: error.name === error.message === 'Canceled'"
        );
        assert!(error["stack"].as_str().unwrap().contains("Canceled"));
    }
}
