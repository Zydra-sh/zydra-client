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
use zydra_proto::input::{Input, InputEvent, mods};
use zydra_proto::scene::{EntryKind, HitTarget, ModelEntry, ModelKind, Panel, PanelKind, PanelModel};
use zydra_proto::view::{Act, Binding, Invoke, KeyMap, MenuItem, MenuPage, MenuTree, View, page};
use zydra_proto::{Capability, Control, Message, Rect, Row, Run, Style};

const ENROLLED: u8 = 1;
const COLS: u16 = 100;
const ROWS: u16 = 30;
/// What the client offers without `--plain` (`app::offered`).
const OFFERED: [Capability; 18] = [
    Capability::DEFLATE,
    Capability::CLIPBOARD,
    Capability::PREDICT,
    Capability::TERMINAL_COLORS,
    Capability::SWITCH_PHASES,
    Capability::FILE_OFFER,
    Capability::TILE_COPY,
    Capability::TILE_CACHE,
    Capability::TILE_ZSTD,
    Capability::RICH_SCENE,
    Capability::PANEL_MODEL,
    Capability::COSMOJA,
    Capability::COSMOJA_INPUT,
    Capability::PAST_PICTURE,
    Capability::VIEW_MENUS,
    Capability::ASK_BUTTON,
    Capability::PICTURES,
    Capability::VIEW_LAYOUT,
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

/// The host menus' tree revision in [`with_host_menus`].
const MENUS_REV: u64 = 4;
const MENU_LABELS: [&str; 2] = ["Local launch", "Local restart"];

/// `stream` as a desktop that sends the host menus sends it: its Welcome
/// grants `VIEW_MENUS` (as the relay does), and the key map (Alt+M opens
/// the main page) and a tree with the main page, two items, follow it.
fn with_host_menus(stream: &str) -> Stream {
    let mut messages = Stream::load(stream).messages();
    let Some(Message::Control(Control::Welcome(welcome))) = messages.first_mut() else { panic!("a Welcome first") };
    welcome.capabilities.push(Capability::VIEW_MENUS);
    let row = |text: &str| Row { runs: vec![Run { style: Style::default(), text: format!(" {text}"), cols: text.len() as u16 + 1, link: 0 }], wrapped: false };
    let rect = Rect { left: 30, top: 8, width: 30, height: 2 };
    let targets = (0..2).map(|at| HitTarget { rect: Rect { left: 0, top: at, width: 30, height: 1 }, action: at as u32 + 1 }).collect();
    let panel = Panel { kind: PanelKind::MENU, rect, rows: MENU_LABELS.map(row).into(), targets, selected: Some(1), ..Panel::default() };
    let entry = |action: u32| ModelEntry { kind: EntryKind::ITEM, action, label: MENU_LABELS[action as usize - 1].into(), enabled: true, ..ModelEntry::default() };
    let model = PanelModel { kind: ModelKind::MENU, entries: vec![entry(1), entry(2)], ..PanelModel::default() };
    let main = MenuPage {
        id: page::MAIN,
        panel,
        model: Some(model),
        items: (1..=2).map(|id| MenuItem { id, act: Act::INVOKE, page: 0, key: String::new() }).collect(),
        selected: 1,
        ..MenuPage::default()
    };
    let keys = KeyMap { bindings: vec![Binding { command: "menu".into(), chords: vec!["alt+m".into()], opens: page::MAIN }] };
    let tree = MenuTree { rev: MENUS_REV, pages: vec![main], images: Vec::new() };
    messages.splice(1..1, [Message::View(View::KeyMap(keys)), Message::View(View::Menus(tree))]);
    Stream::from_frames(messages.iter().map(|message| message.to_frame().expect("a frame")).collect())
}

/// A key the client sent for Alt+M.
fn sent_alt_m(seen: &Seen) -> bool {
    seen.sessions.first().is_some_and(|messages| {
        messages.iter().any(|message| matches!(message, Message::Input(input) if matches!(&input.event, InputEvent::Key(key) if key.key == "m" && key.mods & mods::ALT != 0)))
    })
}

/// With the grant, Alt+M opens the main page in the client and sends
/// nothing, Down moves in it, and Enter sends the one `Invoke` and closes
/// it; keys go to the desktop again after.
async fn runs_the_host_menus_locally(stream: &str) {
    let accepted = key(ENROLLED).public_key().clone();
    let server = FakeServer::start(Setup { accepted, streams: vec![with_host_menus(stream)] }).await;
    let home = Home::new(&format!("menus-{stream}"), &server, ENROLLED);
    let mut zydra = zydra(&home, &server);
    zydra.until("the shell's screen", shows_the_shell);
    zydra.write(b"\x1bm");
    zydra.until("the local menu", |screen| screen.contents().contains(MENU_LABELS[1]));
    zydra.write(b"\x1b[B\r");
    let invoked = |seen: &Seen| seen.sessions.first().is_some_and(|messages| messages.iter().any(|message| matches!(message, Message::View(View::Invoke(_)))));
    let seen = server.until("the menu's Invoke", invoked).await;
    let invokes: Vec<&Invoke> = seen.sessions[0]
        .iter()
        .filter_map(|message| match message {
            Message::View(View::Invoke(invoke)) => Some(invoke),
            _ => None,
        })
        .collect();
    assert_eq!(invokes, [&Invoke { seq: 1, rev: MENUS_REV, page: page::MAIN, item: 2 }]);
    assert!(!sent_alt_m(&seen), "the chord stays in the client");
    assert!(!seen.sessions[0].iter().any(|message| matches!(message, Message::Input(input) if matches!(&input.event, InputEvent::Key(key) if key.key == "ArrowDown" || key.key == "Enter"))), "the menu's keys stay in the client");
    zydra.until("the menu closed", |screen| !screen.contents().contains(MENU_LABELS[1]));
    zydra.write(b"x");
    server.until("the typed key", |seen| typed(seen, "x").is_some()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tiling_desktop_that_sends_the_host_menus_has_them_run_in_the_client() {
    runs_the_host_menus_locally("desktop").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cosmoja_desktop_that_sends_the_host_menus_has_them_run_in_the_client() {
    runs_the_host_menus_locally("cosmoja").await;
}

/// Without the grant (today's production relay) Alt+M goes to the desktop
/// as a key, as before.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_grant_the_menu_chord_goes_to_the_desktop() {
    let server = serve("desktop").await;
    let home = Home::new("menus-fallback", &server, ENROLLED);
    let mut zydra = zydra(&home, &server);
    zydra.until("the shell's screen", shows_the_shell);
    zydra.write(b"\x1bm");
    server.until("Alt+M as a key", sent_alt_m).await;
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

/// Offers `report.pdf` to the client, which takes it, and sends the first
/// half; what is in the Downloads folder then.
async fn half_a_download(server: &FakeServer, home: &Home, zydra: &mut Pty) -> std::path::PathBuf {
    use zydra_proto::control::{FileChunk, FileOffer};
    let accepts = |seen: &Seen| seen.sessions.iter().flatten().filter(|message| matches!(message, Message::Control(Control::FileAccept(7)))).count();
    let before = accepts(&server.seen());
    server.send(&Message::Control(Control::FileOffer(FileOffer { id: 7, name: "report.pdf".into(), size: 10, sha256: sha256(b"0123456789"), source: "the agent".into() })));
    zydra.until("the question", |screen| screen.contents().contains("Save a file from the agent?"));
    zydra.write(b"\r");
    server.until("the accept", |seen| accepts(seen) > before).await;
    server.send(&Message::Control(Control::FileChunk(FileChunk { id: 7, offset: 0, bytes: b"01234".to_vec() })));
    let part = home.0.join("Downloads/report.pdf.part");
    wait_for("half the file", || std::fs::read(&part).is_ok_and(|bytes| bytes == b"01234")).await;
    part
}

fn sha256(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes).as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn wait_for(what: &str, done: impl Fn() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{what} never came");
}

/// A download whose connection drops is given up with its `.part` file,
/// and the same button works on the next connection: its offer has the
/// same number, and the old download took the new one's first piece.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_cut_off_with_its_connection_is_dropped_and_works_again() {
    use zydra_proto::control::FileChunk;
    let mut stream = Stream::load("desktop").messages();
    let Some(Message::Control(Control::Welcome(welcome))) = stream.first_mut() else { panic!("a Welcome first") };
    welcome.capabilities.push(Capability::FILE_OFFER);
    let stream = Stream::from_frames(stream.iter().map(|message| message.to_frame().unwrap()).collect());
    let server = FakeServer::start(Setup { accepted: key(ENROLLED).public_key().clone(), streams: vec![stream] }).await;
    let home = Home::new("download", &server, ENROLLED);
    let mut zydra = zydra(&home, &server);
    zydra.until("the shell's screen", shows_the_shell);
    let part = half_a_download(&server, &home, &mut zydra).await;
    server.drop_connections();
    wait_for("the end of the first try", || !part.exists()).await;
    zydra.until("the word of it", |screen| screen.contents().contains("A file was not saved"));
    server.until("the next connection", |seen| seen.subsystems == 2 && seen.sessions.len() == 2 && !seen.sessions[1].is_empty()).await;
    zydra.until("the shell's screen again", shows_the_shell);
    half_a_download(&server, &home, &mut zydra).await;
    server.send(&Message::Control(Control::FileChunk(FileChunk { id: 7, offset: 5, bytes: b"56789".to_vec() })));
    server.send(&Message::Control(Control::FileDone(7)));
    let saved = home.0.join("Downloads/report.pdf");
    wait_for("the saved file", || std::fs::read(&saved).is_ok_and(|bytes| bytes == b"0123456789")).await;

    // Leaving in the middle of one leaves nothing half done either.
    let half = home.0.join("Downloads/report (2).pdf.part");
    server.send(&Message::Control(Control::FileOffer(zydra_proto::control::FileOffer { id: 8, name: "report.pdf".into(), size: 10, sha256: sha256(b"0123456789"), source: "the agent".into() })));
    zydra.until("the question", |screen| screen.contents().contains("report (2).pdf"));
    zydra.write(b"\r");
    wait_for("the second download", || half.exists()).await;
    zydra.write(b"\x1bZ");
    zydra.until("the menu", |screen| screen.contents().contains("Detach · the desktop keeps running"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    assert!(!half.exists(), "a .part file stayed after the client left");
}
