// SPDX-License-Identifier: AGPL-3.0-only
//! The fake front door (`common::fake_server`) and the server streams it
//! replays.
//!
//! `tests/streams/*.bin` each hold a server's frames as they were before
//! deflate, back to back, the first one `Welcome` or a lone `Close`:
//! - `desktop.bin`: a paid account's desktop in the Tiling layout over the
//!   `zydra` subsystem, recorded from the private full-stack fixture (the
//!   real front door, relay and guest; a `sh` window and a pixel window)
//!   by [`capture_streams`] offering what `zydra` offers ([`OFFERED`]):
//!   `Welcome` granting them, the rich scene (`RichSnapshot`, or
//!   `CosmojaSnapshot` with the layout at `TILING`) and the shell's pane,
//!   `echo zydra-fixture`, `seq 1 60`, one history page, the pixel
//!   window's tile commits and the `Pong` of `Ping(7)`. It has no `Close`:
//!   replayed, the channel stays open.
//! - `cosmoja.bin`: the same script on the same desktop switched to the
//!   Cosmoja layout: a `CosmojaSnapshot` with its windows, top bar and
//!   dock as data.
//! - `gap.bin`: `desktop.bin` without one pane delta, so a client finds a
//!   gap in that pane's revisions and asks `Resync::Pane`.
//! - `no-time-left.bin`: the lone `Close{UNAUTHORIZED}` the server sends an
//!   account with no time left, recorded the same way.
//!
//! The fixture's shell starts with a fixed environment (`USER=zydra`,
//! `HOME=/`, working directory `/`), and
//! [`the_streams_name_nothing_of_the_machine_they_were_recorded_on`]
//! checks each file before it is committed and on every run.
mod common;

use common::fake_server::{DEMO_HINT, FakeServer, Seen, Setup, Stream, TERMINAL_GREETING, fingerprint, key};
use russh::{
    ChannelMsg, client,
    keys::{PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use zydra_proto::{
    Capability, Control, FrameReader, Message, Pane, Scene, Screen,
    control::{Close, Credit, DeviceKind, Hello, Resync, close},
    cosmoja::LayoutMode,
    deflate::Decompressor,
    encode_frame,
    input::{HistoryRequest, Input, InputEvent, Key, KeyAction, mods},
    mirror::Mirror,
    scene::Content,
};

/// Bounds a failure, never a measurement.
const DEADLINE: Duration = Duration::from_secs(60);
/// The shell's window in the fixture's workspace (`guest::fixture::SHELL`).
const SHELL_WINDOW: &str = "00000000-0000-0000-0000-000000000001";
/// The ping the recording sent.
const RECORDED_PING: u64 = 7;
/// What the recording typed and saw echoed.
const ECHOED: &str = "zydra-fixture";
/// What the recording offered: what `zydra` offers (`app::offered`).
const OFFERED: [Capability; 4] = [Capability::DEFLATE, Capability::RICH_SCENE, Capability::PANEL_MODEL, Capability::COSMOJA];

fn hello(capabilities: Vec<Capability>) -> Message {
    Message::Control(Control::Hello(Hello {
        protocol: 1,
        client: "zydra-client-tests".into(),
        version: "1".into(),
        device: DeviceKind::DESKTOP,
        viewer: Screen { cols: 100, rows: 30, cell_width: 8, cell_height: 16 },
        capabilities,
    }))
}

fn frame(message: &Message) -> Vec<u8> {
    message.to_frame().unwrap()
}

/// The accepted key, and a fake server replaying `streams` for it.
async fn serve(streams: Vec<Stream>) -> (FakeServer, PrivateKey) {
    let accepted = key(1);
    (FakeServer::start(Setup { accepted: accepted.public_key().clone(), streams }).await, accepted)
}

/// A russh client that trusts only the fake server's host key.
struct Pinned(PublicKey);

impl client::Handler for Pinned {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(matches!(key, PublicKeyOrCertificate::PublicKey { key, .. } if *key == self.0))
    }
}

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(DEADLINE, future).await.unwrap_or_else(|_| panic!("no {what} within {DEADLINE:?}"))
}

/// Connects to `port` trusting `host_key` and signs in with `key`.
async fn login(port: u16, host_key: &PublicKey, key: &PrivateKey) -> client::Handle<Pinned> {
    let config = Arc::new(client::Config { nodelay: true, ..Default::default() });
    let mut ssh = within("the connection", client::connect(config, ("127.0.0.1", port), Pinned(host_key.clone()))).await.unwrap();
    let signed = PrivateKeyWithHashAlg::new(Arc::new(key.clone()), None);
    assert!(within("the sign-in", ssh.authenticate_publickey("zydra", signed)).await.unwrap().success());
    ssh
}

/// One subsystem channel as a client reads it: frames, inflated after a
/// `Welcome` that granted `DEFLATE`.
struct Subsystem {
    channel: russh::Channel<client::Msg>,
    reader: FrameReader,
    inflate: Option<Decompressor>,
    inflated: FrameReader,
    /// Every frame so far, as it was before deflate.
    frames: Vec<Vec<u8>>,
    stderr: Vec<u8>,
    status: Option<u32>,
    closed: bool,
}

impl Subsystem {
    async fn open(ssh: &client::Handle<Pinned>) -> Self {
        let channel = within("the channel", ssh.channel_open_session()).await.unwrap();
        channel.request_subsystem(true, "zydra").await.unwrap();
        let mut subsystem = Self {
            channel,
            reader: FrameReader::new(),
            inflate: None,
            inflated: FrameReader::new(),
            frames: Vec::new(),
            stderr: Vec::new(),
            status: None,
            closed: false,
        };
        loop {
            match within("the subsystem's answer", subsystem.channel.wait()).await {
                Some(ChannelMsg::Success) => return subsystem,
                Some(ChannelMsg::WindowAdjusted { .. }) => {}
                other => panic!("the subsystem was refused: {other:?}"),
            }
        }
    }

    async fn send(&self, message: &Message) {
        self.channel.data(&frame(message)[..]).await.unwrap();
    }

    /// Reads the next channel message; the frames it completed.
    async fn pump(&mut self) -> Vec<Vec<u8>> {
        match within("a channel message", self.channel.wait()).await {
            Some(ChannelMsg::Data { data }) => {
                let frames = self.feed(&data);
                self.frames.extend(frames.iter().cloned());
                frames
            }
            Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                self.stderr.extend_from_slice(&data);
                Vec::new()
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => {
                self.status = Some(exit_status);
                Vec::new()
            }
            Some(ChannelMsg::Close) | None => {
                self.closed = true;
                Vec::new()
            }
            Some(_) => Vec::new(),
        }
    }

    /// Reads until `count` frames came.
    async fn read_frames(&mut self, count: usize) {
        while self.frames.len() < count {
            assert!(!self.closed, "the channel closed after {} of {count} frames", self.frames.len());
            self.pump().await;
        }
    }

    /// Reads to the channel's end.
    async fn read_to_end(&mut self) {
        while !self.closed {
            self.pump().await;
        }
    }

    fn feed(&mut self, mut bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        while self.inflate.is_none() {
            let Some(frame) = self.reader.read(&mut bytes).unwrap() else { return frames };
            let mut whole = Vec::new();
            encode_frame(frame.family, frame.version, frame.body, &mut whole).unwrap();
            if let Ok(Some(Message::Control(Control::Welcome(welcome)))) = Message::decode(&frame)
                && welcome.capabilities.contains(&Capability::DEFLATE)
            {
                self.inflate = Some(Decompressor::new());
            }
            frames.push(whole);
        }
        let inflate = self.inflate.as_mut().unwrap();
        loop {
            let mut plain = Vec::new();
            let more = inflate.decompress(&mut bytes, &mut plain, 1 << 20).unwrap();
            let mut plain = &plain[..];
            while let Some(frame) = self.inflated.read(&mut plain).unwrap() {
                let mut whole = Vec::new();
                encode_frame(frame.family, frame.version, frame.body, &mut whole).unwrap();
                frames.push(whole);
            }
            if !more {
                return frames;
            }
        }
    }
}

fn message(frame: &[u8]) -> Message {
    Stream::from_frames(vec![frame.to_vec()]).messages().remove(0)
}

fn welcome_capabilities(frame: &[u8]) -> Vec<Capability> {
    match message(frame) {
        Message::Control(Control::Welcome(welcome)) => welcome.capabilities,
        other => panic!("not a Welcome: {other:?}"),
    }
}

/// A client that offers `DEFLATE` gets the recorded stream deflated, the
/// recorded `Welcome` with `DEFLATE`, and its `Ping` answered. The server
/// records the client's frames. A cut connection ends the client's
/// channel, and the next subsystem replays the next stream: here the
/// lone `Close`, after which the channel ends with exit status 1.
#[tokio::test]
async fn replays_a_stream_records_the_client_and_serves_the_next_stream_after_a_cut() {
    let desktop = Stream::load("desktop");
    let (server, accepted) = serve(vec![desktop.clone(), Stream::load("no-time-left")]).await;
    let ssh = login(server.port(), &server.host_key, &accepted).await;
    let mut subsystem = Subsystem::open(&ssh).await;
    let sent = [
        hello(vec![Capability::DEFLATE, Capability(999)]),
        Message::Control(Control::Ping(5)),
        Message::Control(Control::Credit(Credit { channel: zydra_proto::pane::FAMILY, bytes: 100 })),
    ];
    subsystem.send(&sent[0]).await;
    subsystem.read_frames(desktop.frames().len()).await;
    assert!(subsystem.inflate.is_some(), "deflated after the Welcome");
    assert_eq!(welcome_capabilities(&subsystem.frames[0]), [Capability::DEFLATE]);
    assert_eq!(subsystem.frames[1..], desktop.frames()[1..]);
    subsystem.send(&sent[1]).await;
    subsystem.send(&sent[2]).await;
    subsystem.read_frames(desktop.frames().len() + 1).await;
    assert_eq!(message(subsystem.frames.last().unwrap()), Message::Control(Control::Pong(5)));
    let seen = server.until("the client's three frames", |seen| seen.sessions.first().is_some_and(|session| session.len() == 3)).await;
    assert_eq!(seen.sessions[0], sent);

    server.drop_connections();
    within("the end of the cut channel", subsystem.read_to_end()).await;
    assert_eq!(subsystem.status, None, "a cut connection sends no exit status");

    let ssh = login(server.port(), &server.host_key, &accepted).await;
    let mut subsystem = Subsystem::open(&ssh).await;
    subsystem.send(&hello(vec![Capability::DEFLATE])).await;
    subsystem.read_to_end().await;
    let messages: Vec<Message> = subsystem.frames.iter().map(|frame| message(frame)).collect();
    assert_eq!(messages, Stream::load("no-time-left").messages());
    assert_eq!(subsystem.status, Some(1));
    let seen = server.seen();
    assert_eq!((seen.tcp_connections, seen.subsystems, seen.refusals, seen.pty_channels), (2, 2, 0, 0));
    assert_eq!(seen.signed, [fingerprint(accepted.public_key()), fingerprint(accepted.public_key())]);
}

/// Without `DEFLATE` offered, the `Welcome` grants nothing and every
/// frame comes plain. A client's `Close` ends the channel with status 0.
#[tokio::test]
async fn a_client_without_deflate_gets_plain_frames() {
    let desktop = Stream::load("desktop");
    let (server, accepted) = serve(vec![desktop.clone()]).await;
    let ssh = login(server.port(), &server.host_key, &accepted).await;
    let mut subsystem = Subsystem::open(&ssh).await;
    subsystem.send(&hello(Vec::new())).await;
    subsystem.read_frames(desktop.frames().len()).await;
    assert!(subsystem.inflate.is_none());
    assert_eq!(welcome_capabilities(&subsystem.frames[0]), []);
    assert_eq!(subsystem.frames[1..], desktop.frames()[1..]);
    subsystem.send(&Message::Control(Control::Close(Close { code: close::NORMAL, reason: "done".into() }))).await;
    subsystem.read_to_end().await;
    assert_eq!(subsystem.status, Some(0));
    drop(server);
}

/// Any key but the accepted one gets the demo hint on stderr, exit status
/// 1 and no frame; the refusal opens no terminal session. A PTY request
/// is counted, and its shell greets and ends.
#[tokio::test]
async fn refuses_any_other_key_with_the_demo_hint_and_counts_pty_channels() {
    let (server, _accepted) = serve(vec![Stream::load("desktop")]).await;
    let stray = key(2);
    let ssh = login(server.port(), &server.host_key, &stray).await;
    let mut refused = Subsystem::open(&ssh).await;
    refused.read_to_end().await;
    assert_eq!((refused.stderr.as_slice(), refused.status, refused.frames.len()), (DEMO_HINT, Some(1), 0));
    let seen = server.seen();
    assert_eq!((seen.subsystems, seen.refusals, seen.pty_channels), (0, 1, 0));

    let mut terminal = within("the channel", ssh.channel_open_session()).await.unwrap();
    terminal.request_pty(true, "xterm-256color", 80, 24, 0, 0, &[]).await.unwrap();
    terminal.request_shell(true).await.unwrap();
    let mut output = Vec::new();
    while let Some(message) = within("the terminal session", terminal.wait()).await {
        if let ChannelMsg::Data { data } = message {
            output.extend_from_slice(&data);
        }
    }
    assert_eq!(output, TERMINAL_GREETING);
    let seen: Seen = server.seen();
    assert_eq!((seen.subsystems, seen.refusals, seen.pty_channels), (0, 1, 1));
    assert_eq!(seen.signed, [fingerprint(stray.public_key())]);
}

/// The recordings are what the module says: applied in order, each
/// desktop starts with the rich scene in its layout, asks no resync, ends
/// with the sequence's end and the prompt on the shell's screen, holds a
/// history page with the echo, a whole tile commit and the recorded
/// `Pong`; the gap asks for its pane; the lone `Close` is `UNAUTHORIZED`.
#[test]
fn the_streams_hold_what_the_tests_rely_on() {
    for (name, layout) in [("desktop", LayoutMode::TILING), ("cosmoja", LayoutMode::COSMOJA)] {
        let desktop = Stream::load(name).messages();
        let Message::Control(Control::Welcome(welcome)) = &desktop[0] else { panic!("{name}.bin starts with {:?}", desktop[0]) };
        assert_eq!(welcome.capabilities, OFFERED, "{name}.bin");
        let first_scene = desktop.iter().find_map(|message| match message {
            Message::Scene(scene) => Some(scene),
            _ => None,
        });
        assert!(matches!(first_scene, Some(Scene::RichSnapshot(_) | Scene::CosmojaSnapshot(_))), "{name}.bin: {first_scene:?}");
        let mut mirror = Mirror::new();
        let (mut resyncs, mut commits) = (Vec::new(), 0);
        for message in &desktop {
            let outcome = mirror.apply(message);
            resyncs.extend(outcome.resync);
            commits += usize::from(outcome.commit.is_some());
        }
        assert_eq!(resyncs, [], "{name}.bin");
        assert!(commits >= 1, "{name}.bin: a whole tile commit");
        assert_eq!(mirror.cosmoja().map_or(LayoutMode::TILING, |cosmoja| cosmoja.layout.mode), layout, "{name}.bin");
        assert!(desktop.contains(&Message::Control(Control::Pong(RECORDED_PING))), "{name}.bin");
        assert!(!desktop.iter().any(|message| matches!(message, Message::Control(Control::Close(_)))), "{name}.bin: no Close");
        let text = |row: &zydra_proto::Row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>().trim_end().to_owned();
        let shell = shell_pane(&mirror).expect("the shell's pane");
        let screen: Vec<String> = mirror.pane(shell).unwrap().snapshot().rows.iter().map(text).collect();
        assert_eq!(screen[screen.len() - 2..], ["60", "$"], "{name}.bin: {screen:#?}");
        let paged: Vec<String> = desktop
            .iter()
            .filter_map(|message| match message {
                Message::Pane(Pane::History(page)) if page.pane == shell => Some(page.rows.iter().map(text)),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(paged.iter().any(|row| row == ECHOED), "{name}.bin: the history page: {paged:#?}");
    }
    // Each later delta of the pane asks again until a snapshot comes; every
    // ask is for that one pane.
    let mut mirror = Mirror::new();
    let resyncs: Vec<Resync> = Stream::load("gap").messages().iter().flat_map(|message| mirror.apply(message).resync).collect();
    assert!(matches!(resyncs.first(), Some(Resync::Pane(_))) && resyncs.iter().all(|resync| *resync == resyncs[0]), "{resyncs:?}");

    let ended = Stream::load("no-time-left").messages();
    let [Message::Control(Control::Close(ended))] = ended.as_slice() else { panic!("no-time-left.bin is not one Close") };
    assert_eq!(ended.code, close::UNAUTHORIZED);
}

fn shell_pane(mirror: &Mirror) -> Option<u32> {
    let window = mirror.scene()?.windows.iter().find(|window| window.id == SHELL_WINDOW)?;
    match window.content {
        Content::Cells { pane } => Some(pane),
        _ => None,
    }
}

/// No committed stream holds this machine's user or host name, its home
/// directory, or a home path at all.
#[test]
fn the_streams_name_nothing_of_the_machine_they_were_recorded_on() {
    let mut names: Vec<String> = ["USER", "USERNAME", "LOGNAME", "HOSTNAME", "COMPUTERNAME", "HOME", "USERPROFILE"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .chain(std::fs::read_to_string("/etc/hostname").ok().map(|name| name.trim().to_owned()))
        .filter(|name| name.len() >= 3 && name != "zydra")
        .collect();
    names.extend(["/home/", "/Users/", "/root/", "C:\\Users"].map(String::from));
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/streams");
    let mut checked = 0;
    for entry in std::fs::read_dir(&directory).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "bin") {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        for name in &names {
            assert!(!bytes.windows(name.len()).any(|window| window == name.as_bytes()), "{} holds {name:?}", path.display());
        }
        checked += 1;
    }
    assert_eq!(checked, 4, "desktop.bin, cosmoja.bin, gap.bin and no-time-left.bin");
}

/// Records `tests/streams/` from a running front door, as the server's own
/// test fixture serves one with `--ssh-port 0`:
///
/// ```text
/// ZYDRA_CAPTURE=desktop|cosmoja|no-time-left ZYDRA_CAPTURE_PORT=<ssh.port> \
/// ZYDRA_CAPTURE_HOST_KEY=<ssh.host_key> ZYDRA_CAPTURE_IDENTITY=<ssh.identity_file> \
///     cargo test --test fake_server capture_streams -- --ignored --exact
/// ```
///
/// `desktop` runs the fixed script below against a paid account in the
/// Tiling layout and also derives `gap.bin`; `cosmoja` runs it in the
/// Cosmoja layout. A desktop in the other layout (a fresh fixture's
/// workspace starts its app viewers in Cosmoja) is switched first, with
/// Alt+Shift+C in a connection the capture does not keep. `no-time-left`
/// expects a fixture started with `--remaining-seconds 0`. The client
/// offers what `zydra` offers (`app::offered`).
#[tokio::test]
#[ignore = "records the streams from a running fixture; see its docs"]
async fn capture_streams() {
    let variable = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; see capture_streams"));
    let port: u16 = variable("ZYDRA_CAPTURE_PORT").parse().unwrap();
    let host_key = PublicKey::from_openssh(&variable("ZYDRA_CAPTURE_HOST_KEY")).unwrap();
    let identity = russh::keys::load_secret_key(variable("ZYDRA_CAPTURE_IDENTITY"), None).unwrap();
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/streams");
    std::fs::create_dir_all(&directory).unwrap();
    let ssh = login(port, &host_key, &identity).await;
    let what = variable("ZYDRA_CAPTURE");
    let wanted = match what.as_str() {
        "cosmoja" => Some(LayoutMode::COSMOJA),
        "desktop" => Some(LayoutMode::TILING),
        _ => None,
    };
    if let Some(wanted) = wanted {
        let mode = |viewer: &Viewer| viewer.mirror.cosmoja().map_or(LayoutMode::TILING, |cosmoja| cosmoja.layout.mode);
        let mut viewer = Viewer::open(&ssh).await;
        viewer.until("the prompt", |viewer| viewer.shell_rows().last().is_some_and(|row| row == "$")).await;
        if mode(&viewer) != wanted {
            let layout = Key { key: "C".into(), code: "KeyC".into(), mods: mods::ALT | mods::SHIFT, text: String::new(), action: KeyAction::Press };
            let shell = viewer.shell().unwrap();
            viewer.input(shell, InputEvent::Key(layout.clone())).await;
            viewer.input(shell, InputEvent::Key(Key { action: KeyAction::Release, ..layout })).await;
            viewer.until("the layout switch", |viewer| mode(viewer) == wanted).await;
        }
        viewer.close().await;
    }
    let mut viewer = Viewer::open(&ssh).await;
    match what.as_str() {
        "no-time-left" => {
            viewer.subsystem.read_to_end().await;
            std::fs::write(directory.join("no-time-left.bin"), viewer.subsystem.frames.concat()).unwrap();
        }
        "desktop" | "cosmoja" => {
            viewer.until("the prompt", |viewer| viewer.shell_rows().last().is_some_and(|row| row == "$")).await;
            viewer.type_line(&format!("echo {ECHOED}")).await;
            viewer.until("the echo", |viewer| viewer.shell_rows().iter().any(|row| row == ECHOED)).await;
            viewer.type_line("seq 1 60").await;
            viewer.until("the sequence", |viewer| {
                let rows = viewer.shell_rows();
                rows.iter().any(|row| row == "60") && rows.last().is_some_and(|row| row == "$")
            })
            .await;
            let shell = viewer.shell().unwrap();
            let start = viewer.mirror.pane(shell).unwrap().first_existing();
            viewer.input(shell, InputEvent::History(HistoryRequest { pane: shell, start, count: 20 })).await;
            viewer.until("a history page", |viewer| viewer.pages > 0).await;
            viewer.until("two tile commits", |viewer| viewer.commits >= 2).await;
            viewer.subsystem.send(&Message::Control(Control::Ping(RECORDED_PING))).await;
            viewer.until("the Pong", |viewer| viewer.pongs.contains(&RECORDED_PING)).await;
            let frames = viewer.close().await;
            std::fs::write(directory.join(format!("{what}.bin")), frames.concat()).unwrap();
            if what == "desktop" {
                std::fs::write(directory.join("gap.bin"), without_one_pane_delta(&frames).concat()).unwrap();
            }
        }
        other => panic!("ZYDRA_CAPTURE is desktop, cosmoja or no-time-left, not {other}"),
    }
}

/// `frames` without the first pane delta that a later delta of the same
/// pane follows with no snapshot of it between.
fn without_one_pane_delta(frames: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let messages: Vec<Message> = frames.iter().map(|frame| message(frame)).collect();
    let gap = (0..messages.len())
        .find(|&index| {
            let Message::Pane(Pane::Delta(delta)) = &messages[index] else { return false };
            messages[index + 1..]
                .iter()
                .map_while(|later| match later {
                    Message::Pane(Pane::Snapshot(snapshot)) if snapshot.pane == delta.pane => None,
                    other => Some(other),
                })
                .any(|later| matches!(later, Message::Pane(Pane::Delta(next)) if next.pane == delta.pane))
        })
        .expect("a pane delta with a later one");
    frames.iter().enumerate().filter(|(index, _)| *index != gap).map(|(_, frame)| frame.clone()).collect()
}

/// The recording client: it keeps a mirror, returns credit for what it
/// handled and sends the resyncs the mirror asks for, as a real client.
struct Viewer {
    subsystem: Subsystem,
    mirror: Mirror,
    owed: [u64; 4],
    handled: usize,
    pages: usize,
    commits: usize,
    pongs: Vec<u64>,
}

impl Viewer {
    /// A new subsystem channel that said hello as `zydra` does.
    async fn open(ssh: &client::Handle<Pinned>) -> Self {
        let viewer = Self { subsystem: Subsystem::open(ssh).await, mirror: Mirror::new(), owed: [0; 4], handled: 0, pages: 0, commits: 0, pongs: Vec::new() };
        viewer.subsystem.send(&hello(OFFERED.to_vec())).await;
        viewer
    }

    /// Sends `Close`, reads to the channel's end, and returns every frame
    /// the server sent.
    async fn close(mut self) -> Vec<Vec<u8>> {
        self.subsystem.send(&Message::Control(Control::Close(Close { code: close::NORMAL, reason: "recorded".into() }))).await;
        self.subsystem.read_to_end().await;
        let frames = self.subsystem.frames;
        assert!(!frames.iter().any(|frame| matches!(message(frame), Message::Control(Control::Close(_)))), "the server answered the client's Close with one");
        frames
    }

    async fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + DEADLINE;
        while !done(self) {
            assert!(Instant::now() < deadline, "no {what} within {DEADLINE:?}");
            assert!(!self.subsystem.closed, "the channel closed before {what}: {:?}", String::from_utf8_lossy(&self.subsystem.stderr));
            self.subsystem.pump().await;
            let mut resyncs = Vec::new();
            for frame in self.subsystem.frames[self.handled..].to_vec() {
                let message = message(&frame);
                match &message {
                    Message::Control(Control::Pong(nonce)) => self.pongs.push(*nonce),
                    Message::Scene(_) | Message::Pane(_) | Message::Tile(_) => self.owed[usize::from(message.family())] += frame.len() as u64,
                    _ => {}
                }
                if matches!(message, Message::Pane(Pane::History(_))) {
                    self.pages += 1;
                }
                let outcome = self.mirror.apply(&message);
                self.commits += usize::from(outcome.commit.is_some());
                resyncs.extend(outcome.resync);
            }
            self.handled = self.subsystem.frames.len();
            for resync in resyncs {
                self.subsystem.send(&Message::Control(Control::Resync(resync))).await;
            }
            for channel in 1..4 {
                let bytes = std::mem::take(&mut self.owed[channel]);
                if bytes > 0 {
                    let credit = Credit { channel: channel as u8, bytes: u32::try_from(bytes).unwrap() };
                    self.subsystem.send(&Message::Control(Control::Credit(credit))).await;
                }
            }
        }
    }

    fn shell(&self) -> Option<u32> {
        shell_pane(&self.mirror)
    }

    fn shell_rows(&self) -> Vec<String> {
        let Some(pane) = self.shell().and_then(|pane| self.mirror.pane(pane)) else { return Vec::new() };
        pane.snapshot().rows.iter().map(|row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>().trim_end().to_owned()).collect()
    }

    async fn input(&self, pane: u32, event: InputEvent) {
        let scene = self.mirror.scene().map_or(0, |scene| scene.revision);
        let revision = self.mirror.pane(pane).map_or(0, |pane| pane.revision());
        self.subsystem.send(&Message::Input(Input { scene, pane: revision, event })).await;
    }

    async fn type_line(&self, text: &str) {
        let shell = self.shell().unwrap();
        self.input(shell, InputEvent::Text { text: text.into(), paste: false }).await;
        let enter = Key { key: "Enter".into(), code: "Enter".into(), mods: 0, text: String::new(), action: KeyAction::Press };
        self.input(shell, InputEvent::Key(enter)).await;
    }
}
