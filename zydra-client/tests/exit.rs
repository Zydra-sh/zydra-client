// SPDX-License-Identifier: AGPL-3.0-only
//! Every way a cloud session ends, in a pseudo-terminal against the fake
//! front door: the desktop's own Exit and Update and shut down, a detach,
//! a termination signal, a dropped connection, a link gone quiet, the
//! desktop's restart, and a branch switch the desktop started. Each one
//! that ends the client leaves the terminal as it was (main screen, cursor
//! shown, no mouse reports, no bracketed paste) with one line saying what
//! happened and how to come back. A dropped or quiet connection keeps the
//! desktop on screen with a notice on the bar; a restart and a switch
//! show their own cards.
#![cfg(unix)]

mod common;

use common::fake_server::{FakeServer, Setup, Stream, key};
use common::pty::{Home, Pty, shows_the_shell};
use zydra_proto::control::{Close, close};
use zydra_proto::scene::{Panel, PanelKind, Scene, SceneDelta, SceneOp};
use zydra_proto::{Control, Message, Rect, Row, Run, Style};

const ENROLLED: u8 = 1;
const COLS: u16 = 100;
const ROWS: u16 = 30;
/// How the farewell names the fake front door, and the command it gives.
const PLACE: &str = "zydra \u{B7} 127.0.0.1: ";
const AGAIN: &str = "zydra --host 127.0.0.1";

async fn serve() -> FakeServer {
    FakeServer::start(Setup { accepted: key(ENROLLED).public_key().clone(), streams: vec![Stream::load("desktop")] }).await
}

/// The client on the desktop, its shell drawn.
fn on_the_desktop(name: &str, server: &FakeServer) -> (Home, Pty) {
    let home = Home::new(name, server, ENROLLED);
    let zydra = home.zydra(server, &[], COLS, ROWS);
    zydra.until("the shell's screen", shows_the_shell);
    (home, zydra)
}

fn closing(code: u16, reason: &str) -> Message {
    Message::Control(Control::Close(Close { code, reason: reason.into() }))
}

/// The terminal as a shell wants it back: the main screen, the cursor
/// shown, no mouse reports, no bracketed paste; and the one line the
/// client printed.
fn given_back(zydra: &Pty) -> String {
    zydra.screen(|screen| {
        assert!(!screen.alternate_screen(), "left the alternate screen");
        assert!(!screen.hide_cursor(), "the cursor shows");
        assert_eq!(screen.mouse_protocol_mode(), vt100::MouseProtocolMode::None, "no mouse reports");
        assert!(!screen.bracketed_paste(), "no bracketed paste");
        let lines: Vec<String> = screen.contents().lines().map(str::to_owned).filter(|line| !line.trim().is_empty()).collect();
        assert_eq!(lines.len(), 1, "one line: {lines:?}");
        lines[0].clone()
    })
}

/// The desktop menu's Exit closes with `LEFT`: the client ends with exit
/// status 0, as it came.
#[tokio::test(flavor = "multi_thread")]
async fn the_desktops_exit_ends_the_client_with_one_line() {
    let server = serve().await;
    let (home, mut zydra) = on_the_desktop("exit-left", &server);
    server.send(&closing(close::LEFT, "You left your desktop. It keeps running."));
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    assert_eq!(given_back(&zydra), format!("{PLACE}You left your desktop. It keeps running; {AGAIN} opens it again."));
}

#[tokio::test(flavor = "multi_thread")]
async fn update_and_shut_down_ends_the_client_with_one_line() {
    let server = serve().await;
    let (home, mut zydra) = on_the_desktop("exit-shutdown", &server);
    server.send(&closing(close::SHUTTING_DOWN, "Your desktop updates its tools, then shuts down."));
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    assert_eq!(given_back(&zydra), format!("{PLACE}Your desktop updates its tools, then shuts down. {AGAIN} starts it again."));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_detach_says_the_desktop_keeps_running() {
    let server = serve().await;
    let (home, mut zydra) = on_the_desktop("exit-detach", &server);
    zydra.write(b"\x1bZ");
    zydra.until("the menu", |screen| screen.contents().contains("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    assert_eq!(given_back(&zydra), format!("{PLACE}Detached. Your desktop keeps running; {AGAIN} opens it again."));
}

/// SIGTERM ends the client as a quit does: the server gets its Close, the
/// terminal comes back, and the exit status says the signal.
#[tokio::test(flavor = "multi_thread")]
async fn a_termination_signal_ends_the_client_as_a_quit_does() {
    let server = serve().await;
    let (home, mut zydra) = on_the_desktop("exit-signal", &server);
    // SAFETY: kill(2) on the child this test started.
    assert_eq!(unsafe { libc::kill(zydra.pid() as libc::pid_t, libc::SIGTERM) }, 0);
    assert_eq!(zydra.wait(), 128 + 15, "{}", home.log());
    assert_eq!(given_back(&zydra), format!("{PLACE}Closed. Your desktop keeps running; {AGAIN} opens it again."));
    server.until("the client's Close", |seen| seen.sessions[0].iter().any(|message| matches!(message, Message::Control(Control::Close(_))))).await;
}

/// The client's bottom row: where its notices go over the desktop.
fn bar(screen: &vt100::Screen) -> String {
    let (rows, _) = screen.size();
    screen.contents().lines().nth(usize::from(rows) - 1).unwrap_or_default().to_owned()
}

/// The network drops under the desktop and comes back: the desktop stays
/// on screen the whole time, with no card over it, while the bar says the
/// client reconnects; the new connection's desktop takes its place and the
/// bar's notice goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_connection_keeps_the_desktop_and_reconnects_in_the_background() {
    let server = serve().await;
    let (home, mut zydra) = on_the_desktop("exit-soft", &server);
    server.drop_connections();
    let deadline = std::time::Instant::now() + common::pty::DEADLINE;
    let mut said = false;
    loop {
        let (shell, text, bar) = zydra.screen(|screen| (shows_the_shell(screen), screen.contents(), bar(screen)));
        assert!(shell, "the desktop stays on screen:\n{text}");
        assert!(!text.contains("dropped") && !text.contains("Signing in"), "no card covers it:\n{text}");
        said |= bar.contains("Reconnecting");
        if said && server.seen().subsystems == 2 && !bar.contains("Reconnecting") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no reconnect in the background:\n{text}\n{}", home.log());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(home.log().contains("reconnect in the background ended (caught up)"), "{}", home.log());
    zydra.write(b"\x1bZ");
    zydra.until("the menu", |screen| screen.contents().contains("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
}

/// The network goes away for good: the desktop stays with "Reconnecting"
/// on the bar, keys typed meanwhile go nowhere, and leaving from the menu
/// says the desktop runs on.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_keeps_the_desktop_and_leaving_says_so() {
    let server = serve().await;
    let (home, mut zydra) = on_the_desktop("exit-lost", &server);
    server.drop_connections();
    drop(server);
    zydra.until("the bar's notice", |screen| bar(screen).contains("Reconnecting"));
    // q no longer quits from a card: it goes nowhere.
    zydra.write(b"q");
    std::thread::sleep(std::time::Duration::from_millis(300));
    zydra.screen(|screen| assert!(shows_the_shell(screen) && bar(screen).contains("Reconnecting"), "{}", screen.contents()));
    zydra.write(b"\x1bZ");
    zydra.until("the menu", |screen| screen.contents().contains("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    let line = given_back(&zydra);
    assert!(line.ends_with(&format!("Your desktop keeps running; {AGAIN} opens it again.")), "{line}");
}

/// The link goes quiet (the server's answers stop coming): after a few
/// seconds the bar says so over the desktop, and once the answers come
/// again the notice goes, on the same connection.
#[tokio::test(flavor = "multi_thread")]
async fn a_quiet_link_says_so_on_the_bar_until_it_is_heard_again() {
    let server = serve().await;
    let (home, zydra) = on_the_desktop("exit-quiet", &server);
    server.hold_answers(true);
    zydra.until("the quiet link's notice", |screen| bar(screen).contains("Waiting for 127.0.0.1"));
    assert!(zydra.screen(shows_the_shell), "{}", zydra.contents());
    server.hold_answers(false);
    zydra.until("the notice gone", |screen| !bar(screen).contains("Waiting for") && shows_the_shell(screen));
    assert_eq!(server.seen().subsystems, 1, "the same connection: {}", home.log());
}

/// A link quiet for 20 s is given up: a new connection is made while the
/// desktop stays on screen.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_quiet_for_twenty_seconds_is_given_up_for_a_new_connection() {
    let server = serve().await;
    let (home, zydra) = on_the_desktop("exit-stall", &server);
    server.hold_answers(true);
    zydra.until("the quiet link's notice", |screen| bar(screen).contains("Waiting for 127.0.0.1"));
    server.until("a second connection", |seen| seen.subsystems == 2).await;
    assert!(home.log().contains("the connection is given up"), "{}", home.log());
    zydra.until("the new connection's desktop", |screen| shows_the_shell(screen) && !bar(screen).contains("Reconnecting") && !bar(screen).contains("Waiting"));
}

/// The desktop's menu Restart: the relay closes with `RESTARTING` and the
/// client goes straight back, saying what happens meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_comes_back_by_itself() {
    let server = serve().await;
    let (home, mut zydra) = on_the_desktop("exit-restart", &server);
    server.send(&closing(close::RESTARTING, "Restarting your desktop. Your files are kept."));
    zydra.until("the restored shell", |screen| shows_the_shell(screen) && !screen.contents().contains("Restarting"));
    server.until("a second session", |seen| seen.sessions.len() == 2).await;
    assert!(home.log().contains("Retrying(250ms, Closed(11)"), "{}", home.log());
    zydra.write(b"\x1bZ");
    zydra.until("the menu", |screen| screen.contents().contains("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
}

fn row(text: &str) -> Row {
    Row { runs: vec![Run { style: Style::default(), text: text.into(), cols: text.chars().count() as u16, link: 0 }], wrapped: false }
}

/// The desktop shows its switch hint as it sends the switch, then goes
/// away: the client shows the switch's card over the old desktop at once,
/// keeps it (not "Reconnecting") over the reconnect, and drops it on the
/// restored desktop's first frame.
#[tokio::test(flavor = "multi_thread")]
async fn a_branch_switch_shows_its_card_until_the_restored_desktop() {
    let stream = Stream::load("desktop");
    let mut mirror = zydra_proto::mirror::Mirror::new();
    for message in stream.messages() {
        mirror.apply(&message);
    }
    let revision = mirror.scene().expect("a scene").revision;
    let server = FakeServer::start(Setup { accepted: key(ENROLLED).public_key().clone(), streams: vec![stream] }).await;
    let (home, mut zydra) = on_the_desktop("exit-switch", &server);
    let bar = Panel {
        id: 901,
        kind: PanelKind::STATUS_BAR,
        rect: Rect { left: 0, top: i32::from(ROWS) - 1, width: COLS, height: 1 },
        rows: vec![row(" main \u{258C}  Switching to the branch from 01:59\u{2026}")],
        ..Panel::default()
    };
    server.send(&Message::Scene(Scene::Delta(SceneDelta { revision: revision + 1, ops: vec![SceneOp::Panel(bar)] })));
    zydra.until("the switch's card over the desktop", |screen| {
        let text = screen.contents();
        text.contains("Switching branches\u{2026}") && text.contains("[esc] hide") && text.contains("Switching")
    });
    server.send(&closing(close::GOING_AWAY, "the desktop went away; reconnect"));
    zydra.until("the card over the reconnect", |screen| screen.contents().contains("It comes back here by itself."));
    assert!(!zydra.contents().contains("Reconnecting"), "{}", zydra.contents());
    zydra.until("the restored shell", |screen| shows_the_shell(screen) && !screen.contents().contains("Switching branches"));
    zydra.write(b"\x1bZ");
    zydra.until("the menu", |screen| screen.contents().contains("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
}
