//! `rscode-exthost`: the Rust extension-host process (design §3.2). Connects to the parent over the socket it
//! names in `VSCODE_EXTHOST_IPC_HOOK`, runs the §4.2 handshake, and serves the session until Terminate or EOF.
//! The ExtHost core hangs off `Session`'s Running transition as W4 lands.

use exthost_rt::guest;
use exthost_rt::io::Io;
use exthost_rt::session::{HOST_VERSION, Session};

fn main() {
    // The parent's spawn-time build-id gate (exthost::RUST_HOST_BUILD_ID, FR-025) asks before spawning, as
    // `bun --version` serves the Bun gate.
    if std::env::args().nth(1).as_deref() == Some("--build-id") {
        println!("{HOST_VERSION}");
        return;
    }
    // The reaper sidecar's hidden entry (design §10.2): re-exec'd as `--reaper <host-pid> <host-pgid>`,
    // it watches the host and SIGKILLs the process group when the host dies by any means.
    #[cfg(target_os = "macos")]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(String::as_str) == Some(exthost_rt::reaper::REAPER_FLAG) {
            let host_pid = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(0);
            let host_pgid = args.get(3).and_then(|a| a.parse().ok()).unwrap_or(0);
            std::process::exit(exthost_rt::reaper::run_reaper(host_pid, host_pgid));
        }
    }
    let code = match run() {
        Ok(code) => code,
        Err(error) => {
            // The parent's Window log already names a failed spawn; stderr reaches the same log through it.
            eprintln!("rscode-exthost: {error:#}");
            1
        }
    };
    std::process::exit(code);
}

fn run() -> anyhow::Result<i32> {
    let (io, inbound) = Io::connect()?;
    let mut session = Session::new(io, HOST_VERSION);
    // The task-11b spike engine, eagerly: its boot cost belongs inside the NFR-003 startup measurement.
    if let Some(engine) = guest::engine() {
        session.set_guest(engine);
    }
    // Task 28's tree reaping (design §10.2, macOS): make the host its own process-group leader so every
    // attributed spawn lands in that group, then arm the reaper sidecar that SIGKILLs the group if the
    // host dies by any means. Failure to arm is logged, not fatal — a wedged reaper must not block the
    // handshake, and graceful group kill still runs below.
    #[cfg(target_os = "macos")]
    {
        // Become the leader of a process group named by this pid, so attributed spawns can be placed in
        // it with `posix_spawnattr_setpgroup` and one `kill(-pgid, _)` reaches the whole tree. Ignored on
        // failure (already a leader) — `host_group()` still names the group to reap.
        // SAFETY: setpgid(0, 0) makes the caller a group leader; no pointers, no aliased memory.
        unsafe { libc::setpgid(0, 0) };
        let pgid = exthost_rt::reaper::host_group();
        if let Err(error) = exthost_rt::reaper::spawn(pgid, pgid) {
            eprintln!("rscode-exthost: reaper sidecar failed to start ({error}); extension trees are reaped only on graceful exit");
        }
    }
    let outcome = session.run(&inbound)?;
    // Graceful exit (design §10.2's "the host kills the group"): SIGTERM the host's process group so
    // attributed children and their grandchildren exit with the host. The host is the group leader, so
    // `kill(-pgid, SIGTERM)` would take the host down with the group before it can exit with the
    // session's code — ignore SIGTERM in the host for the duration of the group kill. The disposition
    // changes only on this exit path, so a wedged host stays killable by the parent's grace SIGTERM.
    #[cfg(target_os = "macos")]
    {
        // SAFETY: signal(2) changes the calling process's own disposition; SIG_IGN and the signal number
        // are constants by value, no pointers, no aliased memory.
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
        let pgid = exthost_rt::reaper::host_group();
        exthost_rt::reaper::kill_group(pgid);
    }
    // Leak the session instead of dropping it: llrt_core's `Vm` declares `runtime` before `ctx`, so its
    // drop frees the QuickJS runtime while facade emitter closures still live in the context, tripping
    // `JS_FreeRuntime`'s `list_empty(&rt->gc_obj_list)` assertion (the cycle rquickjs-core's
    // `constructor_new_prototype_no_leak` documents). `main` calls `std::process::exit` right after, so
    // the OS reclaims everything; nothing in `Session`'s drop has an observable effect worth keeping.
    std::mem::forget(session);
    Ok(outcome.exit_code())
}
