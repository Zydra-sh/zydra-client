// SPDX-License-Identifier: AGPL-3.0-only
//! Sources (ZPKM v2 spec 8.1, 5a): `zydra` keeps a second desktop from
//! `config.toml`'s `[[source]]` connected beside the one it was started
//! with, shows one at a time, and switches with Alt+Shift+D or the
//! Sources picker in the Zydra menu (Alt+Shift+Z). Two fake front doors
//! stand in for the two desktops (`common::fake_server`).
#![cfg(unix)]

mod common;

use std::time::Duration;

use common::fake_server::{FakeServer, Seen, Setup, Stream, key};
use common::pty::{Home, Pty, shows_the_shell};
use zydra_proto::control::channel;
use zydra_proto::mirror::Mirror;
use zydra_proto::pane::{Pane, PaneDelta, PaneOp};
use zydra_proto::scene::{Content, Notification, Scene, SceneDelta, SceneOp};
use zydra_proto::{Control, Message, Row, Run, Style};

const ENROLLED: u8 = 1;
const COLS: u16 = 100;
const ROWS: u16 = 30;
/// The chord that shows the next source, as a terminal without the Kitty
/// keyboard protocol sends Alt+Shift+D.
const NEXT_SOURCE: &[u8] = b"\x1bD";
/// The Zydra menu's chord, Alt+Shift+Z.
const ZYDRA_MENU: &[u8] = b"\x1bZ";
/// The second source's name in `config.toml`.
const NAME: &str = "lab";

async fn serve(streams: Vec<Stream>) -> FakeServer {
    FakeServer::start(Setup { accepted: key(ENROLLED).public_key().clone(), streams }).await
}

/// A home whose `config.toml` names `second` as the source "lab" beside
/// the cloud desktop on `first` that `zydra` starts with.
fn home(name: &str, first: &FakeServer, second: &FakeServer) -> Home {
    let home = Home::new(name, first, ENROLLED);
    let known_hosts = format!("{}{}", first.known_hosts(), second.known_hosts());
    std::fs::write(home.0.join("known_hosts"), known_hosts).unwrap();
    // Where `Dirs` looks: XDG's folder, or on macOS the home's Library.
    let config = home.0.join(if cfg!(target_os = "macos") { "Library/Application Support/sh.zydra.zydra" } else { ".config/zydra" });
    std::fs::create_dir_all(&config).unwrap();
    let source = format!("[[source]]\nname = \"{NAME}\"\nkind = \"cloud\"\nhost = \"127.0.0.1\"\nport = {}\n", second.port());
    std::fs::write(config.join("config.toml"), source).unwrap();
    home
}

/// The bytes of credit each of the server's sessions returned on
/// `channel`, session by session.
fn credit(seen: &Seen, channel: u8) -> Vec<u64> {
    seen.sessions
        .iter()
        .map(|messages| {
            messages
                .iter()
                .map(|message| match message {
                    Message::Control(Control::Credit(credit)) if credit.channel == channel => u64::from(credit.bytes),
                    _ => 0,
                })
                .sum()
        })
        .collect()
}

/// The recording's state once replayed.
fn replayed(stream: &Stream) -> Mirror {
    let mut mirror = Mirror::new();
    for message in stream.messages() {
        mirror.apply(&message);
    }
    mirror
}

/// A pane delta that writes `text` on the first row of the recording's
/// focused pane.
fn first_row(stream: &Stream, text: &str) -> Message {
    let mirror = replayed(stream);
    let scene = mirror.scene().expect("the recording's scene");
    let window = scene.windows.iter().find(|window| Some(window.handle) == scene.focus).expect("a focused window");
    let Content::Cells { pane } = window.content else { panic!("the focused window shows a pane") };
    let revision = mirror.pane(pane).expect("the focused pane").revision();
    let cols = u16::try_from(text.chars().count()).unwrap();
    let row = Row { runs: vec![Run { style: Style::default(), text: text.into(), cols, link: 0 }], wrapped: false };
    Message::Pane(Pane::Delta(PaneDelta { pane, revision: revision + 1, ops: vec![PaneOp::Rows { first: 0, rows: vec![row] }] }))
}

/// A notification that follows the recording's scene.
fn notify(stream: &Stream, title: &str, body: &str) -> Message {
    let revision = replayed(stream).scene().expect("the recording's scene").revision;
    let notification = Notification { id: 4242, window: None, app: "terminal".into(), title: title.into(), body: body.into() };
    Message::Scene(Scene::Delta(SceneDelta { revision: revision + 1, ops: vec![SceneOp::Notify(notification)] }))
}

/// Waits until `done` holds of the screen; the failure shows the screen
/// and the end of the client's log.
fn until(zydra: &Pty, home: &Home, what: &str, done: impl Fn(&vt100::Screen) -> bool) {
    let deadline = std::time::Instant::now() + common::pty::DEADLINE;
    while !zydra.screen(&done) {
        if std::time::Instant::now() >= deadline {
            let log = home.log();
            let start = log.len().saturating_sub(8000);
            let start = (start..log.len()).find(|at| log.is_char_boundary(*at)).unwrap_or(0);
            panic!("no {what}; the screen:\n{}\nthe log's end:\n{}", zydra.contents(), &log[start..]);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn shows(zydra: &Pty, text: &str) -> bool {
    zydra.contents().contains(text)
}

/// The second source has its desktop: one session, which fed the whole
/// replayed `stream`'s scene (its credit for every scene frame went
/// back), so what the server sends next comes in a batch of its own.
async fn second_connected(second: &FakeServer, stream: &Stream) -> Seen {
    let scene: u64 = stream.frames().iter().zip(stream.messages()).filter(|(_, message)| matches!(message, Message::Scene(_))).map(|(frame, _)| frame.len() as u64).sum();
    second.until("the second source's session", |seen| seen.subsystems == 1 && credit(seen, channel::SCENE).first().is_some_and(|bytes| *bytes >= scene)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn switching_keeps_the_hidden_session_and_resumes_its_view_without_a_reconnect() {
    let stream = Stream::load("desktop");
    let (first, second) = (serve(vec![stream.clone()]).await, serve(vec![stream.clone()]).await);
    let home = home("sources-switch", &first, &second);
    let mut zydra = home.zydra(&first, &[], COLS, ROWS);
    until(&zydra, &home, "the shell's screen", shows_the_shell);
    let seen = second_connected(&second, &stream).await;
    // Hidden, it is paced: the scene's credit goes back, the pictures'
    // does not.
    assert_eq!(credit(&seen, channel::TILE), [0], "{}", home.log());

    // What the hidden desktop draws while hidden reaches its mirror, not
    // the screen.
    second.send(&first_row(&stream, "lab-was-here"));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!shows(&zydra, "lab-was-here"), "a hidden source drew:\n{}", zydra.contents());

    zydra.write(NEXT_SOURCE);
    until(&zydra, &home, "the second source's desktop", |screen| screen.contents().contains("lab-was-here"));
    let seen = second.until("its pictures' credit", |seen| credit(seen, channel::TILE).first().is_some_and(|bytes| *bytes > 0)).await;
    assert_eq!((seen.tcp_connections, seen.subsystems), (1, 1), "shown without a reconnect: {seen:#?}");

    zydra.write(NEXT_SOURCE);
    until(&zydra, &home, "the first desktop again", |screen| !screen.contents().contains("lab-was-here") && shows_the_shell(screen));
    let (first_seen, second_seen) = (first.seen(), second.seen());
    assert_eq!((first_seen.tcp_connections, first_seen.subsystems), (1, 1), "{first_seen:#?}");
    assert_eq!((second_seen.tcp_connections, second_seen.subsystems), (1, 1), "{second_seen:#?}");
    assert!(first_seen.sessions[0].iter().all(|message| !matches!(message, Message::Control(Control::Close(_)))), "the first session closed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hidden_sources_notification_shows_with_its_name() {
    let stream = Stream::load("desktop");
    let (first, second) = (serve(vec![stream.clone()]).await, serve(vec![stream.clone()]).await);
    let home = home("sources-notify", &first, &second);
    let zydra = home.zydra(&first, &[], COLS, ROWS);
    until(&zydra, &home, "the shell's screen", shows_the_shell);
    second_connected(&second, &stream).await;
    second.send(&notify(&stream, "Build done", "All green"));
    until(&zydra, &home, "the labelled notification", |screen| {
        let contents = screen.contents();
        contents.lines().any(|line| line.contains(NAME) && line.contains("Build done")) && contents.contains("All green")
    });
}

/// A notification the desktop sends right behind its first scene is new,
/// though the client fed both before it read the hidden source's mirror
/// (it reads it some milliseconds after the feed, under load seconds):
/// only the notifications the first scene held are history.
#[tokio::test(flavor = "multi_thread")]
async fn a_notification_right_behind_a_hidden_sources_first_scene_shows() {
    let stream = Stream::load("desktop");
    let mut frames = stream.frames().to_vec();
    let behind = stream.messages().iter().rposition(|message| matches!(message, Message::Scene(_))).expect("the recording's scene") + 1;
    frames.insert(behind, notify(&stream, "Build done", "All green").to_frame().expect("a notification that fits a frame"));
    let (first, second) = (serve(vec![stream.clone()]).await, serve(vec![Stream::from_frames(frames)]).await);
    let home = home("sources-notify-behind", &first, &second);
    let zydra = home.zydra(&first, &[], COLS, ROWS);
    until(&zydra, &home, "the labelled notification", |screen| {
        let contents = screen.contents();
        contents.lines().any(|line| line.contains(NAME) && line.contains("Build done")) && contents.contains("All green")
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_source_shows_so_and_reconnects_on_pick() {
    let stream = Stream::load("desktop");
    // The second desktop's first session ends at once (no time left); the
    // next one opens.
    let (first, second) = (serve(vec![stream.clone()]).await, serve(vec![Stream::load("no-time-left"), stream.clone()]).await);
    let home = home("sources-dropped", &first, &second);
    let mut zydra = home.zydra(&first, &[], COLS, ROWS);
    until(&zydra, &home, "the shell's screen", shows_the_shell);
    second.until("the second source's ended session", |seen| seen.subsystems == 1).await;

    zydra.write(ZYDRA_MENU);
    until(&zydra, &home, "the Zydra menu's Sources", |screen| screen.contents().contains("Sources"));
    zydra.write(b"s");
    until(&zydra, &home, "the picker with the dropped source", |screen| screen.contents().lines().any(|line| line.contains(NAME) && line.contains("dropped")));
    assert_eq!(second.seen().subsystems, 1, "a dropped source waits for its pick");
    zydra.write(b"2");
    second.until("the reconnect", |seen| seen.subsystems == 2).await;
    until(&zydra, &home, "the second source's desktop", shows_the_shell);
    second.send(&first_row(&stream, "lab-is-back"));
    until(&zydra, &home, "the second source's text", |screen| screen.contents().contains("lab-is-back"));
}

/// What Kitty answers the probe with, its graphics and shared memory
/// queries included (`term::probe`'s `KITTY_PROBE_ID`, `KITTY_SHM_PROBE_ID`)
/// and its cell size, before DA1: the client draws the Kitty tier with its
/// paint layers, its pictures through shared memory.
const KITTY_SHM_REPLIES: &[u8] = b"\x1bP>|kitty(0.40.1)\x1b\\\x1b_Gi=1879048196;OK\x1b\\\x1b_Gi=1879048197;OK\x1b\\\x1b[6;18;9t\x1b[?62;52;c";

#[tokio::test(flavor = "multi_thread")]
async fn in_kitty_a_switch_places_the_pictures_after_any_erase() {
    let stream = Stream::load("desktop");
    let (first, second) = (serve(vec![stream.clone()]).await, serve(vec![stream.clone()]).await);
    let home = home("sources-kitty", &first, &second);
    let port = first.port().to_string();
    let (identity, known_hosts, log) = (home.0.join("identity"), home.0.join("known_hosts"), home.0.join("zydra.log"));
    let args: Vec<&std::ffi::OsStr> = vec![
        std::ffi::OsStr::new("--host"),
        std::ffi::OsStr::new("127.0.0.1"),
        std::ffi::OsStr::new("--port"),
        std::ffi::OsStr::new(&port),
        std::ffi::OsStr::new("--fallback-port"),
        std::ffi::OsStr::new(&port),
        std::ffi::OsStr::new("--identity"),
        identity.as_os_str(),
        std::ffi::OsStr::new("--known-hosts"),
        known_hosts.as_os_str(),
        std::ffi::OsStr::new("--log"),
        log.as_os_str(),
    ];
    let mut zydra = Pty::spawn_answering(std::path::Path::new(env!("CARGO_BIN_EXE_zydra")), &args, &home.0, &[], COLS, ROWS, KITTY_SHM_REPLIES);
    until(&zydra, &home, "the shell's screen", shows_the_shell);
    second_connected(&second, &stream).await;
    second.send(&first_row(&stream, "lab-was-here"));
    // The first desktop's pictures are on the terminal.
    let placements = |bytes: &[u8]| bytes.windows(7).filter(|command| *command == b"\x1b_Ga=p," || *command == b"\x1b_Ga=t,").count();
    let deadline = std::time::Instant::now() + common::pty::DEADLINE;
    while placements(&zydra.raw()) == 0 {
        assert!(std::time::Instant::now() < deadline, "no pictures; the log:\n{}", home.log());
        std::thread::sleep(Duration::from_millis(20));
    }
    // No fence of the fake terminal's is answered: once the presenter stops
    // waiting for one (`kitty::FENCE_WAIT`), pixels go in the frame they
    // are drawn for, as they do in Kitty, which answers at once.
    std::thread::sleep(Duration::from_millis(600));
    let mark = zydra.raw().len();
    zydra.write(NEXT_SOURCE);
    until(&zydra, &home, "the second source's desktop", |screen| screen.contents().contains("lab-was-here"));
    let deadline = std::time::Instant::now() + common::pty::DEADLINE;
    while placements(&zydra.raw()[mark..]) == 0 {
        assert!(std::time::Instant::now() < deadline, "no pictures after the switch; the log:\n{}", home.log());
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(500));
    // Kitty deletes the placements an erase of the display (ED 2) covers:
    // after the switch none comes after the new pictures are placed.
    let after = &zydra.raw()[mark..];
    let placed = after.windows(7).position(|command| command == b"\x1b_Ga=p," || command == b"\x1b_Ga=t,").expect("a picture");
    assert!(!after[placed..].windows(4).any(|bytes| bytes == b"\x1b[2J"), "an erase after the pictures were placed");
    // Detach: the client ends and takes its shared memory with it.
    zydra.write(ZYDRA_MENU);
    until(&zydra, &home, "the Zydra menu", |screen| screen.contents().contains("Detach"));
    zydra.write(b"d");
    zydra.wait();
}
