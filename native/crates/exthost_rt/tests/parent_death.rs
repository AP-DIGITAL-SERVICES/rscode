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
        assert!(Instant::now() < deadline, "no Regular frame arrived");
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "the host closed its socket during the handshake");
        reader.push(&chunk[..n]);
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

/// Spawns the real binary connected to a fresh listener; returns the child and its accepted socket.
/// `forced_poll` arms the fallback tier in the child (the env var is set on the spawned process, so
/// parallel tests never race on a shared environment).
fn spawn_host(socket_path: &PathBuf, forced_poll: bool) -> (Child, UnixStream) {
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
    let child = command.spawn().expect("the host binary spawns");
    let (stream, _) = listener.accept().expect("the host connects");
    (child, stream)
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
    let status = assert_exits_within(&mut host, Duration::from_secs(5), if forced_poll { "poll" } else { "kqueue" });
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
