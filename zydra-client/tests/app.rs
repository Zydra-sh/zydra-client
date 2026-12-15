// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra` with no `--dump`, in a pseudo-terminal against the fake front
//! door: the app loop connects, draws the shell pane's text through the
//! base renderer and text presenter, sends what is typed stamped with the
//! revisions it drew, shows a refusal's hint without opening a terminal
//! session, and gives the terminal back on quit. The screen tests
//! (`tests/screen.rs`) build on the same harness (`common::pty`).
#![cfg(unix)]

mod common;

use common::fake_server::{FakeServer, Seen, Setup, Stream, key};
use common::pty::{Home, Pty, shows_the_shell};
use zydra_proto::input::{Input, InputEvent};
use zydra_proto::{Capability, Control, Message};

const ENROLLED: u8 = 1;
const COLS: u16 = 100;
const ROWS: u16 = 30;
/// What the client offers without `--plain` (`app::offered`).
const OFFERED: [Capability; 10] = [
    Capability::DEFLATE,
    Capability::CLIPBOARD,
    Capability::PREDICT,
    Capability::TERMINAL_COLORS,
    Capability::SWITCH_PHASES,
    Capability::RICH_SCENE,
    Capability::PANEL_MODEL,
    Capability::COSMOJA,
    Capability::COSMOJA_INPUT,
    Capability::PAST_PICTURE,
];

fn zydra(home: &Home, server: &FakeServer) -> Pty {
    home.zydra(server, &[], COLS, ROWS)
}

async fn serve(stream: &str) -> FakeServer {
    FakeServer::start(Setup { accepted: key(ENROLLED).public_key().clone(), streams: vec![Stream::load(stream)] }).await
}

/// Typed keys reach the server as `Key` inputs stamped with the scene and
/// pane revisions the frame drew.
fn typed(seen: &Seen, text: &str) -> Option<Input> {
    seen.sessions.first()?.iter().find_map(|message| match message {
        Message::Input(input) if matches!(&input.event, InputEvent::Key(key) if key.text == text) => Some(input.clone()),
        _ => None,
    })
}

async fn draws_the_shell_and_sends_keys(stream: &str) {
    let server = serve(stream).await;
    let home = Home::new(stream, &server, ENROLLED);
    let mut zydra = zydra(&home, &server);
    zydra.until("the shell's screen", shows_the_shell);
    assert!(zydra.screen(vt100::Screen::alternate_screen), "the desktop is on the alternate screen");

    let seen = server.seen();
    let Some(Message::Control(Control::Hello(hello))) = seen.sessions.first().and_then(|messages| messages.first()) else {
        panic!("no Hello: {seen:#?}")
    };
    assert_eq!(hello.capabilities, OFFERED);
    assert_eq!((hello.viewer.cols, hello.viewer.rows), (COLS, ROWS));

    zydra.write(b"x");
    let seen = server.until("the typed key", |seen| typed(seen, "x").is_some()).await;
    let input = typed(&seen, "x").unwrap();
    assert!(input.scene > 0 && input.pane > 0, "{input:?}");
    assert_eq!((seen.subsystems, seen.pty_channels), (1, 0), "{seen:#?}");

    // Alt+Shift+Z opens the local menu; Detach quits and gives the
    // terminal back.
    zydra.write(b"\x1bZ");
    zydra.until("the menu", |screen| screen.contents().contains("Detach · the desktop keeps running"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    assert!(!zydra.screen(vt100::Screen::alternate_screen), "left the alternate screen");
    assert!(zydra.screen(|screen| !screen.hide_cursor()), "the cursor shows again");
    server.until("the client's Close", |seen| seen.sessions[0].iter().any(|message| matches!(message, Message::Control(Control::Close(_))))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tiling_desktop_draws_the_shell_and_takes_keys() {
    draws_the_shell_and_sends_keys("desktop").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cosmoja_desktop_draws_the_shell_and_takes_keys() {
    draws_the_shell_and_sends_keys("cosmoja").await;
}

/// The size the server last heard in the newest session: the Hello's
/// viewer, then each `Resize`.
fn knows(seen: &Seen, cols: u16, rows: u16) -> bool {
    let mut last = None;
    for message in seen.sessions.last().into_iter().flatten() {
        match message {
            Message::Control(Control::Hello(hello)) => last = Some((hello.viewer.cols, hello.viewer.rows)),
            Message::Input(Input { event: InputEvent::Resize(screen), .. }) => last = Some((screen.cols, screen.rows)),
            _ => {}
        }
    }
    last == Some((cols, rows))
}

/// The server learns every new terminal size: one right after start
/// (before or after the Welcome, as the timing falls; tmux resizes a new
/// pane just after starting its program) and one on the desktop.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_learns_every_new_terminal_size() {
    let server = serve("desktop").await;
    let home = Home::new("resized", &server, ENROLLED);
    let mut zydra = zydra(&home, &server);
    zydra.resize(120, 40);
    zydra.until("the shell's screen", shows_the_shell);
    server.until("the 120x40 viewer", |seen| knows(seen, 120, 40)).await;
    zydra.resize(90, 28);
    server.until("the 90x28 viewer", |seen| knows(seen, 90, 28)).await;
    zydra.write(b"\x1bZ");
    zydra.until("the menu", |screen| screen.contents().contains("Detach · the desktop keeps running"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
}

/// A key the server refuses gets its hint on screen and the first-run
/// prompt, and nothing opens a terminal session until the user asks.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_shows_the_hint_and_opens_nothing() {
    let server = serve("desktop").await;
    let home = Home::new("refused", &server, 9);
    let mut zydra = zydra(&home, &server);
    zydra.until("the hint", |screen| screen.contents().contains("The Zydra app connects to paid workspaces."));
    zydra.until("the keys", |screen| screen.contents().contains("No cloud desktop for this key") && screen.contents().contains("15-minute demo"));
    let seen = server.seen();
    assert_eq!((seen.refusals, seen.subsystems, seen.pty_channels), (1, 0, 0), "{seen:#?}");
    zydra.write(b"q");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    assert_eq!(server.seen().pty_channels, 0);
}
