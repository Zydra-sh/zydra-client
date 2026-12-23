// SPDX-License-Identifier: AGPL-3.0-only
//! A stand-in for the front door's `zydra` SSH subsystem, for the client's
//! tests on every OS: a russh server on 127.0.0.1 that answers each
//! subsystem channel by replaying a recorded server stream
//! (`tests/streams/*.bin`: the server's frames before deflate, back to
//! back; `tests/fake_server.rs` says what each holds and how they were
//! recorded).
//!
//! It behaves as the front door does where the client's choices matter:
//! - Every key offer is accepted unsigned and every signed key signs in,
//!   so the first key the client signs with decides the connection. The
//!   subsystem opens only for [`Setup::accepted`]; any other key's
//!   subsystem is refused as the front door refuses a key with no paid
//!   account: [`DEMO_HINT`] on stderr, exit status 1, the channel closed.
//! - A PTY request is counted ([`Seen::pty_channels`]) and a shell then
//!   prints [`TERMINAL_GREETING`] and ends, so a test sees whether the
//!   client opened a terminal session and when.
//! - The first client frame must be `Hello`. The answer is the stream's
//!   `Welcome` with the capabilities both sides have; with `DEFLATE`, the
//!   rest of the stream goes out deflated, sync-flushed after each frame.
//!   A stream that ends in `Close` then ends the channel as the relay does
//!   (exit status 0 for `NORMAL`, else 1); any other stream leaves it open.
//! - `Ping` gets its `Pong` (held back while [`FakeServer::hold_answers`]
//!   says so, as a link gone quiet), and a client's `Close` ends the
//!   channel with exit status 0.
//!
//! Credit is not enforced: the stream goes out at once. Every frame a
//! client sends is recorded ([`Seen::sessions`]). It depends only on
//! public crates (russh, tokio, `zydra-proto`).
#![allow(dead_code)]

use std::{
    collections::HashMap,
    net::{Shutdown, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use russh::{
    Channel, ChannelId,
    keys::{HashAlg, PrivateKey, PublicKey, ssh_key},
    server::{self, Auth, Msg, Session},
};
use tokio::{sync::mpsc, task::JoinHandle};
use zydra_proto::{
    Capability, Control, FrameReader, Message,
    control::{Close, close},
    deflate::Compressor,
};

/// The front door's refusal of a key without a paid account (its
/// `DEMO_HINT`).
pub const DEMO_HINT: &[u8] =
    b"The Zydra app connects to paid workspaces. Open your desktop in a terminal with ssh -t zydra.sh, or upgrade with ssh -t zydra.sh login.\r\n";
/// What a terminal session (PTY and shell) prints before it ends.
pub const TERMINAL_GREETING: &[u8] = b"fake front door: a terminal session\r\n";
/// The subsystem a client opens.
pub const SUBSYSTEM: &str = "zydra";
/// How long [`FakeServer::until`] waits. It bounds a failure.
pub const DEADLINE: Duration = Duration::from_secs(30);

/// An Ed25519 key made from `seed`: the same key on every run and OS.
pub fn key(seed: u8) -> PrivateKey {
    PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]))
}

/// `key`'s SHA-256 fingerprint as OpenSSH prints it (`SHA256:...`).
pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// Writes `key` to `dir/name` in OpenSSH's format, readable only by its
/// owner on Unix.
pub fn write_key(dir: &Path, name: &str, key: &PrivateKey) -> PathBuf {
    let path = dir.join(name);
    let encoded = key.to_openssh(ssh_key::LineEnding::LF).expect("encode the key");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path).expect("create the key file");
    std::io::Write::write_all(&mut file, encoded.as_bytes()).expect("write the key file");
    path
}

/// A recorded server stream: its frames as they were before deflate,
/// `Welcome` (or a lone `Close`) first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stream {
    frames: Vec<Vec<u8>>,
}

impl Stream {
    /// `tests/streams/<name>.bin`.
    pub fn load(name: &str) -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/streams").join(format!("{name}.bin"));
        Self::parse(&std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display())))
    }

    /// Splits `bytes` into frames; panics on bytes that are not whole
    /// frames.
    pub fn parse(mut bytes: &[u8]) -> Self {
        let mut reader = FrameReader::new();
        let mut frames = Vec::new();
        while let Some(frame) = reader.read(&mut bytes).expect("a stream of whole frames") {
            frames.push(Message::decode(&frame).expect("a decodable frame").expect("a known family").to_frame().expect("re-encodes"));
        }
        assert!(bytes.is_empty(), "a stream ends on a frame boundary");
        Self { frames }
    }

    pub fn from_frames(frames: Vec<Vec<u8>>) -> Self {
        Self { frames }
    }

    pub fn frames(&self) -> &[Vec<u8>] {
        &self.frames
    }

    /// The file's bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.frames.concat()
    }

    pub fn messages(&self) -> Vec<Message> {
        self.frames.iter().map(|frame| decode(frame)).collect()
    }
}

fn decode(mut frame: &[u8]) -> Message {
    let mut reader = FrameReader::new();
    let frame = reader.read(&mut frame).expect("one frame").expect("a whole frame");
    Message::decode(&frame).expect("a decodable frame").expect("a known family")
}

/// What the fake server serves.
pub struct Setup {
    /// The one key whose subsystem opens.
    pub accepted: PublicKey,
    /// What each opened subsystem replays, in the order they open; the
    /// last one serves every later subsystem too.
    pub streams: Vec<Stream>,
}

/// What the fake server saw, all connections together.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    /// TCP connections accepted.
    pub tcp_connections: usize,
    /// The fingerprint of each key that signed in, in order.
    pub signed: Vec<String>,
    /// The user name each of those signed in as.
    pub users: Vec<String>,
    /// Subsystems opened (the accepted key's).
    pub subsystems: usize,
    /// Subsystems refused with the demo hint.
    pub refusals: usize,
    /// PTY requests.
    pub pty_channels: usize,
    /// The messages each opened subsystem's client sent, in order.
    pub sessions: Vec<Vec<Message>>,
}

/// A running fake server; dropping it stops it.
pub struct FakeServer {
    pub address: SocketAddr,
    pub host_key: PublicKey,
    shared: Arc<Shared>,
    accept: JoinHandle<()>,
}

struct Shared {
    setup: Setup,
    seen: Mutex<Seen>,
    /// The output queue of each subsystem still replaying or open.
    live: Mutex<Vec<mpsc::UnboundedSender<Out>>>,
    /// A second handle on each accepted socket, to cut it.
    sockets: Mutex<Vec<std::net::TcpStream>>,
    /// While the server holds its answers: the `Pong`s it owes, with the
    /// queue each goes to.
    held: Mutex<Option<Vec<(mpsc::UnboundedSender<Out>, Vec<u8>)>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FakeServer {
    pub async fn start(setup: Setup) -> Self {
        assert!(!setup.streams.is_empty(), "at least one stream");
        let host = key(0xF0);
        let host_key = host.public_key().clone();
        let config = Arc::new(server::Config {
            keys: vec![host],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            inactivity_timeout: None,
            nodelay: true,
            ..Default::default()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind 127.0.0.1");
        let address = listener.local_addr().expect("the bound address");
        let shared = Arc::new(Shared { setup, seen: Mutex::default(), live: Mutex::default(), sockets: Mutex::default(), held: Mutex::default() });
        let accepting = shared.clone();
        let accept = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                lock(&accepting.seen).tcp_connections += 1;
                let Some(socket) = keep_a_handle(socket, &accepting) else { continue };
                let handler = Connection { shared: accepting.clone(), key: None, channels: HashMap::new() };
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(config, socket, handler).await {
                        let _ = running.await;
                    }
                });
            }
        });
        Self { address, host_key, shared, accept }
    }

    pub fn port(&self) -> u16 {
        self.address.port()
    }

    /// The host key as a `known_hosts` line for `[127.0.0.1]:port`.
    pub fn known_hosts(&self) -> String {
        format!("[127.0.0.1]:{} {}\n", self.port(), self.host_key.to_openssh().expect("encode the host key"))
    }

    pub fn seen(&self) -> Seen {
        lock(&self.shared.seen).clone()
    }

    /// Waits until `done` holds of what the server saw, at most
    /// [`DEADLINE`]; panics naming `what` after that.
    pub async fn until(&self, what: &str, done: impl Fn(&Seen) -> bool) -> Seen {
        let deadline = Instant::now() + DEADLINE;
        loop {
            let seen = self.seen();
            if done(&seen) {
                return seen;
            }
            assert!(Instant::now() < deadline, "no {what} within {DEADLINE:?}; the server saw {seen:#?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Sends `message` on every open subsystem after what it replayed:
    /// for frames no recording holds, such as hostile text.
    pub fn send(&self, message: &Message) {
        let frame = message.to_frame().expect("a message that fits a frame");
        lock(&self.shared.live).retain(|out| out.send(Out::Frame(frame.clone())).is_ok());
    }

    /// Cuts every connection as a network that went away does: no SSH
    /// message, the sockets shut down.
    pub fn drop_connections(&self) {
        for socket in lock(&self.shared.sockets).drain(..) {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    /// Holds every `Pong` back (`true`), as a link that went quiet does,
    /// or sends the ones held and answers at once again (`false`).
    pub fn hold_answers(&self, hold: bool) {
        let mut held = lock(&self.shared.held);
        match (hold, held.take()) {
            (true, owed) => *held = Some(owed.unwrap_or_default()),
            (false, Some(owed)) => {
                for (queue, frame) in owed {
                    let _ = queue.send(Out::Frame(frame));
                }
            }
            (false, None) => {}
        }
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.accept.abort();
        self.drop_connections();
    }
}

/// Keeps a second handle on `socket` in `shared.sockets`, so
/// `drop_connections` can shut it down.
fn keep_a_handle(socket: tokio::net::TcpStream, shared: &Shared) -> Option<tokio::net::TcpStream> {
    let socket = socket.into_std().ok()?;
    let handle = socket.try_clone().ok()?;
    let socket = tokio::net::TcpStream::from_std(socket).ok()?;
    lock(&shared.sockets).push(handle);
    Some(socket)
}

/// What a subsystem's writer sends next.
enum Out {
    Frame(Vec<u8>),
    /// The exit status, EOF and close: the channel's end.
    End(u32),
}

/// One SSH connection.
struct Connection {
    shared: Arc<Shared>,
    /// The key that signed in.
    key: Option<PublicKey>,
    channels: HashMap<ChannelId, Served>,
}

enum Served {
    /// Open, nothing started.
    Idle,
    /// The subsystem of `session` (an index of `Seen::sessions`): reading
    /// the client's frames; `out` once its `Hello` came.
    Subsystem { session: usize, stream: Stream, reader: FrameReader, out: Option<mpsc::UnboundedSender<Out>> },
    /// Refused, a terminal session, or ended.
    Done,
}

impl server::Handler for Connection {
    type Error = russh::Error;

    async fn auth_publickey(&mut self, user: &str, verified: server::VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        let mut seen = lock(&self.shared.seen);
        seen.signed.push(fingerprint(verified.public_key));
        seen.users.push(user.to_owned());
        drop(seen);
        self.key = Some(verified.public_key.clone());
        Ok(Auth::Accept)
    }

    async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: server::ChannelOpenHandle, _session: &mut Session) -> Result<(), Self::Error> {
        // The handler serves the channel through its callbacks and the
        // session's handle; the channel object itself is not read.
        self.channels.insert(channel.id(), Served::Idle);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _pixel_width: u32,
        _pixel_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        lock(&self.shared.seen).pty_channels += 1;
        session.channel_success(channel)
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        self.channels.insert(channel, Served::Done);
        session.channel_success(channel)?;
        let handle = session.handle();
        tokio::spawn(async move {
            let _ = handle.data(channel, TERMINAL_GREETING.to_vec()).await;
            end(&handle, channel, 0).await;
        });
        Ok(())
    }

    async fn exec_request(&mut self, channel: ChannelId, _command: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        session.channel_failure(channel)
    }

    async fn subsystem_request(&mut self, channel: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        if name != SUBSYSTEM || !matches!(self.channels.get(&channel), Some(Served::Idle)) {
            return session.channel_failure(channel);
        }
        session.channel_success(channel)?;
        if self.key.as_ref() != Some(&self.shared.setup.accepted) {
            lock(&self.shared.seen).refusals += 1;
            self.channels.insert(channel, Served::Done);
            let handle = session.handle();
            tokio::spawn(async move {
                let _ = handle.extended_data(channel, 1, DEMO_HINT.to_vec()).await;
                end(&handle, channel, 1).await;
            });
            return Ok(());
        }
        let (session_index, stream) = {
            let mut seen = lock(&self.shared.seen);
            let streams = &self.shared.setup.streams;
            let stream = streams[seen.subsystems.min(streams.len() - 1)].clone();
            seen.subsystems += 1;
            seen.sessions.push(Vec::new());
            (seen.sessions.len() - 1, stream)
        };
        self.channels.insert(channel, Served::Subsystem { session: session_index, stream, reader: FrameReader::new(), out: None });
        Ok(())
    }

    async fn data(&mut self, channel: ChannelId, mut data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        let Some(Served::Subsystem { session: index, stream, reader, out }) = self.channels.get_mut(&channel) else {
            return Ok(());
        };
        let mut ended = false;
        while !ended {
            let message = match reader.read(&mut data) {
                Ok(Some(frame)) => Message::decode(&frame).ok().flatten(),
                Ok(None) => break,
                // The front door closes on a frame it cannot read.
                Err(_) => {
                    ended = true;
                    None
                }
            };
            if let Some(message) = &message {
                lock(&self.shared.seen).sessions[*index].push(message.clone());
            }
            match (out.as_ref(), message) {
                (None, Some(Message::Control(Control::Hello(hello)))) => {
                    let queue = replay(stream, &hello.capabilities, session.handle(), channel);
                    lock(&self.shared.live).push(queue.clone());
                    *out = Some(queue);
                }
                (None, _) => {
                    let (queue, written) = mpsc::unbounded_channel();
                    tokio::spawn(write(session.handle(), channel, false, written));
                    let close = Close { code: close::PROTOCOL_ERROR, reason: "the first frame must be Hello".into() };
                    let _ = queue.send(Out::Frame(Message::Control(Control::Close(close)).to_frame().expect("a small frame")));
                    let _ = queue.send(Out::End(1));
                    ended = true;
                }
                (Some(queue), Some(Message::Control(Control::Ping(nonce)))) => {
                    let frame = Message::Control(Control::Pong(nonce)).to_frame().expect("a small frame");
                    match lock(&self.shared.held).as_mut() {
                        Some(owed) => owed.push((queue.clone(), frame)),
                        None => {
                            let _ = queue.send(Out::Frame(frame));
                        }
                    }
                }
                (Some(queue), Some(Message::Control(Control::Close(_)))) => {
                    let _ = queue.send(Out::End(0));
                    ended = true;
                }
                (Some(queue), None) if ended => {
                    let _ = queue.send(Out::End(1));
                }
                _ => {}
            }
        }
        if ended {
            self.channels.insert(channel, Served::Done);
        }
        Ok(())
    }
}

/// Starts the writer of a subsystem whose client said hello with
/// `offered`, and queues the stream: the `Welcome` with the capabilities
/// both sides have, then the rest, then the channel's end when the stream
/// ends in `Close`.
fn replay(stream: &Stream, offered: &[Capability], handle: server::Handle, channel: ChannelId) -> mpsc::UnboundedSender<Out> {
    let messages = stream.messages();
    let mut deflate = false;
    let mut frames = stream.frames().to_vec();
    if let Some(Message::Control(Control::Welcome(recorded))) = messages.first() {
        let mut welcome = recorded.clone();
        welcome.capabilities.retain(|capability| offered.contains(capability));
        deflate = welcome.capabilities.contains(&Capability::DEFLATE);
        frames[0] = Message::Control(Control::Welcome(welcome)).to_frame().expect("a small frame");
    }
    let (queue, written) = mpsc::unbounded_channel();
    tokio::spawn(write(handle, channel, deflate, written));
    for frame in frames {
        let _ = queue.send(Out::Frame(frame));
    }
    if let Some(Message::Control(Control::Close(close))) = messages.last() {
        let _ = queue.send(Out::End(u32::from(close.code != close::NORMAL)));
    }
    queue
}

/// Writes a subsystem's frames in order: the first as it is, the rest
/// deflated when `deflate`.
async fn write(handle: server::Handle, channel: ChannelId, deflate: bool, mut queue: mpsc::UnboundedReceiver<Out>) {
    let mut compressor = deflate.then(Compressor::new);
    let mut first = true;
    while let Some(out) = queue.recv().await {
        match out {
            Out::Frame(frame) => {
                let bytes = match compressor.as_mut().filter(|_| !first) {
                    Some(compressor) => {
                        let mut deflated = Vec::new();
                        compressor.compress(&frame, &mut deflated);
                        deflated
                    }
                    None => frame,
                };
                first = false;
                if handle.data(channel, bytes).await.is_err() {
                    return;
                }
            }
            Out::End(status) => return end(&handle, channel, status).await,
        }
    }
}

/// Ends a channel as the front door does: exit status, EOF, close.
async fn end(handle: &server::Handle, channel: ChannelId, status: u32) {
    let _ = handle.exit_status_request(channel, status).await;
    let _ = handle.eof(channel).await;
    let _ = handle.close(channel).await;
}
