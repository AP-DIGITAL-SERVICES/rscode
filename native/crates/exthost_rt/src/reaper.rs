//! The task-28 process-group reaper (design §10.2): extension-spawned trees die with the host, even
//! when the host is SIGKILLed.
//!
//! Every attributed spawn is placed in the host's own process group at spawn ([`group_spawn_attrs`]
//! via `posix_spawnattr_setpgroup`), so the whole tree answers one signal sent to the group. On a
//! graceful exit the host signals the group with SIGTERM ([`kill_group`]) and the registry's
//! `kill_tree_for_extension` bookkeeping still names what was reaped.
//!
//! SIGKILL of the host leaves no host code running, so the group needs a watcher that survives the
//! host's death: a **reaper sidecar**. At startup the host re-execs itself ([`spawn`]) as
//! `rscode-exthost --reaper <host-pid> <host-pgid>` through a double fork plus `setsid` — the sidecar
//! is a session leader in its own group, untargeted by the host's group signal and not a child of the
//! host, so it is reaped by launchd when it exits rather than becoming a zombie of the host. It
//! registers `NOTE_EXIT` on the host pid through the same kqueue as the task-27 parent watch; when the
//! host dies by any means the sidecar `kill(-pgid, SIGKILL)`s the group and exits. The sidecar is part
//! of the `rscode-exthost` binary (re-exec'd with the hidden flag), so no second shipped artifact and
//! codesigning/notarization cover it with the host's signature (risk R6).
//!
//! Linux's real guarantee stays the parent's `setpriv --pdeathsig KILL` spawn and Windows' the parent's
//! job object; the sidecar here is macOS-specific, which is where the design names the gap.

use std::os::unix::io::RawFd;
use std::process::Command;

/// The hidden argv that re-execs this binary as the reaper sidecar: `rscode-exthost --reaper <pid> <pgid>`.
pub const REAPER_FLAG: &str = "--reaper";

/// The reaper sidecar's argv name, for the process-table assertion in task 29's orphan test.
pub const REAPER_ARGV_NAME: &str = "rscode-exthost-reaper";

/// The process group an attributed spawn joins. The host is its own group leader (it is spawned as one,
/// and `setsid` is unnecessary for a group it already leads), so the group id is the host's own pid and
/// every attributed child is placed into it with `pgid == host pid`.
///
/// Returns the host's process-group id.
pub fn host_group() -> libc::pid_t {
    // SAFETY: getpid(2) cannot fail and returns the caller's pid by value.
    unsafe { libc::getpid() }
}

/// Applies the per-host process-group attribute to a spawn's attributes, so the child lands in the
/// host's group and the reaper's `kill(-pgid, _)` reaches it (design §10.2). `pgid` is the host's group.
///
/// # Safety
/// `attrs` must be a live, initialized `posix_spawnattr_t` (the caller ran `posix_spawnattr_init` on
/// it). The call only writes the attribute's group field; no memory of the caller is aliased.
#[cfg(target_os = "macos")]
pub unsafe fn set_spawn_group(attrs: *mut libc::posix_spawnattr_t, pgid: libc::pid_t) -> std::io::Result<()> {
    // SAFETY: attrs is a live, initialized posix_spawnattr_t (the caller initialized it), and pgid is a
    // plain process-group id by value. posix_spawnattr_setpgroup only records the group on the attrs.
    let rc = unsafe { libc::posix_spawnattr_setpgroup(attrs, pgid) };
    if rc != 0 {
        return Err(std::io::Error::from_raw_os_error(rc));
    }
    Ok(())
}

/// Signals the whole process group on a graceful exit (design §10.2's "the host kills the group").
/// SIGTERM gives well-behaved children a chance to exit; the registry's per-pid bookkeeping names the
/// attributed ones, and the group signal reaches any grandchildren the table cannot see. Returns
/// whether the signal was delivered.
#[cfg(unix)]
pub fn kill_group(pgid: libc::pid_t) -> bool {
    // SAFETY: kill(2) with a negative pid signals the process group whose id is -pid. The pgid comes
    // from the host's own group, and a signal number is passed by value — no pointers, no buffers.
    let rc = unsafe { libc::kill(-pgid, libc::SIGTERM) };
    rc == 0
}

/// Force-kills the whole process group; the reaper sidecar's one job when the host dies. SIGKILL cannot
/// be caught, so this is the authoritative tree reap. Returns whether the signal was delivered.
#[cfg(unix)]
pub fn sigkill_group(pgid: libc::pid_t) -> bool {
    // SAFETY: kill(2) with a negative pid signals the process group; SIGKILL is passed by value.
    let rc = unsafe { libc::kill(-pgid, libc::SIGKILL) };
    rc == 0
}

/// Spawns the reaper sidecar (macOS): a double-forked, `setsid`'d re-exec of this binary that watches
/// `host_pid` and SIGKILLs `host_pgid` when the host dies. Returns `Ok(())` once the first fork is
/// reaped (the sidecar is then owned by launchd, not by the host).
#[cfg(target_os = "macos")]
pub fn spawn(host_pid: libc::pid_t, host_pgid: libc::pid_t) -> std::io::Result<()> {
    // The double fork detaches the sidecar from the host: the first child forks and exits immediately,
    // so the second (the real sidecar) is reparented to launchd and cannot become the host's zombie.
    // `setsid` makes it a session leader in its own group, so a later `kill(-host_pgid, _)` cannot reach
    // it and a terminal signal cannot either.
    let exe = std::env::current_exe()?;
    let mut command = Command::new(exe);
    command
        .arg(REAPER_FLAG)
        .arg(host_pid.to_string())
        .arg(host_pgid.to_string())
        // Detach stdio: the sidecar never writes to the host's pipes.
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: the pre_exec closure only calls async-signal-safe libc (setsid) between fork and
    // exec, touching no Rust memory. It runs in the forked child before exec replaces the image.
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            // setsid in the first child detaches from the host's session/group. The double fork is done
            // by the sidecar itself after exec (it forks again and the parent exits) so that the
            // ultimate sidecar is not a session leader's child that could reacquire a tty.
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    // The first child exits right after it forks the real sidecar (see `run_reaper`); reap it now.
    let _ = child.wait();
    Ok(())
}

/// The sidecar's main, dispatched from `main.rs` when argv is `--reaper <pid> <pgid>`. Forks once more
/// (completing the double fork) so the spawning host's first child can exit; the surviving grandchild
/// watches the host and reaps the group.
#[cfg(target_os = "macos")]
pub fn run_reaper(host_pid: libc::pid_t, host_pgid: libc::pid_t) -> i32 {
    // SAFETY: fork(2) in the single-threaded re-exec'd sidecar, before any threads exist. In the child
    // we only use async-signal-safe operations until the kqueue loop, which allocates nothing the parent
    // could have locked.
    match unsafe { libc::fork() } {
        -1 => return 1,
        // The intermediate child exits so the host's `child.wait()` returns and the sidecar is owned by
        // launchd. `_exit` skips atexit handlers that must not run twice.
        0 => {}
        _ => {
            // SAFETY: _exit(2) terminates the intermediate process without running handlers.
            unsafe { libc::_exit(0) }
        }
    }
    // The surviving sidecar: watch the host pid. When it dies by any means, SIGKILL the group.
    let fd = match watch_host(host_pid) {
        Ok(fd) => fd,
        Err(_) => return 1,
    };
    let gone = wait_host_exit(fd);
    // SAFETY: fd is a live kqueue owned here.
    unsafe { libc::close(fd) };
    if gone {
        sigkill_group(host_pgid);
    }
    0
}

/// Registers a kqueue NOTE_EXIT watch on `host_pid`; returns the kqueue fd.
#[cfg(target_os = "macos")]
fn watch_host(host_pid: libc::pid_t) -> std::io::Result<RawFd> {
    // SAFETY: kqueue(2) creates a new queue; a negative return is the errno.
    let fd = unsafe { libc::kqueue() };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let change = libc::kevent {
        ident: host_pid as usize,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: fd is a live kqueue; `change` is an initialized kevent that outlives the call, and the
    // null eventlist with 0 events performs registration only.
    let rc = unsafe { libc::kevent(fd, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    if rc < 0 {
        let error = std::io::Error::last_os_error();
        // SAFETY: fd is still owned here and open.
        unsafe { libc::close(fd) };
        return Err(error);
    }
    Ok(fd)
}

/// Blocks until the host's NOTE_EXIT arrives; `true` means the host is gone and the group must be
/// reaped, `false` means the watch broke and the sidecar gives up (the graceful group kill already ran,
/// or the host outlived a broken queue).
#[cfg(target_os = "macos")]
fn wait_host_exit(fd: RawFd) -> bool {
    let mut out = libc::kevent {
        ident: 0,
        filter: 0,
        flags: 0,
        fflags: 0,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: fd is a live kqueue; `out` is valid for one kevent.
    let rc = unsafe { libc::kevent(fd, std::ptr::null(), 0, &mut out, 1, std::ptr::null()) };
    rc == 1 && out.fflags & libc::NOTE_EXIT != 0
}
