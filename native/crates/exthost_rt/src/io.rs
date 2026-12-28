//! The child end of `PersistentProtocol` (design §4.1, §5.1): the IO thread owns the socket — one reader loop and a
//! single write queue serialize every outbound frame (C4) — speaking the parent's own 13-byte framing back at it with
//! the same ack and keepalive semantics as `ipc.net.ts::PersistentProtocol`.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use crate::protocol::frame::{self, Frame, FrameReader, FrameType, encode_frame};

/// The environment variable the parent names its listening socket in (`extensionHostStarter.ts`).
pub const IPC_HOOK_ENV: &str = "VSCODE_EXTHOST_IPC_HOOK";

/// ipc.net.ts `ProtocolConstants.KeepAliveTime`: a KeepAlive goes out whenever this long passed with nothing written,
/// so the peer's 60 s receive timeout never fires on an idle connection.
const KEEPALIVE_TIME: Duration = Duration::from_millis(20_000);

/// What the reader delivers: the payloads of in-order Regular frames, then Closed at EOF or Disconnect.
/// `ParentDied` is the one event no socket carries: supervision (design §10.1) injects it through
/// `Io::report_parent_death` so the session loop wakes with the reason even when the parent was
/// SIGKILLed and the socket's EOF has not arrived.
#[derive(Debug, PartialEq, Eq)]
pub enum Inbound {
    Message(Vec<u8>),
    Closed,
    /// The watched `parentPid` is gone; the reason is upstream's `onTerminate` wording.
    ParentDied(String),
}

/// One item of the single write queue; every frame the socket ever carries is serialized through it (C4).
#[derive(Debug)]
enum Outbound {
    /// A Regular message's payload; the writer assigns its id and the current ack.
    Message(Vec<u8>),
    /// An Ack of everything received so far, sent after a read batch advanced the incoming counter, as the parent's
    /// reader does.
    Ack,
    /// The peer acknowledged everything up to this id; the replay buffer drops those frames.
    PeerAck(u32),
    /// The peer asked for a replay: resend every unacknowledged frame (`_onReplayRequest`). Dead code on a local
    /// ordered socket, kept for frame completeness (design §4.1).
    Replay,
    /// An inbound Regular frame arrived out of order: ask the peer to replay from its ack.
    SendReplayRequest,
    /// Resume received: the Regular frames held while paused may go out.
    Flush,
    Shutdown,
}

/// The protocol's timers, overridable in tests.
#[derive(Debug, Clone, Copy)]
pub struct Timings {
    pub keepalive: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Timings {
            keepalive: KEEPALIVE_TIME,
        }
    }
}

/// What reader and writer share: the incoming counter every outbound frame's ack field carries, and the pause flag.
#[derive(Default)]
struct Shared {
    incoming_id: AtomicU32,
    /// Pause received: Regular frames wait for Resume. Acks and keepalives still flow.
    paused: AtomicBool,
}

/// A handle to the write queue; cloning shares the one queue, so every sender's frames stay in queue order (C4).
/// The `incoming` clone is the out-of-band end of the inbound channel for session events no socket
/// carries (supervision's parent-death report); socket payloads still come only from the reader thread.
#[derive(Clone)]
pub struct Io {
    queue: Sender<Outbound>,
    incoming: Sender<Inbound>,
}

impl Io {
    /// Connects to the socket the parent named in `VSCODE_EXTHOST_IPC_HOOK` (a named pipe on Windows) and starts the
    /// IO thread; the receiver is the one ordered inbound channel.
    pub fn connect() -> anyhow::Result<(Self, Receiver<Inbound>)> {
        let path = std::env::var_os(IPC_HOOK_ENV)
            .ok_or_else(|| anyhow::anyhow!("{IPC_HOOK_ENV} is not set"))?;
        Self::connect_to(Path::new(&path))
    }

    /// `net.connect` to the parent's socket at `path`.
    #[cfg(unix)]
    pub fn connect_to(path: &Path) -> anyhow::Result<(Self, Receiver<Inbound>)> {
        let stream = std::os::unix::net::UnixStream::connect(path)?;
        let reader = stream.try_clone()?;
        Ok(Self::over(reader, stream))
    }

    /// `net.connect` to the parent's named pipe at `path` (`\\.\pipe\...`).
    #[cfg(windows)]
    pub fn connect_to(path: &Path) -> anyhow::Result<(Self, Receiver<Inbound>)> {
        // ERROR_PIPE_BUSY: every instance of the pipe has a client.
        const ERROR_PIPE_BUSY: i32 = 231;
        // The parent creates one duplex byte-mode instance and waits for exactly this client. A std File opens the
        // pipe without FILE_FLAG_OVERLAPPED, so reads and writes block the reader and writer threads as a
        // UnixStream's do; a short retry rides out the pipe not being bound or its instance being busy yet.
        let deadline = Instant::now() + Duration::from_secs(30);
        let stream = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
            {
                Ok(stream) => break stream,
                Err(error)
                    if Instant::now() < deadline
                        && (error.kind() == std::io::ErrorKind::NotFound
                            || error.raw_os_error() == Some(ERROR_PIPE_BUSY)) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error.into()),
            }
        };
        let reader = stream.try_clone()?;
        Ok(Self::over(reader, stream))
    }

    /// Wraps an already-connected stream: `reader` and `writer` are two handles of one socket (`try_clone`).
    pub fn over<R, W>(reader: R, writer: W) -> (Self, Receiver<Inbound>)
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        Self::over_with(reader, writer, Timings::default())
    }

    /// `over` with explicit timers, for tests.
    pub fn over_with<R, W>(reader: R, writer: W, timings: Timings) -> (Self, Receiver<Inbound>)
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let (queue, outbound) = channel();
        let (incoming, inbound) = channel();
        let shared = Arc::new(Shared::default());
        spawn_writer(writer, outbound, shared.clone(), timings);
        spawn_reader(reader, queue.clone(), incoming.clone(), shared);
        (Io { queue, incoming }, inbound)
    }

    /// Queues one Regular message's payload (a handshake byte or an rpc message): the one ordered outbound channel.
    /// A failed send means the socket is gone; the reader reports Closed.
    pub fn send(&self, data: Vec<u8>) {
        let _ = self.queue.send(Outbound::Message(data));
    }

    /// Ends the writer once the frames queued so far went out; the reader ends when the peer closes the socket.
    pub fn shutdown(&self) {
        let _ = self.queue.send(Outbound::Shutdown);
    }

    /// Supervision's parent-death report (design §10.1): the watch thread injects the event into the
    /// session loop with the reason, exactly as if the socket had closed.
    pub fn report_parent_death(&self, reason: String) {
        let _ = self.incoming.send(Inbound::ParentDied(reason));
    }
}

fn spawn_writer<W: Write + Send + 'static>(
    mut stream: W,
    outbound: Receiver<Outbound>,
    shared: Arc<Shared>,
    timings: Timings,
) {
    std::thread::Builder::new()
        .name("exthost-rt-writer".into())
        .spawn(move || {
            let mut outgoing_id = 0u32;
            // Regular frames sent but not yet acknowledged, for ReplayRequest; the parent's acks keep this empty.
            let mut unacked: VecDeque<Frame> = VecDeque::new();
            // Payloads dequeued while paused; drained before anything newer once resumed, so queue order holds.
            let mut held: VecDeque<Vec<u8>> = VecDeque::new();
            let mut last_sent = Instant::now();
            let send_regular = |stream: &mut W,
                                data: Vec<u8>,
                                unacked: &mut VecDeque<Frame>,
                                outgoing_id: &mut u32,
                                last_sent: &mut Instant| {
                *outgoing_id += 1;
                let ack = shared.incoming_id.load(Ordering::Acquire);
                let frame = Frame {
                    kind: FrameType::Regular,
                    id: *outgoing_id,
                    ack,
                    data,
                };
                if write_frame(stream, &frame, last_sent).is_err() {
                    return false;
                }
                unacked.push_back(frame);
                true
            };
            'queue: loop {
                while !held.is_empty() && !shared.paused.load(Ordering::Acquire) {
                    let data = held.pop_front().expect("checked non-empty");
                    if !send_regular(
                        &mut stream,
                        data,
                        &mut unacked,
                        &mut outgoing_id,
                        &mut last_sent,
                    ) {
                        break 'queue;
                    }
                }
                // Wake on the next queue item or when a keepalive falls due, whichever comes first.
                let wait = timings
                    .keepalive
                    .saturating_sub(last_sent.elapsed())
                    .max(Duration::from_millis(1));
                let item = match outbound.recv_timeout(wait) {
                    Ok(item) => item,
                    Err(RecvTimeoutError::Timeout) => {
                        if write_frame(
                            &mut stream,
                            &Frame {
                                kind: FrameType::KeepAlive,
                                id: 0,
                                ack: 0,
                                data: Vec::new(),
                            },
                            &mut last_sent,
                        )
                        .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                match item {
                    Outbound::Message(data) => {
                        if shared.paused.load(Ordering::Acquire) {
                            held.push_back(data);
                            continue;
                        }
                        if !send_regular(
                            &mut stream,
                            data,
                            &mut unacked,
                            &mut outgoing_id,
                            &mut last_sent,
                        ) {
                            break;
                        }
                    }
                    Outbound::Ack => {
                        let ack = shared.incoming_id.load(Ordering::Acquire);
                        if write_frame(
                            &mut stream,
                            &Frame {
                                kind: FrameType::Ack,
                                id: 0,
                                ack,
                                data: Vec::new(),
                            },
                            &mut last_sent,
                        )
                        .is_err()
                        {
                            break;
                        }
                    }
                    Outbound::PeerAck(id) => {
                        while unacked.front().is_some_and(|frame| frame.id <= id) {
                            unacked.pop_front();
                        }
                    }
                    // ipc.net.ts `_onReplayRequest`: resend everything the peer has not acknowledged, oldest first.
                    Outbound::Replay => {
                        for frame in &unacked {
                            if write_frame(&mut stream, frame, &mut last_sent).is_err() {
                                break 'queue;
                            }
                        }
                    }
                    Outbound::SendReplayRequest => {
                        if write_frame(
                            &mut stream,
                            &Frame {
                                kind: FrameType::ReplayRequest,
                                id: 0,
                                ack: 0,
                                data: Vec::new(),
                            },
                            &mut last_sent,
                        )
                        .is_err()
                        {
                            break;
                        }
                    }
                    // The drain at the top of the loop sends what was held.
                    Outbound::Flush => {}
                    Outbound::Shutdown => break,
                }
            }
        })
        .expect("spawn exthost-rt writer thread");
}

fn spawn_reader<R: Read + Send + 'static>(
    mut stream: R,
    queue: Sender<Outbound>,
    incoming: Sender<Inbound>,
    shared: Arc<Shared>,
) {
    std::thread::Builder::new()
        .name("exthost-rt-reader".into())
        .spawn(move || {
            let mut reader = FrameReader::default();
            let mut chunk = vec![0u8; 64 * 1024];
            'read: loop {
                let n = match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                reader.push(&chunk[..n]);
                let mut received_regular = false;
                loop {
                    match reader.next_frame() {
                        Ok(Some(frame)) => {
                            if !handle_frame(
                                frame,
                                &queue,
                                &incoming,
                                &shared,
                                &mut received_regular,
                            ) {
                                break 'read;
                            }
                        }
                        Ok(None) => break,
                        // The frame reader resyncs past a frame it rejected (frame.rs); keep reading, as the parent does.
                        Err(_) => break,
                    }
                }
                // Upstream acks within 2 s; on a local socket an immediate ack per read costs nothing (the parent
                // acks the same way in its own reader).
                if received_regular {
                    let _ = queue.send(Outbound::Ack);
                }
            }
            let _ = incoming.send(Inbound::Closed);
        })
        .expect("spawn exthost-rt reader thread");
}

/// One decoded frame; false when it ends the connection (Disconnect).
fn handle_frame(
    frame: Frame,
    queue: &Sender<Outbound>,
    incoming: &Sender<Inbound>,
    shared: &Shared,
    received_regular: &mut bool,
) -> bool {
    match frame.kind {
        FrameType::Regular => {
            let expected = shared.incoming_id.load(Ordering::Acquire) + 1;
            if frame.id != expected {
                // Out of order on a socket that cannot reorder is dead code in practice (design §4.1); the protocol's
                // answer is a ReplayRequest, and the frame is dropped as the parent's reader drops it.
                let _ = queue.send(Outbound::SendReplayRequest);
                return true;
            }
            shared.incoming_id.store(expected, Ordering::Release);
            *received_regular = true;
            let _ = incoming.send(Inbound::Message(frame.data));
            true
        }
        FrameType::Ack => {
            let _ = queue.send(Outbound::PeerAck(frame.ack));
            true
        }
        FrameType::KeepAlive => true,
        FrameType::Pause => {
            shared.paused.store(true, Ordering::Release);
            true
        }
        FrameType::Resume => {
            shared.paused.store(false, Ordering::Release);
            let _ = queue.send(Outbound::Flush);
            true
        }
        FrameType::ReplayRequest => {
            let _ = queue.send(Outbound::Replay);
            true
        }
        FrameType::Disconnect => false,
        // None and Control carry no payload the child acts on.
        FrameType::None | FrameType::Control => true,
    }
}

fn write_frame<W: Write>(
    stream: &mut W,
    frame: &Frame,
    last_sent: &mut Instant,
) -> std::io::Result<()> {
    let mut bytes = Vec::with_capacity(frame::HEADER_LENGTH + frame.data.len());
    encode_frame(frame, &mut bytes);
    stream.write_all(&bytes)?;
    *last_sent = Instant::now();
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::ErrorKind;
    use std::os::unix::net::UnixStream;

    use exthost::frame::{
        Frame as PeerFrame, FrameReader as PeerReader, FrameType as PeerType,
        encode_frame as peer_encode,
    };

    use super::*;

    /// The child on one end of a socket pair, the raw peer and a parent-codec reader on the other.
    fn pair(timings: Timings) -> (Io, Receiver<Inbound>, UnixStream, PeerReader) {
        let (stream, peer) = UnixStream::pair().unwrap();
        let (io, inbound) = Io::over_with(stream.try_clone().unwrap(), stream, timings);
        (io, inbound, peer, PeerReader::default())
    }

    /// The next frame of `kind` from the child, skipping the rest, decoded with the parent's own codec.
    fn read_kind(peer: &UnixStream, reader: &mut PeerReader, kind: PeerType) -> PeerFrame {
        let mut chunk = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Some(frame) = reader.next_frame().unwrap() {
                if frame.kind == kind {
                    return frame;
                }
            }
            // Bound the blocking read by the remaining deadline: a missing frame on a still-open socket
            // must fail the test, not hang it.
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "no {kind:?} frame arrived");
            peer.set_read_timeout(Some(remaining)).unwrap();
            match (&*peer).read(&mut chunk) {
                Ok(0) => panic!("the child closed the socket"),
                Ok(n) => reader.push(&chunk[..n]),
                Err(error) if error.kind() == ErrorKind::WouldBlock || error.kind() == ErrorKind::TimedOut => {
                    panic!("no {kind:?} frame arrived within {remaining:?}")
                }
                Err(error) => panic!("socket read failed: {error}"),
            }
        }
    }

    fn write_frame(peer: &UnixStream, frame: &PeerFrame) {
        let mut bytes = Vec::new();
        peer_encode(frame, &mut bytes);
        (&*peer).write_all(&bytes).unwrap();
    }

    fn regular(id: u32, ack: u32, data: &[u8]) -> PeerFrame {
        PeerFrame {
            kind: PeerType::Regular,
            id,
            ack,
            data: data.to_vec(),
        }
    }

    /// Frames leave in send order with consecutive ids, and inbound Regular frames are delivered and acked; an
    /// out-of-order inbound frame is answered with a ReplayRequest (FR-001, FR-004).
    #[test]
    fn frames_flow_in_order_with_acks() {
        let (io, inbound, peer, mut reader) = pair(Timings::default());
        io.send(b"one".to_vec());
        io.send(b"two".to_vec());
        let first = read_kind(&peer, &mut reader, PeerType::Regular);
        let second = read_kind(&peer, &mut reader, PeerType::Regular);
        assert_eq!(
            (first.id, first.ack, first.data.as_slice()),
            (1, 0, b"one".as_slice())
        );
        assert_eq!(
            (second.id, second.ack, second.data.as_slice()),
            (2, 0, b"two".as_slice())
        );

        write_frame(&peer, &regular(1, 0, b"hi"));
        assert_eq!(
            inbound.recv_timeout(Duration::from_secs(5)).unwrap(),
            Inbound::Message(b"hi".to_vec())
        );
        assert_eq!(read_kind(&peer, &mut reader, PeerType::Ack).ack, 1);

        // A second in-order frame carries the child's new ack in the frames it sends afterwards.
        io.send(b"three".to_vec());
        assert_eq!(read_kind(&peer, &mut reader, PeerType::Regular).ack, 1);

        write_frame(&peer, &regular(3, 0, b"skipped"));
        read_kind(&peer, &mut reader, PeerType::ReplayRequest);
        assert!(
            inbound.recv_timeout(Duration::from_millis(100)).is_err(),
            "an out-of-order frame is not delivered"
        );
        io.shutdown();
    }

    /// An idle connection keeps itself alive: the writer wakes on its own timer and sends KeepAlive (design §4.1).
    #[test]
    fn keepalives_flow_when_idle() {
        let (_io, _inbound, peer, mut reader) = pair(Timings {
            keepalive: Duration::from_millis(20),
        });
        read_kind(&peer, &mut reader, PeerType::KeepAlive);
    }

    /// Acknowledged frames leave the replay buffer: a ReplayRequest resends only what the peer has not acked (§4.1).
    #[test]
    fn a_replay_resends_only_unacknowledged_frames() {
        let (io, _inbound, peer, mut reader) = pair(Timings::default());
        io.send(b"a".to_vec());
        assert_eq!(read_kind(&peer, &mut reader, PeerType::Regular).id, 1);
        write_frame(
            &peer,
            &PeerFrame {
                kind: PeerType::Ack,
                id: 0,
                ack: 1,
                data: Vec::new(),
            },
        );
        io.send(b"b".to_vec());
        assert_eq!(read_kind(&peer, &mut reader, PeerType::Regular).id, 2);
        write_frame(
            &peer,
            &PeerFrame {
                kind: PeerType::ReplayRequest,
                id: 0,
                ack: 0,
                data: Vec::new(),
            },
        );
        let replayed = read_kind(&peer, &mut reader, PeerType::Regular);
        assert_eq!(
            (replayed.id, replayed.data.as_slice()),
            (2, b"b".as_slice()),
            "frame 1 was acknowledged"
        );
        io.shutdown();
    }

    /// Pause holds Regular frames — acks still flow — and Resume flushes them in order (design §4.1, C4).
    #[test]
    fn pause_holds_regular_frames_until_resume() {
        let (io, inbound, peer, mut reader) = pair(Timings::default());
        peer.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        write_frame(
            &peer,
            &PeerFrame {
                kind: PeerType::Pause,
                id: 0,
                ack: 0,
                data: Vec::new(),
            },
        );
        // The ack of this in-order frame proves the reader processed the Pause that preceded it.
        write_frame(&peer, &regular(1, 0, b"ping"));
        assert_eq!(
            inbound.recv_timeout(Duration::from_secs(5)).unwrap(),
            Inbound::Message(b"ping".to_vec())
        );
        assert_eq!(read_kind(&peer, &mut reader, PeerType::Ack).ack, 1);

        io.send(b"held".to_vec());
        let mut chunk = [0u8; 64];
        assert!(
            matches!((&peer).read(&mut chunk), Err(error) if error.kind() == ErrorKind::WouldBlock),
            "a paused writer sends nothing",
        );

        write_frame(
            &peer,
            &PeerFrame {
                kind: PeerType::Resume,
                id: 0,
                ack: 0,
                data: Vec::new(),
            },
        );
        peer.set_read_timeout(None).unwrap();
        let flushed = read_kind(&peer, &mut reader, PeerType::Regular);
        assert_eq!(
            (flushed.id, flushed.data.as_slice()),
            (1, b"held".as_slice())
        );
        io.shutdown();
    }

    /// C4: many threads share the one write queue, and the frames still leave with consecutive ids — no sender ever
    /// interleaves another's frame bytes or reorders the queue.
    #[test]
    fn concurrent_senders_stay_one_ordered_queue() {
        const SENDERS: usize = 8;
        const MESSAGES: usize = 64;
        let (io, _inbound, peer, mut reader) = pair(Timings::default());
        let mut threads = Vec::new();
        for sender in 0..SENDERS {
            let io = io.clone();
            threads.push(std::thread::spawn(move || {
                for message in 0..MESSAGES {
                    io.send(format!("{sender}:{message}").into_bytes());
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        let mut seen = Vec::new();
        for expected in 1..=(SENDERS * MESSAGES) as u32 {
            let frame = read_kind(&peer, &mut reader, PeerType::Regular);
            assert_eq!(
                frame.id, expected,
                "the write queue lost or reordered a frame"
            );
            seen.push(String::from_utf8(frame.data).unwrap());
        }
        seen.sort();
        let mut want: Vec<String> = (0..SENDERS)
            .flat_map(|sender| (0..MESSAGES).map(move |message| format!("{sender}:{message}")))
            .collect();
        want.sort();
        assert_eq!(seen, want);
        io.shutdown();
    }

    /// Disconnect and a plain EOF both close the inbound channel (design §4.2's socket-EOF path).
    #[test]
    fn disconnect_and_eof_close_the_inbound_channel() {
        let (_io, inbound, peer, _reader) = pair(Timings::default());
        write_frame(
            &peer,
            &PeerFrame {
                kind: PeerType::Disconnect,
                id: 0,
                ack: 0,
                data: Vec::new(),
            },
        );
        assert_eq!(
            inbound.recv_timeout(Duration::from_secs(5)).unwrap(),
            Inbound::Closed
        );

        let (_io, inbound, peer, _reader) = pair(Timings::default());
        drop(peer);
        assert_eq!(
            inbound.recv_timeout(Duration::from_secs(5)).unwrap(),
            Inbound::Closed
        );
    }
}
