// SPDX-License-Identifier: AGPL-3.0-only
//! The network thread: one tokio runtime that opens the transport, runs
//! [`zydra_proto::client::Session`] and follows the reconnect policy, and
//! talks to the UI thread over channels. Also `--dump` and the log.
//!
//! The UI reads the mirror and encodes its own input through [`Net`]
//! (both lock the session briefly); the network thread feeds the server's
//! bytes, writes what the session queued (Pong, Credit, Resync) and the
//! UI's frames, and reports each batch with [`Update::Batch`].
//!
//! Reconnect policy (from the web app's `net/connection.ts` minus its HTTP
//! probe): `GOING_AWAY` reconnects after 1 s and `RESTARTING` (the desktop
//! the client's menu restarted) after 250 ms, neither counting a failure;
//! `NORMAL`, `UNAVAILABLE`,
//! `OVERLOADED`, `TIMEOUT` and a dropped connection back off 1, 2, 4, 8,
//! 16, 30 s; `UNAUTHORIZED`, `LEFT`, `SHUTTING_DOWN`, codes 1 to 4 and
//! unknown codes stop with the reason. A Welcome resets the back-off.
//! Nothing ever opens a terminal session but [`Command::Passthrough`].
//!
//! A link that goes quiet is noticed by the client itself, sooner than
//! SSH's keepalive (15 s, 4 times): the desktop pings every viewer every
//! 2 s, and after [`PROBE_AFTER`] without a byte the client pings too (a
//! local desktop pings no one). After [`QUIET_AFTER`] the UI hears
//! [`Update::Quiet`] and says so on the bar; after [`GIVE_UP_AFTER`] the
//! connection counts as dropped and a new one is made.
//!
//! A new connection's session takes the old one's place at once, but a
//! session that held a desktop stays in [`Shared::held`] until the UI
//! lets it go ([`Net::release_held`]): the UI keeps drawing that desktop
//! while the new connection catches up ([`Net::with_shown`]).

use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use zydra_proto::client::{Events, Framing, SendError, Session};
use zydra_proto::control::{self, Close, Hello, close};
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{Content, Scene};
use zydra_proto::{Capability, Control, Input, InputEvent, Message, Screen};

use crate::cli::Args;
use crate::config::Remembered;
use crate::frame::CellText;
use crate::login;
use crate::transport::{self, Opened, Passthrough, Plan, PtyRequest, SignAs, Stop, Transport, TtyPrompt};

const BACKOFF_SECONDS: [u64; 6] = [1, 2, 4, 8, 16, 30];
const GOING_AWAY: Duration = Duration::from_secs(1);
/// The relay closes with `RESTARTING` once the desktop stopped; the new
/// connection waits until it is back.
const RESTARTING: Duration = Duration::from_millis(250);
/// The client pings a connection it heard nothing from for this long.
const PROBE_AFTER: Duration = Duration::from_secs(2);
/// Nothing heard for this long: the bar says the link went quiet. The
/// desktop's own pings come every 2 s and the client's after
/// [`PROBE_AFTER`], so a link that works is never this quiet.
const QUIET_AFTER: Duration = Duration::from_secs(4);
/// Nothing heard for this long: the connection is given up and a new one
/// made, as for a dropped one. A stalled TCP connection (a lossy link, a
/// network that changed under it) often never recovers, and a fresh one
/// connects at once.
const GIVE_UP_AFTER: Duration = Duration::from_secs(20);
/// How often the client looks at how long the link was quiet.
const LIVENESS_STEP: Duration = Duration::from_millis(500);
/// How often a hidden source returns some of the pictures' credit it
/// keeps back: often enough that the relay never takes it for a client
/// that stopped reading (`RelayConfig::stall`, 60 s), and so its desktop
/// sends about one picture each time.
const HEARTBEAT: Duration = Duration::from_secs(10);
const HEARTBEAT_CREDIT: u64 = 256 << 10;

/// What the client does after a connection ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Next {
    Retry(Duration),
    Stop,
}

/// Why a connection the client retries ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cause {
    /// The connection dropped without a `Close`: the network went away.
    Lost,
    /// The server closed with this code.
    Closed(u16),
    /// No connection could be made.
    Unreachable,
}

/// Failed attempts since the last Welcome.
#[derive(Clone, Copy, Debug, Default)]
pub struct Backoff {
    failures: usize,
}

impl Backoff {
    fn next(&mut self) -> Duration {
        let seconds = BACKOFF_SECONDS[self.failures.min(BACKOFF_SECONDS.len() - 1)];
        self.failures += 1;
        Duration::from_secs(seconds)
    }

    fn reset(&mut self) {
        self.failures = 0;
    }
}

/// The policy for a `Close` from the server (or one the session sent for
/// the server's protocol error), or for a dropped connection (`None`).
pub fn after_end(code: Option<u16>, backoff: &mut Backoff) -> Next {
    match code {
        None => Next::Retry(backoff.next()),
        Some(close::GOING_AWAY) => Next::Retry(GOING_AWAY),
        Some(close::RESTARTING) => Next::Retry(RESTARTING),
        Some(close::NORMAL | close::UNAVAILABLE | close::OVERLOADED | close::TIMEOUT) => Next::Retry(backoff.next()),
        Some(_) => Next::Stop,
    }
}

/// From the UI to the network thread.
#[derive(Debug)]
pub enum Command {
    /// A frame [`Net::send`] encoded for session `generation`; dropped if a
    /// reconnect started a newer session meanwhile.
    Frame { generation: u64, bytes: Vec<u8> },
    /// The viewer's size: for the next Hello, and as a `Resize` input to a
    /// session past its Welcome (the network thread sends it, so a size
    /// that changes between Hello and Welcome is not lost).
    Viewer(Screen),
    /// Connect again now (the local menu's Reconnect, or after
    /// passthrough ended).
    Reconnect,
    /// The user asked for a terminal session.
    Passthrough(PtyRequest),
    /// The demo from the first-run prompt: a terminal session signed with
    /// the client's own key alone, made first if missing (`crate::login`).
    Demo(PtyRequest),
    /// `zydra login`: a terminal session as the key code's user, signed
    /// with the client's own key alone, which becomes the remembered key.
    Login { code: String, pty: PtyRequest },
    /// The UI shows this source (`true`) or another one. A hidden source
    /// keeps its session: the scene and panes go on (its notifications).
    /// Its pixel windows' pictures are paced down to a heartbeat by keeping
    /// their credit back (`zydra_proto::flow`), which the cloud's relay
    /// honours. The local desktop (here or through `zydra ssh`) counts no
    /// credit; it paces by `TileShown`, which a hidden source never sends,
    /// so it sends a picture per window at most every 100 ms
    /// (`mux::capture`'s `SHOWN_TIMEOUT`). Shown again, the credit goes
    /// back at once.
    Shown(bool),
    /// Close and end the thread.
    Quit,
}

/// From the network thread to the UI. Server text arrives as [`CellText`].
pub enum Update {
    Connecting,
    /// One feed's events; read the mirror through [`Net::with_session`].
    /// The first batch of a connection holds the Welcome.
    Batch {
        events: Events,
        generation: u64,
        /// On the batch that brought the connection's first scene (or
        /// provider): the ids of the notifications it held, which the
        /// desktop had before the client connected. The UI reads the
        /// mirror after this feed and those behind it, so the mirror alone
        /// cannot tell these from notifications that came right after
        /// (`Sources::first_scene`).
        history: Option<Vec<u64>>,
    },
    /// Every key was refused: show the hint and ask (demo, `zydra login`,
    /// quit). Nothing opened.
    Refused { hint: CellText, status: Option<u32> },
    /// No key to offer at all.
    NoKey,
    /// The user name is a share or key code, which only a terminal session
    /// takes.
    CodeUser,
    /// Reconnecting after `after`; keep drawing the last desktop.
    Retrying { after: Duration, reason: CellText, cause: Cause },
    /// The server closed and the policy stops (`UNAUTHORIZED`: show
    /// "Enter: open the terminal session, q: quit").
    Stopped { code: Option<u16>, reason: CellText },
    /// The connection cannot be made without the user (a host key refused,
    /// no network with retries off).
    Failed { message: CellText },
    /// The terminal session the user asked for.
    Passthrough(Passthrough),
    /// The connection went quiet (`true`: nothing heard for
    /// [`QUIET_AFTER`]) or was heard from again (`false`).
    Quiet(bool),
}

impl fmt::Debug for Update {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connecting => f.write_str("Connecting"),
            Self::Batch { generation, .. } => write!(f, "Batch({generation})"),
            Self::Refused { hint, status } => write!(f, "Refused({:?}, {status:?})", hint.as_str()),
            Self::NoKey => f.write_str("NoKey"),
            Self::CodeUser => f.write_str("CodeUser"),
            Self::Retrying { after, reason, cause } => write!(f, "Retrying({after:?}, {cause:?}, {:?})", reason.as_str()),
            Self::Stopped { code, reason } => write!(f, "Stopped({code:?}, {:?})", reason.as_str()),
            Self::Failed { message } => write!(f, "Failed({:?})", message.as_str()),
            Self::Passthrough(_) => f.write_str("Passthrough"),
            Self::Quiet(quiet) => write!(f, "Quiet({quiet})"),
        }
    }
}

/// What the Hello says besides the viewer size.
#[derive(Clone, Debug)]
pub struct NetOptions {
    pub viewer: Screen,
    pub capabilities: Vec<Capability>,
    /// Follow the reconnect policy; `--dump` stops at the first end.
    pub retry: bool,
    /// `zydra login`: connect only once the user picks the desktop; the
    /// UI asks for the key code first.
    pub sign_in_first: bool,
}

/// The session and the number of the connection it belongs to.
pub struct Shared {
    pub session: Session,
    pub generation: u64,
    /// The last session that held a desktop, once a newer connection
    /// started, until the UI lets it go ([`Net::release_held`]).
    held: Option<Session>,
}

/// The UI's handle on the network thread.
pub struct Net {
    commands: mpsc::UnboundedSender<Command>,
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
}

impl Net {
    pub fn spawn(plan: Plan, options: NetOptions, notify: impl FnMut(Update) + Send + 'static) -> io::Result<Self> {
        let (commands, receiver) = mpsc::unbounded_channel();
        let shared = Arc::new(Mutex::new(Shared { session: Session::new(Framing::Stream), generation: 0, held: None }));
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new().name("zydra-net".into()).spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(error) => {
                    log(format_args!("network runtime: {error}"));
                    return;
                }
            };
            let mut worker = Worker { plan, options, shared: thread_shared, commands: receiver, notify: Box::new(notify), backoff: Backoff::default(), hidden: false };
            runtime.block_on(worker.run());
        })?;
        Ok(Self { commands, shared, thread: Some(thread) })
    }

    /// Encodes `message` (the caller's input, stamped with the revisions it
    /// drew, or a Ping or Close) and queues it for the server.
    pub fn send(&self, message: Message) -> Result<(), SendError> {
        let mut shared = self.shared.lock().expect("session lock");
        let bytes = shared.session.encode(message)?;
        let generation = shared.generation;
        drop(shared);
        let _ = self.commands.send(Command::Frame { generation, bytes });
        Ok(())
    }

    pub fn with_session<R>(&self, read: impl FnOnce(&Session) -> R) -> R {
        read(&self.shared.lock().expect("session lock").session)
    }

    /// Reads the session whose desktop the screen shows: with `held`, the
    /// last one that held a desktop while a newer connection catches up
    /// (the current one while none is held, as before the first
    /// reconnect, or while the dropped connection waits to be made again).
    pub fn with_shown<R>(&self, held: bool, read: impl FnOnce(&Session) -> R) -> R {
        let shared = self.shared.lock().expect("session lock");
        read(shared.held.as_ref().filter(|_| held).unwrap_or(&shared.session))
    }

    /// The UI shows the current connection's desktop (or nothing) from now
    /// on: the session held for it goes.
    pub fn release_held(&self) {
        self.shared.lock().expect("session lock").held = None;
    }

    /// Runs `act` on the session under its lock and queues the frames it
    /// returns for the server on this connection (the host menus' `View`
    /// messages, `Session::menu_frames`).
    pub fn with_session_mut<R>(&self, act: impl FnOnce(&mut Session) -> (R, Vec<Vec<u8>>)) -> R {
        let mut shared = self.shared.lock().expect("session lock");
        let (result, frames) = act(&mut shared.session);
        let generation = shared.generation;
        drop(shared);
        for bytes in frames {
            let _ = self.commands.send(Command::Frame { generation, bytes });
        }
        result
    }

    pub fn command(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Sends `Quit` and waits for the thread.
    pub fn quit(mut self) {
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// How a protocol connection ended.
enum End {
    Closed { code: u16, reason: String },
    Dropped,
    Reconnect,
    /// The user asked for a terminal session.
    Terminal(Terminal),
    Quit,
}

/// The terminal sessions the user can ask for.
enum Terminal {
    Usual(PtyRequest),
    Demo(PtyRequest),
    Login { code: String, pty: PtyRequest },
}

/// What the user decided while nothing was connected.
enum Decision {
    Reconnect,
    Quit,
}

struct Worker {
    plan: Plan,
    options: NetOptions,
    shared: Arc<Mutex<Shared>>,
    commands: mpsc::UnboundedReceiver<Command>,
    notify: Box<dyn FnMut(Update) + Send>,
    backoff: Backoff,
    /// The UI shows another source: the pictures' credit is kept back.
    hidden: bool,
}

impl Worker {
    async fn run(&mut self) {
        if transport::is_code_user(&self.plan.user) {
            (self.notify)(Update::CodeUser);
            if let Decision::Quit = self.wait_for_user(None).await {
                return self.plan.transport.close().await;
            }
        }
        if self.options.sign_in_first && let Decision::Quit = self.wait_for_user(None).await {
            return self.plan.transport.close().await;
        }
        loop {
            (self.notify)(Update::Connecting);
            let (hello, generation) = match self.new_session() {
                Ok(hello) => hello,
                Err(error) => {
                    (self.notify)(Update::Failed { message: CellText::new(&format!("Hello: {error}")) });
                    return;
                }
            };
            let opened = tokio::select! {
                opened = self.plan.transport.open(&hello) => opened,
                () = quit_requested(&mut self.commands, &mut self.options, &mut self.hidden) => return self.plan.transport.close().await,
            };
            let next = match opened {
                Ok(Opened::Protocol { rx, tx, key, port }) => {
                    let end = self.protocol(rx, tx, generation, key, port).await;
                    match end {
                        End::Quit => return self.plan.transport.close().await,
                        End::Reconnect => {
                            self.backoff.reset();
                            continue;
                        }
                        End::Terminal(terminal) => {
                            self.terminal(terminal).await;
                            None
                        }
                        End::Closed { code, reason } => self.policy(Some(code), reason),
                        End::Dropped => self.policy(None, "Connection lost".into()),
                    }
                }
                Ok(Opened::Refused { hint, status }) => {
                    (self.notify)(Update::Refused { hint, status });
                    None
                }
                Ok(Opened::NoKey) => {
                    (self.notify)(Update::NoKey);
                    None
                }
                Err(error) => {
                    log(format_args!("connect: {error:#}"));
                    match error.downcast_ref::<Stop>() {
                        Some(stop) => {
                            (self.notify)(Update::Failed { message: CellText::new(&stop.0) });
                            None
                        }
                        None if !self.options.retry => {
                            (self.notify)(Update::Failed { message: CellText::new(&format!("{error:#}")) });
                            None
                        }
                        None => {
                            let after = self.backoff.next();
                            Some((after, format!("{error:#}"), Cause::Unreachable))
                        }
                    }
                }
            };
            let decision = match next {
                Some((after, reason, cause)) => {
                    (self.notify)(Update::Retrying { after, reason: CellText::new(&reason), cause });
                    self.wait_for_user(Some(after)).await
                }
                None => self.wait_for_user(None).await,
            };
            if let Decision::Quit = decision {
                return self.plan.transport.close().await;
            }
        }
    }

    /// A fresh session and its encoded Hello.
    fn new_session(&mut self) -> Result<(Vec<u8>, u64), SendError> {
        let mut shared = self.shared.lock().expect("session lock");
        let old = std::mem::replace(&mut shared.session, Session::new(Framing::Stream));
        // The desktop the screen shows stays until the UI lets it go: the
        // first dropped session that held one, not the attempts after it.
        if shared.held.is_none() && old.mirror().scene().is_some() {
            shared.held = Some(old);
        }
        shared.generation += 1;
        let hello = Hello {
            protocol: control::PROTOCOL_VERSION,
            client: "zydra".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            device: zydra_proto::control::DeviceKind::DESKTOP,
            viewer: self.options.viewer,
            capabilities: self.options.capabilities.clone(),
        };
        let bytes = shared.session.encode(Message::Control(Control::Hello(hello)))?;
        Ok((bytes, shared.generation))
    }

    /// After a protocol end: retry after a delay, or report the stop.
    fn policy(&mut self, code: Option<u16>, reason: String) -> Option<(Duration, String, Cause)> {
        let next = if self.options.retry { after_end(code, &mut self.backoff) } else { Next::Stop };
        match next {
            Next::Retry(after) => Some((after, reason, code.map_or(Cause::Lost, Cause::Closed))),
            Next::Stop => {
                (self.notify)(Update::Stopped { code, reason: CellText::new(&reason) });
                None
            }
        }
    }

    async fn terminal(&mut self, terminal: Terminal) {
        let pty = match terminal {
            Terminal::Usual(pty) => pty,
            Terminal::Demo(pty) => match self.own_key(None) {
                Some(sign) => PtyRequest { sign: Some(sign), ..pty },
                None => return,
            },
            Terminal::Login { code, pty } => match self.own_key(Some(code)) {
                Some(sign) => PtyRequest { sign: Some(sign), ..pty },
                None => return,
            },
        };
        match self.plan.transport.passthrough(&pty).await {
            Ok(passthrough) => (self.notify)(Update::Passthrough(passthrough)),
            Err(error) => {
                log(format_args!("terminal session: {error:#}"));
                (self.notify)(Update::Failed { message: CellText::new(&format!("{error:#}")) });
            }
        }
    }

    /// The client's own key, made if missing, to sign the demo's or
    /// `zydra login`'s terminal session with (`code`: the key code's user
    /// name for `zydra login`). For `zydra login` the own key becomes the
    /// remembered key, so the next launch signs with it first, before a
    /// key that opened another account's desktop. `None` after telling
    /// the UI why there is none.
    fn own_key(&mut self, code: Option<String>) -> Option<SignAs> {
        let Some(dirs) = self.plan.dirs.clone() else {
            (self.notify)(Update::Failed { message: CellText::new("This system names no config directory for the client's own key.") });
            return None;
        };
        let own = match login::own_key(&dirs) {
            Ok(own) => own,
            Err(error) => {
                let message = format!("The client's own key could not be made in {}: {error}", dirs.config.display());
                (self.notify)(Update::Failed { message: CellText::new(&message) });
                return None;
            }
        };
        if code.is_some()
            && let Some(fingerprint) = own.fingerprint.clone()
        {
            let before = dirs.remembered(&self.plan.logical);
            if let Err(error) = dirs.remember(&self.plan.logical, &Remembered { key: Some(fingerprint), ..before }) {
                log(format_args!("could not remember the own key in {}: {error}", dirs.config.display()));
            }
        }
        Some(SignAs { key: own.path, user: code })
    }

    /// Waits for the user (or `delay`, which then means reconnect).
    async fn wait_for_user(&mut self, delay: Option<Duration>) -> Decision {
        let sleep = tokio::time::sleep(delay.unwrap_or(Duration::MAX / 4));
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = &mut sleep, if delay.is_some() => return Decision::Reconnect,
                command = self.commands.recv() => match command {
                    None | Some(Command::Quit) => return Decision::Quit,
                    Some(Command::Reconnect) => {
                        self.backoff.reset();
                        return Decision::Reconnect;
                    }
                    Some(Command::Passthrough(pty)) => self.terminal(Terminal::Usual(pty)).await,
                    Some(Command::Demo(pty)) => self.terminal(Terminal::Demo(pty)).await,
                    Some(Command::Login { code, pty }) => self.terminal(Terminal::Login { code, pty }).await,
                    Some(Command::Viewer(viewer)) => self.options.viewer = viewer,
                    Some(Command::Shown(shown)) => self.hidden = !shown,
                    Some(Command::Frame { .. }) => {}
                },
            }
        }
    }

    /// One protocol connection, until it ends.
    async fn protocol(
        &mut self,
        mut rx: mpsc::Receiver<Vec<u8>>,
        tx: mpsc::Sender<Vec<u8>>,
        generation: u64,
        key: Option<String>,
        port: Option<u16>,
    ) -> End {
        // The viewer size the server knows: the Hello's, then each Resize.
        let mut told = self.options.viewer;
        let mut welcomed = false;
        // When the server was last heard from, the client's own ping
        // waiting for its answer, and whether the UI was told the link
        // went quiet.
        let mut heard = tokio::time::Instant::now();
        // The batch with the first scene carried its notifications.
        let mut history_told = false;
        let mut probed = false;
        let mut quiet = false;
        let mut ping_value = 0u64;
        let mut liveness = tokio::time::interval(LIVENESS_STEP);
        liveness.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Tile credit a hidden source kept back (`Command::Shown`).
        let mut held = 0u64;
        let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
        // Hidden again after a while shown: one heartbeat, not those missed.
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                chunk = rx.recv() => {
                    let Some(bytes) = chunk else { return End::Dropped };
                    heard = tokio::time::Instant::now();
                    probed = false;
                    if std::mem::take(&mut quiet) {
                        log("the link is heard from again");
                        (self.notify)(Update::Quiet(false));
                    }
                    let asked = Instant::now();
                    let (events, outgoing, locked, history) = {
                        let mut shared = self.shared.lock().expect("session lock");
                        let locked = Instant::now();
                        let events = shared.session.feed(&bytes);
                        let history = if history_told { None } else { notification_ids(shared.session.mirror()) };
                        (events, shared.session.take_outgoing(), locked, history)
                    };
                    history_told |= history.is_some();
                    log(format_args!(
                        "feed {} bytes, lock wait {:.2} ms, feed {:.2} ms",
                        bytes.len(),
                        (locked - asked).as_secs_f64() * 1000.0,
                        locked.elapsed().as_secs_f64() * 1000.0
                    ));
                    for frame in outgoing {
                        if self.hidden && let Some(bytes) = tile_credit(&frame) {
                            held = held.saturating_add(bytes);
                            continue;
                        }
                        if tx.send(frame).await.is_err() {
                            return End::Dropped;
                        }
                    }
                    let Ok(events) = events else { return End::Dropped };
                    if events.welcome.is_some() {
                        welcomed = true;
                        self.backoff.reset();
                        self.remember(key.clone(), port);
                        if self.options.viewer != told {
                            told = self.options.viewer;
                            self.send_resize(&tx, told).await;
                        }
                    }
                    let ended = match (&events.error, &events.close) {
                        (Some(error), _) => Some(End::Closed { code: error.code, reason: error.message.clone() }),
                        (None, Some(close)) => Some(End::Closed { code: close.code, reason: close.reason.clone() }),
                        (None, None) => None,
                    };
                    (self.notify)(Update::Batch { events, generation, history });
                    if let Some(ended) = ended {
                        return ended;
                    }
                }
                command = self.commands.recv() => match command {
                    None | Some(Command::Quit) => {
                        self.send_close(&tx, welcomed, "quit").await;
                        return End::Quit;
                    }
                    Some(Command::Frame { generation: of, bytes }) => {
                        if of == generation && tx.send(bytes).await.is_err() {
                            return End::Dropped;
                        }
                    }
                    Some(Command::Shown(shown)) => {
                        self.hidden = !shown;
                        // The pictures come again, the newest first: the
                        // relay asks the desktop for keyframes of what it
                        // dropped meanwhile.
                        if shown {
                            for frame in tile_credit_frames(std::mem::take(&mut held)) {
                                if tx.send(frame).await.is_err() {
                                    return End::Dropped;
                                }
                            }
                        }
                    }
                    Some(Command::Viewer(viewer)) => {
                        self.options.viewer = viewer;
                        if welcomed && viewer != told {
                            told = viewer;
                            self.send_resize(&tx, viewer).await;
                        }
                    }
                    Some(Command::Reconnect) => {
                        self.send_close(&tx, welcomed, "reconnect").await;
                        return End::Reconnect;
                    }
                    Some(Command::Passthrough(pty)) => {
                        self.send_close(&tx, welcomed, "terminal session").await;
                        return End::Terminal(Terminal::Usual(pty));
                    }
                    Some(Command::Demo(pty)) => {
                        self.send_close(&tx, welcomed, "terminal session").await;
                        return End::Terminal(Terminal::Demo(pty));
                    }
                    Some(Command::Login { code, pty }) => {
                        self.send_close(&tx, welcomed, "terminal session").await;
                        return End::Terminal(Terminal::Login { code, pty });
                    }
                },
                _ = liveness.tick(), if welcomed => {
                    let silent = heard.elapsed();
                    if silent >= GIVE_UP_AFTER {
                        log(format_args!("nothing heard for {} s: the connection is given up", silent.as_secs()));
                        return End::Dropped;
                    }
                    if silent >= QUIET_AFTER && !quiet {
                        quiet = true;
                        log(format_args!("nothing heard for {} ms", silent.as_millis()));
                        (self.notify)(Update::Quiet(true));
                    }
                    // Any answer counts: the Pong, or whatever the
                    // server sent meanwhile.
                    if silent >= PROBE_AFTER && !probed {
                        probed = true;
                        ping_value += 1;
                        let frame = self.shared.lock().expect("session lock").session.encode(Message::Control(Control::Ping(ping_value)));
                        if let Ok(frame) = frame
                            && tx.send(frame).await.is_err()
                        {
                            return End::Dropped;
                        }
                    }
                }
                // A hidden source's pictures come at a heartbeat: a little
                // of the credit kept back goes, so the relay sends one
                // picture and sees the client still reading.
                _ = heartbeat.tick(), if self.hidden && held > 0 => {
                    let bytes = held.min(HEARTBEAT_CREDIT);
                    held -= bytes;
                    for frame in tile_credit_frames(bytes) {
                        if tx.send(frame).await.is_err() {
                            return End::Dropped;
                        }
                    }
                }
            }
        }
    }

    /// Tells the server the viewer's size is now `viewer`.
    async fn send_resize(&mut self, tx: &mpsc::Sender<Vec<u8>>, viewer: Screen) {
        let resize = Message::Input(Input { scene: 0, pane: 0, event: InputEvent::Resize(viewer) });
        let frame = self.shared.lock().expect("session lock").session.encode(resize);
        if let Ok(frame) = frame {
            let _ = tx.send(frame).await;
        }
    }

    async fn send_close(&mut self, tx: &mpsc::Sender<Vec<u8>>, welcomed: bool, reason: &str) {
        if !welcomed {
            return;
        }
        let close = Message::Control(Control::Close(Close { code: close::NORMAL, reason: reason.into() }));
        let frame = self.shared.lock().expect("session lock").session.encode(close);
        if let Ok(frame) = frame {
            let _ = tx.send(frame).await;
        }
    }

    /// The key and port that opened a desktop become the remembered ones.
    fn remember(&self, key: Option<String>, port: Option<u16>) {
        let Some(dirs) = &self.plan.dirs else { return };
        let before = dirs.remembered(&self.plan.logical);
        let remembered = before.opened(key, port);
        if remembered != before
            && let Err(error) = dirs.remember(&self.plan.logical, &remembered)
        {
            log(format_args!("could not remember the key and port in {}: {error}", dirs.config.display()));
        }
    }
}

/// Resolves on `Quit` (or the UI gone); keeps the viewer size up to date
/// and drops other commands while a connection is being made.
async fn quit_requested(commands: &mut mpsc::UnboundedReceiver<Command>, options: &mut NetOptions, hidden: &mut bool) {
    loop {
        match commands.recv().await {
            None | Some(Command::Quit) => return,
            Some(Command::Viewer(viewer)) => options.viewer = viewer,
            Some(Command::Shown(shown)) => *hidden = !shown,
            Some(_) => {}
        }
    }
}

/// The credit a frame the session queued returns on the tile channel, if
/// it is one: a hidden source keeps it back ([`Command::Shown`]).
fn tile_credit(frame: &[u8]) -> Option<u64> {
    let mut input = frame;
    let mut reader = zydra_proto::FrameReader::new();
    let frame = reader.read(&mut input).ok()??;
    match Message::decode(&frame) {
        Ok(Some(Message::Control(Control::Credit(credit)))) if credit.channel == control::channel::TILE => Some(credit.bytes.into()),
        _ => None,
    }
}

/// `bytes` of tile credit as `Credit` frames, each at most
/// `MAX_CREDIT`.
fn tile_credit_frames(mut bytes: u64) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    while bytes > 0 {
        let part = bytes.min(u64::from(zydra_proto::validate::MAX_CREDIT)) as u32;
        let credit = Message::Control(Control::Credit(control::Credit { channel: control::channel::TILE, bytes: part }));
        frames.push(credit.to_frame().expect("a credit fits in a frame"));
        bytes -= u64::from(part);
    }
    frames
}

/// `--dump`: connects once, prints the Welcome and a summary of the first
/// scene, and exits. Needs no terminal (an unknown host is refused, a
/// passphrase cannot be asked).
pub fn dump(args: &Args) -> io::Result<bool> {
    let plan = transport::plan(args, TtyPrompt::shared()).map_err(io::Error::other)?;
    let options = NetOptions {
        viewer: Screen { cols: 120, rows: 36, cell_width: 8, cell_height: 16 },
        capabilities: vec![Capability::DEFLATE],
        retry: false,
        sign_in_first: false,
    };
    let (sender, updates) = std::sync::mpsc::channel();
    let started = Instant::now();
    let net = Net::spawn(plan, options, move |update| {
        let _ = sender.send(update);
    })?;
    let mut out = io::stdout().lock();
    let mut ok = false;
    for update in updates.iter() {
        match update {
            Update::Connecting | Update::Quiet(_) => {}
            Update::Batch { events, .. } => {
                if let Some(welcome) = &events.welcome {
                    writeln!(out, "Welcome after {} ms: {welcome:?}", started.elapsed().as_millis())?;
                }
                let scene = net.with_session(|session| session.mirror().scene().cloned());
                if let Some(scene) = scene.filter(|_| events.scene.is_some()) {
                    writeln!(out, "first scene after {} ms:", started.elapsed().as_millis())?;
                    print_scene(&mut out, &Scene::Snapshot(scene))?;
                    ok = true;
                    break;
                }
                if let Some(close) = &events.close {
                    writeln!(out, "server Close {}: {}", close.code, CellText::new(&close.reason).as_str())?;
                    break;
                }
            }
            Update::Refused { hint, status } => {
                writeln!(out, "refused (exit status {status:?}): {}", hint.as_str())?;
                break;
            }
            Update::NoKey => {
                writeln!(out, "no SSH key to offer: pass --identity FILE, or run zydra login")?;
                break;
            }
            Update::CodeUser => {
                writeln!(out, "a share or key code opens a terminal session, which --dump does not")?;
                break;
            }
            Update::Retrying { reason, .. } | Update::Stopped { reason, .. } => {
                writeln!(out, "ended: {}", reason.as_str())?;
                break;
            }
            Update::Failed { message } => {
                writeln!(out, "failed: {}", message.as_str())?;
                break;
            }
            Update::Passthrough(_) => break,
        }
    }
    net.quit();
    Ok(ok)
}

fn print_scene(out: &mut impl Write, scene: &Scene) -> io::Result<()> {
    let Scene::Snapshot(snapshot) = scene else { return Ok(()) };
    let screen = snapshot.screen;
    writeln!(
        out,
        "  snapshot revision {}, screen {}x{} cells of {}x{} px",
        snapshot.revision, screen.cols, screen.rows, screen.cell_width, screen.cell_height
    )?;
    let names: Vec<String> = snapshot.workspaces.iter().map(|workspace| CellText::new(&workspace.name).as_str().to_owned()).collect();
    writeln!(out, "  workspaces {names:?}, active {}", snapshot.active_workspace)?;
    for window in &snapshot.windows {
        let content = match window.content {
            Content::Empty => "empty".to_owned(),
            Content::Cells { pane } => format!("pane {pane}"),
            Content::Pixels => "pixels".to_owned(),
        };
        let rect = window.place.rect;
        writeln!(
            out,
            "  window {} {:?} app={:?} {content} at {},{} {}x{}",
            window.handle,
            CellText::new(&window.title).as_str(),
            CellText::new(&window.app).as_str(),
            rect.left,
            rect.top,
            rect.width,
            rect.height
        )?;
    }
    writeln!(out, "  focus {:?}, {} panels, {} notifications", snapshot.focus, snapshot.panels.len(), snapshot.notifications.len())
}

/// The log file, when `--log` names one.
static LOG: OnceLock<Mutex<File>> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();

pub fn open_log(path: &Path) -> io::Result<()> {
    let file = File::options().create(true).append(true).open(path)?;
    let _ = START.set(Instant::now());
    LOG.set(Mutex::new(file)).map_err(|_| io::Error::other("the log is open already"))
}

/// One log line, with the milliseconds since the log opened (to the
/// microsecond, so local input-to-output times read from it). Nothing
/// without `--log`.
pub fn log(line: impl fmt::Display) {
    let Some(file) = LOG.get() else { return };
    let elapsed = START.get().map(|start| start.elapsed().as_secs_f64() * 1000.0).unwrap_or_default();
    if let Ok(mut file) = file.lock() {
        let _ = writeln!(file, "{elapsed:>12.3} {line}");
    }
}

/// The ids of the notifications `mirror`'s scene holds, or its provider's
/// on a provider connection; `None` before either.
fn notification_ids(mirror: &Mirror) -> Option<Vec<u64>> {
    let notifications = mirror.scene().map(|scene| &scene.notifications).or_else(|| mirror.provider().map(|provider| &provider.notifications))?;
    Some(notifications.iter().map(|notification| notification.id).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closes_follow_the_web_apps_policy() {
        let mut backoff = Backoff::default();
        let secs = |next: Next| match next {
            Next::Retry(after) => after.as_secs(),
            Next::Stop => u64::MAX,
        };
        // Dropped connections and retryable closes count up the back-off.
        let mut seen = Vec::new();
        for code in [None, Some(close::UNAVAILABLE), Some(close::OVERLOADED), Some(close::TIMEOUT), Some(close::NORMAL), None, None] {
            seen.push(secs(after_end(code, &mut backoff)));
        }
        assert_eq!(seen, [1, 2, 4, 8, 16, 30, 30]);
        // GOING_AWAY waits 1 s and does not count; nor does RESTARTING,
        // which comes once the desktop the client restarted stopped.
        assert_eq!(after_end(Some(close::GOING_AWAY), &mut backoff), Next::Retry(Duration::from_secs(1)));
        assert_eq!(after_end(Some(close::RESTARTING), &mut backoff), Next::Retry(Duration::from_millis(250)));
        assert_eq!(secs(after_end(None, &mut backoff)), 30);
        // A Welcome resets it.
        backoff.reset();
        assert_eq!(after_end(Some(close::GOING_AWAY), &mut backoff), Next::Retry(Duration::from_secs(1)));
        assert_eq!(secs(after_end(None, &mut backoff)), 1);
        // UNAUTHORIZED stops: it means the time ran out or the key was
        // removed, and a reconnect would not say why. So do LEFT and
        // SHUTTING_DOWN (the person left from the desktop's menu), protocol
        // errors and codes this client does not know.
        for code in [close::UNAUTHORIZED, close::LEFT, close::SHUTTING_DOWN, close::PROTOCOL_ERROR, close::UNSUPPORTED_VERSION, close::INVALID_INPUT, close::FRAME_TOO_LARGE, 77] {
            assert_eq!(after_end(Some(code), &mut backoff), Next::Stop, "{code}");
        }
    }
}
