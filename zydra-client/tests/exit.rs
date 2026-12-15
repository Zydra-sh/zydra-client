// SPDX-License-Identifier: AGPL-3.0-only
//! Every way a cloud session ends, in a pseudo-terminal against the fake
//! front door: the desktop's own Exit and Update and shut down, a detach,
//! a termination signal, a dropped connection, the desktop's restart, and
//! a branch switch the desktop started. Each one that ends the client
//! leaves the terminal as it was (main screen, cursor shown, no mouse
//! reports, no bracketed paste) with one line saying what happened and
//! how to come back; each one it comes back from shows its own card.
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

/// The network goes away: the reconnect card says so, and quitting from
/// it says the desktop runs on.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_shows_its_card_and_quitting_says_so() {
    let server = serve().await;
    let (home, mut zydra) = on_the_desktop("exit-lost", &server);
    server.drop_connections();
    drop(server);
    zydra.until("the reconnect card", |screen| screen.contents().contains("The connection to 127.0.0.1 dropped. Your desktop keeps running."));
    assert!(zydra.contents().contains("Reconnecting"), "{}", zydra.contents());
    zydra.write(b"q");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    let line = given_back(&zydra);
    assert!(line.ends_with(&format!("Your desktop keeps running; {AGAIN} opens it again.")), "{line}");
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
