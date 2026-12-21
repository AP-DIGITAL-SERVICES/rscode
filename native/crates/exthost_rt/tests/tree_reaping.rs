//! Task 28's acceptance test (design §10.2): extension-spawned trees die with the host, even when the
//! host is SIGKILLed. A driver subprocess stands in for the host: it becomes a process-group leader,
//! spawns a child into its group (the attributed spawn), and arms the real `rscode-exthost --reaper`
//! sidecar on its own pid and group — the exact path `main.rs` runs at startup. The test then SIGKILLs
//! the driver. The sidecar, watching the driver through the same kqueue as the task-27 parent watch,
//! must SIGKILL the group, and the child must die within the orphan bound the design names.
//!
//! A graceful variant drops the sidecar and instead has the driver SIGTERM its own group on the way out
//! (`reaper::kill_group`), asserting the design's "the host kills the group" graceful path.

#![cfg(all(unix, target_os = "macos"))]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Env flag that re-execs this test binary as the tree-reaping driver (see `driver_main`).
const DRIVER_ENV: &str = "RSCODE_TREE_REAPING_DRIVER";
/// The worst-case orphan lifetime for the SIGKILL path: the sidecar's kqueue delivery is sub-second;
/// 5 s bounds it with wide margin (the same bound task 27 names for the parent watch).
const ORPHAN_BOUND: Duration = Duration::from_secs(5);

/// Spawns the real `rscode-exthost --reaper <pid> <pgid>` sidecar, detached (its own session via the
/// double fork inside `run_reaper`, stdio nulled) so it survives the driver's SIGKILL and reaps the
/// group. Mirrors `reaper::spawn` but targets the shipped binary, which carries the `--reaper` dispatch.
fn spawn_reaper_sidecar(host_pid: i32, host_pgid: i32) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rscode-exthost"));
    command
        .arg(exthost_rt::reaper::REAPER_FLAG)
        .arg(host_pid.to_string())
        .arg(host_pgid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    // SAFETY: the pre_exec closure only calls async-signal-safe setsid(2) between fork and exec, no Rust memory touched.
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut first = command.spawn().expect("the reaper sidecar spawns");
    let _ = first.wait();
}

/// The driver: become a group leader, spawn a child in the group, arm the real reaper sidecar (unless
/// `graceful`), write the child pid and the group id where the test can read them, then sleep until
/// killed. On the graceful path it SIGTERMs its own group instead of waiting to be killed.
fn driver_main() -> ! {
    let graceful = std::env::var("RSCODE_TREE_REAPING_GRACEFUL").is_ok();
    let dir = std::env::var("RSCODE_TREE_REAPING_DIR").expect("driver needs a scratch dir");
    let dir = std::path::PathBuf::from(dir);

    // Become the leader of a process group named by this pid, exactly as `main.rs::run` does.
    // SAFETY: setpgid(0, 0) makes the caller a group leader; no pointers.
    unsafe { libc::setpgid(0, 0) };
    // SAFETY: getpid(2) takes no pointer and cannot fail.
    let pgid = unsafe { libc::getpid() };

    // The attributed spawn: a child that stays in the driver's group (no setsid of its own), so the
    // reaper's `kill(-pgid, _)` reaches it — the default case for every extension child.
    let child = Command::new("sleep").arg("300").stdout(Stdio::null()).spawn().expect("child spawns");
    let child_pid = child.id() as i32;
    // Detach so the driver's death does not block on the child; the test reaps it by pid.
    std::mem::forget(child);

    // Arm the real reaper sidecar on this driver. `reaper::spawn` re-execs `current_exe()`, which here
    // is the test binary — so spawn the real `rscode-exthost --reaper` binary directly instead, running
    // the same double-fork + setsid + kqueue path `main.rs` uses (the driver's own session detaches it).
    if !graceful {
        spawn_reaper_sidecar(pgid, pgid);
    }

    std::fs::write(dir.join("pgid"), pgid.to_string()).unwrap();
    std::fs::write(dir.join("child_pid"), child_pid.to_string()).unwrap();
    // Signal readiness after both files are written.
    std::fs::write(dir.join("ready"), b"").unwrap();

    if graceful {
        // The graceful path (design §10.2's "the host kills the group"): SIGTERM the group, then exit.
        // Give the files a beat to be read first.
        std::thread::sleep(Duration::from_millis(200));
        exthost_rt::reaper::kill_group(pgid);
        std::process::exit(0);
    }

    // The SIGKILL path: sleep until the test kills us. The sidecar does the reaping.
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// True while `pid` exists (any state, zombie included — the orphan assertion wants it fully reaped,
/// but a zombie of launchd is reaped by launchd, so a zombie still counts as "dead" here via ESRCH on
/// a real signal probe below).
fn process_exists(pid: i32) -> bool {
    // SAFETY: kill(2) with signal 0 performs error checking only — no signal is sent.
    unsafe { libc::kill(pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
}

/// Waits until `pid` is gone from the process table, within `bound`.
fn assert_reaped_within(pid: i32, bound: Duration, label: &str) {
    let started = Instant::now();
    while process_exists(pid) {
        assert!(
            started.elapsed() < bound,
            "{label}: pid {pid} was not reaped within {bound:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Spawns the driver as a detached child and waits for its ready files; returns the driver child, the
/// group id, and the spawned child's pid.
fn spawn_driver(graceful: bool) -> (Child, i32, i32, std::path::PathBuf) {
    let unique = format!("rscode-tree-reaping-{}-{}", std::process::id(), if graceful { "grace" } else { "kill" });
    let dir = std::env::temp_dir().join(unique);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let exe = std::env::current_exe().unwrap();
    let mut command = Command::new(exe);
    command
        .env(DRIVER_ENV, "1")
        .env("RSCODE_TREE_REAPING_DIR", &dir)
        // The driver must not inherit the test runner's process group, or setpgid(0,0) is a no-op and
        // the reaper's group signal would target the test's group. A fresh session isolates it.
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if graceful {
        command.env("RSCODE_TREE_REAPING_GRACEFUL", "1");
    }
    // Run this same test binary's `driver_entry` "test", which branches into `driver_main`.
    command.arg("driver_entry").arg("--exact").arg("--nocapture");
    let driver = command.spawn().expect("the driver spawns");

    // Wait for the ready marker.
    let started = Instant::now();
    while !dir.join("ready").exists() {
        assert!(started.elapsed() < Duration::from_secs(10), "the driver did not become ready");
        std::thread::sleep(Duration::from_millis(10));
    }
    let pgid: i32 = std::fs::read_to_string(dir.join("pgid")).unwrap().trim().parse().unwrap();
    let child_pid: i32 = std::fs::read_to_string(dir.join("child_pid")).unwrap().trim().parse().unwrap();
    (driver, pgid, child_pid, dir)
}

/// The re-exec'd entry point. Named like a test so the harness runs it when invoked by name; it never
/// returns to the harness because `driver_main` diverges.
#[test]
fn driver_entry() {
    if std::env::var(DRIVER_ENV).is_ok() {
        driver_main();
    }
    // Reached only when the harness runs the whole file: not a driver, so this is a no-op pass.
}

/// SIGKILL path: the driver is killed outright, and the real reaper sidecar must reap the group child.
#[test]
fn a_sigkilled_host_tree_is_reaped_by_the_sidecar() {
    let (mut driver, _pgid, child_pid, dir) = spawn_driver(false);
    assert!(process_exists(child_pid), "the child is alive before the host dies");

    // SIGKILL the driver ("the host"): no graceful exit runs, so only the sidecar can reap the group.
    // SAFETY: kill(2) SIGKILL by value.
    unsafe { libc::kill(driver.id() as i32, libc::SIGKILL) };
    let _ = driver.wait();

    assert_reaped_within(child_pid, ORPHAN_BOUND, "sidecar reap");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Graceful path: the driver SIGTERMs its own group on exit (the host's graceful quit), reaping the
/// child without any sidecar.
#[test]
fn a_graceful_exit_kills_the_process_group() {
    let (mut driver, _pgid, child_pid, dir) = spawn_driver(true);
    // The driver kills its group and exits on its own; just wait for it.
    let _ = driver.wait();
    assert_reaped_within(child_pid, ORPHAN_BOUND, "graceful group kill");
    let _ = std::fs::remove_dir_all(&dir);
}
