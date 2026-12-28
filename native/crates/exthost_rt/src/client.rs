//! The rpcProtocol envelope layer over the one ordered write queue (design §4.1): request ids, JSON and binary
//! buffer arguments, replies, reply errors and cancels — the parent's own envelopes byte for byte (FR-001).

use std::collections::HashMap;

use serde_json::Value;

use crate::io::Io;
use crate::protocol::rpc::{self, Arg, Message, Reply};

/// A host call's result, stored by `handle` until `take_result`: `Err(None)` is ReplyErrEmpty.
pub type CallResult = Result<Reply, Option<Value>>;

/// What `handle` made of one inbound Regular payload.
#[derive(Debug)]
pub enum Received {
    /// A request or a cancel for the dispatcher to serve; the request was already Acknowledged to the peer.
    Dispatch(Message),
    /// A reply to a request of ours, stored for `take_result`; the id tells the session which of its
    /// callers (the guest's RPC queue of W5 included) settles.
    Reply(u32),
    /// The peer acknowledged a cancellable request of ours (`_receiveRequest` on its side).
    Acknowledged,
}

/// The child's rpcProtocol state: the write queue, the ids of the requests it sent, and the answers that arrived.
/// One thread owns it — the JS thread of design §5.1 — so request ids need no atomics.
pub struct Client {
    io: Io,
    next_req: u32,
    results: HashMap<u32, CallResult>,
}

impl Client {
    pub fn new(io: Io) -> Self {
        Client {
            io,
            next_req: 0,
            results: HashMap::new(),
        }
    }

    /// Queues a request and returns its id for `take_result`/`cancel`. `cancellable` maps to the
    /// `*WithCancellation` message types, as `rpcProtocol._remoteCall` sends them.
    pub fn request(&mut self, rpc_id: u8, method: &str, args: Vec<Arg>, cancellable: bool) -> u32 {
        self.next_req += 1;
        let req = self.next_req;
        self.io.send(rpc::encode(&Message::Request {
            req,
            rpc_id,
            method: method.into(),
            args,
            cancellable,
        }));
        req
    }

    /// Cancels an in-flight cancellable request of ours (`raceCancellation`'s timeout path).
    pub fn cancel(&mut self, req: u32) {
        self.io.send(rpc::encode(&Message::Cancel { req }));
    }

    /// Answers a request the parent made; `Reply` carries the binary-buffer shapes unchanged.
    pub fn reply(&self, req: u32, value: Reply) {
        self.io.send(rpc::encode(&Message::ReplyOk { req, value }));
    }

    /// A serialized error (`{$isError, name, message, stack}`), or None for ReplyErrEmpty.
    pub fn reply_err(&self, req: u32, error: Option<Value>) {
        self.io.send(rpc::encode(&Message::ReplyErr { req, error }));
    }

    /// Decodes one inbound Regular payload. Replies to our requests are stored for `take_result`; requests and
    /// cancels go to the dispatcher, every request Acknowledged first — as the parent acknowledges each request of
    /// the child's, and as `rpcProtocol._receiveRequest` does for cancellable ones.
    pub fn handle(&mut self, data: &[u8]) -> anyhow::Result<Received> {
        match rpc::decode(data)? {
            Message::ReplyOk { req, value } => {
                self.results.insert(req, Ok(value));
                Ok(Received::Reply(req))
            }
            Message::ReplyErr { req, error } => {
                self.results.insert(req, Err(error));
                Ok(Received::Reply(req))
            }
            Message::Acknowledged { .. } => Ok(Received::Acknowledged),
            message @ Message::Request { req, .. } => {
                self.io.send(rpc::encode(&Message::Acknowledged { req }));
                Ok(Received::Dispatch(message))
            }
            message @ Message::Cancel { .. } => Ok(Received::Dispatch(message)),
        }
    }

    /// The host's answer to `req`, once it arrived.
    pub fn take_result(&mut self, req: u32) -> Option<CallResult> {
        self.results.remove(&req)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};

    use exthost::frame::{
        FrameReader as PeerReader, FrameType as PeerType, encode_frame as peer_encode,
    };
    use exthost::rpc::{
        self as peer_rpc, Arg as PeerArg, Message as PeerMessage, Reply as PeerReply,
    };
    use exthost::{ExtensionHost, Inbox, Incoming};
    use serde_json::json;

    use super::*;
    use crate::io::{Inbound, Timings};

    /// The raw peer end with the parent's codecs, numbering the frames it sends like a real endpoint: the child's
    /// reader drops frames whose id is not the next in sequence, so the harness must count.
    struct Peer {
        stream: UnixStream,
        reader: PeerReader,
        next_id: u32,
    }

    impl Peer {
        /// The next Regular frame from the child (frame-level acks skipped), decoded with the parent's rpc codec.
        fn read_message(&mut self) -> PeerMessage {
            let mut chunk = [0u8; 64 * 1024];
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                while let Some(frame) = self.reader.next_frame().unwrap() {
                    if frame.kind == PeerType::Regular {
                        return peer_rpc::decode(&frame.data).unwrap();
                    }
                }
                // Bound the blocking read by the remaining deadline: without a socket timeout a missing
                // frame on a still-open socket hangs the test process instead of failing it.
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(!remaining.is_zero(), "no Regular frame arrived");
                self.stream.set_read_timeout(Some(remaining)).unwrap();
                match (&self.stream).read(&mut chunk) {
                    Ok(0) => panic!("the child closed the socket"),
                    Ok(n) => self.reader.push(&chunk[..n]),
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

        fn write_message(&mut self, message: &PeerMessage) {
            self.next_id += 1;
            let mut data = Vec::new();
            peer_encode(
                &exthost::frame::Frame {
                    kind: PeerType::Regular,
                    id: self.next_id,
                    ack: 0,
                    data: peer_rpc::encode(message),
                },
                &mut data,
            );
            (&self.stream).write_all(&data).unwrap();
        }
    }

    /// The child on one end of a socket pair, the peer with the parent's codecs on the other.
    fn pair() -> (Client, Receiver<Inbound>, Peer) {
        let (stream, peer) = UnixStream::pair().unwrap();
        let (io, inbound) = Io::over_with(stream.try_clone().unwrap(), stream, Timings::default());
        (
            Client::new(io),
            inbound,
            Peer {
                stream: peer,
                reader: PeerReader::default(),
                next_id: 0,
            },
        )
    }

    /// Feed the child one inbound payload and return what `handle` made of it.
    fn deliver(
        client: &mut Client,
        inbound: &Receiver<Inbound>,
        message: &PeerMessage,
        peer: &mut Peer,
    ) -> Received {
        peer.write_message(message);
        let Inbound::Message(data) = inbound.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("the child closed")
        };
        client.handle(&data).unwrap()
    }

    /// FR-001 proof: the parent's real reader/writer machinery (`ExtensionHost::silent`) speaks to the Rust child
    /// unmodified — the child's request decodes under the parent's codec and the parent's reply lands in
    /// `take_result`.
    #[test]
    fn the_parent_loopback_speaks_to_the_child() {
        let (host, peer) = ExtensionHost::silent(Inbox::default());
        let (io, inbound) = Io::over(peer.try_clone().unwrap(), peer);
        let mut client = Client::new(io);

        let req = client.request(9, "$test_latency", vec![Arg::Json(json!(42))], false);
        let Some(Incoming::Message(bytes)) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!("the parent heard nothing")
        };
        assert_eq!(
            exthost::rpc::decode(&bytes).unwrap(),
            PeerMessage::Request {
                req,
                rpc_id: 9,
                method: "$test_latency".into(),
                args: vec![PeerArg::Json(json!(42))],
                cancellable: false
            },
        );

        host.send(exthost::rpc::encode(&PeerMessage::ReplyOk {
            req,
            value: PeerReply::Json(json!({"pong": true})),
        }));
        let Inbound::Message(data) = inbound.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("the child heard nothing")
        };
        assert!(matches!(client.handle(&data).unwrap(), Received::Reply(_)));
        assert_eq!(
            client.take_result(req),
            Some(Ok(Reply::Json(json!({"pong": true}))))
        );
    }

    /// Requests leave with monotonically increasing ids in call order, binary-buffer arguments surviving the
    /// parent's decode byte for byte (FR-001, FR-004).
    #[test]
    fn requests_carry_ids_and_buffers_in_order() {
        let (mut client, _inbound, mut peer) = pair();
        let first = client.request(2, "$plain", vec![Arg::Json(json!(1))], false);
        let second = client.request(
            3,
            "$mixed",
            vec![
                Arg::Buffer(vec![0, 1, 255]),
                Arg::JsonWithBuffers {
                    json: json!({"bytes": {"$$ref$$": 0}}),
                    buffers: vec![b"blob".to_vec()],
                },
                Arg::Undefined,
            ],
            true,
        );
        assert_eq!((first, second), (1, 2));
        assert_eq!(
            peer.read_message(),
            PeerMessage::Request {
                req: 1,
                rpc_id: 2,
                method: "$plain".into(),
                args: vec![PeerArg::Json(json!(1))],
                cancellable: false
            },
        );
        assert_eq!(
            peer.read_message(),
            PeerMessage::Request {
                req: 2,
                rpc_id: 3,
                method: "$mixed".into(),
                args: vec![
                    PeerArg::Buffer(vec![0, 1, 255]),
                    PeerArg::JsonWithBuffers {
                        json: json!({"bytes": {"$$ref$$": 0}}),
                        buffers: vec![b"blob".to_vec()]
                    },
                    PeerArg::Undefined,
                ],
                cancellable: true,
            },
        );
    }

    /// Every reply shape decodes into `take_result`: empty, buffer, JSON with buffers, error and empty error.
    #[test]
    fn replies_and_errors_land_in_take_result() {
        let (mut client, inbound, mut peer) = pair();
        let mut cases: Vec<(u32, PeerMessage, CallResult)> = Vec::new();
        let mut case = |client: &mut Client,
                        method: &str,
                        answer: fn(u32) -> PeerMessage,
                        want: CallResult| {
            let req = client.request(1, method, vec![], false);
            cases.push((req, answer(req), want));
        };
        case(
            &mut client,
            "$a",
            |req| PeerMessage::ReplyOk {
                req,
                value: PeerReply::Empty,
            },
            Ok(Reply::Empty),
        );
        case(
            &mut client,
            "$b",
            |req| PeerMessage::ReplyOk {
                req,
                value: PeerReply::Buffer(vec![9, 8]),
            },
            Ok(Reply::Buffer(vec![9, 8])),
        );
        case(
            &mut client,
            "$c",
            |req| PeerMessage::ReplyOk {
                req,
                value: PeerReply::JsonWithBuffers {
                    json: json!([{"$$ref$$": 0}]),
                    buffers: vec![vec![7]],
                },
            },
            Ok(Reply::JsonWithBuffers {
                json: json!([{"$$ref$$": 0}]),
                buffers: vec![vec![7]],
            }),
        );
        case(
            &mut client,
            "$d",
            |req| PeerMessage::ReplyErr {
                req,
                error: Some(json!({"$isError": true, "message": "boom"})),
            },
            Err(Some(json!({"$isError": true, "message": "boom"}))),
        );
        case(
            &mut client,
            "$e",
            |req| PeerMessage::ReplyErr { req, error: None },
            Err(None),
        );
        let mut wants = Vec::new();
        for (req, answer, want) in cases {
            peer.write_message(&answer);
            let Inbound::Message(data) = inbound.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                panic!("the child closed")
            };
            assert!(matches!(client.handle(&data).unwrap(), Received::Reply(_)));
            wants.push((req, want));
        }
        for (req, want) in wants {
            assert_eq!(client.take_result(req), Some(want));
        }
    }

    /// An inbound request is Acknowledged to the peer before the dispatcher sees it (the parent's own order), and a
    /// cancel reaches the dispatcher untouched (design §5.4's registry hooks in here).
    #[test]
    fn inbound_requests_are_acknowledged_then_dispatched() {
        let (mut client, inbound, mut peer) = pair();
        let request = PeerMessage::Request {
            req: 41,
            rpc_id: 5,
            method: "$initializeWorkspace".into(),
            args: vec![PeerArg::Json(json!({}))],
            cancellable: true,
        };
        let received = deliver(&mut client, &inbound, &request, &mut peer);
        assert_eq!(peer.read_message(), PeerMessage::Acknowledged { req: 41 });
        let Received::Dispatch(Message::Request {
            req,
            method,
            cancellable,
            ..
        }) = received
        else {
            panic!("a request dispatches")
        };
        assert_eq!(
            (req, method.as_str(), cancellable),
            (41, "$initializeWorkspace", true)
        );

        let received = deliver(
            &mut client,
            &inbound,
            &PeerMessage::Cancel { req: 41 },
            &mut peer,
        );
        assert!(matches!(
            received,
            Received::Dispatch(Message::Cancel { req: 41 })
        ));
    }

    /// The child's own reply and cancel envelopes decode under the parent's codec (FR-001).
    #[test]
    fn replies_and_cancels_match_the_parents_codec() {
        let (mut client, _inbound, mut peer) = pair();
        client.reply(
            7,
            Reply::JsonWithBuffers {
                json: json!({"cell": {"$$ref$$": 0}}),
                buffers: vec![vec![1, 2, 3]],
            },
        );
        client.reply_err(
            8,
            Some(json!({"$isError": true, "name": "Error", "message": "no"})),
        );
        client.reply_err(9, None);
        let req = client.request(4, "$soon", vec![], true);
        client.cancel(req);
        assert_eq!(
            peer.read_message(),
            PeerMessage::ReplyOk {
                req: 7,
                value: PeerReply::JsonWithBuffers {
                    json: json!({"cell": {"$$ref$$": 0}}),
                    buffers: vec![vec![1, 2, 3]]
                }
            },
        );
        assert_eq!(
            peer.read_message(),
            PeerMessage::ReplyErr {
                req: 8,
                error: Some(json!({"$isError": true, "name": "Error", "message": "no"}))
            }
        );
        assert_eq!(
            peer.read_message(),
            PeerMessage::ReplyErr {
                req: 9,
                error: None
            }
        );
        assert!(matches!(
            peer.read_message(),
            PeerMessage::Request {
                req: 1,
                cancellable: true,
                ..
            }
        ));
        assert_eq!(peer.read_message(), PeerMessage::Cancel { req: 1 });
    }

    /// An inbound Acknowledged for a cancellable request of ours is consumed, not stored as a result.
    #[test]
    fn acknowledged_is_not_a_result() {
        let (mut client, inbound, mut peer) = pair();
        let req = client.request(6, "$cancellable", vec![], true);
        peer.write_message(&PeerMessage::Acknowledged { req });
        let Inbound::Message(data) = inbound.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("the child closed")
        };
        assert!(matches!(
            client.handle(&data).unwrap(),
            Received::Acknowledged
        ));
        assert_eq!(client.take_result(req), None);
    }
}
