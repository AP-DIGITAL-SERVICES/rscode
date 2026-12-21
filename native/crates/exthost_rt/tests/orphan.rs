//! Task 29's acceptance test (NFR-005, SC-003): the full app → host → extension-child chain orphans
//! nothing. A re-exec'd driver plays the **app**: it spawns the real `rscode-exthost` binary, speaks the
//! §4.2 handshake naming itself as `parentPid`, and starts the host with one real on-disk extension whose
//! `*` activation runs llrt's `child_process.spawn('sleep', 300)` — an attributed spawn, placed in the
//! host's process group (§10.2). The test then SIGKILLs the app (and, in the second variant, the host
//! itself) and asserts via the process table that no extension-spawned process survives and none is
//! reparented to PPID 1, within the bound the design names.
//!
//! The two variants exercise both reaping legs of §10.1/§10.2:
//! - app SIGKILL: the host's parent watch fires → graceful deactivation → `kill_group` SIGTERMs the group;
//! - host SIGKILL: the reaper sidecar's `NOTE_EXIT` on the host fires → `kill(-pgid, SIGKILL)`.
//! A process that survived either path would show up in the process table reparented to PPID 1; the
//! dead-within-bound assertion is exactly the failure such an orphan would trip.

#![cfg(all(unix, target_os = "macos"))]

use std::io::Read;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use exthost::frame::{FrameReader, FrameType};
use exthost::scan::ScannedExtension;
use exthost::session::{SessionPaths, init_data};
use exthost_rt::session::{HOST_VERSION, MESSAGE_INITIALIZED, MESSAGE_READY};
use serde_json::json;

/// Env flag that re-execs this test binary as the app-side driver (see `driver_main`).
const DRIVER_ENV: &str = "RSCODE_ORPHAN_DRIVER";
/// Scratch dir handed to the driver (extension fixture, socket, pid files).
const DIR_ENV: &str = "RSCODE_ORPHAN_DIR";
/// The pid file the extension's `entry.js` writes its spawned child's pid into.
const PIDFILE_ENV: &str = "RSCODE_ORPHAN_PIDFILE";
/// The worst-case orphan lifetime the design names: the parent watch's kqueue delivery is sub-second,
/// graceful deactivation plus the group SIGTERM well under a second, and the sidecar's NOTE_EXIT →
/// `kill(-pgid)` is sub-second. 5 s bounds every leg with wide margin.
const ORPHAN_BOUND: Duration = Duration::from_secs(5);

// ---- the driver (the "app") ----

/// Writes the fixture extension: `*` activation so `$startExtensionHost` activates it eagerly, and a
/// top-level attributed spawn of `sleep 300` that records the child's pid for the test.
fn write_fixture(dir: &Path) -> PathBuf {
    let ext = dir.join("ext");
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::write(
        ext.join("package.json"),
        r#"{"name":"orphan-spawn","publisher":"acme","version":"1.0.0","main":"./entry.js","activationEvents":["*"],"engines":{"vscode":"*"}}"#,
    )
    .unwrap();
    std::fs::write(
        ext.join("entry.js"),
        r#"
const { spawn } = require('child_process');
const fs = require('fs');
const child = spawn('sleep', ['300']);
fs.writeFileSync(process.env.RSCODE_ORPHAN_PIDFILE, String(child.pid));
exports.activate = function () {};
"#,
    )
    .unwrap();
    ext
}

/// Reads the next Regular payload off the host's socket, with the parent's own frame codec.
fn read_payload(mut stream: &UnixStream, reader: &mut FrameReader) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut chunk = [0u8; 4096];
    loop {
        while let Some(frame) = reader.next_frame().unwrap() {
            if frame.kind == FrameType::Regular {
                return frame.data;
            }
        }
        assert!(Instant::now() < deadline, "no Regular frame arrived");
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "the host closed its socket during the handshake");
        reader.push(&chunk[..n]);
    }
}

/// Sends one Regular payload, as the parent's writer frames it. The host's reader enforces strictly
/// increasing ids (`ipc.net.ts` ordering), so `next_id` ticks per send.
fn send_payload(stream: &UnixStream, next_id: &mut u32, data: Vec<u8>) {
    use std::io::Write;
    let frame = exthost::frame::Frame { kind: FrameType::Regular, id: *next_id, ack: 0, data };
    *next_id += 1;
    let mut out = Vec::new();
    exthost::frame::encode_frame(&frame, &mut out);
    (&*stream).write_all(&out).unwrap();
}

/// Waits for a file to appear, panicking after `bound`.
fn wait_for_file(path: &Path, bound: Duration) -> String {
    let started = Instant::now();
    loop {
        if let Ok(contents) = std::fs::read_to_string(path) {
            if !contents.trim().is_empty() {
                return contents.trim().to_string();
            }
        }
        assert!(started.elapsed() < bound, "no file at {path:?} within {bound:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The driver: fixture → host → handshake → `$startExtensionHost` → the extension spawns `sleep 300`
/// and writes `child.pid`; the driver records `host.pid` and then sleeps until the test SIGKILLs it
/// (the app's death). `init_data` stamps `parentPid` with this process's own pid — the driver IS the
/// parent the host's §10.1 watch must notice dying.
fn driver_main() -> ! {
    let dir = PathBuf::from(std::env::var(DIR_ENV).expect("driver needs a scratch dir"));
    let ext_dir = write_fixture(&dir);
    let socket_path = dir.join("sock");
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).unwrap();

    let host = Command::new(env!("CARGO_BIN_EXE_rscode-exthost"))
        .env("VSCODE_EXTHOST_IPC_HOOK", &socket_path)
        .env(PIDFILE_ENV, dir.join("child.pid"))
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the host binary spawns");
    let (stream, _) = listener.accept().expect("the host connects");
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut reader = FrameReader::default();

    // The §4.2 handshake: Ready, init data (naming this driver as parentPid, with the fixture
    // extension in myExtensions), Initialized.
    assert_eq!(read_payload(&stream, &mut reader), [MESSAGE_READY]);
    let mut next_id = 1u32;
    let extension = ScannedExtension {
        id: "acme.orphan-spawn".into(),
        location: ext_dir.clone(),
        description: Arc::new(json!({
            "name": "orphan-spawn", "publisher": "acme", "version": "1.0.0", "main": "./entry.js",
            "activationEvents": ["*"], "engines": { "vscode": "*" },
            "identifier": { "value": "acme.orphan-spawn", "_lower": "acme.orphan-spawn" },
            "extensionLocation": { "$mid": 1, "scheme": "file", "path": ext_dir.to_string_lossy() },
        })),
    };
    let paths = SessionPaths { app_root: &dir, user_data: &dir, workspace: None };
    let init = init_data(&paths, std::slice::from_ref(&extension), HOST_VERSION);
    send_payload(&stream, &mut next_id, serde_json::to_vec(&init).unwrap());
    assert_eq!(read_payload(&stream, &mut reader), [MESSAGE_INITIALIZED]);

    // Start the host: the `*` activation event fires the fixture's eager activation, whose module load
    // performs the attributed `spawn('sleep', 300)`.
    let delta = json!({ "versionId": 1, "toRemove": [], "toAdd": [], "addActivationEvents": {}, "myToRemove": [], "myToAdd": [] });
    let request = exthost::rpc::encode(&exthost::rpc::Message::Request {
        req: 1,
        rpc_id: 113, // ExtHostExtensionService
        method: "$startExtensionHost".into(),
        args: vec![exthost::rpc::Arg::Json(delta)],
        cancellable: false,
    });
    send_payload(&stream, &mut next_id, request);

    // The extension's spawn writes child.pid; once it exists the tree is up and the test may kill.
    wait_for_file(&dir.join("child.pid"), Duration::from_secs(10));
    std::fs::write(dir.join("host.pid"), host.id().to_string()).unwrap();

    loop {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The re-exec entry point: a no-op in the test process, the app driver when `DRIVER_ENV` is set.
#[test]
fn driver_entry() {
    if std::env::var(DRIVER_ENV).is_ok() {
        driver_main();
    }
}

// ---- the test side ----

/// Re-execs this binary as the app driver over a fresh scratch dir.
fn spawn_driver(dir: &Path) -> Child {
    std::fs::create_dir_all(dir).unwrap();
    Command::new(std::env::current_exe().unwrap())
        .arg("driver_entry")
        .arg("--exact")
        .arg("--nocapture")
        .env(DRIVER_ENV, "1")
        .env(DIR_ENV, dir)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the driver re-execs")
}

/// Probes the process table: `true` while pid exists (zombies count, EPERM counts).
fn alive(pid: i32) -> bool {
    // SAFETY: kill(pid, 0) sends no signal; it only probes existence and permission.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The process-table assertion of NFR-005: pid must be gone within `bound`. An orphan reparented to
/// PPID 1 would stay in the table and fail this — survival and reparenting are one observable.
fn assert_dead_within(pid: i32, bound: Duration, label: &str) {
    let started = Instant::now();
    while alive(pid) {
        assert!(
            started.elapsed() < bound,
            "{label}: pid {pid} survived {bound:?} after the kill — an orphaned extension process"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// One-shot PPID read via the process table, for the not-reparented-to-PPID-1 assertion.
fn ppid_of(pid: i32) -> Option<i32> {
    let out = Command::new("ps").args(["-o", "ppid=", "-p", &pid.to_string()]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().parse().ok())?
}

/// Brings up the full app → host → extension-child tree; returns (driver, host pid, child pid, dir).
fn the_tree_is_up(label: &str) -> (Child, i32, i32, PathBuf) {
    let dir = std::env::temp_dir().join(format!("rscode-orphan-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let driver = spawn_driver(&dir);
    let host_pid: i32 = wait_for_file(&dir.join("host.pid"), Duration::from_secs(15)).parse().unwrap();
    let child_pid: i32 = wait_for_file(&dir.join("child.pid"), Duration::from_secs(5)).parse().unwrap();
    assert!(alive(host_pid), "the host is up");
    assert!(alive(child_pid), "the extension spawned its child");
    (driver, host_pid, child_pid, dir)
}

#[test]
fn a_sigkilled_app_orphans_nothing() {
    let (mut driver, host_pid, child_pid, dir) = the_tree_is_up("app");

    // SIGKILL the app: no Terminate, no graceful close. The host's parent watch (and socket EOF) must
    // end the host, whose graceful exit SIGTERMs its process group — the extension's child included.
    // SAFETY: SIGKILL to the driver we spawned for exactly this.
    unsafe { libc::kill(driver.id() as i32, libc::SIGKILL) };
    let _ = driver.wait();

    // While the host still winds down, the child may briefly live on — but still under the host's
    // tree, never already reparented to PPID 1.
    if alive(child_pid) {
        assert_ne!(ppid_of(child_pid), Some(1), "the extension child was reparented to PPID 1");
    }
    assert_dead_within(host_pid, ORPHAN_BOUND, "host");
    assert_dead_within(child_pid, ORPHAN_BOUND, "extension child");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_sigkilled_host_orphans_nothing() {
    let (mut driver, host_pid, child_pid, dir) = the_tree_is_up("host");

    // SIGKILL the host itself: no deactivation can run — only the reaper sidecar's NOTE_EXIT →
    // kill(-pgid, SIGKILL) can reap the extension's child.
    // SAFETY: SIGKILL to the host the driver spawned for exactly this.
    unsafe { libc::kill(host_pid, libc::SIGKILL) };

    if alive(child_pid) {
        assert_ne!(ppid_of(child_pid), Some(1), "the extension child was reparented to PPID 1");
    }
    assert_dead_within(child_pid, ORPHAN_BOUND, "extension child");

    // Cleanup: the driver (which holds the dead host as a zombie child) and the scratch dir.
    // SAFETY: SIGKILL to the driver this test spawned.
    unsafe { libc::kill(driver.id() as i32, libc::SIGKILL) };
    let _ = driver.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
