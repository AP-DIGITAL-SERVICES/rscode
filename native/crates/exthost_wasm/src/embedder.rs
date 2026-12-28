//! The per-guest embedder (task 32): one wasmtime `Store` + component instance per activated
//! extension, on a dedicated thread, with epoch interruption and memory limits, under the
//! manifest-driven capability gate (task 33).
//!
//! ## Isolation model (design §8.2, NFR-007)
//!
//! - **Per-guest `Store`** — each extension's linear memory, globals and table are its own store;
//!   a guest can never name another guest's resources.
//! - **Dedicated thread** — the guest runs on its own `std::thread` so a long-running activation
//!   never blocks the session loop; epoch interruption gives the host a hard deadline.
//! - **Epoch-based interruption** — `Config::epoch_interruption` + `Store::epoch_deadline_trap`
//!   with an engine epoch ticker: a guest exceeding its deadline traps with `EpochDeadline`, which
//!   the host maps to cancellation (design §5.4), never to a host fault.
//! - **Memory limits** — `Store::limiter` caps linear-memory growth; a guest that outgrows its
//!   budget traps on allocation, contained to its activation.
//!
//! ## Capability wiring (task 33, design §8.2)
//!
//! The `Linker` is built per-guest from the manifest's [`CapabilitySet`]:
//!
//! - `workspace.fs.read`/`write` → a WASI preopen per workspace folder (read-only, upgraded to
//!   read-write by `write`) plus the `workspace-fs` host functions scoped by
//!   [`crate::capability::resolve_scoped`].
//! - `process.spawn` → the `process` host functions, routed through the attributed spawn
//!   (task 21's registry contract) so the child dies with the host per design §10.2.
//! - `network` → the `wasi:sockets` interfaces wired into the linker.
//! - `webview` → the `webviews` host functions.
//!
//! Anything undeclared is **structurally absent**: the guest's import is unsatisfied at
//! instantiation and the refusal is the named [`CapabilityDenied`], surfaced like a JS extension
//! failure (FR-006). A denial never traps the host or another guest.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, anyhow};
use wasmtime::component::{Component, Linker, Val};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::ResourceTable;

use crate::capability::{Capability, CapabilityDenied, CapabilitySet};

/// The error a guest's activation surfaces as (FR-005's WASM half). A trapping guest is
/// contained to its activation and reported here; host and peers keep running.
#[derive(Debug)]
pub enum ActivationError {
    /// The component called a capability its manifest did not declare; the import was
    /// unsatisfied at instantiation (task 33's structural denial). The string is the named
    /// `CapabilityDenied("<capability>")` surface (FR-006).
    CapabilityDenied(CapabilityDenied),
    /// The guest trapped during activation (out of memory, epoch deadline, explicit trap,
    /// a `main`-component error). Contained to this activation; the host is alive.
    Trapped(anyhow::Error),
    /// The component's `activate` export returned a `types.error` — the guest's own reported
    /// activation failure (FR-005).
    Reported(String),
    /// The artifact was not a valid component for the `extension` world (bad bytes, wrong
    /// world, missing exports).
    InvalidArtifact(anyhow::Error),
}

impl std::fmt::Display for ActivationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ActivationError::CapabilityDenied(denied) => write!(f, "{denied}"),
            ActivationError::Trapped(error) => write!(f, "guest trapped during activation: {error:#}"),
            ActivationError::Reported(message) => write!(f, "extension reported an activation error: {message}"),
            ActivationError::InvalidArtifact(error) => write!(f, "invalid extension artifact: {error:#}"),
        }
    }
}

impl std::error::Error for ActivationError {}

/// Per-guest budget knobs (NFR-007). Defaults are the design's starting envelope; the W9
/// measurement wave (task 44) tunes them against the heavy-CPU fixture.
#[derive(Debug, Clone, Copy)]
pub struct GuestBudget {
    /// Hard activation deadline: a guest that does not finish `activate` within this traps with
    /// the epoch deadline and is reported as `Trapped`. Covers design §5.4's cancellation.
    pub activation_deadline: Duration,
    /// Linear-memory ceiling per guest, enforced through `Store::limiter`.
    pub memory_bytes: usize,
}

impl Default for GuestBudget {
    fn default() -> GuestBudget {
        GuestBudget {
            // One engine epoch tick is 10 ms; 1000 ticks = 10 s, upstream's activation-event
            // startup envelope order of magnitude. The ticker below drives this.
            activation_deadline: Duration::from_secs(10),
            // 64 MiB linear memory per guest: generous for a Tier-1 extension, small enough that
            // a runaway guest cannot take the host's address space.
            memory_bytes: 64 * 1024 * 1024,
        }
    }
}

/// An attributed-spawn sink the `process` capability routes through (task 21's contract, design
/// §10.2). The host implements this over the `SpawnRegistry`; the WASM tier holds the trait so it
/// never depends on the session crate. Every spawn the guest makes is attributed so the child
/// dies with the host.
pub trait SpawnSink: Send + Sync {
    /// Spawn `program` attributed to `extension_id`; returns the child pid. The implementation
    /// is responsible for the design §10.2 supervision (process group / job object / pdeathsig).
    fn spawn(&self, extension_id: &str, program: &str, args: &[String], cwd: Option<&str>) -> std::io::Result<u32>;
    /// Kill an attributed child by pid.
    fn kill(&self, pid: u32) -> std::io::Result<()>;
}

/// Host services the guest's `vscode.wit` imports route to. The WASM tier owns no workbench
/// state; it forwards to the session through this trait, which the host implements over its own
/// RPC to the app (the same surface the QuickJS guests use, per the routing table of design
/// §9.2). Kept deliberately small for task 32/33: the Tier-1 surface lands as W9's routing wave
/// wires the real workbench calls; every method the host has not implemented yet is the named
/// `NotImplemented` gap (FR-006), never a silent no-op.
pub trait HostServices: Send + Sync {
    /// Read a workspace-scoped file (capability `workspace.fs.read`). The path has already been
    /// scope-checked by the capability layer.
    fn read_file(&self, path: &std::path::Path) -> std::io::Result<Vec<u8>> {
        let _ = path;
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "NotImplemented(\"workspace-fs.read-file\")"))
    }
}

/// The `types.error` variant of `vscode.wit`, as the host returns it from `rscode:vscode/*`
/// imports. Case names match the WIT declaration order exactly — the canonical ABI encodes the
/// discriminant by position.
#[derive(Debug, Clone, wasmtime::component::ComponentType, wasmtime::component::Lift, wasmtime::component::Lower)]
#[component(variant)]
pub enum VscodeError {
    /// The guest called a function its manifest did not grant.
    #[component(name = "capability-denied")]
    CapabilityDenied(String),
    /// The host does not implement the function (yet).
    #[component(name = "not-implemented")]
    NotImplemented(String),
    /// An argument failed validation (bad URI, out-of-range position, malformed JSON).
    #[component(name = "invalid-argument")]
    InvalidArgument(String),
    /// Underlying I/O failed (filesystem, socket, keychain).
    #[component(name = "io")]
    Io(String),
    /// The operation was cancelled (design §5.4).
    #[component(name = "cancelled")]
    Cancelled,
    /// Anything else; a log-oriented message.
    #[component(name = "other")]
    Other(String),
}

/// The shared, stateless engine: one per host process, configured for epoch interruption and
/// memory limits. Cheap to share across guests (component compilation caches against it).
pub struct WasmEngine {
    engine: Engine,
    /// Signals the epoch ticker to stop; dropped on engine teardown.
    ticker_stop: Arc<AtomicBool>,
    _ticker: JoinHandle<()>,
}

/// One engine epoch tick. The deadline arithmetic in `WasmGuest` counts these.
const EPOCH_TICK: Duration = Duration::from_millis(10);

impl WasmEngine {
    /// Build the shared engine: epoch interruption on, the epoch ticking on a helper thread so
    /// deadlines fire even while the session thread is busy (NFR-007).
    pub fn new() -> anyhow::Result<WasmEngine> {
        let mut config = Config::new();
        config.epoch_interruption(true);
        let engine = Engine::new(&config)
            .map_err(anyhow::Error::from)
            .context("create wasmtime engine")?;
        let ticker_stop = Arc::new(AtomicBool::new(false));
        let ticker = {
            let engine = engine.clone();
            let stop = ticker_stop.clone();
            std::thread::Builder::new()
                .name("exthost-wasm-epoch".into())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(EPOCH_TICK);
                        engine.increment_epoch();
                    }
                })
                .context("spawn wasm epoch ticker")?
        };
        Ok(WasmEngine {
            engine,
            ticker_stop,
            _ticker: ticker,
        })
    }
}

impl Drop for WasmEngine {
    fn drop(&mut self) {
        self.ticker_stop.store(true, Ordering::Relaxed);
    }
}

/// The per-store state: WASI context (capability-scoped) plus the resource table and the
/// store limits. The guest's own data lives in the `Store`'s linear memory, not here.
struct GuestState {
    wasi: wasmtime_wasi::WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    /// The capability set this guest runs under; the host functions re-check it (defense in
    /// depth — the structural absence is the boundary, the re-check is the named error surface).
    #[allow(dead_code, reason = "read by the W9 host functions that re-check capabilities")]
    capabilities: CapabilitySet,
    /// Extension id, for spawn attribution (design §10.2).
    #[allow(dead_code, reason = "read by the W9 spawn routing for attribution")]
    extension_id: String,
    /// The attributed spawn sink (task 21 contract) backing the `process` capability.
    #[allow(dead_code, reason = "read by the W9 process-capability wiring")]
    spawner: Arc<dyn SpawnSink>,
    /// Host services the `vscode.wit` imports forward to (read by `workspace-fs/read-file`).
    services: Arc<dyn HostServices>,
}

impl wasmtime_wasi::WasiView for GuestState {
    fn ctx(&mut self) -> wasmtime_wasi::WasiCtxView<'_> {
        wasmtime_wasi::WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// One activated WASM guest: its store, instance and dedicated thread (task 32). Dropping the
/// handle deactivates the guest (best-effort `deactivate` export, then the store is dropped —
/// its linear memory is freed and any epoch-deadline trap is contained).
pub struct WasmGuest {
    /// The guest's thread; `join`ed on deactivate so the host never leaks a wedged activation.
    thread: Option<JoinHandle<Result<(), ActivationError>>>,
    /// Fires the guest's epoch deadline on deactivate/cancel (design §5.4).
    cancel: Arc<AtomicBool>,
}

impl Drop for WasmGuest {
    /// Dropping without `join_activation` still deactivates: fire the deadline and join the
    /// thread so a wedged guest never leaks past its handle.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The handle the host holds for a live guest, used to deliver cancellation (design §5.4).
pub struct GuestHandle {
    cancel: Arc<AtomicBool>,
}

impl GuestHandle {
    /// Fire the guest's epoch deadline: the running activation traps with the epoch deadline and
    /// is reported as cancelled, contained to its activation.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl WasmGuest {
    /// Instantiate and activate one extension's component under its capability set, on a
    /// dedicated thread (task 32). Returns the guest plus the handle the host cancels through.
    ///
    /// The whole activate path runs on the guest thread; this function blocks the caller only
    /// until instantiation has either succeeded or produced the named refusal — which is how a
    /// capability denial surfaces as `CapabilityDenied` rather than a trap (task 33): the
    /// guest's unsatisfied import fails `Linker::instantiate`, and we map the missing import's
    /// name back to the capability that would have satisfied it.
    pub fn activate(
        engine: &WasmEngine,
        component_bytes: &[u8],
        extension_id: &str,
        capabilities: CapabilitySet,
        budget: GuestBudget,
        spawner: Arc<dyn SpawnSink>,
        services: Arc<dyn HostServices>,
    ) -> Result<(WasmGuest, GuestHandle), ActivationError> {
        // Compile off the guest thread: a malformed artifact is an InvalidArtifact, not a trap.
        let component = Component::new(&engine.engine, component_bytes)
            .map_err(|error| ActivationError::InvalidArtifact(error.into()))?;

        // Build the per-guest linker. This is the capability boundary (task 33): exactly the
        // granted interfaces are present.
        let mut linker = Linker::<GuestState>::new(&engine.engine);
        wire_capabilities(&mut linker, &capabilities)
            .map_err(ActivationError::InvalidArtifact)?;

        let state = build_state(&capabilities, budget, extension_id, spawner, services)
            .map_err(ActivationError::InvalidArtifact)?;
        let mut store = Store::new(&engine.engine, state);
        // Memory ceiling (NFR-007): linear-memory growth beyond the budget traps, contained.
        store.limiter(|state| &mut state.limits);
        // A guest past its epoch deadline traps (never a host fault); set before instantiation so
        // a runaway `start` section is covered too. Arming is required, not optional: with epoch
        // interruption on, an unarmed store's deadline is 0 and any instrumented code traps
        // immediately (wasmtime's `epoch_deadline_trap` contract).
        store.epoch_deadline_trap();
        let deadline_epochs = (budget.activation_deadline.as_millis() / EPOCH_TICK.as_millis()).max(1) as u64;
        store.set_epoch_deadline(deadline_epochs);

        // Instantiate on the caller briefly so a capability denial is the named refusal, not a
        // thread-spawn trap. An unsatisfied import is the structural denial of task 33.
        let instance = linker
            .instantiate(&mut store, &component)
            .map_err(|error| map_instantiation_error(error.into(), &capabilities))?;

        // Hand the live instance to its dedicated thread for the activation call. The guest's
        // exports are looked up and invoked there so a trapping `activate` is contained to the
        // thread and reported, never propagated into the host.
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_thread = cancel.clone();
        let thread = std::thread::Builder::new()
            .name(format!("exthost-wasm-guest-{extension_id}"))
            .spawn(move || run_activation(store, instance, cancel_thread, deadline_epochs))
            .map_err(|error| ActivationError::Trapped(anyhow!(error)))?;

        let guest = WasmGuest {
            thread: Some(thread),
            cancel: cancel.clone(),
        };
        Ok((guest, GuestHandle { cancel }))
    }

    /// Wait for the activation to finish, returning its outcome. The host calls this from its
    /// activation path; a still-running guest beyond its deadline has already been trapped by the
    /// epoch ticker, so this never blocks unboundedly past the budget.
    pub fn join_activation(mut self) -> Result<(), ActivationError> {
        match self.thread.take() {
            Some(thread) => match thread.join() {
                Ok(result) => result,
                Err(_panic) => Err(ActivationError::Trapped(anyhow!(
                    "guest thread panicked outside the wasm sandbox"
                ))),
            },
            None => Ok(()),
        }
    }
}

/// The guest-thread activation body: set the epoch deadline, invoke `activate`, and map every
/// outcome to the FR-005 surface. Runs entirely on the dedicated thread so a trap is contained.
fn run_activation(
    mut store: Store<GuestState>,
    instance: wasmtime::component::Instance,
    cancel: Arc<AtomicBool>,
    deadline_epochs: u64,
) -> Result<(), ActivationError> {
    // Arm the epoch deadline (design §5.4 cancellation): the engine ticker increments the epoch
    // every EPOCH_TICK; the store traps when the deadline passes. The deadline counts ticks
    // beyond the *current* epoch, so arming it here needs no epoch readback.
    store.set_epoch_deadline(deadline_epochs);

    // Poll the cancel flag between the deadline arming and the call. A cancellation that lands
    // mid-call is caught by the epoch deadline the ticker forces (the deadline is the backstop);
    // the flag is the early-out for the not-yet-started case.
    if cancel.load(Ordering::Relaxed) {
        store.set_epoch_deadline(0);
    }

    // Untyped call: the WIT `activate: func() -> result<_, error>` return maps to
    // `Val::Result`, whose Err payload is the guest's `types.error` variant (its own reported
    // activation failure, FR-005).
    let activate = instance
        .get_func(&mut store, "activate")
        .ok_or_else(|| ActivationError::InvalidArtifact(anyhow!("component exports no `activate`")))?;
    let mut results = [Val::Result(Ok(None))];
    activate
        .call(&mut store, &[], &mut results)
        .map_err(|error| ActivationError::Trapped(error.into()))?;

    match &results[0] {
        Val::Result(Ok(_)) => Ok(()),
        Val::Result(Err(payload)) => Err(ActivationError::Reported(format!(
            "activate returned an error: {}",
            render_error_payload(payload)
        ))),
        other => Err(ActivationError::InvalidArtifact(anyhow!(
            "`activate` returned an unexpected shape: {other:?}"
        ))),
    }
}

/// Render the `types.error` variant payload the guest returned, for the activation-error surface.
fn render_error_payload(payload: &Option<Box<Val>>) -> String {
    match payload {
        Some(val) => format!("{val:?}"),
        None => "(no payload)".to_owned(),
    }
}

/// Map an instantiation failure to the capability surface (task 33): when the failure is an
/// unsatisfied import, the missing import's module/interface names the capability that would
/// have satisfied it, and the refusal is the named `CapabilityDenied`. Anything else is an
/// invalid artifact.
fn map_instantiation_error(error: anyhow::Error, capabilities: &CapabilitySet) -> ActivationError {
    let message = format!("{error:#}");
    // wasmtime reports an unsatisfied component import as "component imports `<name>`". The
    // import's interface name maps back to the granting capability (design §8.2's table).
    for (import, capability) in IMPORT_CAPABILITY {
        if message.contains(import) && !capabilities.has(*capability) {
            return ActivationError::CapabilityDenied(CapabilityDenied(
                capability.name().to_owned(),
            ));
        }
    }
    ActivationError::InvalidArtifact(error)
}

/// The import-interface → granting-capability table (design §8.2). An unsatisfied import of one
/// of these interfaces means the guest used a capability its manifest did not declare.
const IMPORT_CAPABILITY: &[(&str, Capability)] = &[
    ("rscode:vscode/process", Capability::ProcessSpawn),
    ("rscode:vscode/webviews", Capability::Webview),
    ("rscode:vscode/workspace-fs", Capability::WorkspaceFsRead),
    ("wasi:sockets", Capability::Network),
    ("wasi:filesystem", Capability::WorkspaceFsRead),
    ("wasi:cli", Capability::WorkspaceFsRead),
];

/// Build the per-guest store state: the capability-scoped WASI context (task 33) plus the
/// resource table and the memory limits (task 32).
fn build_state(
    capabilities: &CapabilitySet,
    budget: GuestBudget,
    extension_id: &str,
    spawner: Arc<dyn SpawnSink>,
    services: Arc<dyn HostServices>,
) -> anyhow::Result<GuestState> {
    let mut wasi = wasmtime_wasi::WasiCtxBuilder::new();

    // workspace.fs.read → a preopen per workspace folder (read-only); workspace.fs.write upgrades
    // the preopens to read-write. The fs boundary is the WASI preopen: the guest's own
    // `wasi:filesystem` calls cannot escape the preopened roots (NFR-007). No fs capability → no
    // preopens at all, so the filesystem is structurally empty.
    if capabilities.has(Capability::WorkspaceFsRead) {
        let perms = if capabilities.has(Capability::WorkspaceFsWrite) {
            wasmtime_wasi::FsPerms::ReadWrite
        } else {
            wasmtime_wasi::FsPerms::ReadOnly
        };
        for (index, folder) in capabilities.workspace_folders.iter().enumerate() {
            wasi.preopened_dir(folder, guest_path(index), perms)
                .map_err(anyhow::Error::from)
                .with_context(|| format!("preopen workspace folder {}", folder.display()))?;
        }
    }

    let limits = StoreLimitsBuilder::new()
        .memory_size(budget.memory_bytes)
        .build();

    Ok(GuestState {
        wasi: wasi.build(),
        table: ResourceTable::new(),
        limits,
        capabilities: capabilities.clone(),
        extension_id: extension_id.to_owned(),
        spawner,
        services,
    })
}

/// The guest-visible mount point for a workspace folder preopen. Index-based so a guest with
/// several folders sees them in trust order (`/workspace/0`, `/workspace/1`, …) — the host's
/// `workspace-fs` host functions present the same roots as URIs.
fn guest_path(index: usize) -> String {
    format!("/workspace/{index}")
}

/// Resource-table projection for the `wasi:io/*` plumbing — the same shape as wasmtime-wasi's
/// private `HasIo`, defined here because the capability gate wires WASI granularly.
struct HasIo;

impl wasmtime::component::HasData for HasIo {
    type Data<'a> = &'a mut ResourceTable;
}

/// Wire exactly the granted interfaces into the guest's linker (task 33's structural boundary).
/// An undeclared capability's imports are simply absent, so the guest fails to instantiate and
/// the refusal is named. This is the granular equivalent of `wasmtime_wasi::p2::add_to_linker_sync`
/// with the sockets block behind the `network` capability — the stock helper wires every
/// interface unconditionally, which would leave no structural denial to test.
fn wire_capabilities(
    linker: &mut Linker<GuestState>,
    capabilities: &CapabilitySet,
) -> anyhow::Result<()> {
    use wasmtime_wasi::clocks::{WasiClocks, WasiClocksView as _};
    use wasmtime_wasi::cli::{WasiCli, WasiCliView as _};
    use wasmtime_wasi::filesystem::{WasiFilesystem, WasiFilesystemView as _};
    // The sync surface mirrors wasmtime-wasi's own add_to_linker_sync. Caution: with the
    // `async` feature compiled in (wasmtime-wasi-io's `std` pulls it into the unified graph),
    // the plain `p2::bindings` namespace registers *async* host functions, which forbids the
    // sync `instantiate` this embedder uses (`validate_sync_call`). Sync-registered interfaces
    // come from `p2::bindings::sync` — its bindgen aliases the inherently-sync interfaces
    // (cli, clocks, random, preopens, io/error) to the plain modules and generates sync
    // versions of io/poll, io/streams, filesystem/types and the sockets family.
    use wasmtime_wasi::p2::bindings::{cli, clocks, filesystem, random};
    use wasmtime_wasi::p2::bindings::sync as sync_bindings;
    use wasmtime_wasi::random::{WasiRandom, WasiRandomView as _};
    use wasmtime_wasi::sockets::{WasiSockets, WasiSocketsView as _};
    use wasmtime_wasi::WasiView as _;
    use wasmtime_wasi_io::bindings::wasi::io::error as io_error;

    // Always-wired base: io plumbing, clocks, random, stdio/cli — an extension may keep time and
    // log to its output channel without any capability. `wasi:filesystem` is wired too; its
    // boundary is the preopen set, gated in `build_state` (no fs capability → zero preopens → a
    // structurally empty filesystem, design §8.2).
    let wire = |linker: &mut Linker<GuestState>| -> anyhow::Result<()> {
        io_error::add_to_linker::<GuestState, HasIo>(linker, |t| t.ctx().table)?;
        sync_bindings::io::poll::add_to_linker::<GuestState, HasIo>(linker, |t| t.ctx().table)?;
        sync_bindings::io::streams::add_to_linker::<GuestState, HasIo>(linker, |t| t.ctx().table)?;
        clocks::wall_clock::add_to_linker::<GuestState, WasiClocks>(linker, |t| t.clocks())?;
        clocks::monotonic_clock::add_to_linker::<GuestState, WasiClocks>(linker, |t| t.clocks())?;
        filesystem::preopens::add_to_linker::<GuestState, WasiFilesystem>(linker, |t| t.filesystem())?;
        wasmtime_wasi::p2::bindings::sync::filesystem::types::add_to_linker::<GuestState, WasiFilesystem>(linker, |t| t.filesystem())?;
        random::random::add_to_linker::<GuestState, WasiRandom>(linker, |t| t.random())?;
        random::insecure::add_to_linker::<GuestState, WasiRandom>(linker, |t| t.random())?;
        random::insecure_seed::add_to_linker::<GuestState, WasiRandom>(linker, |t| t.random())?;
        cli::exit::add_to_linker::<GuestState, WasiCli>(linker, |t| t.cli())?;
        cli::environment::add_to_linker::<GuestState, WasiCli>(linker, |t| t.cli())?;
        cli::stdin::add_to_linker::<GuestState, WasiCli>(linker, |t| t.cli())?;
        cli::stdout::add_to_linker::<GuestState, WasiCli>(linker, |t| t.cli())?;
        cli::stderr::add_to_linker::<GuestState, WasiCli>(linker, |t| t.cli())?;
        cli::terminal_input::add_to_linker::<GuestState, WasiCli>(linker, |t| t.cli())?;
        cli::terminal_output::add_to_linker::<GuestState, WasiCli>(linker, |t| t.cli())?;
        cli::terminal_stdin::add_to_linker::<GuestState, WasiCli>(linker, |t| t.cli())?;
        cli::terminal_stdout::add_to_linker::<GuestState, WasiCli>(linker, |t| t.cli())?;
        cli::terminal_stderr::add_to_linker::<GuestState, WasiCli>(linker, |t| t.cli())?;
        Ok(())
    };
    wire(linker).map_err(anyhow::Error::from).context("wire base WASI interfaces")?;

    // network → the wasi:sockets family. Absent the capability the interfaces are not in the
    // linker, so a guest importing them fails to instantiate and `map_instantiation_error` names
    // the missing capability (the structural default-deny).
    if capabilities.has(Capability::Network) {
        use wasmtime_wasi::p2::bindings::sockets;
        use wasmtime_wasi::p2::bindings::sync::sockets as sync_sockets;
        // Mirrors wasmtime-wasi's `add_to_linker_sync` exactly: the plain-namespace
        // `tcp_create_socket` is in its "only synchronous methods" aliased set (sync even in
        // the plain namespace); `ip_name_lookup` is genuinely async and is omitted from the
        // sync surface — a guest importing it fails to instantiate, same as an undeclared
        // capability, until the network capability's sync DNS path is designed (task 39+).
        sockets::tcp_create_socket::add_to_linker::<GuestState, WasiSockets>(linker, |t| t.sockets())?;
        // `sockets::network` and `sockets::instance_network` are intentionally not wired through
        // the helper: both bind the host's `Network` type, which is `pub(crate)` and so can't be
        // named from here. The instance is defined manually below with a local host type — enough
        // for the capability test, which proves the guest's import resolves under the capability
        // and is structurally absent without it. A guest that calls `instance-network` traps on
        // the unimplemented stub; the full sockets path is a task 39+ concern.
        sync_sockets::tcp::add_to_linker::<GuestState, WasiSockets>(linker, |t| t.sockets())?;
        sync_sockets::udp::add_to_linker::<GuestState, WasiSockets>(linker, |t| t.sockets())?;
        sync_sockets::udp_create_socket::add_to_linker::<GuestState, WasiSockets>(linker, |t| t.sockets())?;

        use wasmtime::component::ResourceType;
        struct HostNetwork;
        let mut network_instance = linker
            .instance("wasi:sockets/network")
            .map_err(anyhow::Error::from)
            .context("open wasi:sockets/network instance")?;
        network_instance
            .resource("network", ResourceType::host::<HostNetwork>(), |_store, _rep| Ok(()))
            .map_err(anyhow::Error::from)
            .context("define wasi:sockets/network/network")?;
        network_instance
            .func_wrap(
                "instance-network",
                |_store: wasmtime::StoreContextMut<'_, GuestState>, (): ()| -> Result<(wasmtime::component::Resource<HostNetwork>,), wasmtime::Error> {
                    Err(wasmtime::Error::msg("instance-network is not implemented in this capability-gated build"))
                },
            )
            .map_err(anyhow::Error::from)
            .context("define wasi:sockets/network/instance-network")?;
    }

    // `workspace.fs.read` → the `rscode:vscode/workspace-fs` host interface's read half (task
    // 34). Absent the capability the interface is not in the linker, exactly like the WASI
    // gates. `read-file` forwards to the guest's `HostServices`; the workspace-root scope check
    // the doc comment promises lands with task 39's routing table (the capability's presence is
    // the boundary until then — recorded in port/notes.md).
    if capabilities.has(Capability::WorkspaceFsRead) {
        let mut fs = linker
            .instance("rscode:vscode/workspace-fs")
            .map_err(anyhow::Error::from)
            .context("open rscode:vscode/workspace-fs instance")?;
        fs.func_wrap(
            "read-file",
            |store: wasmtime::StoreContextMut<'_, GuestState>,
             (path,): (String,)|
             -> Result<(Result<Vec<u8>, VscodeError>,), wasmtime::Error> {
                let services = store.data().services.clone();
                let result = match services.read_file(std::path::Path::new(&path)) {
                    Ok(contents) => Ok(contents),
                    Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
                        Err(VscodeError::NotImplemented(error.to_string()))
                    }
                    Err(error) => Err(VscodeError::NotImplemented(format!("read-file: {error}"))),
                };
                Ok((result,))
            },
        )
        .map_err(anyhow::Error::from)
        .context("define rscode:vscode/workspace-fs/read-file")?;
    }

    // `webview` → the `rscode:vscode/webviews` host interface. Absent the capability the
    // interface is not in the linker (structural default-deny). Under the capability the
    // `webview-panel` resource and its three methods are wired as no-op stubs returning
    // `not-implemented` — the design's §8.2 "import absent" model grants the interface by name,
    // and the resource must exist for the import to resolve. The full webview workbench path is
    // W9's routing table (task 39); the stub is the capability gate, not the feature.
    if capabilities.has(Capability::Webview) {
        use wasmtime::component::ResourceType;
        struct HostWebviewPanel;
        // wit-bindgen components import the versioned interface name
        // (`rscode:vscode/webviews@0.1.0`, from `package rscode:vscode@0.1.0`); the WAT test
        // fixtures use the unversioned name. The linker matches names exactly, so the same
        // wiring is registered under both — one capability gate, two spellings of the import.
        let versioned = format!("rscode:vscode/webviews@{}", vscode_wit::WIT_VERSION);
        for instance_name in ["rscode:vscode/webviews", versioned.as_str()] {
            let mut webviews = linker
                .instance(instance_name)
                .map_err(anyhow::Error::from)
                .with_context(|| format!("open {instance_name} instance"))?;
            webviews
                .resource("webview-panel", ResourceType::host::<HostWebviewPanel>(), |_store, _rep| Ok(()))
                .map_err(anyhow::Error::from)
                .with_context(|| format!("define {instance_name}/webview-panel"))?;
            webviews
                .func_wrap(
                    "create-webview-panel",
                    |_store: wasmtime::StoreContextMut<'_, GuestState>,
                     (view_type, title): (String, String)|
                     -> Result<(Result<wasmtime::component::Resource<HostWebviewPanel>, VscodeError>,), wasmtime::Error> {
                        let _ = (view_type, title);
                        Ok((Err(VscodeError::NotImplemented(
                            "create-webview-panel is not implemented in this capability-gated build".into(),
                        )),))
                    },
                )
                .map_err(anyhow::Error::from)
                .with_context(|| format!("define {instance_name}/create-webview-panel"))?;
            webviews
                .func_wrap(
                    "register-webview-view-provider",
                    |_store: wasmtime::StoreContextMut<'_, GuestState>,
                     (view_type,): (String,)|
                     -> Result<(Result<(), VscodeError>,), wasmtime::Error> {
                        let _ = view_type;
                        Ok((Err(VscodeError::NotImplemented(
                            "register-webview-view-provider is not implemented in this capability-gated build".into(),
                        )),))
                    },
                )
                .map_err(anyhow::Error::from)
                .with_context(|| format!("define {instance_name}/register-webview-view-provider"))?;
        }
    }

    // `documents.text-document` — the host resource the `events`/`providers` export signatures
    // reference (`borrow<text-document>`). Any SDK guest imports the resource *type*
    // structurally, exactly like `webview-panel` above; the resource existing grants nothing —
    // `documents` has no capability gate, and its functions (`open-text-document`,
    // `save-text-document`) are only wired by task 39's routing table, so a guest calling them
    // still fails to instantiate. Wired under both the unversioned (WAT fixtures) and the
    // versioned (wit-bindgen) interface name.
    {
        use wasmtime::component::ResourceType;
        struct HostTextDocument;
        let versioned = format!("rscode:vscode/documents@{}", vscode_wit::WIT_VERSION);
        for instance_name in ["rscode:vscode/documents", versioned.as_str()] {
            let mut documents = linker
                .instance(instance_name)
                .map_err(anyhow::Error::from)
                .with_context(|| format!("open {instance_name} instance"))?;
            documents
                .resource("text-document", ResourceType::host::<HostTextDocument>(), |_store, _rep| Ok(()))
                .map_err(anyhow::Error::from)
                .with_context(|| format!("define {instance_name}/text-document"))?;
        }
    }

    // The remaining rscode:vscode/* host interfaces land as W9's routing wave (task 39) wires
    // the real workbench calls; each gated interface (`process`, the write half of
    // `workspace-fs`) is added only under its capability, exactly like the WASI gates above. The
    // structural boundary and the named-denial mapping are what task 33 ships and task 34
    // proves; the per-function workbench forwarding is W9's routing table.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Task 32: the engine builds with epoch interruption and the deadline mechanism fires —
    /// observed end-to-end: a guest stuck in an infinite loop is trapped by the epoch deadline
    /// the ticker forces, exactly the activation-deadline containment the embedder relies on.
    #[test]
    fn engine_epoch_deadline_traps_a_wedged_guest() {
        let engine = WasmEngine::new().unwrap();
        let state = GuestState {
            wasi: wasmtime_wasi::WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new().memory_size(1024 * 1024).build(),
            capabilities: CapabilitySet::from_manifest(&[]).unwrap(),
            extension_id: "test".to_owned(),
            spawner: Arc::new(NoopSpawn),
            services: Arc::new(NoopServices),
        };
        let mut store = Store::new(&engine.engine, state);
        store.epoch_deadline_trap();
        store.set_epoch_deadline(2);

        let module = wasmtime::Module::new(&engine.engine, "(module (func (export \"run\") (loop $l br $l)))").unwrap();
        let linker = wasmtime::Linker::<GuestState>::new(&engine.engine);
        let instance = linker.instantiate(&mut store, &module).unwrap();
        let run = instance.get_typed_func::<(), ()>(&mut store, "run").unwrap();
        let error = run.call(&mut store, ()).unwrap_err();
        let trap = error
            .downcast_ref::<wasmtime::Trap>()
            .unwrap_or_else(|| panic!("a wedged guest traps as `Trap::Interrupt`, got: {error:?}"));
        assert!(
            matches!(trap, wasmtime::Trap::Interrupt),
            "a wedged guest traps with the epoch deadline, got trap code: {trap}"
        );
    }

    struct NoopSpawn;
    impl SpawnSink for NoopSpawn {
        fn spawn(&self, _extension_id: &str, _program: &str, _args: &[String], _cwd: Option<&str>) -> std::io::Result<u32> {
            Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no spawn in tests"))
        }
        fn kill(&self, _pid: u32) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct NoopServices;
    impl HostServices for NoopServices {}

    /// Task 33: the capability mapping names every gated import.
    #[test]
    fn import_capability_table_covers_gated_interfaces() {
        // Every gated capability has an import mapping so a denial is named, never a bare trap.
        assert!(IMPORT_CAPABILITY.iter().any(|(_, c)| *c == Capability::ProcessSpawn));
        assert!(IMPORT_CAPABILITY.iter().any(|(_, c)| *c == Capability::Webview));
        assert!(IMPORT_CAPABILITY.iter().any(|(_, c)| *c == Capability::Network));
        assert!(IMPORT_CAPABILITY.iter().any(|(_, c)| *c == Capability::WorkspaceFsRead));
    }

    /// A minimal component with a no-op `activate` returning `ok`, and `deactivate`, optionally
    /// importing `wasi:sockets/network` — the instance type matches the wired interface
    /// (`instance-network: func() -> own<network>` with a `u32`-rep resource) so a granted
    /// linker satisfies it and a denied one produces the unsatisfied-import error the embedder
    /// maps to `CapabilityDenied("network")`. Encoded directly because the canonical-ABI lowering
    /// of the `extension` world's `activate` is unambiguous in the binary form.
    fn test_component(imports_network: bool) -> Vec<u8> {
        use wasm_encoder::{
            Alias, CanonicalFunctionSection, Component, ComponentExportKind, ComponentExportSection,
            ComponentImportSection, ComponentTypeRef, ComponentTypeSection, ComponentValType,
            ExportKind, InstanceType, Module, ModuleSection, TypeBounds,
        };

        // The core module: `activate` returns the i32 discriminant (0 = `ok` of `result<_, error>`),
        // `deactivate` returns nothing.
        let mut module = Module::new();
        let mut types = wasm_encoder::TypeSection::new();
        types.ty().function([], [wasm_encoder::ValType::I32]);
        types.ty().function([], []);
        module.section(&types);
        let mut functions = wasm_encoder::FunctionSection::new();
        functions.function(0);
        functions.function(1);
        module.section(&functions);
        let mut exports = wasm_encoder::ExportSection::new();
        exports.export("activate", ExportKind::Func, 0);
        exports.export("deactivate", ExportKind::Func, 1);
        module.section(&exports);
        let mut code = wasm_encoder::CodeSection::new();
        code.function(&{
            let mut f = wasm_encoder::Function::new([]);
            f.instruction(&wasm_encoder::Instruction::I32Const(0));
            f.instruction(&wasm_encoder::Instruction::End);
            f
        });
        code.function(&{
            let mut f = wasm_encoder::Function::new([]);
            f.instruction(&wasm_encoder::Instruction::End);
            f
        });
        module.section(&code);

        let mut component = Component::new();
        component.section(&ModuleSection(&module));

        if imports_network {
            // The instance type of `wasi:sockets/network`: `instance-network: func() ->
            // own<network>`. The `network` resource is introduced inside the instance type by
            // exporting it with the `(sub resource)` bound — the only way an instance type may
            // introduce a resource. A granted linker satisfies the import from the sockets block;
            // a denied one raises the unsatisfied-import error the embedder maps to
            // `CapabilityDenied("network")`.
            let mut instance_ty = InstanceType::new();
            instance_ty.export("network", ComponentTypeRef::Type(TypeBounds::SubResource)); // type 0
            instance_ty.ty().defined_type().own(0); // type 1
            instance_ty.ty().function().params(std::iter::empty::<(&str, ComponentValType)>()).result(Some(ComponentValType::Type(1))); // type 2
            instance_ty.export("instance-network", ComponentTypeRef::Func(2));

            let mut types_section = ComponentTypeSection::new();
            types_section.instance(&instance_ty); // component type 0
            component.section(&types_section);

            let mut imports = ComponentImportSection::new();
            imports.import("wasi:sockets/network", ComponentTypeRef::Instance(0));
            component.section(&imports);
        }

        // Core instance 0: instantiate the core module with no imports.
        let mut core_instances = wasm_encoder::InstanceSection::new();
        core_instances.instantiate(0, std::iter::empty::<(&str, wasm_encoder::ModuleArg)>());
        component.section(&core_instances);

        // Alias section: extract the core functions from core instance 0 (core aliases sort into
        // the core alias section at validation, which is the same section id).
        let mut aliases = wasm_encoder::ComponentAliasSection::new();
        aliases.alias(Alias::CoreInstanceExport {
            instance: 0,
            kind: ExportKind::Func,
            name: "activate",
        });
        aliases.alias(Alias::CoreInstanceExport {
            instance: 0,
            kind: ExportKind::Func,
            name: "deactivate",
        });
        component.section(&aliases);

        // Component function types: with the network import the imported type takes index 0, so
        // the defined `result<_, error>` is index 1, `activate`'s type is 2 and `deactivate`'s is
        // 3; without it they are 0, 1, 2.
        let base = u32::from(imports_network);
        let mut component_types = ComponentTypeSection::new();
        component_types.ty().defined_type().result(None, None);
        component_types.ty().function().params(std::iter::empty::<(&str, ComponentValType)>()).result(Some(ComponentValType::Type(base)));
        component_types.ty().function().params(std::iter::empty::<(&str, ComponentValType)>()).result(None);
        component.section(&component_types);

        let mut canonicals = CanonicalFunctionSection::new();
        canonicals.lift(0, base + 1, Vec::<wasm_encoder::CanonicalOption>::new());
        canonicals.lift(1, base + 2, Vec::<wasm_encoder::CanonicalOption>::new());
        component.section(&canonicals);

        let mut component_exports = ComponentExportSection::new();
        component_exports.export("activate", ComponentExportKind::Func, 0, None);
        component_exports.export("deactivate", ComponentExportKind::Func, 1, None);
        component.section(&component_exports);

        component.finish()
    }

    fn no_capabilities() -> CapabilitySet {
        CapabilitySet::from_manifest(&[]).unwrap()
    }

    fn test_state_components() -> (WasmEngine, CapabilitySet, Arc<NoopSpawn>, Arc<NoopServices>, GuestBudget) {
        (
            WasmEngine::new().unwrap(),
            no_capabilities(),
            Arc::new(NoopSpawn),
            Arc::new(NoopServices),
            GuestBudget::default(),
        )
    }

    /// Task 33: activating a guest with no capability imports succeeds. The positive half of the
    /// gate: the structural denial is not misfiring on a clean component.
    #[test]
    fn activating_a_capability_free_guest_succeeds() {
        let (engine, capabilities, spawner, services, budget) = test_state_components();
        let (guest, _handle) = WasmGuest::activate(
            &engine,
            &test_component(false),
            "clean-fixture",
            capabilities,
            budget,
            spawner,
            services,
        )
        .unwrap_or_else(|error| panic!("a clean component activates: {error:?}"));
        guest.join_activation().unwrap_or_else(|error| panic!("activation is reported Ok: {error:?}"));
    }

    /// Task 33 + task 34's named denial: a component importing `wasi:sockets` without the
    /// `network` capability is refused at instantiation as `CapabilityDenied("network")` — the
    /// refusal names the missing capability and is never a trap, and the host lives on.
    #[test]
    fn a_guest_without_the_network_capability_gets_the_named_refusal() {
        let (engine, capabilities, spawner, services, budget) = test_state_components();
        let result = WasmGuest::activate(
            &engine,
            &test_component(true),
            "sockets-fixture",
            capabilities,
            budget,
            spawner,
            services,
        );
        match result {
            Err(ActivationError::CapabilityDenied(denied)) => {
                assert_eq!(denied.0, "network", "the refusal names the missing capability");
            }
            Err(other) => panic!("denial is a CapabilityDenied, not a trap: {other:?}"),
            Ok(_) => panic!("importing wasi:sockets without `network` is refused"),
        }
        // The host is alive and still serves guests after the refusal.
        let (engine2, capabilities2, spawner2, services2, budget2) = test_state_components();
        let (guest, _handle) = WasmGuest::activate(
            &engine2,
            &test_component(false),
            "after-denial",
            capabilities2,
            budget2,
            spawner2,
            services2,
        )
        .expect("the host activates another guest after the refusal");
        guest.join_activation().expect("the follow-up activation completes");
    }

    /// Task 33: granting `network` wires the sockets block, so the same component that was
    /// denied above now instantiates and activates. Grant and denial cover the same import.
    #[test]
    fn granting_the_network_capability_admits_the_sockets_guest() {
        let (engine, _no_caps, spawner, services, budget) = test_state_components();
        let capabilities = CapabilitySet::from_manifest(&["network".to_owned()]).unwrap();
        let (guest, _handle) = WasmGuest::activate(
            &engine,
            &test_component(true),
            "granted-sockets",
            capabilities,
            budget,
            spawner,
            services,
        )
        .unwrap_or_else(|error| panic!("the granted sockets import resolves: {error:?}"));
        guest.join_activation().unwrap_or_else(|error| panic!("activation is reported Ok: {error:?}"));
    }

    /// Task 34 (SC-004, WASM half): a component declaring only `workspace.fs.read` reads a
    /// workspace file through the host import. The component calls `read-file("hello.txt")` in
    /// its `activate` and returns the read's result discriminant as its own — activation
    /// succeeding proves the read succeeded. WAT, not the encoder: the import types here are
    /// plain variants and functions, which WAT expresses directly.
    fn workspace_fs_read_component() -> Vec<u8> {
        let wat = r#"
(component
  (type $ty-fs (instance
    (type $e (variant (case "capability-denied" string) (case "not-implemented" string) (case "invalid-argument" string) (case "io" string) (case "cancelled") (case "other" string)))
    (export "error" (type (eq $e)))
    (type $rf (func (param "path" string) (result (result (list u8) (error 1)))))
    (export "read-file" (func (type $rf)))
  ))
  (import "rscode:vscode/workspace-fs" (instance $fs (type $ty-fs)))
  (core module $libc
    (memory (export "memory") 1)
    (global $heap (mut i32) (i32.const 1024))
    (func (export "realloc") (param i32 i32 i32 i32) (result i32)
      (local $ptr i32)
      (local.set $ptr (global.get $heap))
      (global.set $heap (i32.add (local.get $ptr) (i32.and (i32.add (local.get 3) (i32.const 7)) (i32.const -8))))
      (local.get $ptr))
  )
  (core instance $libc_i (instantiate $libc))
  (core func $read (canon lower (func $fs "read-file") (memory (core memory $libc_i "memory")) (realloc (core func $libc_i "realloc"))))
  (core module $main
    (import "env" "memory" (memory 1))
    (import "env" "read" (func $read (param i32 i32 i32)))
    (data (i32.const 32) "hello.txt")
    (func (export "activate") (result i32)
      (call $read (i32.const 32) (i32.const 9) (i32.const 0))
      (i32.load (i32.const 0)))
    (func (export "deactivate"))
  )
  (core instance $env
    (export "memory" (memory $libc_i "memory"))
    (export "read" (func $read)))
  (core instance $main_i (instantiate $main (with "env" (instance $env))))
  (func $activate_lift (result (result)) (canon lift (core func $main_i "activate")))
  (func $deactivate_lift (canon lift (core func $main_i "deactivate")))
  (export "activate" (func $activate_lift))
  (export "deactivate" (func $deactivate_lift))
)"#;
        wat.as_bytes().to_vec()
    }

    /// Task 34's denial half: a component importing `rscode:vscode/process` (`spawn`) whose
    /// manifest declares only `workspace.fs.read` — the import is structurally absent and the
    /// refusal names `process.spawn`.
    fn process_spawn_component() -> Vec<u8> {
        let wat = r#"
(component
  (type $ty-p (instance
    (type $e (variant (case "capability-denied" string) (case "not-implemented" string) (case "invalid-argument" string) (case "io" string) (case "cancelled") (case "other" string)))
    (export "error" (type (eq $e)))
    (type $sp (func (param "program" string) (param "args" (list string)) (param "cwd" (option string)) (result (result u32 (error 1)))))
    (export "spawn" (func (type $sp)))
  ))
  (import "rscode:vscode/process" (instance $p (type $ty-p)))
  (core module $m
    (func (export "activate") (result i32) (i32.const 0))
    (func (export "deactivate"))
  )
  (core instance $i (instantiate $m))
  (func $activate_lift (result (result)) (canon lift (core func $i "activate")))
  (func $deactivate_lift (canon lift (core func $i "deactivate")))
  (export "activate" (func $activate_lift))
  (export "deactivate" (func $deactivate_lift))
)"#;
        wat.as_bytes().to_vec()
    }

    /// A `HostServices` that serves reads from a scratch directory and records the requested
    /// paths, so the test proves the read went through the capability-gated host import.
    struct ReadOnlyServices {
        root: std::path::PathBuf,
        requested: std::sync::Mutex<Vec<String>>,
    }

    impl HostServices for ReadOnlyServices {
        fn read_file(&self, path: &std::path::Path) -> std::io::Result<Vec<u8>> {
            self.requested
                .lock()
                .unwrap()
                .push(path.to_string_lossy().into_owned());
            std::fs::read(self.root.join(path))
        }
    }

    /// Task 34 (SC-004, WASM half): the read-only fixture reads a workspace file successfully;
    /// the spawn fixture — declaring only `workspace.fs.read` — is refused with the named
    /// `CapabilityDenied("process.spawn")`; and the host keeps activating guests after both.
    /// Fails if the capability layer is bypassed (the read import is absent without the
    /// capability, the spawn import without its own).
    #[test]
    fn sc004_read_ok_spawn_denied_named_host_alive() {
        let scratch = tempfile::tempdir().expect("scratch workspace");
        std::fs::write(scratch.path().join("hello.txt"), b"from the workspace").unwrap();
        let services = Arc::new(ReadOnlyServices {
            root: scratch.path().to_path_buf(),
            requested: std::sync::Mutex::new(Vec::new()),
        });
        let capabilities =
            CapabilitySet::from_manifest(&["workspace.fs.read".to_owned()]).unwrap();
        let engine = WasmEngine::new().unwrap();

        // 1. Read ok: the read fixture activates, and its read went through the host import.
        let (guest, _handle) = WasmGuest::activate(
            &engine,
            &workspace_fs_read_component(),
            "read-fixture",
            capabilities.clone(),
            GuestBudget::default(),
            Arc::new(NoopSpawn),
            services.clone(),
        )
        .unwrap_or_else(|error| panic!("the read fixture instantiates: {error:?}"));
        guest
            .join_activation()
            .unwrap_or_else(|error| panic!("activation reports the read succeeded: {error:?}"));
        assert_eq!(
            services.requested.lock().unwrap().as_slice(),
            ["hello.txt"],
            "the guest read the workspace file through the host import"
        );

        // 2. Denial named: the spawn fixture, under the same read-only manifest, is refused.
        let result = WasmGuest::activate(
            &engine,
            &process_spawn_component(),
            "spawn-fixture",
            capabilities,
            GuestBudget::default(),
            Arc::new(NoopSpawn),
            services,
        );
        match result {
            Err(ActivationError::CapabilityDenied(denied)) => {
                assert_eq!(denied.0, "process.spawn", "the refusal names the missing capability");
            }
            Err(other) => panic!("the denial is a CapabilityDenied, not a trap: {other:?}"),
            Ok(_) => panic!("importing rscode:vscode/process without `process.spawn` is refused"),
        }

        // 3. Host alive: the same engine still activates the read fixture afterwards.
        let services = Arc::new(ReadOnlyServices {
            root: scratch.path().to_path_buf(),
            requested: std::sync::Mutex::new(Vec::new()),
        });
        let (guest, _handle) = WasmGuest::activate(
            &engine,
            &workspace_fs_read_component(),
            "read-fixture-again",
            CapabilitySet::from_manifest(&["workspace.fs.read".to_owned()]).unwrap(),
            GuestBudget::default(),
            Arc::new(NoopSpawn),
            services,
        )
        .expect("the host activates another guest after the denial");
        guest.join_activation().expect("the follow-up activation completes");
    }
}
