//! The handshake state machine of design §4.2 (FR-002), ported from `extensionHostProcess.ts::connectToRenderer`:
//! Ready → init data → version gate → Initialized → the pre-start calls answered in arrival order through the
//! normal dispatch (C4 — no special-casing that could reorder them) → Running on `$startExtensionHost`, with
//! Terminate or socket EOF ending the session. The design's `InitDataReceived`, `VersionCheck` and
//! `InitializedSent` states are traversed inside one `step`: parsing the init data, gating its version and
//! answering Initialized need no interleave with the socket.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use serde_json::{Value, json};

use crate::activation::{Activation, Activator, Report};
use crate::cancel::{Cancels, cancellation_error};
use crate::client::{Client, Received};
use crate::console::{ConsoleForwarder, ErrorAttribution};
use crate::documents::Mirror;
use crate::guest::{GuestRuntime, NullGuest, TestsRun};
use crate::io::{Inbound, Io};
use crate::protocol::rpc::{Arg, Message, Reply, VSBUFFER_KEY};
use crate::registry::{Identifier, Registry};
use crate::supervision::{self, ParentWatch};

/// extensionHostProtocol.ts `MessageType`: the one-byte Regular payloads of the handshake and of Terminate.
/// `pub` for the wire-peer integration tests (`tests/`), which speak the protocol from the parent side.
pub const MESSAGE_INITIALIZED: u8 = 1;
pub const MESSAGE_READY: u8 = 2;
pub const MESSAGE_TERMINATE: u8 = 3;

/// The `payload` the reply settle passes for a `Reply::Empty`: upstream resolves `ReplyOKEmpty` with
/// `undefined`, and the facade's `__rscodeRpcSettle` turns this non-JSON sentinel back into `undefined`.
/// A real reply value is always serialized JSON, so the bare text never collides with one.
pub const UNDEFINED_REPLY: &str = "$undefined";

/// Design §4.2 fixes exit 81 for a version mismatch (upstream's `ExtensionHostExitCode.VersionMismatch` is 55;
/// the spec's code wins so the parent's host-exit path can tell the Rust gate apart from the Bun host).
pub const EXIT_VERSION_MISMATCH: i32 = 81;

/// The version this binary expects in `IExtensionHostInitData.version`, mirroring
/// `app/src/main.rs::version_for_quality` for a stable build; the gate compares base versions, so a
/// `-<quality>` suffix on either side is not a mismatch. Task 7's parent-side build-id check is the
/// spawn-time half of this gate.
pub const HOST_VERSION: &str = "1.151.0";

/// The states the socket observes (design §4.2's diagram); `Deactivating`'s deactivate-and-exit work is
/// task 6's, this task records the transition and exits cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Ready sent, waiting for the init data.
    ReadySent,
    /// Initialized sent, answering the pre-start calls until `$startExtensionHost`.
    PreStart,
    /// `$startExtensionHost` ran: star activation is no longer held (its orchestration is W4's).
    Running,
    /// Terminate or EOF: shutdown in progress.
    Deactivating,
}

/// How `run` ends; `exit_code` is what the process exits with.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Terminate or socket EOF (the parent is gone): deactivate and exit 0.
    Shutdown,
    /// The version gate refused the parent's init data.
    VersionMismatch { expected: String, found: String },
}

impl Outcome {
    pub fn exit_code(&self) -> i32 {
        match self {
            Outcome::Shutdown => 0,
            Outcome::VersionMismatch { .. } => EXIT_VERSION_MISMATCH,
        }
    }
}

/// The parts of `IExtensionHostInitData` the handshake itself consumes, exactly as
/// `exthost/src/session.rs::init_data` produces them; the rest stays in `raw` for the ExtHost core (W4).
/// `telemetryInfo` is deliberately never read into a pipeline: the host initializes telemetry nowhere
/// (C6, NFR-002).
#[derive(Debug)]
pub struct InitData {
    raw: Value,
    version: String,
    parent_pid: u32,
    auto_start: bool,
    is_remote: bool,
}

impl InitData {
    fn parse(data: &[u8]) -> anyhow::Result<Self> {
        let raw: Value = serde_json::from_slice(data)?;
        let version = raw["version"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("init data has no string version"))?
            .to_owned();
        let parent_pid = u32::try_from(raw["parentPid"].as_u64().unwrap_or(0)).unwrap_or(0);
        let auto_start = raw["autoStart"].as_bool().unwrap_or(false);
        let is_remote = raw["remote"]["isRemote"].as_bool().unwrap_or(false);
        Ok(InitData {
            raw,
            version,
            parent_pid,
            auto_start,
            is_remote,
        })
    }

    /// The untouched `IExtensionHostInitData` for the ExtHost core's actors (W4).
    pub fn raw(&self) -> &Value {
        &self.raw
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// Drives §10's parent-death watch; `0` disables it.
    pub fn parent_pid(&self) -> u32 {
        self.parent_pid
    }

    /// The port always sends `false` (EagerManualStart): activation waits for `$startExtensionHost`.
    pub fn auto_start(&self) -> bool {
        self.auto_start
    }

    pub fn is_remote(&self) -> bool {
        self.is_remote
    }
}

/// The base of `1.151.0[-insider]`: build channels of one version are not a mismatch.
fn base_version(version: &str) -> &str {
    version.split('-').next().unwrap_or(version)
}

/// The one-based rpc id of a MainContext proxy, resolved against the generated table (the same lookup the
/// parent's `exthost::proxy_id` does) so a host call never hardcodes a number the generator could move.
fn proxy_id(name: &str) -> u8 {
    let index = crate::protocol::proxy_ids::PROXY_NAMES
        .iter()
        .position(|n| *n == name)
        .unwrap_or_else(|| panic!("unknown proxy {name}"));
    u8::try_from(index + 1).expect("more than 255 proxies")
}

fn proxy_name(rpc_id: u8) -> Option<&'static str> {
    let index = usize::from(rpc_id.saturating_sub(1));
    crate::protocol::proxy_ids::PROXY_NAMES.get(index).copied()
}

/// The JSON value of an argument as the guest reads it: the inverse of `Arg::from_value`, so a `VSBuffer`
/// crosses as `{"$vsbuffer": <base64>}` — the shape the facade's `$writeFile` handler decodes. Dropping a
/// buffer would shift every later argument into the wrong slot.
fn arg_json(arg: Arg) -> Option<Value> {
    match arg {
        Arg::Json(value) => Some(value),
        Arg::Buffer(bytes) => Some(vsbuffer(bytes)),
        Arg::Undefined => Some(Value::Null),
        Arg::JsonWithBuffers { .. } => None,
    }
}

fn vsbuffer(bytes: Vec<u8>) -> Value {
    use base64::Engine;
    json!({ VSBUFFER_KEY: base64::engine::general_purpose::STANDARD.encode(bytes) })
}

/// The handshake and the dispatch that survives it: one `Session` owns the `Client` on the JS thread of
/// design §5.1, so every inbound message is handled in socket order.
pub struct Session {
    io: Io,
    client: Client,
    expected_version: String,
    phase: Phase,
    init: Option<InitData>,
    /// The pre-start calls answered while `PreStart`, in arrival order (FR-002).
    pre_start: Vec<String>,
    /// The extension delta `$startExtensionHost` carried — the hook task 12's activation orchestration took over.
    start_delta: Option<Value>,
    /// The registry of design §5.2, seeded from the init data and advanced by every extension delta in wire
    /// order (C4). Present once the init data passed the version gate.
    registry: Option<Registry>,
    /// Ids of `myExtensions` (lowercased): the only extensions this host activates (`isHostExtension`).
    mine: HashSet<String>,
    /// The activation orchestration (FR-003, FR-005): per-extension operations, event matching, eager/star
    /// order, reverse-order deactivation on shutdown.
    activator: Activator,
    /// The document mirror of design §5.3 (task 14): every open document's text and the tab model, fed by
    /// the document/tab calls below in the same wire order every other call observes (C4).
    mirror: Mirror,
    /// The spike engine when the build carries one and the process installed it, else the `NullGuest` (task
    /// 5's honest not-implemented failure): one field, one orchestration path.
    guest: Box<dyn GuestRuntime>,
    /// §5.4's cancellation registry: in-flight token-backed requests and whether a cancel frame caught
    /// them; settles swap the reply to upstream's cancellation shape.
    cancels: Cancels,
    /// The Window-log lines the session produced (deactivation errors and the activation-error mirror);
    /// task 13 also forwards each one as a console entry, and the tests keep asserting them here.
    window_log: Vec<String>,
    /// The console mirror of design §5.2 (task 13): the init data's `consoleForward` flags, the
    /// `$logExtensionHostMessage` entries and the stderr mirror. The facade (W5) routes every
    /// `console.*` call through `console_log`.
    console: ConsoleForwarder,
    /// `Error.prepareStackTrace`'s attribution state (task 13): session-owned so one cache serves
    /// every guest of the process, driven by the facade on stack access.
    attribution: ErrorAttribution,
    /// Pending facade → parent calls: wire request id → facade local id (task 22).
    guest_calls: HashMap<u32, u32>,
    /// Pending async parent → facade calls: facade call id → wire request id (task 22).
    host_calls: HashMap<u32, u32>,
    /// §10.1's parent-death watch, armed from `run` once the init data's `parentPid` is known
    /// (upstream arms at the same point, right before Initialized crosses).
    watch: Option<ParentWatch>,
    /// A session-ending outcome a nested `step_inner` produced inside the extension-tests drive
    /// loop (SC-002): `step` surfaces it to `run` once `dispatch` returns.
    pending_outcome: Option<Outcome>,
}

impl Session {
    /// Sends Ready: construction is the `Connecting → ReadySent` transition.
    pub fn new(io: Io, expected_version: impl Into<String>) -> Self {
        io.send(vec![MESSAGE_READY]);
        Session {
            client: Client::new(io.clone()),
            io,
            expected_version: expected_version.into(),
            phase: Phase::ReadySent,
            init: None,
            pre_start: Vec::new(),
            start_delta: None,
            registry: None,
            mine: HashSet::new(),
            activator: Activator::default(),
            guest: Box::new(NullGuest),
            window_log: Vec::new(),
            console: ConsoleForwarder::new(),
            attribution: ErrorAttribution::new(),
            mirror: Mirror::default(),
            cancels: Cancels::default(),
            guest_calls: HashMap::new(),
            host_calls: HashMap::new(),
            watch: None,
            pending_outcome: None,
        }
    }

    /// Installs the spike engine (design §6.1). `main` does it eagerly so the engine's boot cost is inside
    /// the NFR-003 startup measurement, never amortized into the first activation.
    pub fn set_guest(&mut self, guest: Box<dyn GuestRuntime>) {
        self.guest = guest;
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Present once the init data arrived and passed the version gate.
    pub fn init(&self) -> Option<&InitData> {
        self.init.as_ref()
    }

    /// The pre-start calls answered before `$startExtensionHost`, in the order they arrived.
    pub fn pre_start_calls(&self) -> &[String] {
        &self.pre_start
    }

    /// The delta of `$startExtensionHost`, once it ran.
    pub fn start_delta(&self) -> Option<&Value> {
        self.start_delta.as_ref()
    }

    /// The registry, once the init data seeded it.
    pub fn registry(&self) -> Option<&Registry> {
        self.registry.as_ref()
    }

    /// The session's Window-log lines (task 13 forwards them to the real Window log).
    pub fn window_log(&self) -> &[String] {
        &self.window_log
    }

    /// The document mirror (design §5.3): the guest-API surface of W5 reads open documents and the tab
    /// model from here, UTF-16 conversion included (`documents` is the only converter, C5).
    pub fn mirror(&self) -> &Mirror {
        &self.mirror
    }

    /// One inbound Regular payload through the state machine; `Some` ends the session.
    fn step_inner(
        &mut self,
        data: &[u8],
        inbound: Option<&Receiver<Inbound>>,
    ) -> anyhow::Result<Option<Outcome>> {
        if self.phase == Phase::ReadySent {
            let init = InitData::parse(data)?;
            if base_version(&init.version) != base_version(&self.expected_version) {
                self.phase = Phase::Deactivating;
                return Ok(Some(Outcome::VersionMismatch {
                    expected: self.expected_version.clone(),
                    found: init.version,
                }));
            }
            self.io.send(vec![MESSAGE_INITIALIZED]);
            self.console.configure(&init.raw()["consoleForward"]);
            self.registry = Some(Registry::from_init(init.raw()));
            self.mine = init.raw()["extensions"]["myExtensions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Identifier::parse)
                .map(|id| id.lower)
                .collect();
            self.init = Some(init);
            self.phase = Phase::PreStart;
            // Task 42: the facade's session/env/workspace stores consume the init payload; feed it
            // before any pre-start call so a module-scope `vscode.env.language` read (port.anchor
            // picks its locale table this way) sees it. The guest JS derives `env` from it
            // (vscode_runtime.js `session:$init` handler).
            let raw = self.init.as_ref().unwrap().raw().clone();
            self.feed_to_guest("session", "$init", &[Arg::Json(raw)]);
            return Ok(None);
        }
        if data == [MESSAGE_TERMINATE] {
            self.phase = Phase::Deactivating;
            self.deactivate_all();
            return Ok(Some(Outcome::Shutdown));
        }
        match self.client.handle(data)? {
            Received::Dispatch(message) => self.dispatch(message, inbound),
            Received::Reply(req) => self.handle_reply(req),
            Received::Acknowledged => {}
        }
        self.drain_guest();
        self.drain_host_settlements();
        self.drain_native_loads();
        // A `$extensionTestsExecute` drive loop that consumed a session-ending frame (Terminate,
        // parent death, EOF) parks the outcome here — the reply to the tests request never crosses,
        // exactly like upstream dying with the request in flight.
        if let Some(outcome) = self.pending_outcome.take() {
            return Ok(Some(outcome));
        }
        Ok(None)
    }

    /// The public single-frame entry the tests drive: no wire pump, so an in-flight extension-tests
    /// run would advance on timer ticks only. The socket loop uses `step_inner` with its receiver.
    pub fn step(&mut self, data: &[u8]) -> anyhow::Result<Option<Outcome>> {
        self.step_inner(data, None)
    }

    fn handle_reply(&mut self, req: u32) {
        // Consume the result before the ownership guard: a reply for a request no guest caller owns
        // (a forwarded console entry or an activation report the host answered) still has to be taken,
        // or its entry lingers in the result map until the session ends.
        let result = self.client.take_result(req);
        let Some(local_id) = self.guest_calls.remove(&req) else {
            return;
        };
        if std::env::var_os("EXTHOST_TRACE").is_some() {
            eprintln!("guest< reply req={req} local={local_id}");
        }
        let Some(result) = result else {
            return;
        };
        let (ok, payload) = match result {
            Ok(Reply::Json(value)) => (
                true,
                serde_json::to_string(&value).unwrap_or_else(|_| "null".to_string()),
            ),
            Ok(Reply::Buffer(bytes)) => (
                true,
                serde_json::to_string(&json!({ "$kind": "buffer", "data": bytes }))
                    .unwrap_or_else(|_| "null".to_string()),
            ),
            // A `Reply::Empty` is upstream's `ReplyOKEmpty` (rpcProtocol.ts:318), which the host resolves
            // with `undefined` — not `null`. The app encodes a void answer as `Reply::Empty`, and a literal
            // `null` reply travels as `Reply::Json(null)` (a distinct arm above), so the sentinel is
            // unambiguous: no serialized JSON value is ever the bare text `$undefined`.
            Ok(Reply::Empty) => (true, UNDEFINED_REPLY.to_string()),
            Ok(Reply::JsonWithBuffers { json, .. }) => (
                true,
                serde_json::to_string(&json).unwrap_or_else(|_| "null".to_string()),
            ),
            Err(Some(error)) => (
                false,
                serde_json::to_string(&error).unwrap_or_else(|_| {
                    r#"{"$isError":true,"name":"Error","message":"RPC failed"}"#.to_string()
                }),
            ),
            Err(None) => (
                false,
                r#"{"$isError":true,"name":"Error","message":"RPC failed"}"#.to_string(),
            ),
        };
        if let Err(e) = self.guest.settle_guest_call(local_id, ok, &payload) {
            self.console_log(
                "error",
                &[json!(format!(
                    "failed to settle guest call {local_id}: {e}"
                ))],
                None,
            );
        }
    }

    fn args_json(args: &[Arg]) -> Option<String> {
        let values: Vec<Value> = args.iter().filter_map(|a| arg_json(a.clone())).collect();
        serde_json::to_string(&values).ok()
    }

    /// The facade's parent → guest feed (task 22): feed frames update the JS state stores so the
    /// `vscode` facade observes the same documents, editors, configuration and workspace the Rust
    /// mirror does, in wire order.
    fn feed_to_guest(&mut self, proxy: &str, method: &str, args: &[Arg]) {
        if let Some(json) = Self::args_json(args) {
            if let Err(e) = self.guest.feed(proxy, method, &json) {
                self.console_log(
                    "error",
                    &[json!(format!(
                        "facade feed failed for {proxy}.{method}: {e}"
                    ))],
                    None,
                );
            }
        }
    }

    /// Drains facade → parent calls the JS eval queued (task 22): each gets a wire request and is
    /// remembered so the reply settles the JS promise.
    fn drain_guest(&mut self) {
        for call in self.guest.take_guest_calls() {
            let args: Vec<Arg> = match serde_json::from_str::<Vec<Value>>(&call.args) {
                Ok(values) => values.into_iter().map(Arg::from_value).collect(),
                Err(_) => vec![Arg::Json(Value::Null)],
            };
            let req = self
                .client
                .request(proxy_id(&call.proxy), &call.method, args, false);
            if std::env::var_os("EXTHOST_TRACE").is_some() {
                eprintln!("guest> {}.{} req={req} args={}", call.proxy, call.method, call.args);
            }
            self.guest_calls.insert(req, call.local_id);
        }
    }

    /// Drains async parent → facade settlements (task 22) and answers the parked wire requests.
    fn drain_host_settlements(&mut self) {
        for (call_id, ok, payload) in self.guest.take_host_settlements() {
            let Some(req) = self.host_calls.remove(&call_id) else {
                continue;
            };
            let outcome = serde_json::from_str(&payload).unwrap_or(Value::Null);
            // Route through `answer`/`answer_err` so the request's cancellation state is settled here
            // too; replying directly would leave a completed cancellable request registered, and a late
            // Cancel would then interrupt work that already finished.
            if ok {
                self.answer(req, Self::reply_from_value(outcome));
            } else {
                self.answer_err(req, Some(outcome));
            }
        }
    }

    /// Mirrors native-addon loads into the Window log (design §7, task 26, NFR-008): the engine's
    /// `__rscodeLoadNativeModule` bridge records each `.node` with the activating extension's id,
    /// and the line lands here exactly like the activation/deactivation mirrors above.
    fn drain_native_loads(&mut self) {
        for load in self.guest.take_native_loads() {
            let line = format!(
                "Extension '{}' loaded a native module: {}",
                load.extension_id, load.path
            );
            self.window_log.push(line.clone());
            self.console_log("info", &[Value::String(line)], None);
        }
    }

    /// The socket loop: `step` every inbound payload in order until Terminate, EOF, the version gate or
    /// the §10.1 parent-death watch firing.
    pub fn run(&mut self, inbound: &Receiver<Inbound>) -> anyhow::Result<Outcome> {
        loop {
            match inbound.recv() {
                Ok(Inbound::Message(data)) => {
                    if let Some(outcome) = self.step_inner(&data, Some(inbound))? {
                        return Ok(outcome);
                    }
                    self.arm_parent_watch();
                }
                // The parent is gone by any means, SIGKILL included (the watch's kernel/poll report):
                // upstream's `onTerminate(reason)` — deactivation runs here exactly like a Terminate
                // (task 6's fast path), the reason lands in the Window log and on stderr.
                Ok(Inbound::ParentDied(reason)) => {
                    self.phase = Phase::Deactivating;
                    let line = format!("Extension host terminating: {reason}");
                    self.window_log.push(line.clone());
                    eprintln!("rscode-exthost: {line}");
                    self.deactivate_all();
                    return Ok(Outcome::Shutdown);
                }
                // EOF at any point is the parent going away: the same shutdown path as Terminate (§4.2).
                Ok(Inbound::Closed) | Err(_) => {
                    self.phase = Phase::Deactivating;
                    self.deactivate_all();
                    return Ok(Outcome::Shutdown);
                }
            }
        }
    }

    /// SC-002's mid-run wire drive: `$extensionTestsExecute` blocks `dispatch` for the whole mocha
    /// run (as upstream's awaited method blocks its event turn), and the parked guest's facade→parent
    /// calls can only settle off inbound frames — so between the engine's start/resume legs this loop
    /// flushes what the run queued, serves inbound frames until the next reply or a 50ms tick (the
    /// timer-driven-work budget `host_call` already uses), and resumes the engine. Terminate, parent
    /// death or EOF mid-run parks the session-ending outcome in `pending_outcome`; the tests reply
    /// then never crosses, exactly like upstream dying with the request in flight.
    fn drive_tests_run(
        &mut self,
        first: TestsRun,
        inbound: Option<&Receiver<Inbound>>,
    ) -> anyhow::Result<Option<i32>> {
        let mut run = first;
        loop {
            if let TestsRun::Settled(code) = run {
                return Ok(Some(code));
            }
            // Parked: flush the facade's queued calls, then wait for the frame that unblocks the
            // run — or the tick that advances its timer-driven work.
            self.drain_guest();
            self.drain_host_settlements();
            self.drain_native_loads();
            let frame = match inbound {
                Some(inbound) => match inbound.recv_timeout(Duration::from_millis(50)) {
                    Ok(frame) => Some(frame),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Some(Inbound::Closed),
                },
                None => None,
            };
            match frame {
                None => {}
                Some(Inbound::Message(data)) => {
                    if let Some(outcome) = self.step_inner(&data, None)? {
                        self.pending_outcome = Some(outcome);
                        return Ok(None);
                    }
                }
                Some(Inbound::ParentDied(reason)) => {
                    self.phase = Phase::Deactivating;
                    let line = format!("Extension host terminating: {reason}");
                    self.window_log.push(line.clone());
                    eprintln!("rscode-exthost: {line}");
                    self.deactivate_all();
                    self.pending_outcome = Some(Outcome::Shutdown);
                    return Ok(None);
                }
                Some(Inbound::Closed) => {
                    self.phase = Phase::Deactivating;
                    self.deactivate_all();
                    self.pending_outcome = Some(Outcome::Shutdown);
                    return Ok(None);
                }
            }
            run = self.guest.resume_extension_tests()?;
        }
    }

    /// Arms §10.1's parent-death watch once the init data named `parentPid` (upstream arms at the same
    /// point, right before Initialized crosses, inside `if (initData.parentPid)`). A kqueue registration
    /// failure lands here as the poll tier with its fallback reason — the "logged" half of the design's
    /// fallback rule (Window log + stderr, the channels that always reach the app's log).
    fn arm_parent_watch(&mut self) {
        if self.watch.is_some() {
            return;
        }
        let Some(init) = &self.init else { return };
        let pid = init.parent_pid();
        let io = self.io.clone();
        let Some(watch) = supervision::watch_parent(pid, move |reason| io.report_parent_death(reason))
        else {
            return;
        };
        if let Some(why) = watch.fallback_reason() {
            let line = format!("parent-death watch using the 1s kill(0) poll fallback: {why}");
            self.window_log.push(line.clone());
            eprintln!("rscode-exthost: {line}");
        }
        self.watch = Some(watch);
    }

    /// Every inbound request answered in arrival order — the pre-start calls go through this same dispatch
    /// as any later call (C4). Cancellation's registry (§5.4) and the real actor methods (W4) hook in here.
    /// `inbound` is the socket loop's receiver; the `$extensionTestsExecute` drive loop pumps it while the
    /// guest is parked (SC-002), and every other method ignores it.
    fn dispatch(&mut self, message: Message, inbound: Option<&Receiver<Inbound>>) {
        // §5.4: a cancel frame drives the registry — a pending request's guest takes its kind's
        // cancellation route and the settle answers the cancellation shape; an unknown or settled id is
        // upstream's no-op (`_receiveCancel` on an absent handler).
        let Message::Request {
            req,
            rpc_id,
            method,
            args,
            cancellable,
        } = message
        else {
            if let Message::Cancel { req } = message {
                self.cancels.cancel(req, self.guest.as_mut());
            }
            return;
        };
        // Only token-backed requests register, as `_receiveRequest` only then stores a cancel handler.
        if cancellable {
            self.cancels.begin(req);
        }
        let proxy = proxy_name(rpc_id).unwrap_or("");
        match method.as_str() {
            "$initializeConfiguration" | "$initializeWorkspace" | "$initializeTelemetryLevel" => {
                if self.phase == Phase::PreStart {
                    self.pre_start.push(method.clone());
                }
                self.feed_to_guest(proxy, &method, &args);
                self.answer(req, Reply::Empty);
            }
            // The tab model is both a pre-start call (the empty model of `Session::start`) and the tab
            // feed of §5.3: the mirror replaces its groups with every arrival, in wire order (C4).
            "$acceptEditorTabModel" => {
                if self.phase == Phase::PreStart {
                    self.pre_start.push(method.clone());
                }
                if let Some(model) = args.clone().into_iter().find_map(arg_json) {
                    self.mirror.accept_editor_tab_model(&model);
                }
                self.feed_to_guest("ExtHostEditorTabs", "$acceptEditorTabModel", &args);
                self.answer(req, Reply::Empty);
            }
            // The document feed of §5.3: documents arrive in the delta (`ExtHostDocumentsAndEditors`) and
            // change in `$acceptModelChanged` (`ExtHostDocuments`) — [uri, event, isDirty], with a notebook
            // event's trailing metadata ignored as the mirror's `accept_model_changed` does.
            "$acceptDocumentsAndEditorsDelta" => {
                if let Some(delta) = args.clone().into_iter().find_map(arg_json) {
                    self.mirror.accept_documents_and_editors_delta(&delta);
                }
                self.feed_to_guest(
                    "ExtHostDocumentsAndEditors",
                    "$acceptDocumentsAndEditorsDelta",
                    &args,
                );
                self.answer(req, Reply::Empty);
            }
            "$acceptModelChanged" => {
                let mut args_json = args.clone().into_iter().filter_map(arg_json);
                if let (Some(uri), Some(event)) = (args_json.next(), args_json.next()) {
                    let dirty = args_json
                        .next()
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false);
                    self.mirror.accept_model_changed(&uri, &event, dirty);
                }
                self.feed_to_guest("ExtHostDocuments", "$acceptModelChanged", &args);
                self.answer(req, Reply::Empty);
            }
            "$startExtensionHost" => {
                let delta = args.into_iter().find_map(|arg| match arg {
                    Arg::Json(value) => Some(value),
                    _ => None,
                });
                if let Some(delta) = &delta {
                    if let Some(registry) = self.registry.as_mut() {
                        // The start delta's `myToAdd`/`myToRemove` are empty; `mine` was seeded from init.
                        let _ = registry.apply_delta(delta);
                    }
                }
                self.start_delta = delta;
                self.phase = Phase::Running;
                // `_startExtensionHost`: eager (`*`) activation in registry order once the host starts. The
                // port's autoStart is always false, so the held-star dance upstream does around `autoStart`
                // never applies here (design §4.2). The startup-finished sweep runs right after, as upstream's
                // `_handleEagerExtensions` races the eager leg against a 10 s timeout and then always calls
                // `_activateAllStartupFinished` — the host owns `onStartupFinished`, so `port.anchor` and
                // every other `onStartupFinished` extension activates only through it.
                let reports = {
                    let Session {
                        activator,
                        registry,
                        mine,
                        guest,
                        ..
                    } = self;
                    let registry = registry.as_ref().expect("registry exists after init");
                    let mut reports = activator.activate_eager(registry, mine, guest.as_mut());
                    reports.extend(activator.activate_startup_finished(registry, mine, guest.as_mut()));
                    reports
                };
                self.emit(reports);
                self.answer(req, Reply::Empty);
            }
            // The main→host round trip of extHostExtensionService's test seam: `$test_latency` is the identity.
            "$test_latency" => {
                let value = args
                    .into_iter()
                    .next()
                    .and_then(arg_json)
                    .unwrap_or(Value::Null);
                self.answer(req, Reply::Json(value));
            }
            // `$test_up` answers the byte length of the buffer it got; `$test_down` returns a buffer of the asked size.
            "$test_up" => {
                let length = args.into_iter().next().map(|arg| match arg {
                    Arg::Buffer(bytes) => bytes.len(),
                    Arg::JsonWithBuffers { buffers, .. } => buffers.iter().map(Vec::len).sum(),
                    _ => 0,
                });
                self.answer(req, Reply::Json(json!(length)));
            }
            "$test_down" => {
                let size = args
                    .into_iter()
                    .next()
                    .and_then(arg_json)
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                self.answer(req, Reply::Buffer(vec![0; size as usize]));
            }
            // Activation by id, as `extHostExtensionService.$activate`: false for an unknown or not-mine id
            // with no host calls; a known extension starts activation and resolves whether it succeeded.
            "$activate" => {
                let id = args
                    .into_iter()
                    .next()
                    .and_then(arg_json)
                    .unwrap_or(Value::Null);
                let lower = Identifier::parse(&id)
                    .map(|id| id.lower)
                    .unwrap_or_default();
                let (activation, reports) = {
                    let Session {
                        activator,
                        registry,
                        mine,
                        guest,
                        ..
                    } = self;
                    activator.activate_by_id(
                        registry.as_ref().expect("registry exists after init"),
                        mine,
                        &lower,
                        guest.as_mut(),
                    )
                };
                self.emit(reports);
                self.answer(
                    req,
                    Reply::Json(json!(matches!(activation, Some(Activation::Activated)))),
                );
            }
            // `ExtensionHostManager.activateByEvent`: every extension listening on the event, in registry
            // order (FR-003); a repeated event re-runs nothing that completed (upstream's activatedEvents map).
            "$activateByEvent" => {
                let event = args
                    .into_iter()
                    .next()
                    .and_then(arg_json)
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let reports = {
                    let Session {
                        activator,
                        registry,
                        mine,
                        guest,
                        ..
                    } = self;
                    activator.activate_by_event(
                        registry.as_ref().expect("registry exists after init"),
                        mine,
                        &event,
                        guest.as_mut(),
                    )
                };
                self.emit(reports);
                self.answer(req, Reply::Empty);
            }
            // The registry delta the workbench pushes on install/uninstall (FR-003): applied in wire order by
            // versionId, so the guest registry never diverges from the main side (C4).
            "$deltaExtensions" => {
                 if let Some(delta) = args.into_iter().find_map(arg_json) {
                     // `apply_delta` drops a stale/repeated `versionId`; `mine` follows the same rule,
                     // so a newly installed extension becomes ownable and an uninstalled one stops being
                     // offered (otherwise the next `$activate` fails the ownership guard).
                     let applied = self.registry.as_mut().is_some_and(|registry| registry.apply_delta(&delta));
                     if applied {
                         for id in delta["myToRemove"].as_array().into_iter().flatten().filter_map(Identifier::parse) {
                             self.mine.remove(&id.lower);
                         }
                         for id in delta["myToAdd"].as_array().into_iter().flatten().filter_map(Identifier::parse) {
                             self.mine.insert(id.lower);
                         }
                     }
                 }
                 self.answer(req, Reply::Empty);
             }
             // Upstream's `ExtHostExtensionService.$extensionTestsExecute` (api-tests, SC-002): the
             // guest loads the test-runner module from `extensionTestsLocationURI`, runs its old- or
             // new-style `run`, and the reply is the exit code (0 ok, 1 failures). The facade's JS
             // does the loading so the runner's `require('vscode')`, its mocha tree and its relative
             // imports bind exactly as an activation's would; the engine's park-and-resume legs keep
             // the wire served while the run awaits `vscode.*` round trips (task 41).
             "$extensionTestsExecute" => {
                 let environment = self.init.as_ref().map(|init| init.raw()["environment"].clone());
                 let tests_path = environment.as_ref().and_then(|environment| {
                     let uri = &environment["extensionTestsLocationURI"];
                     (uri["$mid"].as_u64() == Some(1))
                         .then(|| {
                             uri["fsPath"].as_str().or_else(|| uri["path"].as_str()).map(str::to_owned)
                         })
                         .flatten()
                 });
                 match tests_path {
                     Some(tests_path) => {
                         // The runner's `vscode` calls are the development extension's (upstream's
                         // per-extension factory); the shared facade's slot otherwise names the last
                         // eager-activated built-in, and its allowlist lacks the test extension's
                         // proposals (`browser`).
                         let development = self.registry.as_ref().and_then(|registry| registry.entries().iter().find(|entry| entry.is_under_development));
                         if let Some(development) = development {
                             let description = development.guest_description();
                             if let Err(error) = self.guest.stamp_current_extension_for_tests(&description.id, &description.enabled_api_proposals) {
                                 self.console_log("error", &[json!(format!("{error:#}"))], None);
                             }
                         }
                         match self.guest.start_extension_tests(&tests_path) {
                             Err(error) => {
                                 // Upstream rethrows after logging so the runner's failure is the
                                 // reply error the parent turns into exit code 1 (`console.error`
                                 // lands on the host console either way).
                                 self.console_log("error", &[json!(format!("{error:#}"))], None);
                                 self.answer_err(req, Some(json!({ "$isError": true, "name": "Error", "message": format!("{error:#}") })));
                             }
                             Ok(first) => match self.drive_tests_run(first, inbound) {
                                 Ok(Some(code)) => self.answer(req, Reply::Json(json!(code))),
                                 // The session is ending (Terminate/parent-death/EOF mid-run): the
                                 // outcome is parked for `step` to surface; no reply crosses.
                                 Ok(None) => {}
                                 Err(error) => {
                                     self.console_log("error", &[json!(format!("{error:#}"))], None);
                                     self.answer_err(req, Some(json!({ "$isError": true, "name": "Error", "message": format!("{error:#}") })));
                                 }
                             },
                         }
                     }
                     None => self.answer_err(req, Some(json!({ "$isError": true, "name": "Error", "message": "Cannot load test runner." }))),
                 }
             }
            _ => {
                // ExtHost proxy feeds update the JS state stores; then the facade may serve the call itself.
                if proxy.starts_with("ExtHost") {
                    self.feed_to_guest(proxy, &method, &args);
                }
                if let Ok(Some(result)) = self.guest.host_call(
                    proxy,
                    &method,
                    &Self::args_json(&args).unwrap_or_default(),
                ) {
                    match serde_json::from_str::<Value>(&result) {
                        Ok(Value::Object(mut obj)) => {
                            let settled = obj
                                .get("settled")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let ok = obj.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                            let value = obj.remove("value").unwrap_or(Value::Null);
                            if settled {
                                if ok {
                                    self.answer(req, Self::reply_from_value(value));
                                } else {
                                    self.answer_err(req, Some(value));
                                }
                            } else if let Some(call_id) =
                                obj.get("callId").and_then(|v| v.as_u64()).map(|v| v as u32)
                            {
                                self.host_calls.insert(call_id, req);
                            } else {
                                self.answer_err(req, Some(json!({ "$isError": true, "name": "Error", "message": "invalid async host call shape" })));
                            }
                        }
                        _ => {
                            self.answer_err(req, Some(json!({ "$isError": true, "name": "Error", "message": "invalid host call result" })));
                        }
                    }
                    return;
                }
                self.answer_err(req, Some(json!({ "$isError": true, "name": "Error", "message": format!("unknown method: {method}") })));
            }
        }
    }

    /// The settle half of §5.4's registry: a request whose cancel landed in flight answers upstream's
    /// serialized `CancellationError` — its guest was interrupted, so the value it would have produced is
    /// gone. Anything else (and every non-cancellable request, which never registered) replies as computed.
    fn answer(&mut self, req: u32, value: Reply) {
        if self.cancels.settle(req).is_cancelled() {
            self.client.reply_err(req, Some(cancellation_error()));
            return;
        }
        self.client.reply(req, value);
    }

    /// A guest handler's JSON value as its wire reply, mirroring `extHost`'s own reply shaping
    /// (`exthost/src/session.rs` `reply`): a `{$vsbuffer}` value is upstream's `ReplyOKVSBuffer` — the
    /// shape `extHostFileSystem.$readFile` returns — a `$withBuffers` object is `ReplyOKJSONWithBuffers`,
    /// and the `$$ref$$: -1` sentinel (undefined) is `ReplyOKEmpty`.
    fn reply_from_value(value: Value) -> Reply {
        match Arg::from_value(value) {
            Arg::Buffer(bytes) => Reply::Buffer(bytes),
            Arg::JsonWithBuffers { json, buffers } => Reply::JsonWithBuffers { json, buffers },
            Arg::Json(value) => Reply::Json(value),
            Arg::Undefined => Reply::Empty,
        }
    }

    /// `answer` for the error leg: a cancelled request still settles with the cancellation shape.
    fn answer_err(&mut self, req: u32, error: Option<Value>) {
        if self.cancels.settle(req).is_cancelled() {
            self.client.reply_err(req, Some(cancellation_error()));
            return;
        }
        self.client.reply_err(req, error);
    }

    /// Shutdown's deactivation leg (design §5.2): every activated extension's `deactivate`, in reverse
    /// activation order; a failing one logs to the Window log and never stops the rest.
    fn deactivate_all(&mut self) {
        let reports = {
            let Session {
                activator, guest, ..
            } = self;
            activator.deactivate_all(guest.as_mut())
        };
        self.emit(reports);
    }

    /// Turns the activator's reports into the protocol calls and Window-log lines upstream produces
    /// (`$onWillActivateExtension`/`$onExtensionActivationError` on MainThreadExtensionService; the
    /// `_logService.error` pair into the Window log).
    fn emit(&mut self, reports: Vec<Report>) {
        for report in reports {
            match report {
                Report::WillActivate(id) => {
                    self.host_call(
                        "$onWillActivateExtension",
                        vec![Arg::Json(
                            json!({ "value": id, "_lower": id.to_lowercase() }),
                        )],
                    );
                }
                Report::ActivationError { id, message } => {
                    self.host_call(
                        "$onExtensionActivationError",
                        vec![
                            Arg::Json(json!({ "value": id, "_lower": id.to_lowercase() })),
                            Arg::Json(json!({ "$isError": true, "name": "Error", "message": message.clone() })),
                        ],
                    );
                    let line =
                        format!("Activating extension {id} failed due to an error: {message}");
                    self.window_log.push(line.clone());
                    self.console_error(&[Value::String(line)]);
                }
                Report::DeactivateError { id, message } => {
                    let line = format!(
                        "An error occurred when deactivating the extension '{id}': {message}"
                    );
                    self.window_log.push(line.clone());
                    self.console_error(&[Value::String(line)]);
                }
            }
        }
    }

    /// A fire-and-forget call on `MainThreadExtensionService`: the reply (always `undefined`) is stored by the
    /// client and never read, matching upstream's one-way reporting of activation progress to the main side.
    fn host_call(&mut self, method: &str, args: Vec<Arg>) {
        self.client
            .request(proxy_id("MainThreadExtensionService"), method, args, false);
    }

    /// One console call through the forwarder of design §5.2 (task 13): the entry crosses to
    /// `MainThreadConsole.$logExtensionHostMessage` — the `Path::Observed` entry the app renders
    /// into the Window log with today's content — and `logNative` mirrors the original call to
    /// stderr. The engine facade (W5) routes every wrapped `console.*` here; `stack` is the
    /// facade-captured `new Error().stack` for `includeStack`.
    pub fn console_log(&mut self, method: &str, args: &[Value], stack: Option<&str>) {
        let Some(entry) = self.console.log(method, args, stack) else {
            return;
        };
        self.client.request(
            proxy_id("MainThreadConsole"),
            "$logExtensionHostMessage",
            vec![Arg::Json(entry)],
            false,
        );
    }

    /// The session's own error lines (the activation/deactivation mirror) as one `console.error`
    /// call — upstream's `_logService.error` reaches the same Window-log line through the logger,
    /// and this port routes it through the observed console path instead (§5.2).
    fn console_error(&mut self, args: &[Value]) {
        self.console_log("error", args, None);
    }

    /// `Error.prepareStackTrace`'s attribution state (task 13): the facade reads it to drive the
    /// engine's stack computation and the extension-installed handler's composition.
    pub fn attribution(&mut self) -> &mut ErrorAttribution {
        &mut self.attribution
    }

    /// The console forwarder's flags and sink, for the facade and the tests.
    pub fn console(&self) -> &ConsoleForwarder {
        &self.console
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};

    use exthost::frame::{FrameReader as PeerReader, FrameType as PeerType};
    use exthost::rpc::{Arg as ParentArg, Reply as ParentReply};
    use exthost::scan::ScannedExtension;
    use exthost::session::{Session as ParentSession, SessionPaths, init_data};
    use exthost::{ExtensionHost, Inbox, Incoming};

    use super::*;
    use crate::io::Timings;

    /// The child on one end of a socket pair, the raw parent end with the parent's frame codec on the other.
    fn pair(expected: &str) -> (Session, Receiver<Inbound>, UnixStream, PeerReader) {
        let (stream, peer) = UnixStream::pair().unwrap();
        let (io, inbound) = Io::over_with(stream.try_clone().unwrap(), stream, Timings::default());
        (
            Session::new(io, expected),
            inbound,
            peer,
            PeerReader::default(),
        )
    }

    /// The child's next Regular payload, decoded with the parent's codec.
    fn read_payload(peer: &UnixStream, reader: &mut PeerReader) -> Vec<u8> {
        let mut chunk = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Some(frame) = reader.next_frame().unwrap() {
                if frame.kind == PeerType::Regular {
                    return frame.data;
                }
            }
            assert!(Instant::now() < deadline, "no Regular frame arrived");
            let n = (&*peer).read(&mut chunk).unwrap();
            assert!(n > 0, "the child closed the socket");
            reader.push(&chunk[..n]);
        }
    }

    /// `init_data` against throwaway paths, as the app builds it (`extension_host_start.rs`).
    fn test_init(version: &str) -> Value {
        let dir = std::env::temp_dir();
        let paths = SessionPaths {
            app_root: &dir,
            user_data: &dir,
            workspace: None,
        };
        serde_json::to_value(init_data(&paths, &[], version)).unwrap()
    }

    /// FR-002 against a real parent `Session` (the probe's setup over `ExtensionHost::silent`): the parent
    /// observes Ready then Initialized, its `Session::start` completes, and the child answered the four
    /// pre-start calls in order before `$startExtensionHost` released star activation.
    #[test]
    fn handshake_with_a_real_parent_session() {
        let (host, peer) = ExtensionHost::silent(Inbox::default());
        let (io, inbound) = Io::over(peer.try_clone().unwrap(), peer);
        let mut child = Session::new(io, HOST_VERSION);
        let child_thread = std::thread::spawn(move || {
            let outcome = child.run(&inbound).unwrap();
            (child, outcome)
        });

        // The parent's own handshake (`ExtensionHost::handshake`), driven by hand over the silent host.
        let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!("no Ready")
        };
        assert_eq!(bytes, [MESSAGE_READY]);
        host.send(serde_json::to_vec(&test_init(HOST_VERSION)).unwrap());
        let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!("no Initialized")
        };
        assert_eq!(bytes, [MESSAGE_INITIALIZED]);

        // The real workbench sequence: the four pre-start calls, then $startExtensionHost awaited.
        let mut parent = ParentSession::new(host);
        parent.start(&[], None).unwrap();

        // stopExtensionHost's Terminate (localProcessExtensionHost.ts `disconnect`).
        parent.host.send(vec![MESSAGE_TERMINATE]);
        let (child, outcome) = child_thread.join().unwrap();
        assert_eq!(outcome, Outcome::Shutdown);
        assert_eq!(child.phase(), Phase::Deactivating);

        // The four pre-start calls in arrival order, before star activation was released (C4, FR-002).
        assert_eq!(
            child.pre_start_calls(),
            [
                "$initializeConfiguration",
                "$initializeWorkspace",
                "$initializeTelemetryLevel",
                "$acceptEditorTabModel"
            ],
        );
        let delta = child.start_delta().expect("$startExtensionHost ran");
        assert_eq!(delta["versionId"], 1);
        // The init data was consumed as init_data produced it (EagerManualStart, parentPid for §10's watch).
        let init = child.init().expect("init data consumed");
        assert!(!init.auto_start());
        assert!(!init.is_remote());
        assert_eq!(init.parent_pid(), std::process::id());
        assert_eq!(init.version(), HOST_VERSION);
    }

    /// §10.1's watch drives the same exit as Terminate when the parent dies (task 27): a subprocess as
    /// the dead parent, SIGKILLed after the handshake armed the watch; the session deactivates and exits
    /// Shutdown, and the reason uses upstream's `onTerminate` wording.
    #[test]
    fn the_parent_death_watch_exits_the_session_like_terminate() {
        let (host, peer) = ExtensionHost::silent(Inbox::default());
        let (io, inbound) = Io::over(peer.try_clone().unwrap(), peer);
        let mut child = Session::new(io, HOST_VERSION);
        let child_thread = std::thread::spawn(move || {
            let outcome = child.run(&inbound).unwrap();
            (child, outcome)
        });

        // A real short-lived process is the watched parent, so the kernel's exit is what fires the watch.
        let mut dead_parent = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let dead_pid = dead_parent.id();

        let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!("no Ready")
        };
        assert_eq!(bytes, [MESSAGE_READY]);
        let mut init = test_init(HOST_VERSION);
        init["parentPid"] = json!(dead_pid);
        host.send(serde_json::to_vec(&init).unwrap());
        let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!("no Initialized")
        };
        assert_eq!(bytes, [MESSAGE_INITIALIZED]);

        // SIGKILL the parent: no Terminate, no graceful close — the watch is the only way the session
        // learns of it (upstream's `kill(pid, 0)` poll or macOS's kqueue NOTE_EXIT).
        dead_parent.kill().unwrap();
        dead_parent.wait().unwrap();
        let (child, outcome) = child_thread.join().unwrap();
        assert_eq!(outcome, Outcome::Shutdown);
        assert_eq!(child.phase(), Phase::Deactivating);
        let log = child.window_log().join("\n");
        assert!(
            log.contains(&format!("parent process {dead_pid} does not exist anymore")),
            "upstream's onTerminate reason is logged: {log}"
        );
    }

    /// `parentPid: 0` arms nothing — upstream's `if (initData.parentPid)` guard (task 27).
    #[test]
    fn a_zero_parent_pid_arms_no_watch() {
        let (host, peer) = ExtensionHost::silent(Inbox::default());
        let (io, inbound) = Io::over(peer.try_clone().unwrap(), peer);
        let mut child = Session::new(io, HOST_VERSION);
        let child_thread = std::thread::spawn(move || {
            let outcome = child.run(&inbound).unwrap();
            (child, outcome)
        });

        let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!("no Ready")
        };
        assert_eq!(bytes, [MESSAGE_READY]);
        let mut init = test_init(HOST_VERSION);
        init["parentPid"] = json!(0);
        host.send(serde_json::to_vec(&init).unwrap());
        let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!("no Initialized")
        };
        assert_eq!(bytes, [MESSAGE_INITIALIZED]);

        // Terminate still ends the session; no watch fired (the poll would target pid 0 = the process
        // group and kill this test's own group — the guard exists exactly to prevent that).
        host.send(vec![MESSAGE_TERMINATE]);
        let (child, outcome) = child_thread.join().unwrap();
        assert_eq!(outcome, Outcome::Shutdown);
        assert!(
            !child
                .window_log()
                .join("\n")
                .contains("does not exist anymore"),
            "no parent-death report for pid 0"
        );
    }

    /// The probe's calls on a running session (task 9): `$test_latency` is the identity (main→host round trip),
    /// and `$activate` of a known id starts activation (`$onWillActivateExtension`, the host→main round trip) then
    /// fails honestly, naming the QuickJS guest that is W5; an unknown id resolves false with no activation start,
    /// as upstream's `$activate` does.
    #[test]
    fn the_probe_round_trips_and_activation_names_the_unimplemented_guest() {
        let (host, peer) = ExtensionHost::silent(Inbox::default());
        let (io, inbound) = Io::over(peer.try_clone().unwrap(), peer);
        let mut child = Session::new(io, HOST_VERSION);
        let child_thread = std::thread::spawn(move || {
            let outcome = child.run(&inbound).unwrap();
            (child, outcome)
        });

        // One code extension in the init data, so `myExtensions` names it. The description carries the
        // scanner's own fields (`scan_extension` inserts identifier/location before the session ever sees it).
        let dir = std::env::temp_dir();
        let extension = ScannedExtension {
            id: "vscode.test-extension".into(),
            location: dir.clone(),
            description: Arc::new(json!({
                "name": "test-extension", "publisher": "vscode", "version": "1.0.0", "main": "./out/main.js",
                "identifier": { "value": "vscode.test-extension", "_lower": "vscode.test-extension" },
                "extensionLocation": { "$mid": 1, "scheme": "file", "path": dir.to_string_lossy() },
            })),
        };
        let paths = SessionPaths {
            app_root: &dir,
            user_data: &dir,
            workspace: None,
        };
        let init = init_data(&paths, std::slice::from_ref(&extension), HOST_VERSION);

        let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!("no Ready")
        };
        assert_eq!(bytes, [MESSAGE_READY]);
        host.send(serde_json::to_vec(&init).unwrap());
        let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!("no Initialized")
        };
        assert_eq!(bytes, [MESSAGE_INITIALIZED]);

        let mut parent = ParentSession::new(host);
        parent
            .start(std::slice::from_ref(&extension), None)
            .unwrap();

        // Main→host: `$test_latency` returns its argument unchanged.
        let latency = parent
            .call(
                "ExtHostExtensionService",
                "$test_latency",
                vec![ParentArg::Json(json!(7))],
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(latency, ParentReply::Json(json!(7)));

        // A known id: activation starts, then fails honestly naming the guest; the parent's log recorded both.
        let identifier =
            json!({ "value": "vscode.test-extension", "_lower": "vscode.test-extension" });
        let reason =
            json!({ "startup": false, "extensionId": identifier, "activationEvent": "api" });
        let activated = parent
            .call(
                "ExtHostExtensionService",
                "$activate",
                vec![ParentArg::Json(identifier.clone()), ParentArg::Json(reason)],
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(activated, ParentReply::Json(json!(false)));
        assert!(
            parent
                .log
                .activation_started
                .contains("vscode.test-extension")
        );
        let error = &parent.log.activation_errors["vscode.test-extension"];
        assert!(
            error.contains("exthost_qjs"),
            "the unimplemented guest is named: {error}"
        );

        // Task 13: the Window-log line also crossed the wire as one observed
        // `$logExtensionHostMessage` entry — the parent rendered it with the same text today's
        // Bun host produces, severity error.
        let prefix = "[error] Activating extension vscode.test-extension failed due to an error: ";
        let forwarded = parent
            .log
            .console
            .iter()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| {
                panic!(
                    "the console mirror carries the activation failure: {:?}",
                    parent.log.console
                )
            });
        assert!(forwarded.contains("exthost_qjs"));

        // An unknown id resolves false with no activation start and no error.
        let unknown = parent
            .call(
                "ExtHostExtensionService",
                "$activate",
                vec![
                    ParentArg::Json(
                        json!({ "value": "vscode.unknown", "_lower": "vscode.unknown" }),
                    ),
                    ParentArg::Json(json!({})),
                ],
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(unknown, ParentReply::Json(json!(false)));
        assert!(!parent.log.activation_started.contains("vscode.unknown"));
        assert!(!parent.log.activation_errors.contains_key("vscode.unknown"));

        parent.host.send(vec![MESSAGE_TERMINATE]);
        let (child, outcome) = child_thread.join().unwrap();
        assert_eq!(outcome, Outcome::Shutdown);

        // Task 13: the session kept the Window-log line and applied the init data's
        // `consoleForward` flags (the parent sends includeStack on, logNative off).
        assert!(child.window_log().iter().any(|line| {
            line.starts_with("Activating extension vscode.test-extension failed due to an error: ")
        }));
        assert!(child.console().include_stack());
        assert!(!child.console().log_native());
    }

    /// NFR-008's log line (task 26): a native-addon load drained from the guest lands in the
    /// Window log with the addon path and the owning extension's id, alongside the activation
    /// mirrors above.
    #[test]
    fn a_native_addon_load_lands_in_the_window_log() {
        struct LoadGuest {
            loads: Vec<exthost_qjs::NativeLoad>,
        }
        impl crate::guest::GuestRuntime for LoadGuest {
            fn activate(
                &mut self,
                _extension: &crate::guest::ExtensionDescription,
                _event: &str,
            ) -> anyhow::Result<()> {
                Ok(())
            }
            fn deactivate(&mut self, _id: &str) -> anyhow::Result<()> {
                Ok(())
            }
            fn interrupt(&mut self) {}
            fn take_native_loads(&mut self) -> Vec<exthost_qjs::NativeLoad> {
                std::mem::take(&mut self.loads)
            }
        }

        let (mut session, _inbound, peer, mut reader) = pair(HOST_VERSION);
        session.set_guest(Box::new(LoadGuest {
            loads: vec![exthost_qjs::NativeLoad {
                extension_id: "acme.napi".into(),
                path: "/ext/acme.napi/build/Release/fixture.node".into(),
            }],
        }));
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_READY]);
        session
            .step(&serde_json::to_vec(&test_init(HOST_VERSION)).unwrap())
            .unwrap();
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_INITIALIZED]);

        session.drain_native_loads();

        assert!(session.window_log().iter().any(|line| {
            line == "Extension 'acme.napi' loaded a native module: /ext/acme.napi/build/Release/fixture.node"
        }));
        // The drain consumed the record: a second pass logs nothing new.
        let lines = session.window_log().len();
        session.drain_native_loads();
        assert_eq!(session.window_log().len(), lines);
    }

    /// The version gate: a mismatched init data exits 81 and never sends Initialized (design §4.2).
    #[test]
    fn a_version_mismatch_exits_81() {
        let (mut session, _inbound, peer, mut reader) = pair("2.0.0");
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_READY]);

        let outcome = session
            .step(&serde_json::to_vec(&test_init(HOST_VERSION)).unwrap())
            .unwrap();
        let Some(Outcome::VersionMismatch { expected, found }) = outcome else {
            panic!("the gate must refuse")
        };
        assert_eq!((expected.as_str(), found.as_str()), ("2.0.0", HOST_VERSION));
        assert_eq!(
            Outcome::VersionMismatch { expected, found }.exit_code(),
            EXIT_VERSION_MISMATCH
        );
        assert_eq!(session.phase(), Phase::Deactivating);
        assert!(session.init().is_none());

        // Nothing but Ready ever left the child: no Initialized, no error frame.
        peer.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let mut chunk = [0u8; 64];
        assert!(
            (&peer).read(&mut chunk).is_err(),
            "the gate answered something after Ready"
        );
    }

    /// A `-<quality>` suffix on either side is one version, not a mismatch (`version_for_quality`).
    #[test]
    fn quality_suffixes_are_not_a_mismatch() {
        let (mut session, _inbound, peer, mut reader) = pair("1.151.0-insider");
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_READY]);
        let outcome = session
            .step(&serde_json::to_vec(&test_init(HOST_VERSION)).unwrap())
            .unwrap();
        assert_eq!(outcome, None);
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_INITIALIZED]);
        assert_eq!(session.phase(), Phase::PreStart);
    }

    /// Terminate and socket EOF both end the session as Shutdown (§4.2's `Running → Deactivating`).
    #[test]
    fn terminate_and_eof_shut_down() {
        let (mut session, _inbound, peer, mut reader) = pair(HOST_VERSION);
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_READY]);
        session
            .step(&serde_json::to_vec(&test_init(HOST_VERSION)).unwrap())
            .unwrap();
        assert_eq!(
            session.step(&[MESSAGE_TERMINATE]).unwrap(),
            Some(Outcome::Shutdown)
        );
        assert_eq!(session.phase(), Phase::Deactivating);

        // EOF during the handshake is the same path (the parent died before init data).
        let (stream, peer) = UnixStream::pair().unwrap();
        let (io, inbound) = Io::over(stream.try_clone().unwrap(), stream);
        let mut session = Session::new(io, HOST_VERSION);
        drop(peer);
        assert_eq!(session.run(&inbound).unwrap(), Outcome::Shutdown);
        assert_eq!(session.phase(), Phase::Deactivating);
    }

    /// Pre-start calls dispatched after Initialized are answered through the same path as any call, and an
    /// unknown method gets a serialized error, as rpcProtocol's unknown-actor throw does (FR-001).
    #[test]
    fn unknown_methods_are_reply_errors() {
        let (mut session, _inbound, peer, mut reader) = pair(HOST_VERSION);
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_READY]);
        session
            .step(&serde_json::to_vec(&test_init(HOST_VERSION)).unwrap())
            .unwrap();
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_INITIALIZED]);

        let request = exthost::rpc::encode(&exthost::rpc::Message::Request {
            req: 9,
            rpc_id: 5,
            method: "$notAMethod".into(),
            args: vec![],
            cancellable: false,
        });
        session.step(&request).unwrap();
        // The request's Acknowledged goes first (task 4), then the error reply under the parent's codec.
        let ack = read_payload(&peer, &mut reader);
        assert!(matches!(
            exthost::rpc::decode(&ack).unwrap(),
            exthost::rpc::Message::Acknowledged { req: 9 }
        ));
        let reply = read_payload(&peer, &mut reader);
        let exthost::rpc::Message::ReplyErr {
            req: 9,
            error: Some(error),
        } = exthost::rpc::decode(&reply).unwrap()
        else {
            panic!("an unknown method is a reply error")
        };
        assert_eq!(error["$isError"], true);
        assert!(error["message"].as_str().unwrap().contains("$notAMethod"));
    }

    /// FR-004/C4: the document and tab feeds land in the mirror in wire order, ahead of any dependent
    /// request — delta add, two model changes and the tab model, dispatched as the parent sends them, then
    /// read back through `Session::mirror` as the W5 facade will.
    #[test]
    fn document_feeds_arrive_in_wire_order_before_use() {
        let (mut session, _inbound, peer, mut reader) = pair(HOST_VERSION);
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_READY]);
        session
            .step(&serde_json::to_vec(&test_init(HOST_VERSION)).unwrap())
            .unwrap();
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_INITIALIZED]);

        let uri = json!({ "$mid": 1, "scheme": "file", "authority": "", "path": "/w/a.rs", "query": "", "fragment": "" });
        let calls = [
            (
                "$acceptDocumentsAndEditorsDelta",
                vec![
                    json!({ "addedDocuments": [{ "uri": uri.clone(), "versionId": 1, "lines": ["a𝄞b"], "EOL": "\n", "languageId": "rust", "isDirty": false }] }),
                ],
            ),
            (
                "$acceptModelChanged",
                vec![
                    uri.clone(),
                    json!({ "changes": [{ "range": { "startLineNumber": 1, "startColumn": 2, "endLineNumber": 1, "endColumn": 4 }, "rangeOffset": 1, "rangeLength": 2, "text": "é" }], "eol": "\n", "versionId": 2, "isEolChange": false }),
                    json!(true),
                ],
            ),
            (
                "$acceptEditorTabModel",
                vec![
                    json!([{ "isActive": true, "viewColumn": 1, "groupId": 0, "tabs": [{ "id": "0~default-x ", "label": "a.rs", "input": { "kind": 1, "uri": uri.clone() }, "editorId": "default", "isActive": true, "isPinned": false, "isPreview": false, "isDirty": true }] }]),
                ],
            ),
        ];
        for (req, (method, args)) in calls.into_iter().enumerate() {
            let request = exthost::rpc::encode(&exthost::rpc::Message::Request {
                req: req as u32 + 1,
                rpc_id: 5,
                method: method.into(),
                args: args.into_iter().map(ParentArg::Json).collect(),
                cancellable: false,
            });
            session.step(&request).unwrap();
            // Every feed answers ack-then-empty-reply in order; none reorders ahead of its predecessor.
            let ack = read_payload(&peer, &mut reader);
            assert!(matches!(
                exthost::rpc::decode(&ack).unwrap(),
                exthost::rpc::Message::Acknowledged { .. }
            ));
            let reply = read_payload(&peer, &mut reader);
            assert!(
                matches!(
                    exthost::rpc::decode(&reply).unwrap(),
                    exthost::rpc::Message::ReplyOk { .. }
                ),
                "{method} answers an empty reply"
            );
        }

        let document = session
            .mirror()
            .document(&uri)
            .expect("the delta added the document before the change used it");
        assert_eq!(
            document.text(),
            "aéb",
            "the UTF-16 range of the second call applied over the astral pair"
        );
        assert_eq!(document.version_id(), 2);
        assert!(document.is_dirty());
        let tab = session
            .mirror()
            .active_tab()
            .expect("the tab model arrived");
        assert_eq!(
            tab.resource(),
            Some(document.key()),
            "the tab's resource keys into the same mirror"
        );
    }

    /// The cancellation tests' guest: counts interrupts and records activations behind shared handles, so
    /// the tests see what the registry drove after the guest moved into the session.
    #[derive(Clone, Default)]
    struct SpyGuest {
        interrupts: Arc<std::sync::atomic::AtomicUsize>,
        activated: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl crate::guest::GuestRuntime for SpyGuest {
        fn activate(
            &mut self,
            extension: &crate::guest::ExtensionDescription,
            _event: &str,
        ) -> anyhow::Result<()> {
            self.activated.lock().unwrap().push(extension.id.clone());
            Ok(())
        }

        fn deactivate(&mut self, _id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        fn interrupt(&mut self) {
            self.interrupts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// The async-settlement tests' guest: `host_call` parks every call under a fixed call id, and
    /// `take_host_settlements` yields one queued outcome once the test pushes it — the async host-call
    /// shape the parent's facade produces, driven by hand so the settle path is exercised directly.
    #[derive(Clone, Default)]
    struct ParkGuest {
        interrupts: Arc<std::sync::atomic::AtomicUsize>,
        queued: Arc<std::sync::Mutex<Vec<(u32, bool, String)>>>,
    }

    impl ParkGuest {
        /// Queues one settlement the next `take_host_settlements` drain will yield.
        fn queue_settlement(&self, call_id: u32, ok: bool, payload: Value) {
            self.queued
                .lock()
                .unwrap()
                .push((call_id, ok, payload.to_string()));
        }
    }

    impl crate::guest::GuestRuntime for ParkGuest {
        fn activate(
            &mut self,
            _extension: &crate::guest::ExtensionDescription,
            _event: &str,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        fn deactivate(&mut self, _id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        fn interrupt(&mut self) {
            self.interrupts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }

        fn take_host_settlements(&mut self) -> Vec<(u32, bool, String)> {
            std::mem::take(&mut *self.queued.lock().unwrap())
        }

        fn host_call(
            &mut self,
            _proxy: &str,
            _method: &str,
            _args_json: &str,
        ) -> anyhow::Result<Option<String>> {
            Ok(Some(json!({ "settled": false, "callId": 1 }).to_string()))
        }
    }

    /// A cancellable request on the wire: the parent's codec, the parent's request id space.
    fn wire_request(req: u32, method: &str, args: Vec<Value>, cancellable: bool) -> Vec<u8> {
        exthost::rpc::encode(&exthost::rpc::Message::Request {
            req,
            rpc_id: 5,
            method: method.into(),
            args: args.into_iter().map(ParentArg::Json).collect(),
            cancellable,
        })
    }

    /// §5.4 against the wire (task 15): a cancel for an id nobody is waiting on is upstream's no-op — no
    /// interrupt, no outbound frame; a cancellable request that replies before any cancel settles Normal
    /// (its value goes out untouched), and the late cancel after it is the same no-op.
    #[test]
    fn cancels_for_unknown_and_settled_requests_are_no_ops() {
        let (mut session, _inbound, peer, mut reader) = pair(HOST_VERSION);
        let spy = SpyGuest::default();
        session.set_guest(Box::new(spy.clone()));
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_READY]);
        session
            .step(&serde_json::to_vec(&test_init(HOST_VERSION)).unwrap())
            .unwrap();
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_INITIALIZED]);

        // Unknown id: nothing happens, nothing is sent.
        session
            .step(&exthost::rpc::encode(&exthost::rpc::Message::Cancel {
                req: 77,
            }))
            .unwrap();
        assert_eq!(spy.interrupts.load(std::sync::atomic::Ordering::SeqCst), 0);

        // A cancellable request with no cancel settles Normal: the value goes out untouched.
        session
            .step(&wire_request(41, "$test_latency", vec![json!(7)], true))
            .unwrap();
        let ack = read_payload(&peer, &mut reader);
        assert!(matches!(
            exthost::rpc::decode(&ack).unwrap(),
            exthost::rpc::Message::Acknowledged { req: 41 }
        ));
        let reply = read_payload(&peer, &mut reader);
        let exthost::rpc::Message::ReplyOk {
            req: 41,
            value: ParentReply::Json(value),
        } = exthost::rpc::decode(&reply).unwrap()
        else {
            panic!("a settled-normal request replies its value")
        };
        assert_eq!(value, json!(7));

        // Settled id: the late cancel is the unknown-id no-op.
        session
            .step(&exthost::rpc::encode(&exthost::rpc::Message::Cancel {
                req: 41,
            }))
            .unwrap();
        assert_eq!(spy.interrupts.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Neither no-op cancel produced an outbound frame.
        peer.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let mut chunk = [0u8; 64];
        assert!(
            (&peer).read(&mut chunk).is_err(),
            "a no-op cancel answers something"
        );
    }

    /// §5.4's cancellation shape on the wire (task 15): a cancel that catches a pending request fires the
    /// guest's interrupt through the registry, and the settle answers `ReplyErrError` carrying the
    /// serialized `CancellationError` errors.ts recognizes — decoded under the parent's own codec.
    /// Dispatch is synchronous today (design §5.1), so the test holds the in-flight window open by hand:
    /// `begin` where dispatch registers the request, the wire cancel, then `answer` where the reply goes.
    #[test]
    fn a_cancelled_request_answers_upstreams_cancellation_shape() {
        let (mut session, _inbound, peer, mut reader) = pair(HOST_VERSION);
        let spy = SpyGuest::default();
        session.set_guest(Box::new(spy.clone()));
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_READY]);
        session
            .step(&serde_json::to_vec(&test_init(HOST_VERSION)).unwrap())
            .unwrap();
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_INITIALIZED]);

        session.cancels.begin(9);
        session
            .step(&exthost::rpc::encode(&exthost::rpc::Message::Cancel {
                req: 9,
            }))
            .unwrap();
        assert_eq!(
            spy.interrupts.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the pending request's guest was interrupted"
        );

        session.answer(9, Reply::Empty);
        let reply = read_payload(&peer, &mut reader);
        let exthost::rpc::Message::ReplyErr {
            req: 9,
            error: Some(error),
        } = exthost::rpc::decode(&reply).unwrap()
        else {
            panic!("a cancelled request settles with a reply error")
        };
        // errors.ts `isCancellationError`: name and message are both `Canceled`.
        assert_eq!(error["$isError"], true);
        assert_eq!(error["name"], "Canceled");
        assert_eq!(error["message"], "Canceled");
    }

    /// The corrected async-settlement path (task 22, §5.4): a facade host call that parks and settles
    /// later must route its reply through `answer`/`answer_err`, so the request leaves the cancellation
    /// registry — a direct `Client` reply would leave it registered and a late `Cancel` would then
    /// interrupt work that already finished. Covers the ok and the error settlement. Fails without the
    /// fix (the late cancel would reach the guest).
    fn late_cancel_after_async_settlement_is_a_no_op(ok: bool) {
        let (mut session, _inbound, peer, mut reader) = pair(HOST_VERSION);
        let guest = ParkGuest::default();
        session.set_guest(Box::new(guest.clone()));
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_READY]);
        session
            .step(&serde_json::to_vec(&test_init(HOST_VERSION)).unwrap())
            .unwrap();
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_INITIALIZED]);

        // A cancellable request whose facade handler parks: it is acknowledged, and no reply crosses yet.
        session
            .step(&wire_request(50, "ExtHostPark.$wait", vec![json!(1)], true))
            .unwrap();
        let ack = read_payload(&peer, &mut reader);
        assert!(matches!(
            exthost::rpc::decode(&ack).unwrap(),
            exthost::rpc::Message::Acknowledged { req: 50 }
        ));

        // The async work settles: queued, then drained on the next step. The unrelated cancel drives the
        // drain and must not touch request 50.
        guest.queue_settlement(1, ok, json!({ "answer": 1 }));
        session
            .step(&exthost::rpc::encode(&exthost::rpc::Message::Cancel {
                req: 999,
            }))
            .unwrap();
        let reply = read_payload(&peer, &mut reader);
        match exthost::rpc::decode(&reply).unwrap() {
            exthost::rpc::Message::ReplyOk { req, .. } => {
                assert!(ok, "a failed settlement must not reply ok");
                assert_eq!(req, 50);
            }
            exthost::rpc::Message::ReplyErr { req, .. } => {
                assert!(!ok, "a successful settlement must not reply an error");
                assert_eq!(req, 50);
            }
            other => panic!("unexpected settle reply: {other:?}"),
        }

        // The request left the registry: a late Cancel is upstream's no-op — the guest is not interrupted.
        session
            .step(&exthost::rpc::encode(&exthost::rpc::Message::Cancel {
                req: 50,
            }))
            .unwrap();
        assert_eq!(
            guest.interrupts.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a request settled through the async path forgets its cancel"
        );
    }

    #[test]
    fn late_cancel_after_a_successful_async_settlement_is_a_no_op() {
        late_cancel_after_async_settlement_is_a_no_op(true);
    }

    #[test]
    fn late_cancel_after_a_failed_async_settlement_is_a_no_op() {
        late_cancel_after_async_settlement_is_a_no_op(false);
    }

    /// FR-005's cancellation half (task 15): a cancel interrupts only its own request's guest route — the
    /// activator and every other extension are untouched; a later activation still runs and resolves true.
    #[test]
    fn cancellation_during_activation_leaves_the_other_extensions_unaffected() {
        let (mut session, _inbound, peer, mut reader) = pair(HOST_VERSION);
        let spy = SpyGuest::default();
        session.set_guest(Box::new(spy.clone()));
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_READY]);

        // One code extension in the init data, as the probe's test builds it.
        let dir = std::env::temp_dir();
        let extension = ScannedExtension {
            id: "vscode.test-extension".into(),
            location: dir.clone(),
            description: Arc::new(json!({
                "name": "test-extension", "publisher": "vscode", "version": "1.0.0", "main": "./out/main.js",
                "identifier": { "value": "vscode.test-extension", "_lower": "vscode.test-extension" },
                "extensionLocation": { "$mid": 1, "scheme": "file", "path": dir.to_string_lossy() },
            })),
        };
        let paths = SessionPaths {
            app_root: &dir,
            user_data: &dir,
            workspace: None,
        };
        let init = init_data(&paths, std::slice::from_ref(&extension), HOST_VERSION);
        session.step(&serde_json::to_vec(&init).unwrap()).unwrap();
        assert_eq!(read_payload(&peer, &mut reader), [MESSAGE_INITIALIZED]);

        // The cancellation of the in-flight request: only the interrupt fires.
        session.cancels.begin(9);
        session
            .step(&exthost::rpc::encode(&exthost::rpc::Message::Cancel {
                req: 9,
            }))
            .unwrap();
        assert_eq!(spy.interrupts.load(std::sync::atomic::Ordering::SeqCst), 1);
        session.answer(9, Reply::Empty);
        let reply = read_payload(&peer, &mut reader);
        assert!(matches!(
            exthost::rpc::decode(&reply).unwrap(),
            exthost::rpc::Message::ReplyErr { req: 9, .. }
        ));

        // The extension still activates and the call resolves true — orchestration untouched (FR-005).
        let identifier =
            json!({ "value": "vscode.test-extension", "_lower": "vscode.test-extension" });
        let reason =
            json!({ "startup": false, "extensionId": identifier, "activationEvent": "api" });
        session
            .step(&wire_request(
                10,
                "$activate",
                vec![identifier, reason],
                false,
            ))
            .unwrap();
        let ack = read_payload(&peer, &mut reader);
        assert!(matches!(
            exthost::rpc::decode(&ack).unwrap(),
            exthost::rpc::Message::Acknowledged { req: 10 }
        ));
        // `$onWillActivateExtension` (fire-and-forget) precedes the reply, as `emit` runs before it.
        let will_activate = read_payload(&peer, &mut reader);
        assert!(matches!(
            exthost::rpc::decode(&will_activate).unwrap(),
            exthost::rpc::Message::Request { .. }
        ));
        let reply = read_payload(&peer, &mut reader);
        let exthost::rpc::Message::ReplyOk {
            req: 10,
            value: ParentReply::Json(value),
        } = exthost::rpc::decode(&reply).unwrap()
        else {
            panic!("$activate resolves")
        };
        assert_eq!(value, json!(true));
        assert_eq!(
            spy.activated.lock().unwrap().as_slice(),
            ["vscode.test-extension"]
        );
    }

    /// SC-002's wire flow (task 41): with `extensionTestsLocationURI` in the init data, the Rust
    /// session serves `$extensionTestsExecute` by loading the runner module in the guest and
    /// answering the run's settled exit code — the reply the parent maps to the process exit code.
    /// A runner reporting zero failures answers 0; one reporting failures answers 1; a module with
    /// no `run` export is upstream's named "not a valid extension test runner" reply error, not a
    /// hang and not an unknown-method error.
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn extension_tests_execute_loads_the_runner_and_answers_its_exit_code() {
        use std::io::Write as _;
        use std::path::Path;

        // The runner fixture tree: three modules the session must distinguish by behavior.
        let root = std::env::temp_dir().join(format!("rscode-tests-runner-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let write_runner = |name: &str, source: &str| {
            let path = root.join(name);
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(source.as_bytes()).unwrap();
            path
        };
        // Old spec: `run(testsPath, callback)`, zero failures → exit 0.
        let green = write_runner(
            "green.js",
            "exports.run = function (testsPath, callback) { callback(null, 0); };",
        );
        // Old spec with failures → exit 1.
        let red = write_runner(
            "red.js",
            "exports.run = function (testsPath, callback) { callback(null, 3); };",
        );
        // Not a runner: upstream's `extensionTestError` throw.
        let not_a_runner = write_runner("empty.js", "exports.notRun = function () {};");

        let run_once = |tests_path: &Path| {
            let (host, peer) = ExtensionHost::silent(Inbox::default());
            let (io, inbound) = Io::over(peer.try_clone().unwrap(), peer);
            let mut child = Session::new(io, HOST_VERSION);
            // `Session::new` starts on the handshake-only NullGuest; `main` installs the compiled-in
            // engine eagerly, and this test — which needs the real JS engine to load the runner —
            // does the same.
            child.set_guest(crate::guest::engine().expect("engine-llrt builds carry the llrt engine"));
            let child_thread = std::thread::spawn(move || {
                let outcome = child.run(&inbound).unwrap();
                (child, outcome)
            });

            let dir = std::env::temp_dir();
            let extension = ScannedExtension {
                id: "vscode.test-extension".into(),
                location: dir.clone(),
                description: Arc::new(json!({
                    "name": "test-extension", "publisher": "vscode", "version": "1.0.0", "main": "./out/main.js",
                    "identifier": { "value": "vscode.test-extension", "_lower": "vscode.test-extension" },
                    "extensionLocation": { "$mid": 1, "scheme": "file", "path": dir.to_string_lossy() },
                })),
            };
            let paths = SessionPaths {
                app_root: &dir,
                user_data: &dir,
                workspace: None,
            };
            let mut init = serde_json::to_value(init_data(&paths, std::slice::from_ref(&extension), HOST_VERSION)).unwrap();
            // The `--extensionTestsPath=<dir>` halves `extension_development` stamps into the app's
            // own init data; the test names the runner module directly.
            init["environment"]["extensionTestsLocationURI"] =
                json!({ "$mid": 1, "scheme": "file", "path": tests_path.to_string_lossy(), "fsPath": tests_path.to_string_lossy() });

            let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
                panic!("no Ready")
            };
            assert_eq!(bytes, [MESSAGE_READY]);
            host.send(serde_json::to_vec(&init).unwrap());
            let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
                panic!("no Initialized")
            };
            assert_eq!(bytes, [MESSAGE_INITIALIZED]);

            let mut parent = ParentSession::new(host);
            parent.start(std::slice::from_ref(&extension), None).unwrap();
            let result = parent.call(
                "ExtHostExtensionService",
                "$extensionTestsExecute",
                vec![],
                Duration::from_secs(30),
            );
            // The session holds a writer clone inside `Io`, so EOF never fires on drop; Terminate is
            // the shutdown signal, as every session test drives it.
            parent.host.send(vec![MESSAGE_TERMINATE]);
            drop(parent);
            let _ = child_thread.join();
            result
        };

        let green_result = run_once(&green).unwrap();
        assert_eq!(green_result, ParentReply::Json(json!(0)));
        let red_result = run_once(&red).unwrap();
        assert_eq!(red_result, ParentReply::Json(json!(1)));
        let invalid = run_once(&not_a_runner);
        let error = format!("{invalid:?}");
        assert!(
            error.contains("does not point to a valid extension test runner"),
            "upstream's named runner error, not an unknown-method error: {error}"
        );

        std::fs::remove_dir_all(&root).ok();
    }
}
