// SPDX-License-Identifier: AGPL-3.0-only
//! What `zydra --tier text` draws, in a pseudo-terminal against the fake
//! front door, parsed with `vt100`: the pane text, the status bar and
//! Cosmoja's chrome, an open menu that hover lights without
//! a frame to the server, typed keys whose echo is drawn, a wheel through
//! history that asks for one page and none while inside it, and `--plain`
//! with the cursor on the pane's cursor, no image command and a
//! notification as a text line.
#![cfg(unix)]

mod common;

use std::time::{Duration, Instant};

use common::fake_server::{FakeServer, Seen, Setup, Stream, key};
use common::pty::{Home, shows_the_shell};
use zydra_proto::cosmoja::LayoutMode;
use zydra_proto::input::{Button, HistoryRequest, InputEvent, Pointer, PointerAction, PointerPos};
use zydra_proto::mirror::Mirror;
use zydra_proto::pane::{Cursor, HistoryPage, Pane, PaneDelta, PaneOp, PaneSnapshot};
use zydra_proto::scene::{Content, HitTarget, Notification, Panel, PanelKind, Place, Rich, RichSnapshot, Scene, SceneDelta, SceneOp, SceneSnapshot, Theme, Window};
use zydra_proto::{Control, GridSize, Message, Rect, Row, Run, Screen, Style};

const ENROLLED: u8 = 1;
const COLS: u16 = 100;
const ROWS: u16 = 30;

async fn serve(stream: Stream) -> FakeServer {
    FakeServer::start(Setup { accepted: key(ENROLLED).public_key().clone(), streams: vec![stream] }).await
}

/// A recording replayed into a mirror, as the client holds it at the end.
fn replayed(stream: &Stream) -> Mirror {
    let mut mirror = Mirror::new();
    for message in stream.messages() {
        mirror.apply(&message);
    }
    mirror
}

/// The shell's pane in a mirror: its handle and state.
fn shell(mirror: &Mirror) -> (u32, &zydra_proto::mirror::PaneMirror) {
    let scene = mirror.scene().expect("a scene");
    scene
        .windows
        .iter()
        .find_map(|window| match window.content {
            Content::Cells { pane } => mirror.pane(pane).map(|state| (pane, state)),
            _ => None,
        })
        .expect("a shell window")
}

fn row_text(row: &Row) -> String {
    row.runs.iter().map(|run| run.text.as_str()).collect()
}

fn line(screen: &vt100::Screen, row: u16) -> String {
    screen.contents_between(row, 0, row, COLS)
}

fn row(text: &str) -> Row {
    Row { runs: vec![Run { style: Style::default(), text: text.into(), cols: text.chars().count() as u16, link: 0 }], wrapped: false }
}

/// Waits until the server has seen no new client frame for 300 ms and
/// returns how many it saw in the first session.
async fn settled(server: &FakeServer) -> usize {
    let mut count = server.seen().sessions.first().map_or(0, Vec::len);
    let mut since = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(10);
    while since.elapsed() < Duration::from_millis(300) {
        assert!(Instant::now() < deadline, "the client kept sending");
        tokio::time::sleep(Duration::from_millis(20)).await;
        let now = server.seen().sessions.first().map_or(0, Vec::len);
        if now != count {
            (count, since) = (now, Instant::now());
        }
    }
    count
}

fn inputs(seen: &Seen) -> Vec<InputEvent> {
    seen.sessions.first().into_iter().flatten().filter_map(|message| if let Message::Input(input) = message { Some(input.event.clone()) } else { None }).collect()
}

/// An SGR mouse report for 0-based `col`, `row`.
fn sgr(button: u8, col: u16, row: u16, release: bool) -> Vec<u8> {
    format!("\x1b[<{button};{};{}{}", col + 1, row + 1, if release { 'm' } else { 'M' }).into_bytes()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tiling_desktop_draws_its_panes_frames_and_status_bar() {
    let stream = Stream::load("desktop");
    let mirror = replayed(&stream);
    let server = serve(stream).await;
    let home = Home::new("screen-tiling", &server, ENROLLED);
    let mut zydra = home.zydra(&server, &[], COLS, ROWS);
    zydra.until("the shell's screen", shows_the_shell);
    let scene = mirror.scene().unwrap();
    let status = scene.panels.iter().find(|panel| panel.kind == PanelKind::STATUS_BAR).expect("a status bar in the recording");
    let wanted = row_text(&status.rows[0]).trim().to_owned();
    zydra.until("the status bar", |screen| line(screen, status.rect.top as u16).trim() == wanted);
    // The shell's window is framed, its title in the tag on the top edge.
    let window = scene.windows.iter().find(|window| matches!(window.content, Content::Cells { .. })).unwrap();
    let tile = window.place.chrome.expect("a tiled window has chrome").tile;
    zydra.screen(|screen| {
        let top = line(screen, tile.top as u16);
        assert!(top.contains(&window.title), "{top:?}");
        let corner = screen.cell(tile.top as u16, tile.left as u16).unwrap().contents();
        assert!(matches!(corner, "╭" | "┌" | "├"), "{corner:?}");
    });
    zydra.write(b"\x1bZ");
    zydra.until("the menu", |screen| screen.contents().contains("Detach · the desktop keeps running"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cosmoja_desktop_draws_its_top_bar_title_bars_and_dock() {
    let stream = Stream::load("cosmoja");
    let mirror = replayed(&stream);
    let cosmoja = mirror.cosmoja().expect("a Cosmoja recording");
    assert_eq!(cosmoja.layout.mode, LayoutMode::COSMOJA);
    let server = serve(stream).await;
    let home = Home::new("screen-cosmoja", &server, ENROLLED);
    let zydra = home.zydra(&server, &[], COLS, ROWS);
    zydra.until("the shell's screen", shows_the_shell);
    zydra.until("the top bar", |screen| line(screen, 0).contains("Zydra") && line(screen, 0).contains(cosmoja.top_bar.app.as_str()));
    let shell_window = mirror.scene().unwrap().windows.iter().find(|window| matches!(window.content, Content::Cells { .. })).unwrap();
    let placed = cosmoja.windows.iter().find(|placed| placed.handle == shell_window.handle).unwrap();
    zydra.screen(|screen| {
        let bar = line(screen, placed.frame.top as u16);
        assert!(bar.contains(&shell_window.title) && bar.contains('×'), "{bar:?}");
        let dock = line(screen, ROWS - 2);
        assert!(!dock.trim().is_empty(), "the dock's marks: {dock:?}");
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn typed_keys_reach_the_desktop_and_their_echo_is_drawn() {
    let stream = Stream::load("desktop");
    let mirror = replayed(&stream);
    let (pane, state) = shell(&mirror);
    let (revision, cursor) = (state.revision(), *state.cursor());
    let server = serve(stream).await;
    let home = Home::new("screen-echo", &server, ENROLLED);
    let mut zydra = home.zydra(&server, &[], COLS, ROWS);
    zydra.until("the shell's screen", shows_the_shell);
    zydra.write(b"x");
    let seen = server.until("the typed key", |seen| inputs(seen).iter().any(|event| matches!(event, InputEvent::Key(key) if key.text == "x"))).await;
    let stamped = seen.sessions[0].iter().find_map(|message| match message {
        Message::Input(input) if matches!(&input.event, InputEvent::Key(key) if key.text == "x") => Some(input.pane),
        _ => None,
    });
    assert_eq!(stamped, Some(revision), "the key names the pane revision drawn");
    // The desktop's echo: the typed letter after the prompt, the cursor
    // after it.
    let ops = vec![
        PaneOp::Cells { row: cursor.row, col: cursor.col, runs: vec![Run { style: Style::default(), text: "x".into(), cols: 1, link: 0 }] },
        PaneOp::Cursor(Cursor { col: cursor.col + 1, ..cursor }),
    ];
    server.send(&Message::Pane(Pane::Delta(PaneDelta { pane, revision: revision + 1, ops })));
    zydra.until("the echo", |screen| screen.contents().lines().any(|line| line.contains("$ x")));
    zydra.screen(|screen| {
        let (row, col) = screen.cursor_position();
        assert_eq!(screen.cell(row, col - 1).unwrap().contents(), "x", "the cursor follows the echo");
    });
}

/// The menu's hovered item lights at once, before the desktop answers (this
/// fake desktop never does), and the pointer move goes to the desktop too,
/// as over SSH, so the desktop's own selection can follow it.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_menu_is_drawn_and_hover_lights_it_and_goes_to_the_desktop() {
    let stream = Stream::load("desktop");
    let revision = replayed(&stream).scene().unwrap().revision;
    let server = serve(stream).await;
    let home = Home::new("screen-menu", &server, ENROLLED);
    let mut zydra = home.zydra(&server, &[], COLS, ROWS);
    zydra.until("the shell's screen", shows_the_shell);
    let menu = Panel {
        id: 900,
        kind: PanelKind::MENU,
        rect: Rect { left: 10, top: 5, width: 24, height: 3 },
        rows: vec![row(" Open settings"), row(" Leave the desktop")],
        targets: vec![HitTarget { rect: Rect { left: 0, top: 0, width: 24, height: 1 }, action: 1 }, HitTarget { rect: Rect { left: 0, top: 1, width: 24, height: 1 }, action: 2 }],
        ..Panel::default()
    };
    server.send(&Message::Scene(Scene::Delta(SceneDelta { revision: revision + 1, ops: vec![SceneOp::Panel(menu)] })));
    zydra.until("the menu", |screen| line(screen, 5).contains("Open settings") && line(screen, 6).contains("Leave the desktop"));
    settled(&server).await;
    let unlit = zydra.screen(|screen| screen.cell(6, 12).unwrap().bgcolor());
    zydra.write(&sgr(35, 12, 6, false));
    zydra.until("the hovered item lit", |screen| screen.cell(6, 12).unwrap().bgcolor() != unlit);
    zydra.screen(|screen| assert_ne!(screen.cell(6, 30).unwrap().bgcolor(), screen.cell(5, 30).unwrap().bgcolor(), "the whole item lights, the other does not"));
    let hover = Pointer { pos: PointerPos { col: 12, row: 6, px: None }, button: Button::None, action: PointerAction::Move, mods: 0 };
    server.until("the hover at the desktop", |seen| inputs(seen).contains(&InputEvent::Pointer(hover))).await;
    assert!(!inputs(&server.seen()).iter().any(|input| matches!(input, InputEvent::PanelAction { .. })), "hover acts on nothing");
    // A click sends the item's action.
    zydra.write(&sgr(0, 12, 6, false));
    zydra.write(&sgr(0, 12, 6, true));
    server.until("the action", |seen| inputs(seen).contains(&InputEvent::PanelAction { panel: 900, action: 2 })).await;
}

/// A desktop of one shell window whose pane holds 1000 rows of history
/// the client has none of.
fn long_history() -> (Stream, u32) {
    let recorded = Stream::load("desktop");
    let welcome = recorded.frames()[0].clone();
    assert!(matches!(recorded.messages()[0], Message::Control(Control::Welcome(_))));
    let theme = Theme { foreground: [220, 220, 220], background: [10, 10, 10], ..Theme::default() };
    let window = Window {
        handle: 1,
        id: "shell".into(),
        app: "terminal".into(),
        title: "shell".into(),
        place: Place { rect: Rect { left: 0, top: 0, width: COLS, height: ROWS - 1 }, ..Place::default() },
        flags: 0,
        content: Content::Cells { pane: 1 },
    };
    let screen = Screen { cols: COLS, rows: ROWS, cell_width: 0, cell_height: 0 };
    let scene = SceneSnapshot { revision: 1, screen, theme, windows: vec![window], focus: Some(1), ..SceneSnapshot::default() };
    let pane = PaneSnapshot {
        pane: 1,
        revision: 1,
        size: GridSize { cols: COLS, rows: ROWS - 1 },
        top: 1000,
        history: 1000,
        rows: vec![row("live")],
        cursor: Cursor { row: 0, col: 4, visible: true, ..Cursor::default() },
        ..PaneSnapshot::default()
    };
    let frames = vec![
        welcome,
        Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: Rich::default() })).to_frame().unwrap(),
        Message::Pane(Pane::Snapshot(pane)).to_frame().unwrap(),
    ];
    (Stream::from_frames(frames), 1)
}

fn history_requests(seen: &Seen) -> Vec<HistoryRequest> {
    inputs(seen).into_iter().filter_map(|event| if let InputEvent::History(request) = event { Some(request) } else { None }).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wheel_in_history_asks_for_one_page_and_none_inside_it() {
    let (stream, pane) = long_history();
    let server = serve(stream).await;
    let home = Home::new("screen-history", &server, ENROLLED);
    let mut zydra = home.zydra(&server, &[], COLS, ROWS);
    zydra.until("the live row", |screen| line(screen, 0).starts_with("live"));
    zydra.write(&sgr(64, 10, 10, false));
    zydra.until("three rows of history above", |screen| line(screen, 3).starts_with("live") && line(screen, ROWS - 2).contains("Jump to live"));
    let seen = server.until("a history request", |seen| !history_requests(seen).is_empty()).await;
    let asked = history_requests(&seen);
    assert_eq!(asked.len(), 1, "{asked:?}");
    let request = asked[0];
    assert_eq!(request.pane, pane);
    assert!(request.start + u64::from(request.count) == 1000 && request.count >= ROWS - 1, "{request:?}");
    let rows = (0..request.count).map(|index| row(&format!("old {}", request.start + u64::from(index)))).collect();
    server.send(&Message::Pane(Pane::History(HistoryPage { pane, revision: 1, start: request.start, first_existing: 0, rows })));
    zydra.until("the page's rows", |screen| line(screen, 2).starts_with("old 999"));
    // Past the client's first history prefetch (800 ms after the Welcome),
    // as a slow runner is (macOS CI): the frames the wheel draws now also
    // prefetch older history, which may ask for rows above the page but
    // never for the page's own.
    tokio::time::sleep(Duration::from_secs(1)).await;
    for notch in 0..5 {
        zydra.write(&sgr(64, 10, 10, false));
        let first = format!("old {}", 997 - 3 * (notch + 1));
        zydra.until(&first, |screen| line(screen, 0).starts_with(&first));
    }
    settled(&server).await;
    let later = history_requests(&server.seen());
    assert!(
        later[1..].iter().all(|asked| asked.start + u64::from(asked.count) <= request.start),
        "scrolling inside the fetched page asks for none of it: {later:?}"
    );
    // A key goes back to the live screen.
    zydra.write(b"a");
    zydra.until("the live screen", |screen| line(screen, 0).starts_with("live"));
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_shows_the_focused_pane_its_cursor_and_a_notification_line() {
    let stream = Stream::load("desktop");
    let mirror = replayed(&stream);
    let (_, state) = shell(&mirror);
    let cursor = *state.cursor();
    let revision = mirror.scene().unwrap().revision;
    let server = serve(stream).await;
    let home = Home::new("screen-plain", &server, ENROLLED);
    let zydra = home.zydra(&server, &["--plain"], COLS, ROWS);
    zydra.until("the shell's screen", shows_the_shell);
    zydra.screen(|screen| {
        assert!(!screen.contents().chars().any(|char| ('\u{2500}'..='\u{257f}').contains(&char)), "no frames:\n{}", screen.contents());
        assert_eq!(screen.cursor_position(), (cursor.row, cursor.col), "the terminal's cursor is the pane's");
        assert!(!screen.hide_cursor());
        assert!(line(screen, ROWS - 1).contains("window"), "the status row: {:?}", line(screen, ROWS - 1));
    });
    // After the probe's queries, which end with DA1: a Kitty graphics
    // command (APC G) or a Sixel (DCS) would be an image.
    let raw = zydra.raw();
    let drawn = &raw[raw.windows(3).rposition(|bytes| bytes == b"\x1b[c").map_or(0, |at| at + 3)..];
    assert!(!drawn.windows(3).any(|bytes| bytes == b"\x1b_G") && !drawn.windows(2).any(|bytes| bytes == b"\x1bP"), "an image command");
    let notification = Notification { id: 77, window: None, app: "terminal".into(), title: "Build done".into(), body: "All green".into() };
    server.send(&Message::Scene(Scene::Delta(SceneDelta { revision: revision + 1, ops: vec![SceneOp::Notify(notification)] })));
    zydra.until("the notification's line", |screen| (0..ROWS).any(|row| line(screen, row).starts_with("! Build done: All green")));
}
