//! The host-side attributed-spawn registry (design §10.2, FR-021, task 21): the process-wide table
//! of live extension-spawned child processes, keyed by pid and attributed to the owning extension
//! id. `exthost_qjs`'s spawn sink reports every guest `child_process.spawn` and every child `exit`
//! here; this module is what W7 consumes — task 27 (kill-tree-on-deactivate), task 28 (the macOS
//! process-group reaper sidecar), and task 29 (crash reaping) all read and act through this table,
//! so the API below is their contract:
//!
//! - [`SpawnRegistry::children_of`] — every live child attributed to an extension. Task 27's
//!   deactivate path iterates this to kill the extension's children.
//! - [`SpawnRegistry::kill_tree_for_extension`] — the kill hook. Task 21 implements the honest
//!   best-effort tier: SIGTERM each registered direct child, then drop the entries (the processes
//!   are dead-or-dying; a stale entry is worse than a lost one). **Task 28 replaces the signaling
//!   with the process-group reaper** (`posix_spawnattr_setpgroup` per host plus the re-exec'd
//!   `rscode-exthost-reaper` sidecar) which reaps whole trees authoritatively, including
//!   grandchildren the table cannot see; this hook's bookkeeping contract (entries removed, count
//!   returned) stays.
//! - [`SpawnRegistry::all`] / [`SpawnRegistry::dump`] — the debug dump, for the session log and
//!   task 29's crash-reaping reconciliation.
//!
//! The registry is process-global ([`global`]) because the engine-side sink slot is process-wide by
//! construction (one Vm serves every extension of the process, §5.2, and llrt's `with_global`
//! attachments can carry no per-engine state) — one host process owns one registry, installed as the
//! sink when the engine is created.
//!
//! Attribution caveat (recorded in `port/notes.md`): the child_process shim attributes a spawn to
//! the extension stamped as *currently activating* (`__rscodeCurrentExtension`). A spawn made after
//! another extension activated is attributed to the most recently activated one. W7's kill paths
//! must treat the table as best-effort attribution, not a security boundary — which is exactly why
//! task 28's reaper works by process group, not by this table.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use exthost_qjs::spawn::{self, SpawnSink};

/// One live extension-spawned child process.
#[derive(Clone)]
pub struct SpawnedChild {
    /// The child's process id, as reported by llrt's `ChildProcess.pid` at spawn time.
    pub pid: u32,
    /// The extension stamped as current when the spawn happened (the shim's attribution; see the
    /// module docs' caveat). `"unknown"` when no extension had activated yet.
    pub extension_id: String,
    /// The executable the guest passed to `spawn`, for diagnostics.
    pub command: String,
    /// When the registry recorded the spawn (monotonic, for age computations in the reaper).
    pub spawned_at: Instant,
}

impl fmt::Debug for SpawnedChild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpawnedChild")
            .field("pid", &self.pid)
            .field("extension_id", &self.extension_id)
            .field("command", &self.command)
            .field("age", &self.spawned_at.elapsed())
            .finish()
    }
}

/// The process-wide table of live extension children. Cheap to clone (Arc inside); all methods
/// take the internal lock briefly and never block on the child processes themselves.
pub struct SpawnRegistry {
    children: Mutex<BTreeMap<u32, SpawnedChild>>,
}

impl SpawnRegistry {
    fn new() -> Self {
        SpawnRegistry {
            children: Mutex::new(BTreeMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<u32, SpawnedChild>> {
        // Poisoning means a previous Vm callback panicked mid-update; the table is still structurally
        // sound (BTreeMap updates here are single assignments/removals), so recover the guard rather
        // than wedge the spawn path.
        self.children.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every live child attributed to `extension_id`, pid-ordered. Task 27's contract.
    pub fn children_of(&self, extension_id: &str) -> Vec<SpawnedChild> {
        self.lock()
            .values()
            .filter(|c| c.extension_id == extension_id)
            .cloned()
            .collect()
    }

    /// Every live child in the table, pid-ordered — the debug dump's data. Task 29's crash reaper
    /// reconciles this against the process table on host restart.
    pub fn all(&self) -> Vec<SpawnedChild> {
        self.lock().values().cloned().collect()
    }

    /// The debug dump as a log line per child (`<none>` when empty), for session diagnostics.
    pub fn dump(&self) -> String {
        let all = self.all();
        if all.is_empty() {
            return "<none>".to_string();
        }
        all.iter()
            .map(|c| {
                format!(
                    "pid={} extension={} command={} age={:?}",
                    c.pid,
                    c.extension_id,
                    c.command,
                    c.spawned_at.elapsed()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The kill-tree hook (task 27's call site): best-effort SIGTERM of every child attributed to
    /// `extension_id`, then removal of those entries. Returns how many processes were signaled.
    ///
    /// Task 21 tier: direct children only, TERM with no KILL escalation and no grandchildren —
    /// task 28's process-group reaper replaces the signaling and reaps trees authoritatively.
    /// Entries are removed eagerly: after a successful TERM the process is dead-or-dying, and a
    /// late `exit` event unregisters idempotently.
    pub fn kill_tree_for_extension(&self, extension_id: &str) -> usize {
        self.kill_tree_with(extension_id, terminate)
    }

    /// The kill-tree body with the signaling operation injected, so a test can exercise the
    /// bookkeeping without ever sending a signal to a pid it cannot guarantee is unused.
    fn kill_tree_with(&self, extension_id: &str, terminate: impl Fn(u32) -> bool) -> usize {
        let children = self.children_of(extension_id);
        let mut signaled = 0;
        for child in &children {
            if terminate(child.pid) {
                signaled += 1;
            }
        }
        let mut table = self.lock();
        for child in children {
            table.remove(&child.pid);
        }
        signaled
    }
}

impl SpawnSink for SpawnRegistry {
    fn spawned(&self, pid: u32, extension_id: &str, command: &str) {
        self.lock().insert(
            pid,
            SpawnedChild {
                pid,
                extension_id: extension_id.to_string(),
                command: command.to_string(),
                spawned_at: Instant::now(),
            },
        );
    }

    fn exited(&self, pid: u32) {
        self.lock().remove(&pid);
    }
}

/// Best-effort SIGTERM of one process. Returns false when the process is already gone (ESRCH) or
/// the signal failed. Unix tier only; design §10.2's Windows job object is W7's task.
#[cfg(unix)]
fn terminate(pid: u32) -> bool {
    // SAFETY: kill(2) takes the pid and signal by value — no pointers, no buffers, no memory of
    // the caller is accessed. Sending SIGTERM cannot invalidate any Rust memory-safety invariant;
    // the only hazards are semantic (wrong pid), which the registry's bookkeeping guards.
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    rc == 0
}

/// The non-unix placeholder for the task-21 tier: no signal mechanism exists here until W7 lands
/// the platform reapers, so nothing is signaled and callers see 0. Documented rather than silent:
/// `kill_tree_for_extension` still clears the entries so the table never leaks.
#[cfg(not(unix))]
fn terminate(_pid: u32) -> bool {
    false
}

/// The process-global registry (see the module docs for why the table is process-wide). The first
/// call installs it as `exthost_qjs`'s spawn sink; `QjsEngine::new` calls this at engine creation,
/// and tests call it directly to observe attribution.
pub fn global() -> Arc<SpawnRegistry> {
    static REGISTRY: OnceLock<Arc<SpawnRegistry>> = OnceLock::new();
    REGISTRY
        .get_or_init(|| {
            let registry = Arc::new(SpawnRegistry::new());
            spawn::set_spawn_sink(registry.clone());
            registry
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_list_exit_round_trip() {
        let registry = SpawnRegistry::new();
        registry.spawned(4242, "acme.widget", "/bin/cat");
        registry.spawned(4343, "acme.widget", "/bin/sh");
        registry.spawned(4545, "other.ext", "/bin/ls");

        let acme = registry.children_of("acme.widget");
        assert_eq!(acme.len(), 2);
        assert_eq!(acme[0].pid, 4242);
        assert_eq!(acme[0].command, "/bin/cat");
        assert_eq!(acme[1].pid, 4343);
        assert_eq!(registry.children_of("other.ext").len(), 1);
        assert_eq!(registry.all().len(), 3);

        registry.exited(4242);
        assert_eq!(registry.children_of("acme.widget").len(), 1);
        // Unregister is idempotent (the shim's exit path tolerates spawn failures and kills).
        registry.exited(4242);
        assert_eq!(registry.all().len(), 2);
    }

    #[test]
    fn dump_lists_children() {
        let registry = SpawnRegistry::new();
        assert_eq!(registry.dump(), "<none>");
        registry.spawned(4242, "acme.widget", "/bin/cat");
        let dump = registry.dump();
        assert!(dump.contains("pid=4242"));
        assert!(dump.contains("extension=acme.widget"));
        assert!(dump.contains("command=/bin/cat"));
    }

    #[test]
    fn kill_tree_clears_only_that_extension() {
        let registry = SpawnRegistry::new();
        // Inject the signaling operation: a test must never send SIGTERM to a pid it cannot prove is
        // unused (pid 4,000,000 is below Linux's `pid_max`, so it could name a real process).
        registry.spawned(4_000_000, "acme.widget", "/bin/cat");
        registry.spawned(4545, "other.ext", "/bin/ls");

        let signalled: std::cell::RefCell<Vec<u32>> = std::cell::RefCell::new(Vec::new());
        let signaled = registry.kill_tree_with("acme.widget", |pid| {
            signalled.borrow_mut().push(pid);
            true
        });
        assert_eq!(signalled.borrow().as_slice(), [4_000_000], "only the target extension's child is signaled");
        assert_eq!(signaled, 1);
        assert!(registry.children_of("acme.widget").is_empty());
        assert_eq!(registry.children_of("other.ext").len(), 1);
    }

    #[test]
    fn global_is_a_singleton() {
        let first = global();
        let second = global();
        assert!(std::sync::Arc::ptr_eq(&first, &second));
        // Reports through the trait land in the same table either handle reads.
        first.spawned(4_000_001, "acme.widget", "/bin/cat");
        assert!(
            second
                .children_of("acme.widget")
                .iter()
                .any(|c| c.pid == 4_000_001)
        );
        second.exited(4_000_001);
    }

    /// Task 21's acceptance chain end to end (design §10.2, FR-021): a fixture extension's
    /// `child_process.spawn` lands in the process-global registry under its extension id, and the
    /// child's exit removes it. Requires an engine build (default features carry llrt).
    #[cfg(feature = "engine-llrt")]
    #[test]
    fn extension_spawn_flows_through_the_global_registry() {
        let registry = global();
        let mut engine = exthost_qjs::Engine::new("0.0.0-test");
        let dir = std::env::temp_dir().join(format!("spawn-registry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("entry.js"),
            r#"
const { spawn } = require('child_process');
const child = spawn('cat');
globalThis.__killSpawned = function () { child.kill(); };
child.on('exit', function () { globalThis.__spawnExitSeen = true; });
exports.activate = function () {};
"#,
        )
        .unwrap();

        engine
            .activate_module("acme.spawner", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[])
            .unwrap();

        // The child is registered synchronously at spawn, attributed to the activating extension.
        let children = registry.children_of("acme.spawner");
        assert_eq!(children.len(), 1, "registry: {}", registry.dump());
        assert_eq!(children[0].command, "cat");
        let pid = children[0].pid;

        // Kill it; the exit event unregisters once the runtime is driven.
        engine.eval("globalThis.__killSpawned()").unwrap();
        let mut last_error = None;
        for _ in 0..100 {
            match engine.eval("if (!globalThis.__spawnExitSeen) throw new Error('exit not yet')") {
                Ok(()) => {
                    last_error = None;
                    break;
                }
                Err(error) => {
                    last_error = Some(error);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
        assert!(last_error.is_none(), "exit never fired: {last_error:?}");
        assert!(
            registry.children_of("acme.spawner").is_empty(),
            "pid {pid} still registered: {}",
            registry.dump()
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
