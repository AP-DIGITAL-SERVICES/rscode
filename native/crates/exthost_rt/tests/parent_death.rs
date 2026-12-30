//! Task 27's acceptance test, on the real `rscode-exthost` binary: a parent-side driver speaks the §4.2
//! handshake over a Unix socket, names a surrogate process as `parentPid`, then SIGKILLs the surrogate.
//! The host must terminate — the §10.1 parent-death watch is the only channel that can tell it (no
//! Terminate crosses, no graceful close) — inside the bound the design names for the orphan lifetime.
//! A second variant forces the poll fallback and asserts the same termination, proving the fallback
//! tier works where the kqueue registration is skipped.

#![cfg(unix)]

use std::io::Read;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use exthost::frame::{FrameReader, FrameType};
use exthost::session::{SessionPaths, init_data};
use exthost_rt::session::{HOST_VERSION, MESSAGE_INITIALIZED, MESSAGE_READY};
use serde_json::json;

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
        // Bound the read by the remaining deadline so a stalled host fails the test instead of hanging it.
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "no Regular frame arrived");
        stream.set_read_timeout(Some(remaining)).unwrap();
        match stream.read(&mut chunk) {
            Ok(0) => panic!("the host closed its socket during the handshake"),
            Ok(n) => reader.push(&chunk[..n]),
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                panic!("no Regular frame arrived within {remaining:?}")
            }
            Err(error) => panic!("socket read failed: {error}"),
        }
    }
}

/// Sends one Regular payload, as the parent's writer frames it.
fn send_payload(stream: &UnixStream, data: Vec<u8>) {
    use std::io::Write;
    let frame = exthost::frame::Frame {
        kind: FrameType::Regular,
        id: 1,
        ack: 0,
        data,
    };
    let mut out = Vec::new();
    exthost::frame::encode_frame(&frame, &mut out);
    (&*stream).write_all(&out).unwrap();
}

/// Accepts the host's connection within `bound`, failing early if the host exits first. A bare
/// `listener.accept()` blocks forever when the host stalls or dies before connecting, hanging the
/// test instead of failing it.
fn accept_within(listener: &UnixListener, child: &mut Child, bound: Duration) -> UnixStream {
    listener.set_nonblocking(true).unwrap();
    let started = Instant::now();
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                return stream;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("the host exited before connecting: {status}");
                }
                assert!(started.elapsed() < bound, "the host did not connect within {bound:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("accept failed: {error}"),
        }
    }
}

/// Owns the spawned host and kills+reaps it on drop: a failed connection setup (a stall, an early
/// exit, or a panicking assertion inside `accept_within`) must not leave the host running with nothing
/// supervising it — before `$initializeExtensionHost` the §10.1 parent watch is not yet armed, so no
/// later signal would reach it.
struct HostChild(Option<Child>);

impl HostChild {
    fn child_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("the host is present until drop")
    }
}

impl Drop for HostChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Spawns the real binary connected to a fresh listener; returns the host (reaped on drop) and its
/// accepted socket. `forced_poll` arms the fallback tier in the child (the env var is set on the
/// spawned process, so parallel tests never race on a shared environment).
fn spawn_host(socket_path: &PathBuf, forced_poll: bool) -> (HostChild, UnixStream) {
    let _ = std::fs::remove_file(socket_path);
    let listener = UnixListener::bind(socket_path).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_rscode-exthost"));
    command
        .env("VSCODE_EXTHOST_IPC_HOOK", socket_path)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if forced_poll {
        command.env("RSCODE_EXTHOST_PARENT_WATCH", "poll");
    }
    let mut host = HostChild(Some(command.spawn().expect("the host binary spawns")));
    let stream = accept_within(&listener, host.child_mut(), Duration::from_secs(5));
    (host, stream)
}

/// Waits for the host to exit within `bound`, returning its status; panics with the elapsed time when
/// it does not (the orphan the test exists to prevent).
fn assert_exits_within(child: &mut Child, bound: Duration, label: &str) -> std::process::ExitStatus {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(
            started.elapsed() < bound,
            "{label}: the host did not terminate within {bound:?} of its parent's SIGKILL"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The full scenario: handshake naming `surrogate` as the parent, SIGKILL it, assert the host dies.
/// `forced_poll` runs the fallback variant (the kqueue registration is skipped).
fn the_host_dies_with_a_sigkilled_parent(forced_poll: bool) {
    let unique = format!("rscode-exthost-death-{}-{}", std::process::id(), if forced_poll { "poll" } else { "kq" });
    let socket_path = std::env::temp_dir().join(unique);
    let (mut host, stream) = spawn_host(&socket_path, forced_poll);
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = FrameReader::default();

    // Ready, then the init data naming the surrogate parent — the point upstream arms its watch.
    assert_eq!(read_payload(&stream, &mut reader), [MESSAGE_READY]);
    let mut surrogate = Command::new("sleep")
        .arg("60")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let surrogate_pid = surrogate.id();
    let dir = std::env::temp_dir();
    let paths = SessionPaths {
        app_root: &dir,
        user_data: &dir,
        workspace: None,
    };
    let mut init = serde_json::to_value(init_data(&paths, &[], HOST_VERSION)).unwrap();
    init["parentPid"] = json!(surrogate_pid);
    send_payload(&stream, serde_json::to_vec(&init).unwrap());
    assert_eq!(read_payload(&stream, &mut reader), [MESSAGE_INITIALIZED]);

    // SIGKILL the surrogate: no Terminate, no graceful close — only the §10.1 watch can end the host.
    surrogate.kill().unwrap();
    surrogate.wait().unwrap();
    // Kernel kqueue delivery is sub-second; the poll fallback needs one 1 s tick. 5 s bounds both with
    // wide margin, and is the worst-case orphan lifetime the design names.
    let status = assert_exits_within(host.child_mut(), Duration::from_secs(5), if forced_poll { "poll" } else { "kqueue" });
    assert!(
        status.success(),
        "the host exits cleanly (deactivation's Shutdown) on its parent's death: {status}"
    );

    let _ = std::fs::remove_file(&socket_path);
}

#[test]
fn the_host_dies_with_a_sigkilled_parent_kqueue() {
    the_host_dies_with_a_sigkilled_parent(false);
}

#[test]
fn the_host_dies_with_a_sigkilled_parent_poll_fallback() {
    the_host_dies_with_a_sigkilled_parent(true);
}
