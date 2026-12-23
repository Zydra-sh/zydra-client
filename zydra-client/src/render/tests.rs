// SPDX-License-Identifier: AGPL-3.0-only
//! The renderer and its local state against scenes built here: what lands
//! in which cell, what each cell hits, and what input sends.

use std::time::{Duration, Instant};

use zydra_proto::client::{Events, HistoryLoaded, SceneChange, SceneParts};
use zydra_proto::control::{Limits, Welcome};
use zydra_proto::cosmoja::{
    Cosmoja, CosmojaInput, CosmojaSnapshot, CosmojaWindow, DragPhase, FrameHit, Geometry, Layout, LayoutMode, WindowAction, WindowState, frame_rect, hit_frame, work_area,
};
use zydra_proto::input::{Button, InputEvent, KeyAction, PointerAction, mods};
use zydra_proto::pane::{CellPos, HistoryPage, Pane, PaneSnapshot, Selection};
use zydra_proto::scene::{
    Chrome, Content, HitTarget, Motion, Notification, Panel, PanelKind, Place, Rich, RichSnapshot, Scene, SceneDelta, SceneOp, SceneSnapshot, Theme, Window,
};
use zydra_proto::{Capability, Color, GridSize, Message, Rect, Row, Run, Screen, Style};

use super::*;
use crate::frame::{PaneKey, SourceId};
use crate::term::input::{Event, Mouse, Pos, Wheel};

const SCREEN: Screen = Screen { cols: 80, rows: 24, cell_width: 0, cell_height: 0 };

fn theme() -> Theme {
    let mut palette = [[0; 3]; 16];
    palette[1] = [200, 0, 0];
    palette[4] = [0, 0, 200];
    Theme { foreground: [220, 220, 220], background: [10, 10, 10], selection: [60, 60, 120], palette, accents: vec![[0, 120, 200]], ..Theme::default() }
}

fn row(text: &str) -> Row {
    Row { runs: vec![Run { style: Style::default(), text: text.into(), cols: width(text), link: 0 }], wrapped: false }
}

fn cells(frame: &Frame, row: u16) -> String {
    frame.row(row).unwrap().iter().map(|cell| if cell.text.is_empty() { " " } else { cell.text.as_str() }).collect()
}

fn shell(handle: u32, rect: Rect, chrome: Option<Chrome>) -> Window {
    Window { handle, id: format!("w{handle}"), app: "terminal".into(), title: "shell".into(), place: Place { rect, chrome, ..Place::default() }, flags: 0, content: Content::Cells { pane: handle } }
}

fn scene(windows: Vec<Window>, panels: Vec<Panel>) -> SceneSnapshot {
    let focus = windows.first().map(|window| window.handle);
    SceneSnapshot { revision: 1, screen: SCREEN, theme: theme(), windows, focus, panels, ..SceneSnapshot::default() }
}

fn pane(handle: u32, size: GridSize, top: u64, history: u32, rows: &[&str]) -> Message {
    let snapshot = PaneSnapshot { pane: handle, revision: 1, size, top, history, rows: rows.iter().map(|text| row(text)).collect(), ..PaneSnapshot::default() };
    Message::Pane(Pane::Snapshot(snapshot))
}

fn mirror(messages: &[Message]) -> Mirror {
    let mut mirror = Mirror::new();
    for message in messages {
        assert!(mirror.apply(message).resync.is_empty(), "{message:?}");
    }
    mirror
}

fn rich(scene: SceneSnapshot) -> Message {
    Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: Rich::default() }))
}

fn draw(mirror: &Mirror, ui: &Ui, plain: bool) -> Frame {
    render(&View { screen: SCREEN, mirror, plain, painted: false, ui, phone: None }).expect("a scene")
}

fn mouse(col: u16, row: u16, button: Button, action: PointerAction) -> Event {
    Event::Mouse(Mouse { pos: Pos { col, row, pixel: None }, button, action, mods: 0 })
}

fn wheel(col: u16, row: u16, dy: i16) -> Event {
    Event::Wheel(Wheel { pos: Pos { col, row, pixel: None }, dx: 0, dy, mods: 0 })
}

fn welcome(capabilities: Vec<Capability>) -> Welcome {
    Welcome { protocol: 1, viewer: 1, capabilities, limits: Limits { max_frame: 1 << 20, max_client_frame: 1 << 16, max_text: 4096, credit: 1 << 20, history_page: 1000 } }
}

#[test]
fn runs_keep_their_columns_whatever_their_text() {
    let screen = Screen { cols: 12, rows: 1, cell_width: 0, cell_height: 0 };
    let mut frame = Frame::new(screen, &Cell::default());
    let colors = Colors::new(&theme());
    let run = |text: &str, cols, fg| Run { style: Style { fg, ..Style::default() }, text: text.into(), cols, link: 0 };
    // A run whose text is longer than its cells is clipped; a shorter one
    // is padded; a wide grapheme takes two cells; a control character
    // never reaches a cell.
    let row = Row { runs: vec![run("abcdef", 3, Color::Indexed(1)), run("\u{4e2d}x", 4, Color::Default), run("\u{1b}[z", 2, Color::Indexed(196))], wrapped: false };
    draw_row(&mut frame, &row, &colors, &mut PaneLinks::default(), 0, 0, 12, colors.background);
    let drawn = cells(&frame, 0);
    assert!(drawn.starts_with("abc\u{4e2d} x "), "{drawn:?}");
    assert_eq!(drawn.chars().count(), 12, "{drawn:?}");
    assert_eq!(frame.cell(0, 0).unwrap().fg, Rgb { r: 200, g: 0, b: 0 });
    assert_eq!(frame.cell(7, 0).unwrap().fg, Rgb { r: 255, g: 0, b: 0 });
    assert!(frame.cells.iter().all(|cell| !cell.text.as_str().contains('\u{1b}')));
}

#[test]
fn only_links_past_the_scheme_gate_reach_the_cells() {
    use zydra_proto::pane::Hyperlink;
    let screen = Screen { cols: 9, rows: 1, cell_width: 0, cell_height: 0 };
    let mut frame = Frame::new(screen, &Cell::default());
    let colors = Colors::new(&theme());
    let run = |text: &str, link| Run { style: Style::default(), text: text.into(), cols: 3, link };
    let table = [Hyperlink { id: 1, uri: "https://zydra.sh/".into() }, Hyperlink { id: 2, uri: "javascript:alert(1)".into() }];
    let row = Row { runs: vec![run("ab", 1), run("cd", 2), run("ef", 9)], wrapped: false };
    draw_row(&mut frame, &row, &colors, &mut PaneLinks::new(&table), 0, 0, 9, colors.background);
    let links: Vec<_> = frame.cells.iter().map(|cell| cell.link.as_ref().map(Link::as_str)).collect();
    let safe = Some("https://zydra.sh/");
    // The padding after a run's text has no link.
    assert_eq!(links, [safe, safe, None, None, None, None, None, None, None]);
}

#[test]
fn a_tiling_window_has_its_frame_title_tag_cursor_and_hits() {
    let tile = Rect { left: 2, top: 1, width: 40, height: 10 };
    let content = Rect { left: 3, top: 2, width: 38, height: 8 };
    let chrome = Chrome { tile, corners: 0b1111, separator: false, accent: 0 };
    let mut cursor_pane = pane(1, GridSize { cols: 38, rows: 8 }, 0, 0, &["$ echo hi", "hi", "$"]);
    if let Message::Pane(Pane::Snapshot(snapshot)) = &mut cursor_pane {
        snapshot.cursor = zydra_proto::pane::Cursor { row: 2, col: 2, visible: true, ..Default::default() };
    }
    let mirror = mirror(&[rich(scene(vec![shell(1, content, Some(chrome))], vec![])), cursor_pane]);
    let frame = draw(&mirror, &Ui::new(SourceId(0)), false);
    assert_eq!(frame.cell(2, 1).unwrap().text.as_str(), "╭");
    assert_eq!(frame.cell(41, 10).unwrap().text.as_str(), "╯");
    assert!(cells(&frame, 1).contains(" shell "), "{:?}", cells(&frame, 1));
    assert!(cells(&frame, 2).starts_with("  │$ echo hi"), "{:?}", cells(&frame, 2));
    assert_eq!(frame.cursor.map(|cursor| (cursor.col, cursor.row)), Some((5, 4)));
    assert_eq!(frame.hits.at(4, 3).map(|at| at.hit), Some(Hit::Pane { source: SourceId(0), window: 1, pane: 1 }));
    assert_eq!(frame.hits.at(2, 5).map(|at| at.hit), Some(Hit::Window { source: SourceId(0), window: 1 }));
    assert_eq!(frame.drawn.pane(PaneKey { source: SourceId(0), pane: 1 }), 1);
}

/// A press (and its moves and release), a hover and a wheel notch on
/// another source's pane send this source nothing (spec 8.4): in a mixed
/// view the pane under the pointer may be another desktop's, whose handle
/// this source may use for a pane of its own. The same press on this
/// source's own pane goes as before.
#[test]
fn input_on_another_sources_pane_sends_this_source_nothing() {
    let content = Rect { left: 0, top: 0, width: 40, height: 10 };
    let mirror = mirror(&[rich(scene(vec![shell(1, content, None)], vec![])), pane(1, GridSize { cols: 40, rows: 10 }, 0, 0, &["$"])]);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![]));
    let own = draw(&mirror, &ui, false);
    let mut other = own.clone();
    other.hits = crate::frame::HitMap::default();
    other.hits.push(content, Hit::Pane { source: SourceId(1), window: 9, pane: 9 });
    let now = Instant::now();
    let events = [
        mouse(5, 5, Button::Left, PointerAction::Press),
        mouse(6, 5, Button::Left, PointerAction::Move),
        mouse(6, 5, Button::Left, PointerAction::Release),
        mouse(7, 5, Button::None, PointerAction::Move),
        wheel(5, 5, -1),
    ];
    for event in events {
        assert_eq!(ui.event(event.clone(), &other, &mirror, now), [], "{event:?}");
    }
    let press = ui.event(mouse(5, 5, Button::Left, PointerAction::Press), &own, &mirror, now);
    assert!(matches!(press.as_slice(), [(_, InputEvent::Pointer(pointer))] if pointer.action == PointerAction::Press), "{press:?}");
}

#[test]
fn the_selection_is_drawn_in_the_theme_colour() {
    let content = Rect { left: 0, top: 0, width: 20, height: 4 };
    let mut message = pane(1, GridSize { cols: 20, rows: 4 }, 10, 10, &["one two", "three"]);
    if let Message::Pane(Pane::Snapshot(snapshot)) = &mut message {
        snapshot.selection = Some(Selection { start: CellPos { row: 10, col: 4 }, end: CellPos { row: 11, col: 1 }, rectangular: false });
    }
    let mirror = mirror(&[rich(scene(vec![shell(1, content, None)], vec![])), message]);
    let frame = draw(&mirror, &Ui::new(SourceId(0)), false);
    let selected = |col: i32, row: i32| frame.cell(col, row).unwrap().bg == Rgb { r: 60, g: 60, b: 120 };
    assert!(!selected(3, 0) && selected(4, 0) && selected(19, 0));
    assert!(selected(0, 1) && selected(1, 1) && !selected(2, 1));
}

/// One Cosmoja window, focused, at `geometry`.
fn cosmoja_mirror(geometry: Geometry, state: WindowState) -> (Mirror, Rect) {
    let work = work_area(SCREEN.cols, SCREEN.rows);
    let frame = zydra_proto::cosmoja::window_frame(geometry, state, work);
    let window = shell(1, zydra_proto::cosmoja::content_rect(frame), None);
    let placed = CosmojaWindow { handle: 1, geometry, frame, z: 0, state, group: 0, icon: 0 };
    let cosmoja = Cosmoja { layout: Layout { mode: LayoutMode::COSMOJA, work_area: work, ..Layout::default() }, windows: vec![placed], ..Cosmoja::default() };
    let snapshot = CosmojaSnapshot { scene: scene(vec![window], vec![]), rich: Rich::default(), cosmoja, picture: None };
    let content = zydra_proto::cosmoja::content_rect(frame);
    let size = GridSize { cols: content.width, rows: content.height };
    (mirror(&[Message::Scene(Scene::CosmojaSnapshot(snapshot)), pane(1, size, 0, 0, &["$"])]), frame)
}

#[test]
fn cosmoja_hits_are_the_shared_rules() {
    let geometry = Geometry { x: 100, y: 100, w: 500, h: 600 };
    let (mirror, rect) = cosmoja_mirror(geometry, WindowState::NORMAL);
    let frame = draw(&mirror, &Ui::new(SourceId(0)), false);
    for row in 1..i32::from(SCREEN.rows) - 2 {
        for col in 0..i32::from(SCREEN.cols) {
            let hit = frame.hits.at(col as u16, row as u16).map(|at| at.hit);
            let wanted = match hit_frame(rect, WindowState::NORMAL, col, row) {
                Some(FrameHit::Content) => Some(Hit::Pane { source: SourceId(0), window: 1, pane: 1 }),
                Some(part) => Some(Hit::Chrome { source: SourceId(0), window: 1, part }),
                None => None,
            };
            assert_eq!(hit, wanted, "cell {col},{row}");
        }
    }
    assert!(cells(&frame, rect.top as u16).contains("shell"));
    assert_eq!(frame.cell(rect.left + 1, rect.top).unwrap().text.as_str(), "×");
}

#[test]
fn a_title_bar_drag_follows_the_shared_rules_and_sends_moving_then_done() {
    let geometry = Geometry { x: 100, y: 100, w: 500, h: 600 };
    let (mirror, rect) = cosmoja_mirror(geometry, WindowState::NORMAL);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![Capability::COSMOJA, Capability::COSMOJA_INPUT]));
    let start = Instant::now();
    let frame = draw(&mirror, &ui, false);
    let (col, row) = ((rect.left + 10) as u16, rect.top as u16);
    assert!(ui.event(mouse(col, row, Button::Left, PointerAction::Press), &frame, &mirror, start).is_empty());
    let sent = ui.event(mouse(col + 6, row + 3, Button::Left, PointerAction::Move), &frame, &mirror, start);
    let work = work_area(SCREEN.cols, SCREEN.rows);
    let [(0, InputEvent::Cosmoja(CosmojaInput::Drag(drag)))] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!((drag.window, drag.edges, drag.phase), (1, 0, DragPhase::MOVING));
    let moved = frame_rect(drag.geometry, work);
    assert!((moved.left - rect.left - 6).abs() <= 1 && (moved.top - rect.top - 3).abs() <= 1, "{moved:?} {rect:?}");
    assert_eq!((moved.width, moved.height), (rect.width, rect.height), "a move keeps the size");
    // The preview draws the title bar at its new place before the guest
    // answers; a move within 50 ms waits.
    let preview = draw(&mirror, &ui, false);
    assert!(cells(&preview, moved.top as u16).contains("shell"));
    assert!(ui.event(mouse(col + 7, row + 3, Button::Left, PointerAction::Move), &preview, &mirror, start + Duration::from_millis(10)).is_empty());
    assert!(ui.deadline().is_some());
    assert_eq!(ui.tick(start + Duration::from_millis(60)).len(), 1);
    let done = ui.event(mouse(col + 7, row + 3, Button::Left, PointerAction::Release), &preview, &mirror, start + Duration::from_millis(70));
    assert!(matches!(&done[..], [(0, InputEvent::Cosmoja(CosmojaInput::Drag(drag)))] if drag.phase == DragPhase::DONE), "{done:?}");
    assert!(ui.drag_preview().is_none());
}

/// A release outside the terminal can go unreported (xterm 404 and later
/// report nothing outside their window): the first report with no button
/// held ends the drag where it last was, so the window drops and the
/// preview goes instead of staying stuck at the edge.
#[test]
fn a_title_bar_drag_whose_release_never_came_drops_at_the_next_report_without_a_button() {
    let (mirror, rect) = cosmoja_mirror(Geometry { x: 100, y: 100, w: 500, h: 600 }, WindowState::NORMAL);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![Capability::COSMOJA, Capability::COSMOJA_INPUT]));
    let start = Instant::now();
    let frame = draw(&mirror, &ui, false);
    let (col, row) = ((rect.left + 10) as u16, rect.top as u16);
    assert!(ui.event(mouse(col, row, Button::Left, PointerAction::Press), &frame, &mirror, start).is_empty());
    let sent = ui.event(mouse(0, row + 3, Button::Left, PointerAction::Move), &frame, &mirror, start);
    let [(0, InputEvent::Cosmoja(CosmojaInput::Drag(moving)))] = &sent[..] else { panic!("{sent:?}") };
    let later = start + Duration::from_millis(100);
    let after = ui.event(mouse(4, row + 3, Button::None, PointerAction::Move), &frame, &mirror, later);
    let done: Vec<_> = after.iter().filter_map(|(_, event)| if let InputEvent::Cosmoja(CosmojaInput::Drag(drag)) = event { Some(drag) } else { None }).collect();
    let [done] = &done[..] else { panic!("{after:?}") };
    assert_eq!((done.phase, done.window, done.geometry, done.pointer), (DragPhase::DONE, 1, moving.geometry, moving.pointer));
    assert!(ui.drag_preview().is_none());
}

#[test]
fn title_bar_buttons_and_clicks_go_as_cosmoja_input() {
    let (mirror, rect) = cosmoja_mirror(Geometry { x: 100, y: 100, w: 500, h: 600 }, WindowState::NORMAL);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![Capability::COSMOJA_INPUT]));
    let frame = draw(&mirror, &ui, false);
    let now = Instant::now();
    let close = ui.event(mouse((rect.left + 1) as u16, rect.top as u16, Button::Left, PointerAction::Press), &frame, &mirror, now);
    assert_eq!(close, vec![(0, InputEvent::Cosmoja(CosmojaInput::Window { window: 1, action: WindowAction::CLOSE }))]);
    assert!(ui.event(mouse((rect.left + 1) as u16, rect.top as u16, Button::Left, PointerAction::Release), &frame, &mirror, now).is_empty());
    // A click on the title bar focuses; a second soon after maximises.
    let title = ((rect.left + 12) as u16, rect.top as u16);
    ui.event(mouse(title.0, title.1, Button::Left, PointerAction::Press), &frame, &mirror, now);
    let focus = ui.event(mouse(title.0, title.1, Button::Left, PointerAction::Release), &frame, &mirror, now);
    assert_eq!(focus, vec![(0, InputEvent::Cosmoja(CosmojaInput::Window { window: 1, action: WindowAction::FOCUS }))]);
    let twice = ui.event(mouse(title.0, title.1, Button::Left, PointerAction::Press), &frame, &mirror, now + Duration::from_millis(200));
    assert_eq!(twice, vec![(0, InputEvent::Cosmoja(CosmojaInput::Window { window: 1, action: WindowAction::TOGGLE_MAXIMISE }))]);
}

/// Granted `ASK_BUTTON`, each title bar carries the Ask spark two cells in
/// from the right, where `hit_frame_with` finds it, and a click on it asks
/// for the prompt box on that window; not granted, that cell is the title.
#[test]
fn the_ask_button_draws_where_granted_and_its_click_asks() {
    let (mirror, rect) = cosmoja_mirror(Geometry { x: 100, y: 100, w: 500, h: 600 }, WindowState::NORMAL);
    let ask = zydra_proto::cosmoja::ask_col(rect);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![Capability::COSMOJA_INPUT]));
    let plain = draw(&mirror, &ui, false);
    assert_eq!(plain.hits.at(ask as u16, rect.top as u16).map(|at| at.hit), Some(Hit::Chrome { source: SourceId(0), window: 1, part: FrameHit::Title }));
    ui.welcome(&welcome(vec![Capability::COSMOJA_INPUT, Capability::ASK_BUTTON]));
    let frame = draw(&mirror, &ui, false);
    assert_eq!(frame.cell(ask, rect.top).unwrap().text.as_str(), zydra_desktop_paint::status::ASK_MARK);
    for col in rect.left..rect.left + i32::from(rect.width) {
        let wanted = match zydra_proto::cosmoja::hit_frame_with(rect, WindowState::NORMAL, col, rect.top, true) {
            Some(part) => Some(Hit::Chrome { source: SourceId(0), window: 1, part }),
            None => None,
        };
        assert_eq!(frame.hits.at(col as u16, rect.top as u16).map(|at| at.hit), wanted, "cell {col}");
    }
    assert!(cells(&frame, rect.top as u16).contains("shell"), "the title still shows");
    let now = Instant::now();
    let sent = ui.event(mouse(ask as u16, rect.top as u16, Button::Left, PointerAction::Press), &frame, &mirror, now);
    assert_eq!(sent, vec![(0, InputEvent::Cosmoja(CosmojaInput::Window { window: 1, action: WindowAction::ASK }))]);
}

/// The pointer on Cosmoja's dock raises the timeline's sheet, as it does
/// over SSH: the client asks once, keeps the sheet up while the pointer is
/// on the dock, the row it rises into or the sheet, and lets it go 300 ms
/// after the pointer left them all.
#[test]
fn the_pointer_on_the_dock_or_the_sheet_holds_the_timeline_sheet_up() {
    use zydra_proto::cosmoja::{Dock, DockItem, dock_item_rects, dock_shelf_rect};
    let work = work_area(SCREEN.cols, SCREEN.rows);
    let items = vec![DockItem { id: 1, title: "shell".into(), ..DockItem::default() }, DockItem { id: 2, title: "web".into(), ..DockItem::default() }];
    let desktop = |panels: Vec<Panel>| {
        let layout = Layout { mode: LayoutMode::COSMOJA, work_area: work, ..Layout::default() };
        let cosmoja = Cosmoja { layout, dock: Dock { items: items.clone() }, ..Cosmoja::default() };
        let snapshot = CosmojaSnapshot { scene: scene(vec![], panels), rich: Rich::default(), cosmoja, picture: None };
        mirror(&[Message::Scene(Scene::CosmojaSnapshot(snapshot))])
    };
    let shelf = dock_shelf_rect(SCREEN.cols, SCREEN.rows, items.len());
    let sheet = Rect { left: 10, top: shelf.top - 6, width: 60, height: 5 };
    let (rest, up) = (desktop(vec![]), desktop(vec![Panel { id: 9, kind: PanelKind::TIMELINE_SHEET, rect: sheet, ..Panel::default() }]));
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![Capability::COSMOJA, Capability::COSMOJA_INPUT]));
    let (lowered, raised) = (draw(&rest, &ui, false), draw(&up, &ui, false));
    let open = |open| vec![(0, InputEvent::Cosmoja(CosmojaInput::Timeline { open }))];
    let hover = |col: i32, row: i32| mouse(col as u16, row as u16, Button::None, PointerAction::Move);
    // The moves themselves go too (as over SSH); this is about the sheet.
    let sheet_only = |sends: Vec<(u64, InputEvent)>| sends.into_iter().filter(|(_, event)| !matches!(event, InputEvent::Pointer(_))).collect::<Vec<_>>();
    let start = Instant::now();
    assert!(sheet_only(ui.event(hover(40, 5), &lowered, &rest, start)).is_empty(), "the desktop raises nothing");
    let item = dock_item_rects(SCREEN.cols, SCREEN.rows, items.len()).next().unwrap();
    assert_eq!(sheet_only(ui.event(hover(item.left, item.top), &lowered, &rest, start)), open(true));
    assert!(sheet_only(ui.event(hover(item.left + 1, item.top), &lowered, &rest, start)).is_empty(), "asked once");
    assert!(sheet_only(ui.event(hover(shelf.left, shelf.top - 1), &raised, &up, start)).is_empty());
    assert!(sheet_only(ui.event(hover(sheet.left + 2, sheet.top + 1), &raised, &up, start)).is_empty());
    assert_eq!(ui.deadline(), None, "up while the pointer is on the risen dock or the sheet");
    // Off them, back within 300 ms: it stays.
    let off = start + Duration::from_millis(100);
    assert!(sheet_only(ui.event(hover(40, 2), &raised, &up, off)).is_empty());
    assert!(ui.tick(off + Duration::from_millis(200)).is_empty());
    assert!(sheet_only(ui.event(hover(sheet.left + 2, sheet.top + 1), &raised, &up, off + Duration::from_millis(250))).is_empty());
    assert_eq!(ui.deadline(), None);
    // Off them for 300 ms: it goes.
    let gone = off + Duration::from_millis(400);
    assert!(sheet_only(ui.event(hover(40, 2), &raised, &up, gone)).is_empty());
    assert_eq!(ui.deadline(), Some(gone + Duration::from_millis(300)));
    assert_eq!(ui.tick(gone + Duration::from_millis(300)), open(false));
    assert_eq!(ui.deadline(), None);
}

fn menu() -> Panel {
    Panel {
        id: 7,
        kind: PanelKind::MENU,
        rect: Rect { left: 10, top: 5, width: 20, height: 3 },
        rows: vec![row(" Settings"), row(" Exit")],
        targets: vec![HitTarget { rect: Rect { left: 0, top: 0, width: 20, height: 1 }, action: 1 }, HitTarget { rect: Rect { left: 0, top: 1, width: 20, height: 1 }, action: 2 }],
        ..Panel::default()
    }
}

/// A menu over the focused pane's cursor hides it: Kitty draws its cursor
/// over every cell, so it showed through the menu ("Dark \u{2588}"). One
/// beside the menu stays.
#[test]
fn a_panel_over_the_panes_cursor_hides_it() {
    let content = Rect { left: 0, top: 0, width: 80, height: 23 };
    let at = |col: u16, line: u16| {
        let cursor = zydra_proto::pane::Cursor { row: line, col, visible: true, ..Default::default() };
        let snapshot = PaneSnapshot { pane: 1, revision: 1, size: GridSize { cols: 80, rows: 23 }, rows: vec![row("$")], cursor, ..PaneSnapshot::default() };
        mirror(&[rich(scene(vec![shell(1, content, None)], vec![menu()])), Message::Pane(Pane::Snapshot(snapshot))])
    };
    let ui = Ui::new(SourceId(0));
    assert_eq!(draw(&at(12, 6), &ui, false).cursor, None, "under the menu");
    assert_eq!(draw(&at(40, 10), &ui, false).cursor.map(|place| (place.col, place.row)), Some((40, 10)), "beside it");
}

#[test]
fn hover_lights_a_menu_item_at_once_goes_to_the_desktop_and_a_click_sends_its_action() {
    let content = Rect { left: 0, top: 0, width: 80, height: 23 };
    let mut mirror = mirror(&[rich(scene(vec![shell(1, content, None)], vec![menu()])), pane(1, GridSize { cols: 80, rows: 23 }, 0, 0, &["$"])]);
    let mut ui = Ui::new(SourceId(0));
    let before = draw(&mirror, &ui, false);
    assert!(cells(&before, 5).contains("Settings") && cells(&before, 6).contains("Exit"));
    let now = Instant::now();
    let moved = ui.event(mouse(12, 6, Button::None, PointerAction::Move), &before, &mirror, now);
    let pointer = |col, row| zydra_proto::input::Pointer { pos: zydra_proto::input::PointerPos { col, row, px: None }, button: Button::None, action: PointerAction::Move, mods: 0 };
    assert_eq!(moved, vec![(0, InputEvent::Pointer(pointer(12, 6)))], "the desktop hears the hover, as over SSH");
    assert!(ui.event(mouse(12, 6, Button::None, PointerAction::Move), &before, &mirror, now).is_empty(), "the same cell once");
    let after = draw(&mirror, &ui, false);
    assert_ne!(after.cell(12, 6).unwrap().bg, before.cell(12, 6).unwrap().bg, "the item under the pointer lights up at once");
    assert_eq!(after.cell(12, 5).unwrap().bg, before.cell(12, 5).unwrap().bg);
    assert_eq!(after.pointer, PointerShape::HAND);
    // The desktop moved its selection there (`PanelSelect`): its own
    // highlight shows, the local light gives way to it.
    let select = Message::Scene(Scene::Delta(SceneDelta { revision: 2, ops: vec![SceneOp::PanelSelect { panel: 7, selected: Some(2) }] }));
    assert!(mirror.apply(&select).resync.is_empty());
    let guest = draw(&mirror, &Ui::new(SourceId(0)), false);
    let followed = draw(&mirror, &ui, false);
    assert_eq!(followed.cell(12, 6).unwrap().bg, guest.cell(12, 6).unwrap().bg, "one highlight, the desktop's");
    // A desktop that maps the cell to another item by its own rows: its
    // choice wins once it moved the selection, never two lit rows.
    let mut other = Ui::new(SourceId(0));
    let before = draw(&mirror, &other, false);
    other.event(mouse(12, 5, Button::None, PointerAction::Move), &before, &mirror, now);
    assert_ne!(draw(&mirror, &other, false).cell(12, 5).unwrap().bg, before.cell(12, 5).unwrap().bg, "lit at once");
    let elsewhere = Message::Scene(Scene::Delta(SceneDelta { revision: 3, ops: vec![SceneOp::PanelSelect { panel: 7, selected: None }] }));
    assert!(mirror.apply(&elsewhere).resync.is_empty());
    let guest = draw(&mirror, &Ui::new(SourceId(0)), false);
    assert_eq!(draw(&mirror, &other, false).cell(12, 5).unwrap().bg, guest.cell(12, 5).unwrap().bg, "the desktop answered: its look");
    let click = ui.event(mouse(12, 6, Button::Left, PointerAction::Press), &after, &mirror, now);
    assert_eq!(click, vec![(0, InputEvent::PanelAction { panel: 7, action: 2 })]);
    assert!(ui.event(mouse(12, 6, Button::Left, PointerAction::Release), &after, &mirror, now).is_empty());
}

#[test]
fn hover_over_a_pixel_window_names_the_surface_pixel_at_most_every_16_ms() {
    use zydra_proto::Tile;
    let screen = Screen { cell_width: 10, cell_height: 20, ..SCREEN };
    let content = Rect { left: 10, top: 2, width: 40, height: 10 };
    let browser = Window { content: Content::Pixels, title: "browser".into(), ..shell(1, content, None) };
    let mirror = mirror(&[rich(scene(vec![browser], vec![])), Message::Tile(Tile::Size { window: 1, width: 800, height: 400 })]);
    let ui = Ui::new(SourceId(0));
    let mut drawn = draw(&mirror, &ui, false);
    drawn.screen = screen;
    let mut ui = ui;
    let at = |x: u32, y: u32| Event::Mouse(Mouse { pos: Pos { col: (x / 10) as u16, row: (y / 20) as u16, pixel: Some((x, y)) }, button: Button::None, action: PointerAction::Move, mods: 0 });
    let px = |sends: Vec<(u64, InputEvent)>| match sends.as_slice() {
        [(_, InputEvent::Pointer(pointer))] => pointer.pos.px,
        other => panic!("{other:?}"),
    };
    let now = Instant::now();
    // The window's cells start at 100,40 px and span 400x200 px for an
    // 800x400 surface: twice the pixel.
    assert_eq!(px(ui.event(at(150, 60), &drawn, &mirror, now)), Some((100, 40)));
    // Inside the same cell within 16 ms: held, then sent on the tick.
    assert!(ui.event(at(151, 61), &drawn, &mirror, now + Duration::from_millis(5)).is_empty());
    assert!(ui.event(at(152, 62), &drawn, &mirror, now + Duration::from_millis(8)).is_empty());
    assert_eq!(ui.deadline(), Some(now + Duration::from_millis(16)));
    assert_eq!(px(ui.tick(now + Duration::from_millis(16))), Some((104, 44)), "the newest");
    assert_eq!(ui.deadline(), None);
    // Another cell goes at once.
    assert_eq!(px(ui.event(at(165, 60), &drawn, &mirror, now + Duration::from_millis(17))), Some((130, 40)));
}

#[test]
fn a_panel_over_a_pixel_window_hides_its_picture() {
    use zydra_proto::tile::{Damage, TileFormat};
    use zydra_proto::{PixelRect, Tile};
    let content = Rect { left: 0, top: 0, width: 80, height: 23 };
    let browser = Window { content: Content::Pixels, title: "browser".into(), ..shell(1, content, None) };
    let damage = Damage { window: 1, commit: 1, keyframe: true, last: true, width: 8, height: 8, rect: PixelRect { x: 0, y: 0, width: 2, height: 2 }, format: TileFormat::Rgba, data: vec![0; 16] };
    let mirror = mirror(&[rich(scene(vec![browser], vec![menu()])), Message::Tile(Tile::Size { window: 1, width: 8, height: 8 }), Message::Tile(Tile::Damage(damage))]);
    let frame = draw(&mirror, &Ui::new(SourceId(0)), false);
    assert_eq!(frame.images, [Placement { key: ImageKey::tile(SourceId(0), 1, 1), cells: content, z: z::PICTURE, source: ImageSource::Tile { source: SourceId(0), window: 1, commit: 1 }, rounded: None }]);
    let panel = menu().rect;
    for row in 0..23 {
        for col in 0..80 {
            let under_panel = (panel.left..panel.left + i32::from(panel.width)).contains(&col) && (panel.top..panel.top + i32::from(panel.height)).contains(&row);
            assert_eq!(frame.cell(col, row).unwrap().shows_under(), !under_panel, "cell {col},{row}");
        }
    }
}

/// A tiled pixel window as the SSH compositor draws it: the picture fills
/// its whole tile (not the content's inset, which ended a row low), under
/// the title tag, rounded at the tile's corners; no box lines over it.
#[test]
fn a_tiled_picture_fills_its_tile_under_the_tag_with_the_tiles_corners() {
    use zydra_proto::tile::{Damage, TileFormat};
    use zydra_proto::{PixelRect, Tile};
    let tile = Rect { left: 40, top: 1, width: 38, height: 21 };
    let inset = Rect { left: 41, top: 2, width: 36, height: 20 };
    let corners = zydra_proto::scene::corner_bits::TOP_LEFT | zydra_proto::scene::corner_bits::BOTTOM_RIGHT;
    let chrome = Chrome { tile, corners, separator: false, accent: 0 };
    let browser = Window { content: Content::Pixels, title: "picture".into(), ..shell(1, inset, Some(chrome)) };
    let damage = Damage { window: 1, commit: 1, keyframe: true, last: true, width: 8, height: 8, rect: PixelRect { x: 0, y: 0, width: 2, height: 2 }, format: TileFormat::Rgba, data: vec![0; 16] };
    let mirror = mirror(&[rich(scene(vec![browser], vec![])), Message::Tile(Tile::Size { window: 1, width: 8, height: 8 }), Message::Tile(Tile::Damage(damage))]);
    let frame = draw(&mirror, &Ui::new(SourceId(0)), false);
    assert_eq!(frame.images, [Placement { key: ImageKey::tile(SourceId(0), 1, 1), cells: tile, z: z::PICTURE, source: ImageSource::Tile { source: SourceId(0), window: 1, commit: 1 }, rounded: Some(corners) }]);
    assert!(cells(&frame, 1).contains(" picture "), "the tag over the picture: {:?}", cells(&frame, 1));
    assert!(!frame.cell(42, 1).unwrap().shows_under(), "the tag's cells hide the picture");
    for (col, row) in [(40, 1), (77, 21), (40, 21), (77, 10), (60, 21)] {
        let cell = frame.cell(col, row).unwrap();
        assert!(cell.shows_under() && cell.text.is_empty(), "cell {col},{row} shows the picture, no frame line");
    }
    assert_eq!(frame.hits.at(40, 21).map(|at| at.hit), Some(Hit::Window { source: SourceId(0), window: 1 }));
    // Before its first commit the window keeps its frame and label.
    let starting = Window { content: Content::Pixels, title: "picture".into(), ..shell(1, inset, Some(chrome)) };
    let frame = draw(&self::mirror(&[rich(scene(vec![starting], vec![]))]), &Ui::new(SourceId(0)), false);
    assert!(frame.images.is_empty());
    assert_eq!(frame.cell(40, 10).unwrap().text.as_str(), "│");
}

/// Cosmoja draws a window's content where the guest places it in its
/// frame (a terminal keeps a clear column each side), keeps those insets
/// while the user drags, and rounds a picture at every corner.
#[test]
fn cosmoja_content_keeps_the_guests_insets_in_its_frame() {
    let geometry = Geometry { x: 100, y: 100, w: 500, h: 600 };
    let work = work_area(SCREEN.cols, SCREEN.rows);
    let frame_at = zydra_proto::cosmoja::window_frame(geometry, WindowState::NORMAL, work);
    let body = zydra_proto::cosmoja::content_rect(frame_at);
    let place = Rect { left: body.left + 1, width: body.width - 2, ..body };
    let window = shell(1, place, None);
    let placed = CosmojaWindow { handle: 1, geometry, frame: frame_at, z: 0, state: WindowState::NORMAL, group: 0, icon: 0 };
    let cosmoja = Cosmoja { layout: Layout { mode: LayoutMode::COSMOJA, work_area: work, ..Layout::default() }, windows: vec![placed], ..Cosmoja::default() };
    let snapshot = CosmojaSnapshot { scene: scene(vec![window], vec![]), rich: Rich::default(), cosmoja, picture: None };
    let mirror = mirror(&[Message::Scene(Scene::CosmojaSnapshot(snapshot)), pane(1, GridSize { cols: place.width, rows: place.height }, 0, 0, &["$"])]);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![Capability::COSMOJA, Capability::COSMOJA_INPUT]));
    let drawn = draw(&mirror, &ui, false);
    assert_eq!(drawn.cell(place.left, place.top).unwrap().text.as_str(), "$");
    assert!(drawn.cell(body.left, body.top).unwrap().text.is_empty(), "the clear column");
    assert_eq!(drawn.hits.at(place.left as u16, place.top as u16).map(|at| at.hit), Some(Hit::Pane { source: SourceId(0), window: 1, pane: 1 }));
    // Dragged: the content moves with the frame, its insets kept.
    let now = Instant::now();
    let (col, row) = ((frame_at.left + 10) as u16, frame_at.top as u16);
    ui.event(mouse(col, row, Button::Left, PointerAction::Press), &drawn, &mirror, now);
    ui.event(mouse(col + 5, row + 2, Button::Left, PointerAction::Move), &drawn, &mirror, now);
    let preview = ui.drag_preview().expect("a drag");
    let moved = zydra_proto::cosmoja::window_frame(preview.geometry, WindowState::NORMAL, work);
    let dragged = draw(&mirror, &ui, false);
    assert_eq!(dragged.cell(moved.left + 1, moved.top + 1).unwrap().text.as_str(), "$");
    // A guest place outside the frame falls back to the body.
    assert_eq!(cosmoja::inset(frame_at, Rect { left: frame_at.left - 3, ..place }, frame_at), body);
    assert_eq!(cosmoja::inset(frame_at, place, moved), Rect { left: moved.left + 1, top: moved.top + 1, width: moved.width - 2, height: moved.height - 1 });
}

#[test]
fn a_cosmoja_picture_is_rounded_at_every_corner_at_the_guests_inset() {
    use zydra_proto::tile::{Damage, TileFormat};
    use zydra_proto::{PixelRect, Tile};
    let geometry = Geometry { x: 100, y: 100, w: 500, h: 600 };
    let work = work_area(SCREEN.cols, SCREEN.rows);
    let frame_at = zydra_proto::cosmoja::window_frame(geometry, WindowState::NORMAL, work);
    let body = zydra_proto::cosmoja::content_rect(frame_at);
    let browser = Window { content: Content::Pixels, title: "picture".into(), ..shell(1, body, None) };
    let placed = CosmojaWindow { handle: 1, geometry, frame: frame_at, z: 0, state: WindowState::NORMAL, group: 0, icon: 0 };
    let cosmoja = Cosmoja { layout: Layout { mode: LayoutMode::COSMOJA, work_area: work, ..Layout::default() }, windows: vec![placed], ..Cosmoja::default() };
    let snapshot = CosmojaSnapshot { scene: scene(vec![browser], vec![]), rich: Rich::default(), cosmoja, picture: None };
    let damage = Damage { window: 1, commit: 1, keyframe: true, last: true, width: 8, height: 8, rect: PixelRect { x: 0, y: 0, width: 2, height: 2 }, format: TileFormat::Rgba, data: vec![0; 16] };
    let mirror = mirror(&[Message::Scene(Scene::CosmojaSnapshot(snapshot)), Message::Tile(Tile::Size { window: 1, width: 8, height: 8 }), Message::Tile(Tile::Damage(damage))]);
    let frame = draw(&mirror, &Ui::new(SourceId(0)), false);
    let [placement] = &frame.images[..] else { panic!("{:?}", frame.images) };
    assert_eq!((placement.cells, placement.rounded), (body, Some(0b1111)));
}

#[test]
fn the_wheel_scrolls_history_locally_and_asks_for_one_page_at_a_time() {
    let content = Rect { left: 0, top: 0, width: 80, height: 20 };
    let size = GridSize { cols: 80, rows: 20 };
    let mut mirror = mirror(&[rich(scene(vec![shell(1, content, None)], vec![])), pane(1, size, 1000, 1000, &["live"])]);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![]));
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    assert!(ui.requests(&mirror, now).is_empty(), "nothing to ask at the live screen");
    assert!(ui.event(wheel(5, 5, 1), &frame, &mirror, now).is_empty(), "the wheel scrolls here");
    // The notch eases over the shared camera's 150 ms, as the SSH desktop
    // scrolls: a step on the first frame, all three rows once it settles.
    let first = draw(&mirror, &ui, false);
    assert!(!cells(&first, 0).starts_with("live"), "the first frame already moved: {:?}", cells(&first, 0));
    assert!(ui.deadline().is_some(), "the next step is due");
    ui.tick(now + Duration::from_millis(200));
    assert!(ui.deadline().is_none(), "settled");
    let scrolled = draw(&mirror, &ui, false);
    assert!(cells(&scrolled, 3).starts_with("live"), "three rows of history above: {:?}", cells(&scrolled, 3));
    assert!(cells(&scrolled, 19).contains("Jump to live"));
    let asked = ui.requests(&mirror, now);
    let [(1, InputEvent::History(request))] = &asked[..] else { panic!("{asked:?}") };
    assert_eq!((request.pane, request.start, request.count), (1, 800, 200));
    assert!(ui.requests(&mirror, now).is_empty(), "one request at a time");
    let rows = (0..200).map(|index| row(&format!("old {}", 800 + index))).collect();
    let page = Message::Pane(Pane::History(HistoryPage { pane: 1, revision: 1, start: 800, first_existing: 0, rows }));
    assert!(mirror.apply(&page).resync.is_empty());
    let loaded = HistoryLoaded { pane: 1, start: 800, count: 200, first_existing: 0, applied: true };
    ui.batch(&Events { history: vec![loaded], ..Events::default() }, &mirror, now);
    for _ in 0..10 {
        let frame = draw(&mirror, &ui, false);
        assert!(ui.event(wheel(5, 5, 1), &frame, &mirror, now).is_empty());
        assert!(ui.requests(&mirror, now).is_empty(), "inside the fetched page");
    }
    // Notches in quick succession add up; the drawn rows catch up.
    ui.tick(now + Duration::from_millis(200));
    let frame = draw(&mirror, &ui, false);
    assert!(cells(&frame, 0).starts_with("old 967"), "{:?}", cells(&frame, 0));
    // A key goes back to the live screen.
    let key = zydra_proto::input::Key { key: "a".into(), code: "KeyA".into(), mods: 0, text: "a".into(), action: zydra_proto::input::KeyAction::Press };
    assert_eq!(ui.event(Event::Key(key), &frame, &mirror, now).len(), 1);
    assert!(cells(&draw(&mirror, &ui, false), 0).starts_with("live"));
    // Ctrl+wheel and a program that reads the mouse get the wheel.
    let sent = ui.event(Event::Wheel(Wheel { pos: Pos { col: 5, row: 5, pixel: None }, dx: 0, dy: 1, mods: mods::CTRL }), &frame, &mirror, now);
    assert!(matches!(&sent[..], [(1, InputEvent::Scroll(_))]), "{sent:?}");
}

#[test]
fn every_pane_prefetches_its_history_newest_first_while_at_the_live_screen() {
    let content = Rect { left: 0, top: 0, width: 80, height: 20 };
    let size = GridSize { cols: 80, rows: 20 };
    let mut mirror = mirror(&[rich(scene(vec![shell(1, content, None)], vec![])), pane(1, size, 1000, 1000, &["live"])]);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![]));
    let now = Instant::now();
    assert!(ui.requests(&mirror, now).is_empty(), "the first screens go first");
    let later = now + Duration::from_secs(1);
    let asked = ui.requests(&mirror, later);
    let [(1, InputEvent::History(request))] = &asked[..] else { panic!("{asked:?}") };
    assert_eq!((request.pane, request.start, request.count), (1, 750, 250));
    assert!(ui.requests(&mirror, later + Duration::from_millis(200)).is_empty(), "one request at a time");
    let rows = (0..250).map(|index| row(&format!("old {}", 750 + index))).collect();
    let page = Message::Pane(Pane::History(HistoryPage { pane: 1, revision: 1, start: 750, first_existing: 0, rows }));
    assert!(mirror.apply(&page).resync.is_empty());
    let loaded = HistoryLoaded { pane: 1, start: 750, count: 250, first_existing: 0, applied: true };
    ui.batch(&Events { history: vec![loaded], ..Events::default() }, &mirror, later);
    let asked = ui.requests(&mirror, later + Duration::from_millis(300));
    let [(1, InputEvent::History(request))] = &asked[..] else { panic!("{asked:?}") };
    assert_eq!((request.start, request.count), (500, 250), "the next page down");
    // A page for an older revision: the pane is busy, so it waits.
    let stale = HistoryLoaded { pane: 1, start: 500, count: 250, first_existing: 0, applied: false };
    let at = later + Duration::from_millis(400);
    ui.batch(&Events { history: vec![stale], ..Events::default() }, &mirror, at);
    assert!(ui.requests(&mirror, at + Duration::from_millis(200)).is_empty(), "backs off");
    let asked = ui.requests(&mirror, at + Duration::from_millis(600));
    assert!(matches!(&asked[..], [(1, InputEvent::History(request))] if request.start == 500), "{asked:?}");
    // The scroll back then draws fetched rows at once.
    let frame = draw(&mirror, &ui, false);
    assert!(ui.event(wheel(5, 5, 10), &frame, &mirror, at).is_empty());
    ui.tick(at + Duration::from_millis(200));
    assert!(cells(&draw(&mirror, &ui, false), 0).starts_with("old 970"));
}

#[test]
fn shift_page_up_pages_through_the_history_locally() {
    let content = Rect { left: 0, top: 0, width: 80, height: 20 };
    let size = GridSize { cols: 80, rows: 20 };
    let mirror = mirror(&[rich(scene(vec![shell(1, content, None)], vec![])), pane(1, size, 1000, 1000, &["live"])]);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![]));
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    let key = |key: &str, mods: u8, action| zydra_proto::input::Key { key: key.into(), code: key.into(), mods, text: String::new(), action };
    assert!(ui.event(Event::Key(key("PageUp", mods::SHIFT, KeyAction::Press)), &frame, &mirror, now).is_empty());
    assert!(ui.event(Event::Key(key("PageUp", mods::SHIFT, KeyAction::Release)), &frame, &mirror, now).is_empty());
    ui.tick(now + Duration::from_millis(200));
    let scrolled = draw(&mirror, &ui, false);
    assert!(cells(&scrolled, 19).contains("Jump to live"), "a screen back: {:?}", cells(&scrolled, 19));
    assert!(ui.event(Event::Key(key("PageDown", mods::SHIFT, KeyAction::Press)), &frame, &mirror, now).is_empty());
    ui.tick(now + Duration::from_millis(400));
    assert!(cells(&draw(&mirror, &ui, false), 0).starts_with("live"), "back at the live screen");
    // Without Shift the shell gets PageUp.
    let sent = ui.event(Event::Key(key("PageUp", 0, KeyAction::Press)), &frame, &mirror, now);
    assert!(matches!(&sent[..], [(1, InputEvent::Key(_))]), "{sent:?}");
}

#[test]
fn a_notification_that_arrives_shows_a_toast_and_the_first_snapshots_do_not() {
    let content = Rect { left: 0, top: 0, width: 80, height: 23 };
    let mut first = scene(vec![shell(1, content, None)], vec![]);
    first.notifications = vec![Notification { id: 1, window: None, app: "x".into(), title: "Old news".into(), body: String::new() }];
    let mut mirror = mirror(&[rich(first), pane(1, GridSize { cols: 80, rows: 23 }, 0, 0, &["$"])]);
    let mut ui = Ui::new(SourceId(0));
    let now = Instant::now();
    let change = SceneChange { revision: 1, snapshot: true, parts: SceneParts::ALL, windows: vec![], panels: vec![], motion: Motion::Snap, bounce: None };
    ui.batch(&Events { scene: Some(change.clone()), ..Events::default() }, &mirror, now);
    assert_eq!(ui.toasts().count(), 0);
    let arrived = Notification { id: 2, window: Some(1), app: "x".into(), title: "Build done\u{1b}]52;c;x\u{7}".into(), body: "All green".into() };
    let delta = Message::Scene(Scene::Delta(SceneDelta { revision: 2, ops: vec![SceneOp::Notify(arrived)] }));
    assert!(mirror.apply(&delta).resync.is_empty());
    ui.batch(&Events { scene: Some(SceneChange { revision: 2, snapshot: false, ..change }), ..Events::default() }, &mirror, now);
    assert_eq!(ui.toasts().collect::<Vec<_>>(), vec![2]);
    let frame = draw(&mirror, &ui, false);
    let text: String = (0..SCREEN.rows).map(|row| cells(&frame, row)).collect();
    assert!(text.contains("Build done ]52;c;x") && text.contains("All green") && !text.contains("Old news"), "{text}");
    let plain = draw(&mirror, &ui, true);
    assert!((0..SCREEN.rows).any(|row| cells(&plain, row).starts_with("! Build done")));
    ui.tick(now + Duration::from_secs(9));
    assert_eq!(ui.toasts().count(), 0);
}

/// One that came right behind the first scene, before that was drawn, is
/// news too: the mirror holds both by then.
#[test]
fn a_notification_right_behind_the_first_scene_shows_a_toast() {
    let mut first = scene(vec![shell(1, Rect { left: 0, top: 0, width: 80, height: 23 }, None)], vec![]);
    let note = |id| Notification { id, window: None, app: "x".into(), title: "News".into(), body: String::new() };
    first.notifications = vec![note(1), note(2)];
    let mirror = mirror(&[rich(first)]);
    let mut ui = Ui::new(SourceId(0));
    let change = SceneChange { revision: 1, snapshot: true, parts: SceneParts::ALL, windows: vec![], panels: vec![], motion: Motion::Snap, bounce: None };
    ui.first_scene(vec![1]);
    ui.batch(&Events { scene: Some(change), ..Events::default() }, &mirror, Instant::now());
    assert_eq!(ui.toasts().collect::<Vec<_>>(), vec![2]);
}

#[test]
fn plain_draws_the_focused_pane_alone_with_a_status_row() {
    let other = Window { place: Place { rect: Rect { left: 40, top: 0, width: 40, height: 23 }, ..Place::default() }, title: "other".into(), ..shell(2, Rect::default(), None) };
    let mut message = pane(1, GridSize { cols: 38, rows: 20 }, 0, 0, &["$ ls", "file", "$"]);
    if let Message::Pane(Pane::Snapshot(snapshot)) = &mut message {
        snapshot.cursor = zydra_proto::pane::Cursor { row: 2, col: 2, visible: true, ..Default::default() };
    }
    let first = shell(1, Rect { left: 1, top: 1, width: 38, height: 20 }, Some(Chrome { tile: Rect { left: 0, top: 0, width: 40, height: 22 }, ..Chrome::default() }));
    let mirror = mirror(&[rich(scene(vec![first, other], vec![])), message]);
    let frame = draw(&mirror, &Ui::new(SourceId(0)), true);
    assert!(cells(&frame, 0).starts_with("$ ls"), "{:?}", cells(&frame, 0));
    assert_eq!(frame.cursor.map(|cursor| (cursor.col, cursor.row)), Some((2, 2)));
    let status = cells(&frame, SCREEN.rows - 1);
    assert!(status.starts_with(" shell") && status.contains("2 windows"), "{status:?}");
    assert!(!(0..SCREEN.rows).any(|row| cells(&frame, row).contains('╭') || cells(&frame, row).contains("other")));
}

/// A rich panel's graphics are the frame's marks over their substitutes:
/// an icon, a key's chip (its substitute on raised cells in the text
/// tiers, as over SSH; the row's ground under the Kitty tier's picture).
#[test]
fn a_panels_icons_and_key_chips_are_marks_over_their_substitutes() {
    use zydra_proto::scene::{Graphic, PanelDetail, PanelGraphic, Symbol};
    let panel = Panel { id: 7, kind: PanelKind::MENU, rect: Rect { left: 10, top: 5, width: 20, height: 2 }, rows: vec![row(" ≡  Settings"), row(" Quit [Esc]")], ..Panel::default() };
    let graphics = vec![
        PanelGraphic { row: 0, col: 1, cols: 2, rows: 1, graphic: Graphic::Icon { symbol: Symbol::GEAR } },
        PanelGraphic { row: 1, col: 6, cols: 5, rows: 1, graphic: Graphic::Keycap { legend: "Esc".into() } },
    ];
    let detail = PanelDetail { panel: 7, graphics, base: [30, 30, 40, 255], ..PanelDetail::default() };
    let message = Message::Scene(Scene::RichSnapshot(RichSnapshot { scene: scene(vec![], vec![panel]), rich: Rich { details: vec![detail], ..Rich::default() } }));
    let mirror = mirror(&[message]);
    let ui = Ui::new(SourceId(0));
    let text = draw(&mirror, &ui, false);
    use crate::frame::{Mark, Shape};
    // The empty workspace's hint has key chips of its own.
    let ours = |marks: &[Mark]| marks.iter().filter(|mark| mark.panel == 7).cloned().collect::<Vec<_>>();
    assert_eq!(
        ours(&text.marks),
        [
            Mark { cells: Rect { left: 11, top: 5, width: 2, height: 1 }, panel: 7, shape: Shape::Symbol(4) },
            Mark { cells: Rect { left: 16, top: 6, width: 5, height: 1 }, panel: 7, shape: Shape::Keycap("Esc".into()) },
        ]
    );
    assert_eq!(cells(&text, 6)[10..21].to_owned(), " Quit [Esc]", "the substitute as the guest writes it");
    assert_ne!(text.cell(17, 6).unwrap().bg, text.cell(12, 6).unwrap().bg, "the chip raised");
    let painted = render(&View { screen: SCREEN, mirror: &mirror, plain: false, painted: true, ui: &ui, phone: None }).unwrap();
    assert_eq!(painted.cell(17, 6).unwrap().bg, painted.cell(12, 6).unwrap().bg, "the row's ground under the chip's picture");
    assert_eq!(ours(&painted.marks), ours(&text.marks));
}

/// The status bar's powerline arrow is a mark under the Kitty tier, drawn
/// as over SSH; the text tiers keep its half-block substitute.
#[test]
fn the_status_bars_arrow_is_a_mark_where_pictures_are_drawn() {
    use zydra_proto::scene::{Graphic, PanelDetail, PanelGraphic};
    let panel = Panel { id: 1, kind: PanelKind::STATUS_BAR, rect: Rect { left: 0, top: SCREEN.rows as i32 - 1, width: 20, height: 1 }, rows: vec![row(" main \u{258C}")], ..Panel::default() };
    let fill = [40, 120, 220, 56];
    let graphics = vec![PanelGraphic { row: 0, col: 6, cols: 1, rows: 1, graphic: Graphic::Arrow { fill } }];
    let detail = PanelDetail { panel: 1, graphics, base: [30, 30, 40, 255], ..PanelDetail::default() };
    let message = Message::Scene(Scene::RichSnapshot(RichSnapshot { scene: scene(vec![], vec![panel]), rich: Rich { details: vec![detail], ..Rich::default() } }));
    let mirror = mirror(&[message]);
    let ui = Ui::new(SourceId(0));
    use crate::frame::{Mark, Shape};
    let ours = |marks: &[Mark]| marks.iter().filter(|mark| mark.panel == 1).cloned().collect::<Vec<_>>();
    assert!(ours(&draw(&mirror, &ui, false).marks).is_empty(), "the text tiers draw the substitute");
    let painted = render(&View { screen: SCREEN, mirror: &mirror, plain: false, painted: true, ui: &ui, phone: None }).unwrap();
    assert_eq!(ours(&painted.marks), [Mark { cells: Rect { left: 6, top: SCREEN.rows as i32 - 1, width: 1, height: 1 }, panel: 1, shape: Shape::Arrow(fill) }]);
}

/// The Zydra menu's phone code with no modules is the client's own
/// address: half blocks, black on white, centred in the decoration's rect,
/// and a mark over them for the Kitty tier.
#[test]
fn a_phone_code_without_modules_is_the_clients_own_address() {
    use std::sync::Arc;

    use zydra_proto::scene::{Decoration, PanelDetail};

    use crate::frame::Shape;
    use crate::qr::Code;
    let panel = Panel { id: 7, kind: PanelKind::MENU, rect: Rect { left: 2, top: 1, width: 40, height: 20 }, ..Panel::default() };
    let decoration = Decoration::Qr { rect: Rect { left: 1, top: 1, width: 34, height: 17 }, span: 0, modules: Vec::new() };
    let detail = PanelDetail { panel: 7, decorations: vec![decoration], base: [30, 30, 40, 255], ..PanelDetail::default() };
    let message = Message::Scene(Scene::RichSnapshot(RichSnapshot { scene: scene(vec![], vec![panel]), rich: Rich { details: vec![detail], ..Rich::default() } }));
    let mirror = mirror(&[message]);
    let code = Arc::new(Code::own("zydra.sh").unwrap());
    let ui = Ui::new(SourceId(0));
    let without = render(&View { screen: SCREEN, mirror: &mirror, plain: false, painted: false, ui: &ui, phone: None }).unwrap();
    let ours = |marks: &[crate::frame::Mark]| marks.iter().filter(|mark| mark.panel == 7).cloned().collect::<Vec<_>>();
    assert!(ours(&without.marks).is_empty(), "no code without an address");
    let frame = render(&View { screen: SCREEN, mirror: &mirror, plain: false, painted: false, ui: &ui, phone: Some(&code) }).unwrap();
    let marks = ours(&frame.marks);
    let [mark] = &marks[..] else { panic!("{:?}", frame.marks) };
    assert_eq!(mark.shape, Shape::Qr(code.clone()));
    let (cols, rows) = code.text_size();
    assert_eq!((mark.cells.width, mark.cells.height), (cols, rows));
    assert_eq!((mark.cells.left, mark.cells.top), (3 + i32::from((34 - cols) / 2), 2 + i32::from((17 - rows) / 2)));
    let at = |col: u16, row: u16| frame.cell(mark.cells.left + i32::from(col), mark.cells.top + i32::from(row)).unwrap();
    assert_eq!((at(0, 0).text.as_str(), at(0, 0).bg), (" ", Rgb { r: 255, g: 255, b: 255 }), "the quiet zone");
    // Modules 2 and 3 of column 2: the finder pattern's left edge.
    assert_eq!((at(2, 1).text.as_str(), at(2, 1).fg), ("\u{2588}", Rgb { r: 0, g: 0, b: 0 }));
}

/// Under Cosmoja the Zydra menu drops down from the top bar's left end as
/// over SSH, drawn from its model (icon, label, note, chips, chevron,
/// hairline) instead of the classic panel's rows; a click on a row sends
/// the panel's action for it.
#[test]
fn under_cosmoja_the_zydra_menu_drops_down_from_its_model() {
    use zydra_proto::scene::{EntryKind, ModelEntry, PanelModel, Symbol};

    use crate::frame::Shape;
    let work = work_area(SCREEN.cols, SCREEN.rows);
    let layout = Layout { mode: LayoutMode::COSMOJA, work_area: work, ..Layout::default() };
    let panel = Panel { id: 7, kind: PanelKind::MENU, rect: Rect { left: 20, top: 5, width: 40, height: 6 }, rows: vec![row(" Classic rows")], ..Panel::default() };
    let snapshot = CosmojaSnapshot { scene: scene(vec![], vec![panel]), rich: Rich::default(), cosmoja: Cosmoja { layout, ..Cosmoja::default() }, picture: None };
    let item = |action: u32, label: &str| ModelEntry { kind: EntryKind::ITEM, action, label: label.into(), enabled: true, ..ModelEntry::default() };
    let entries = vec![
        ModelEntry { icon: Symbol::GEAR, submenu: true, ..item(1, "Settings") },
        ModelEntry { kind: EntryKind::SEPARATOR, ..ModelEntry::default() },
        ModelEntry { icon: Symbol::POWER, note: "keeps files".into(), shortcut: vec!["Ctrl".into(), "R".into()], ..item(2, "Restart") },
    ];
    let model = PanelModel { panel: 7, entries, ..PanelModel::default() };
    let mirror = mirror(&[Message::Scene(Scene::CosmojaSnapshot(snapshot)), Message::Scene(Scene::Delta(SceneDelta { revision: 2, ops: vec![SceneOp::Model(model)] }))]);
    let mut ui = Ui::new(SourceId(0));
    let frame = draw(&mirror, &ui, false);
    assert!(!(0..SCREEN.rows).any(|row| cells(&frame, row).contains("Classic")), "the classic panel is not drawn");
    let settings = cells(&frame, 2);
    assert!(settings.starts_with("  \u{2261}  Settings"), "{settings:?}");
    assert_eq!(settings.chars().nth(43), Some('\u{203A}'), "{settings:?}");
    assert!(cells(&frame, 3).chars().skip(1).take(44).all(|glyph| glyph == '\u{2500}'), "the hairline");
    let restart = cells(&frame, 4);
    assert!(restart.starts_with("  \u{21BB}  Restart keeps files") && restart.contains(" Ctrl  R "), "{restart:?}");
    let shapes: Vec<&Shape> = frame.marks.iter().map(|mark| &mark.shape).collect();
    assert_eq!(shapes, [&Shape::Symbol(4), &Shape::Keycap("Ctrl".into()), &Shape::Keycap("R".into()), &Shape::Symbol(5)]);
    assert_eq!(frame.panels, [(7, Rect { left: 0, top: 1, width: 46, height: 5 })]);
    let now = Instant::now();
    let click = ui.event(mouse(10, 4, Button::Left, PointerAction::Press), &frame, &mirror, now);
    assert_eq!(click, vec![(0, InputEvent::PanelAction { panel: 7, action: 2 })]);
}

/// A shell pane at `$ ` with its cursor after the prompt, its PTY in a line
/// editor (readline, zle: echo off, canonical off), for predicted echo.
fn predicting_shell() -> (Mirror, Ui) {
    let content = Rect { left: 0, top: 0, width: 80, height: 20 };
    let size = GridSize { cols: 80, rows: 20 };
    let cursor = zydra_proto::pane::Cursor { row: 0, col: 2, visible: true, ..Default::default() };
    let snapshot = PaneSnapshot { pane: 1, revision: 1, size, rows: vec![row("$ ")], cursor, ..PaneSnapshot::default() };
    let line = zydra_proto::pane::PaneOp::Line(zydra_proto::pane::LineMode { echo: false, canonical: false });
    let mirror = mirror(&[
        rich(scene(vec![shell(1, content, None)], vec![])),
        Message::Pane(Pane::Snapshot(snapshot)),
        Message::Pane(Pane::Delta(zydra_proto::pane::PaneDelta { pane: 1, revision: 2, ops: vec![line] })),
    ]);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![Capability::PREDICT]));
    (mirror, ui)
}

fn letter(text: &str) -> Event {
    let code = format!("Key{}", text.to_uppercase());
    Event::Key(zydra_proto::input::Key { key: text.into(), code, mods: 0, text: text.into(), action: zydra_proto::input::KeyAction::Press })
}

/// The desktop's screen row 0 as `text` with the cursor after it, at pane
/// revision `revision`.
fn echoed(mirror: &mut Mirror, text: &str, revision: u64) {
    let cursor = zydra_proto::pane::Cursor { row: 0, col: width(text), visible: true, ..Default::default() };
    let ops = vec![zydra_proto::pane::PaneOp::Rows { first: 0, rows: vec![row(text)] }, zydra_proto::pane::PaneOp::Cursor(cursor)];
    assert!(mirror.apply(&Message::Pane(Pane::Delta(zydra_proto::pane::PaneDelta { pane: 1, revision, ops }))).resync.is_empty());
}

#[test]
fn typed_letters_show_at_once_underlined_once_the_desktop_confirmed_its_echo() {
    let (mut mirror, mut ui) = predicting_shell();
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    // The first key's epoch is tentative: nothing drawn yet.
    assert_eq!(ui.event(letter("l"), &frame, &mirror, now).len(), 1);
    let frame = draw(&mirror, &ui, false);
    assert!(cells(&frame, 0).starts_with("$  "), "{:?}", cells(&frame, 0));
    // The desktop echoes it and acks the key: the epoch is confirmed.
    echoed(&mut mirror, "$ l", 3);
    ui.batch(&Events { ack: Some(1), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    assert_eq!(frame.cursor.map(|place| (place.col, place.row)), Some((3, 0)));
    // The next key shows before any answer, underlined, with the cursor after it.
    ui.event(letter("s"), &frame, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    assert!(cells(&frame, 0).starts_with("$ ls "), "{:?}", cells(&frame, 0));
    let cell = &frame.row(0).unwrap()[3];
    assert_ne!(cell.attrs & zydra_proto::attrs::UNDERLINE, 0, "the prediction is underlined");
    assert_eq!(frame.cursor.map(|place| (place.col, place.row)), Some((4, 0)));
    // The desktop's own echo replaces it.
    echoed(&mut mirror, "$ ls", 4);
    ui.batch(&Events { ack: Some(2), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    assert!(cells(&frame, 0).starts_with("$ ls "));
    assert_eq!(frame.row(0).unwrap()[3].attrs & zydra_proto::attrs::UNDERLINE, 0, "the desktop's cell");
}

#[test]
fn a_wrong_prediction_goes_at_the_ack_and_nothing_is_predicted_without_the_grant() {
    let (mut mirror, mut ui) = predicting_shell();
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("a"), &frame, &mirror, now);
    echoed(&mut mirror, "$ a", 3);
    ui.batch(&Events { ack: Some(1), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("b"), &frame, &mirror, now);
    assert!(cells(&draw(&mirror, &ui, false), 0).starts_with("$ ab"));
    // The program showed something else for the key (a vi mode, a menu).
    echoed(&mut mirror, "$ a", 4);
    ui.batch(&Events { ack: Some(2), ..Events::default() }, &mirror, now);
    assert!(cells(&draw(&mirror, &ui, false), 0).starts_with("$ a "), "the wrong cell went");

    // A desktop that did not grant PREDICT gets no predictions.
    let (mirror, mut ui) = predicting_shell();
    ui.welcome(&welcome(vec![]));
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("x"), &frame, &mirror, now);
    assert!(cells(&draw(&mirror, &ui, false), 0).starts_with("$  "));
}

#[test]
fn an_unanswered_prediction_expires_on_the_tick() {
    let (mut mirror, mut ui) = predicting_shell();
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("a"), &frame, &mirror, now);
    echoed(&mut mirror, "$ a", 3);
    ui.batch(&Events { ack: Some(1), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("b"), &frame, &mirror, now);
    let due = ui.deadline().expect("the prediction's expiry");
    assert!(due > now + Duration::from_secs(4), "with acks the desktop has 5 s");
    ui.settle(&mirror, due);
    assert!(ui.deadline().is_none(), "expired");
    assert!(cells(&draw(&mirror, &ui, false), 0).starts_with("$ a "));
}

#[test]
fn shift_pressed_alone_before_a_capital_keeps_the_prediction_going() {
    let (mut mirror, mut ui) = predicting_shell();
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("a"), &frame, &mirror, now);
    echoed(&mut mirror, "$ a", 3);
    ui.batch(&Events { ack: Some(1), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    let key = |key: &str, text: &str| {
        Event::Key(zydra_proto::input::Key { key: key.into(), code: String::new(), mods: mods::SHIFT, text: text.into(), action: zydra_proto::input::KeyAction::Press })
    };
    // Shift goes to the desktop (and counts) but predicts nothing and refuses nothing.
    assert_eq!(ui.event(key("Shift", ""), &frame, &mirror, now).len(), 1);
    ui.event(key("B", "B"), &frame, &mirror, now);
    assert!(cells(&draw(&mirror, &ui, false), 0).starts_with("$ aB "), "{:?}", cells(&draw(&mirror, &ui, false), 0));
}

/// A paste (or any key the predictor does not predict: Tab, an arrow it
/// refuses) moves the desktop's cursor a round trip later. Until the
/// desktop acked it, the cursor the client holds is stale, so a key typed
/// right after it would be predicted at the wrong column; at a long round
/// trip the desktop's echo of the paste can even seem to confirm it.
#[test]
fn nothing_is_predicted_until_the_desktop_acked_what_was_not_predicted() {
    let (mut mirror, mut ui) = predicting_shell();
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("a"), &frame, &mirror, now);
    echoed(&mut mirror, "$ a", 3);
    ui.batch(&Events { ack: Some(1), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    // Input 2: a paste of "b", not predicted. Input 3: the key b, typed
    // before the paste's echo came back.
    ui.event(Event::Text { text: "b".into(), paste: true }, &frame, &mirror, now);
    ui.event(letter("b"), &frame, &mirror, now);
    // The paste's echo arrives (acked) while the key is still on its way.
    echoed(&mut mirror, "$ ab", 4);
    ui.batch(&Events { ack: Some(2), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("c"), &frame, &mirror, now);
    // The desktop will show "$ abbc": the client must not draw "$ abc".
    let shown = cells(&draw(&mirror, &ui, false), 0);
    assert!(shown.starts_with("$ ab "), "{shown:?}");
    // Once the desktop acked every key, prediction goes on where it is.
    echoed(&mut mirror, "$ abbc", 5);
    ui.batch(&Events { ack: Some(4), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("d"), &frame, &mirror, now);
    echoed(&mut mirror, "$ abbcd", 6);
    ui.batch(&Events { ack: Some(5), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("e"), &frame, &mirror, now);
    let shown = cells(&draw(&mirror, &ui, false), 0);
    assert!(shown.starts_with("$ abbcde "), "{shown:?}");
}

#[test]
fn a_space_proves_nothing_so_the_epoch_stays_tentative() {
    let (mut mirror, mut ui) = predicting_shell();
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    ui.event(letter(" "), &frame, &mirror, now);
    ui.event(letter("x"), &frame, &mirror, now);
    // A frame of the pane that shows nothing new: the blank under the
    // space is not its echo.
    echoed(&mut mirror, "$ ", 3);
    ui.batch(&Events::default(), &mirror, now);
    assert!(cells(&draw(&mirror, &ui, false), 0).starts_with("$    "), "{:?}", cells(&draw(&mirror, &ui, false), 0));
}

#[test]
fn a_password_read_is_never_predicted_even_after_a_shown_epoch() {
    let (mut mirror, mut ui) = predicting_shell();
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("a"), &frame, &mirror, now);
    echoed(&mut mirror, "$ a", 3);
    ui.batch(&Events { ack: Some(1), ..Events::default() }, &mirror, now);
    // sudo asks for a password: echo off in canonical mode.
    let line = zydra_proto::pane::PaneOp::Line(zydra_proto::pane::LineMode { echo: false, canonical: true });
    assert!(mirror.apply(&Message::Pane(Pane::Delta(zydra_proto::pane::PaneDelta { pane: 1, revision: 4, ops: vec![line] }))).resync.is_empty());
    let frame = draw(&mirror, &ui, false);
    for key in ["s", "e", "c"] {
        ui.event(letter(key), &frame, &mirror, now);
    }
    assert!(cells(&draw(&mirror, &ui, false), 0).starts_with("$ a   "), "{:?}", cells(&draw(&mirror, &ui, false), 0));
}

/// An agent's input box as Claude Code draws it: the alternate screen,
/// mouse reporting on, the cursor hidden and parked after the typed text,
/// where an inverse cell is the program's own cursor. Row 5 of a 40x10
/// pane.
const AGENT_ROW: u16 = 5;

fn agent_row(text: &str) -> Row {
    let reverse = Style { fg: Color::Indexed(0), bg: Color::Indexed(7), attrs: zydra_proto::attrs::REVERSE };
    Row { runs: vec![Run { style: Style::default(), text: text.into(), cols: width(text), link: 0 }, Run { style: reverse, text: " ".into(), cols: 1, link: 0 }], wrapped: false }
}

fn agent_cursor(row: u16, col: u16) -> zydra_proto::pane::Cursor {
    zydra_proto::pane::Cursor { row, col, visible: false, ..Default::default() }
}

fn predicting_agent() -> (Mirror, Ui) {
    let content = Rect { left: 0, top: 0, width: 40, height: 10 };
    let size = GridSize { cols: 40, rows: 10 };
    let mut rows = vec![row(""); 10];
    rows[usize::from(AGENT_ROW)] = agent_row("\u{276F} ");
    let modes = zydra_proto::pane::Modes { mouse: true, alt_screen: true, bracketed_paste: true };
    let snapshot = PaneSnapshot { pane: 1, revision: 1, size, rows, cursor: agent_cursor(AGENT_ROW, 2), modes, ..PaneSnapshot::default() };
    let line = zydra_proto::pane::PaneOp::Line(zydra_proto::pane::LineMode { echo: false, canonical: false });
    let mirror = mirror(&[
        rich(scene(vec![shell(1, content, None)], vec![])),
        Message::Pane(Pane::Snapshot(snapshot)),
        Message::Pane(Pane::Delta(zydra_proto::pane::PaneDelta { pane: 1, revision: 2, ops: vec![line] })),
    ]);
    let mut ui = Ui::new(SourceId(0));
    ui.welcome(&welcome(vec![Capability::PREDICT]));
    (mirror, ui)
}

/// The agent echoed `text` (the prompt and what was typed) on row `row`,
/// its own cursor after it; `rows` more rows of the box follow it.
fn agent_echoed(mirror: &mut Mirror, rows: &[(u16, &str)], cursor: (u16, u16), revision: u64) {
    let mut ops: Vec<zydra_proto::pane::PaneOp> = rows
        .iter()
        .map(|(index, text)| {
            let shown = if *index == cursor.0 { agent_row(text) } else { row(text) };
            zydra_proto::pane::PaneOp::Rows { first: *index, rows: vec![shown] }
        })
        .collect();
    ops.push(zydra_proto::pane::PaneOp::Cursor(agent_cursor(cursor.0, cursor.1)));
    assert!(mirror.apply(&Message::Pane(Pane::Delta(zydra_proto::pane::PaneDelta { pane: 1, revision, ops }))).resync.is_empty());
}

fn reversed(frame: &Frame, col: u16, row: u16) -> bool {
    frame.row(row).unwrap()[usize::from(col)].attrs & zydra_proto::attrs::REVERSE != 0
}

#[test]
fn an_agents_input_box_is_predicted_once_it_echoed_and_its_own_cursor_moves_along() {
    let (mut mirror, mut ui) = predicting_agent();
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    assert!(reversed(&frame, 2, AGENT_ROW), "the agent's own cursor");
    // The first key is tentative.
    ui.event(letter("h"), &frame, &mirror, now);
    assert!(cells(&draw(&mirror, &ui, false), AGENT_ROW).starts_with("\u{276F}   "));
    agent_echoed(&mut mirror, &[(AGENT_ROW, "\u{276F} h")], (AGENT_ROW, 3), 3);
    ui.batch(&Events { ack: Some(1), ..Events::default() }, &mirror, now);
    // The rest shows at once, underlined, with the agent's cursor after it.
    for key in ["e", "l", "l", "o"] {
        let frame = draw(&mirror, &ui, false);
        ui.event(letter(key), &frame, &mirror, now);
    }
    let frame = draw(&mirror, &ui, false);
    assert!(cells(&frame, AGENT_ROW).starts_with("\u{276F} hello "), "{:?}", cells(&frame, AGENT_ROW));
    assert_ne!(frame.row(AGENT_ROW).unwrap()[3].attrs & zydra_proto::attrs::UNDERLINE, 0, "predicted");
    assert!(!reversed(&frame, 3, AGENT_ROW), "the agent's cursor left its old cell");
    assert!(reversed(&frame, 7, AGENT_ROW), "and shows after the prediction");
    assert!(frame.cursor.is_none(), "the terminal's cursor stays hidden");
    // The agent's echo settles them: nothing underlined, nothing wrong left.
    agent_echoed(&mut mirror, &[(AGENT_ROW, "\u{276F} hello")], (AGENT_ROW, 7), 4);
    ui.batch(&Events { ack: Some(5), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    assert!(cells(&frame, AGENT_ROW).starts_with("\u{276F} hello "));
    assert!(frame.row(AGENT_ROW).unwrap().iter().all(|cell| cell.attrs & zydra_proto::attrs::UNDERLINE == 0));
    assert!(reversed(&frame, 7, AGENT_ROW) && !reversed(&frame, 6, AGENT_ROW));
}

#[test]
fn a_program_that_does_not_echo_never_shows_a_prediction() {
    // An editor's normal mode on the alternate screen: keys move, nothing
    // is typed.
    let (mut mirror, mut ui) = predicting_agent();
    let now = Instant::now();
    for (n, key) in ["j", "k", "j", "x"].into_iter().enumerate() {
        let frame = draw(&mirror, &ui, false);
        ui.event(letter(key), &frame, &mirror, now);
        assert!(cells(&draw(&mirror, &ui, false), AGENT_ROW).starts_with("\u{276F}   "), "key {key}");
        agent_echoed(&mut mirror, &[(AGENT_ROW, "\u{276F} ")], (AGENT_ROW, 2), 3 + n as u64);
        ui.batch(&Events { ack: Some(n as u64 + 1), ..Events::default() }, &mirror, now);
        assert!(cells(&draw(&mirror, &ui, false), AGENT_ROW).starts_with("\u{276F}   "), "key {key} after its ack");
    }
}

#[test]
fn a_repaint_slower_than_the_ack_is_late_not_wrong() {
    let (mut mirror, mut ui) = predicting_agent();
    let now = Instant::now();
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("h"), &frame, &mirror, now);
    agent_echoed(&mut mirror, &[(AGENT_ROW, "\u{276F} h")], (AGENT_ROW, 3), 3);
    ui.batch(&Events { ack: Some(1), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("i"), &frame, &mirror, now);
    // The ack comes before the agent drew the key.
    ui.batch(&Events { ack: Some(2), ..Events::default() }, &mirror, now + Duration::from_millis(40));
    assert!(cells(&draw(&mirror, &ui, false), AGENT_ROW).starts_with("\u{276F} hi"), "still shown");
    let due = ui.deadline().expect("an expiry");
    assert!(due < now + Duration::from_secs(4), "late predictions wait for their expiry, not the ack");
    agent_echoed(&mut mirror, &[(AGENT_ROW, "\u{276F} hi")], (AGENT_ROW, 4), 4);
    ui.batch(&Events::default(), &mirror, now + Duration::from_millis(60));
    assert!(ui.deadline().is_none(), "settled");
    let frame = draw(&mirror, &ui, false);
    assert!(cells(&frame, AGENT_ROW).starts_with("\u{276F} hi "));
    assert!(frame.row(AGENT_ROW).unwrap().iter().all(|cell| cell.attrs & zydra_proto::attrs::UNDERLINE == 0));
}

#[test]
fn typing_stops_before_a_boxs_right_border() {
    // `│ > aaa ... │`, the border at column 39, a visible cursor after the text.
    let (mut mirror, mut ui) = predicting_shell();
    let now = Instant::now();
    let boxed = |typed: &str| format!("\u{2502} > {typed:<35}\u{2502}");
    let cursor = |col: u16| zydra_proto::pane::Cursor { row: 0, col, visible: true, ..Default::default() };
    let set = |mirror: &mut Mirror, typed: &str, revision: u64| {
        let ops = vec![zydra_proto::pane::PaneOp::Rows { first: 0, rows: vec![row(&boxed(typed))] }, zydra_proto::pane::PaneOp::Cursor(cursor(4 + width(typed)))];
        assert!(mirror.apply(&Message::Pane(Pane::Delta(zydra_proto::pane::PaneDelta { pane: 1, revision, ops }))).resync.is_empty());
    };
    let typed = "a".repeat(32);
    set(&mut mirror, &typed, 3);
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("b"), &frame, &mirror, now);
    set(&mut mirror, &format!("{typed}b"), 4);
    ui.batch(&Events { ack: Some(1), ..Events::default() }, &mirror, now);
    // Column 37 is the last before the border's blank: shown; 38 is not.
    for key in ["c", "d"] {
        let frame = draw(&mirror, &ui, false);
        ui.event(letter(key), &frame, &mirror, now);
    }
    let shown = cells(&draw(&mirror, &ui, false), 0);
    assert_eq!(shown.chars().nth(37), Some('c'), "{shown:?}");
    assert_eq!(shown.chars().nth(38), Some(' '), "{shown:?}");
    assert_eq!(shown.chars().nth(39), Some('\u{2502}'), "the border stays: {shown:?}");
}

#[test]
fn where_the_agent_wraps_is_learned_and_typing_goes_on_shown_on_the_next_row() {
    // The agent wraps its input at column 30 of the 40.
    let (mut mirror, mut ui) = predicting_agent();
    let now = Instant::now();
    let line = |count: usize| format!("\u{276F} {}", "a".repeat(count));
    agent_echoed(&mut mirror, &[(AGENT_ROW, &line(27))], (AGENT_ROW, 29), 3);
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("a"), &frame, &mirror, now);
    agent_echoed(&mut mirror, &[(AGENT_ROW, &line(28))], (AGENT_ROW, 30), 4);
    ui.batch(&Events { ack: Some(1), ..Events::default() }, &mirror, now);
    // Column 30: predicted the first time, but the agent puts it on the next row.
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("b"), &frame, &mirror, now);
    assert_eq!(cells(&draw(&mirror, &ui, false), AGENT_ROW).chars().nth(30), Some('b'));
    agent_echoed(&mut mirror, &[(AGENT_ROW, &line(28)), (AGENT_ROW + 1, "b")], (AGENT_ROW + 1, 1), 5);
    ui.batch(&Events { ack: Some(2), ..Events::default() }, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    assert_eq!(cells(&frame, AGENT_ROW).chars().nth(30), Some(' '), "the wrong cell went");

    // The input back on one row (Backspace): typed up to column 30 again
    // in a shown epoch.
    agent_echoed(&mut mirror, &[(AGENT_ROW, &line(27)), (AGENT_ROW + 1, "")], (AGENT_ROW, 29), 6);
    ui.batch(&Events::default(), &mirror, now);
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("a"), &frame, &mirror, now);
    agent_echoed(&mut mirror, &[(AGENT_ROW, &line(28))], (AGENT_ROW, 30), 7);
    ui.batch(&Events { ack: Some(3), ..Events::default() }, &mirror, now);
    // Now column 30 is not predicted: the agent wraps there.
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("b"), &frame, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    assert_eq!(cells(&frame, AGENT_ROW).chars().nth(30), Some(' '), "{:?}", cells(&frame, AGENT_ROW));
    agent_echoed(&mut mirror, &[(AGENT_ROW, &line(28)), (AGENT_ROW + 1, "b")], (AGENT_ROW + 1, 1), 8);
    ui.batch(&Events { ack: Some(4), ..Events::default() }, &mirror, now);
    // The next row goes on shown at once.
    let frame = draw(&mirror, &ui, false);
    ui.event(letter("c"), &frame, &mirror, now);
    let frame = draw(&mirror, &ui, false);
    assert!(cells(&frame, AGENT_ROW + 1).starts_with("bc"), "{:?}", cells(&frame, AGENT_ROW + 1));
    assert!(reversed(&frame, 2, AGENT_ROW + 1));
}

/// A pan (every window's place moves in a change that animates) eases
/// from where the windows were drawn to their places over the shared
/// camera's 150 ms, a step on each 16 ms frame; a snapshot lands at once.
#[test]
fn a_pan_eases_the_windows_to_their_places_and_a_snapshot_lands_at_once() {
    let rect = |left: i32| Rect { left, top: 0, width: 40, height: 23 };
    let mut mirror = mirror(&[rich(scene(vec![shell(1, rect(0), None), shell(2, rect(42), None)], vec![]))]);
    let mut ui = Ui::new(SourceId(0));
    let start = Instant::now();
    let snapshot = SceneChange { revision: 1, snapshot: true, parts: SceneParts::ALL, windows: vec![], panels: vec![], motion: Motion::Snap, bounce: None };
    ui.batch(&Events { scene: Some(snapshot.clone()), ..Events::default() }, &mirror, start);
    let pan = Message::Scene(Scene::Delta(SceneDelta {
        revision: 2,
        ops: vec![SceneOp::Place { window: 1, place: Place { rect: rect(-42), ..Place::default() } }, SceneOp::Place { window: 2, place: Place { rect: rect(0), ..Place::default() } }],
    }));
    assert!(mirror.apply(&pan).resync.is_empty());
    let animate = SceneChange { revision: 2, snapshot: false, motion: Motion::Animate, ..snapshot.clone() };
    ui.batch(&Events { scene: Some(animate), ..Events::default() }, &mirror, start);
    let first = ui.slides().offset(2).0;
    assert!(first > 0 && first < 42, "the first frame already moves, from where it was: {first}");
    assert_eq!(ui.slides().offset(1).0, first, "the strip moves as one");
    assert!(ui.deadline().is_some_and(|at| at <= start + Duration::from_millis(16)), "the next step is a frame away");
    let mut offsets = vec![first];
    let mut now = start;
    while ui.slides().offset(2) != (0, 0) {
        now += Duration::from_millis(16);
        ui.tick(now);
        offsets.push(ui.slides().offset(2).0);
        assert!(now < start + Duration::from_millis(200), "the slide never settled: {offsets:?}");
    }
    assert!(offsets.windows(2).all(|pair| pair[1] <= pair[0]), "{offsets:?}");
    assert!(offsets.len() >= 6, "several frames of motion, as over SSH: {offsets:?}");
    // A snapshot that moves a window draws it in place at once.
    let back = Message::Scene(Scene::RichSnapshot(RichSnapshot { scene: scene(vec![shell(1, rect(0), None), shell(2, rect(42), None)], vec![]), rich: Rich::default() }));
    mirror.apply(&back);
    ui.batch(&Events { scene: Some(snapshot), ..Events::default() }, &mirror, now);
    assert_eq!(ui.slides().offset(1), (0, 0));
}

/// A focus move with nothing that way: the windows nudge away from the
/// edge and spring back, as the SSH desktop's camera bounces.
#[test]
fn a_bounce_nudges_the_windows_and_springs_back() {
    let rect = Rect { left: 0, top: 0, width: 80, height: 23 };
    let mirror = mirror(&[rich(scene(vec![shell(1, rect, None)], vec![]))]);
    let mut ui = Ui::new(SourceId(0));
    let start = Instant::now();
    let change = SceneChange { revision: 1, snapshot: false, parts: SceneParts::ALL, windows: vec![], panels: vec![], motion: Motion::Animate, bounce: Some(zydra_proto::scene::Edge::Left) };
    ui.batch(&Events { scene: Some(change), ..Events::default() }, &mirror, start);
    assert!(ui.slides().offset(1).0 > 0, "towards the right, away from the left edge: {:?}", ui.slides().offset(1));
    let mut now = start;
    let mut peak = 0;
    while ui.slides().deadline().is_some() {
        now += Duration::from_millis(16);
        ui.tick(now);
        peak = peak.max(ui.slides().offset(1).0);
        assert!(now < start + Duration::from_millis(400), "the bounce never rested");
    }
    assert!(peak >= 2, "at least two cells out: {peak}");
    assert_eq!(ui.slides().offset(1), (0, 0));
}

/// An empty workspace row shows its slot as over SSH: the inside filled a
/// little lighter than the canvas and the launcher's keys in its middle,
/// as chips under the Kitty tier; a row with a window shows none of it.
#[test]
fn an_empty_workspace_shows_its_slot_and_the_launchers_keys() {
    use crate::frame::Shape;
    let ui = Ui::new(SourceId(0));
    let empty = mirror(&[rich(scene(vec![], vec![]))]);
    let frame = draw(&empty, &ui, false);
    let middle = (0..SCREEN.rows).find(|&row| cells(&frame, row).contains("opens applications")).expect("the hint");
    assert!((8..16).contains(&middle), "in the slot's middle: {middle}");
    assert!(cells(&frame, middle).contains("[alt][p]") || cells(&frame, middle).contains("alt"), "{:?}", cells(&frame, middle));
    let canvas = frame.cell(0, 0).unwrap().bg;
    assert_ne!(frame.cell(10, 4).unwrap().bg, canvas, "the slot's fill");
    let painted = render(&View { screen: SCREEN, mirror: &empty, plain: false, painted: true, ui: &ui, phone: None }).unwrap();
    let chips: Vec<&Shape> = painted.marks.iter().map(|mark| &mark.shape).collect();
    assert_eq!(chips, [&Shape::Keycap("alt".into()), &Shape::Keycap("p".into())]);
    let busy = mirror(&[rich(scene(vec![shell(1, Rect { left: 1, top: 1, width: 38, height: 20 }, None)], vec![]))]);
    let frame = draw(&busy, &ui, false);
    assert!(!(0..SCREEN.rows).any(|row| cells(&frame, row).contains("opens applications")));
}

/// Boxy: Alt+J past the last row opens an empty workspace below, and the
/// camera moves one desktop area down (Boxy rows have no gaps or peeks).
/// The slot was placed by the rounded tiles' geometry, a shorter row
/// stride, so it hung off the top of the screen with the bottom of the
/// desktop left bare. It fills the desktop area edge to edge where the
/// camera looks, as Boxy tiles do.
#[test]
fn a_new_boxy_workspace_below_shows_its_slot_where_the_camera_looks() {
    use zydra_proto::scene::{Camera, Workspace, corner_bits};
    let area = SCREEN.rows - 1;
    let edges = corner_bits::DRAW_LEFT | corner_bits::DRAW_TOP | corner_bits::DRAW_RIGHT | corner_bits::DRAW_BOTTOM;
    let tile = Rect { left: 0, top: 0, width: SCREEN.cols, height: area };
    let above = shell(1, Rect { left: 1, top: 1, width: SCREEN.cols - 2, height: area - 2 }, Some(Chrome { tile, corners: edges, separator: false, accent: 0 }));
    let mut scene = scene(vec![above], vec![]);
    scene.workspaces = vec![Workspace::default(); 2];
    scene.active_workspace = 1;
    scene.focus = None;
    let rich = Rich { camera: Camera { x: 0, y: i32::from(area) }, ..Rich::default() };
    let below = mirror(&[Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich }))]);
    let frame = draw(&below, &Ui::new(SourceId(0)), false);
    let middle = (0..SCREEN.rows).find(|&row| cells(&frame, row).contains("opens applications")).expect("the hint");
    assert_eq!(middle, area / 2, "in the middle of the desktop area");
    let fill = frame.cell(10, 4).unwrap().bg;
    // The fill inside the slot's one-cell ring, the ring on the area's edges.
    for (col, row) in [(1, 1), (SCREEN.cols - 2, 1), (1, area - 2), (SCREEN.cols - 2, area - 2)].map(|(col, row)| (i32::from(col), i32::from(row))) {
        assert_eq!(frame.cell(col, row).unwrap().bg, fill, "the slot's inside reaches ({col}, {row})");
    }
}

/// The overview as the guest sends it to a viewer that draws panels: the
/// open overview in `Rich`, and its panel over the whole desktop with only
/// the key hint's row on it.
fn overview_mirror(selected: u32) -> Mirror {
    let chrome = |tile: Rect| Some(Chrome { tile, corners: 0b1111, separator: false, accent: 0 });
    let left = Rect { left: 0, top: 1, width: 40, height: 22 };
    let right = Rect { left: 40, top: 1, width: 40, height: 22 };
    let mut picture = shell(2, Rect { left: 41, top: 2, width: 38, height: 20 }, chrome(right));
    picture.content = Content::Pixels;
    let windows = vec![shell(1, Rect { left: 1, top: 2, width: 38, height: 20 }, chrome(left)), picture];
    let mut rows = vec![Row::default(); 21];
    rows.push(row("select  open  close"));
    let panel = Panel { id: 9, kind: PanelKind::OVERVIEW, rect: Rect { left: 0, top: 0, width: 80, height: 23 }, rows, ..Panel::default() };
    let rich = Rich { overview: Some(zydra_proto::scene::Overview { selected: Some(selected) }), ..Rich::default() };
    mirror(&[Message::Scene(Scene::RichSnapshot(RichSnapshot { scene: scene(windows, vec![panel]), rich })), pane(1, GridSize { cols: 38, rows: 20 }, 0, 0, &["$ ls"])])
}

/// Alt+Space in `zydra cloud` showed the hint alone: the overview's panel
/// was filled over the cards and took their clicks. Now every window has
/// its card, each takes its click, and only the hint's row is the panel's.
#[test]
fn the_overview_panel_leaves_the_cards_seen_and_clickable() {
    let mirror = overview_mirror(2);
    let ui = Ui::new(SourceId(0));
    let frame = draw(&mirror, &ui, false);
    let text: String = (0..SCREEN.rows).map(|row| cells(&frame, row)).collect::<Vec<_>>().join("\n");
    assert!(text.contains("terminal") && text.contains("select  open  close"), "{text}");
    let cards: Vec<Hit> = (0..SCREEN.rows).flat_map(|row| (0..SCREEN.cols).map(move |col| (col, row))).filter_map(|(col, row)| frame.hits.at(col, row)).map(|at| at.hit).collect();
    assert!(cards.contains(&Hit::Overview { source: SourceId(0), window: 1 }) && cards.contains(&Hit::Overview { source: SourceId(0), window: 2 }), "{cards:?}");
    let hint = (0..SCREEN.rows).find(|&row| cells(&frame, row).contains("select")).unwrap();
    for row in 0..SCREEN.rows - 1 {
        let panel = (0..SCREEN.cols).any(|col| matches!(frame.hits.at(col, row).map(|at| at.hit), Some(Hit::Panel { panel: 9, .. })));
        assert_eq!(panel, row == hint, "row {row}");
    }
}

/// Painted (Kitty), the cards are the painter's pictures: their cells are
/// clear in the default background with no text, and the pixel window's
/// picture stays placed, off the screen at its tile's size.
#[test]
fn painted_overview_cards_are_clear_for_their_pictures_and_keep_the_window_picture() {
    let mut mirror = overview_mirror(1);
    let ui = Ui::new(SourceId(0));
    let size = Message::Tile(zydra_proto::Tile::Size { window: 2, width: 2, height: 2 });
    let rect = zydra_proto::PixelRect { x: 0, y: 0, width: 2, height: 2 };
    let damage = zydra_proto::tile::Damage { window: 2, commit: 1, keyframe: true, last: true, width: 2, height: 2, rect, format: zydra_proto::tile::TileFormat::Rgba, data: vec![9; 16] };
    for message in [size, Message::Tile(zydra_proto::Tile::Damage(damage))] {
        assert!(mirror.apply(&message).resync.is_empty());
    }
    let frame = render(&View { screen: SCREEN, mirror: &mirror, plain: false, painted: true, ui: &ui, phone: None }).unwrap();
    let card = (0..SCREEN.rows).flat_map(|row| (0..SCREEN.cols).map(move |col| (col, row))).find(|&(col, row)| frame.hits.at(col, row).is_some_and(|at| at.hit == Hit::Overview { source: SourceId(0), window: 1 })).unwrap();
    let cell = frame.cell(i32::from(card.0), i32::from(card.1)).unwrap();
    assert!(cell.attrs & DEFAULT_BG != 0 && cell.text.is_empty(), "{cell:?}");
    assert!(!(0..SCREEN.rows).any(|row| cells(&frame, row).contains("terminal")), "no app names over the pictures");
    assert_eq!(frame.images.len(), 1, "the pixel window's picture: {:?}", frame.images);
    for placement in &frame.images {
        assert!(placement.cells.left + i32::from(placement.cells.width) <= 0, "kept off the screen: {placement:?}");
    }
}

/// Opening the overview zooms every window from its tile to its card over
/// 180 ms, on the shared ease-out; closing zooms back; reduced motion or a
/// snapshot shows the grid at once.
#[test]
fn the_overview_zooms_in_and_out() {
    let open = overview_mirror(1);
    let closed = mirror(&[rich(scene(vec![shell(1, Rect { left: 1, top: 2, width: 38, height: 20 }, None)], vec![]))]);
    let mut ui = Ui::new(SourceId(0));
    let start = Instant::now();
    let change = SceneChange { revision: 2, snapshot: false, parts: SceneParts::ALL, windows: vec![], panels: vec![], motion: Motion::Animate, bounce: None };
    ui.batch(&Events { scene: Some(change.clone()), ..Events::default() }, &closed, start);
    assert!(ui.slides().zoom().is_none());
    ui.batch(&Events { scene: Some(change.clone()), ..Events::default() }, &open, start);
    let zoom = ui.slides().zoom().expect("zooming in");
    assert!(zoom.opening && zoom.progress() == 0.0);
    let mut now = start;
    let mut steps = vec![];
    while let Some(zoom) = ui.slides().zoom() {
        steps.push(zoom.progress());
        now += Duration::from_millis(16);
        ui.tick(now);
        assert!(now < start + Duration::from_millis(300), "{steps:?}");
    }
    assert!(steps.windows(2).all(|pair| pair[1] > pair[0]) && steps.len() >= 10, "{steps:?}");
    // Painted, the zoom draws the desktop's rows clear for the pictures.
    ui.batch(&Events { scene: Some(change.clone()), ..Events::default() }, &closed, now);
    let zoom = ui.slides().zoom().expect("zooming out");
    assert!(!zoom.opening && zoom.progress() == 1.0);
    let frame = render(&View { screen: SCREEN, mirror: &closed, plain: false, painted: true, ui: &ui, phone: None }).unwrap();
    assert!(frame.cell(5, 5).unwrap().attrs & DEFAULT_BG != 0);
    // A snapshot opens it at once.
    let snapshot = SceneChange { snapshot: true, motion: Motion::Snap, ..change };
    ui.batch(&Events { scene: Some(snapshot), ..Events::default() }, &open, now);
    assert!(ui.slides().zoom().is_none());
}

/// Under Cosmoja the overview lays out the floating frames, as the guest's
/// `overview_base`; a minimised window lives in the dock and has no card.
#[test]
fn cosmoja_cards_take_the_floating_frames_and_leave_minimised_windows_out() {
    let geometry = Geometry { x: 100, y: 100, w: 500, h: 600 };
    let (shown, frame) = cosmoja_mirror(geometry, WindowState::NORMAL);
    let selected = zydra_proto::scene::Overview { selected: Some(1) };
    let cards = overview::cards(&shown, SCREEN, selected);
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].tile, frame, "its floating frame, title bar and all");
    let (minimised, _) = cosmoja_mirror(geometry, WindowState::MINIMISED);
    assert!(overview::cards(&minimised, SCREEN, selected).is_empty());
}

/// Under Cosmoja a window's pictures stay in its place in the stack
/// when the windows over it cover it whole: a GUI app's picture and a
/// terminal's Kitty pictures (its pane's overlay) lie under a maximised
/// window's image, each placed once (owner, 2026-12-21: a browser stayed
/// over the app he made fullscreen; such pictures were left at the
/// renderer's z, over every window, and a pane's twice).
#[test]
fn pictures_of_covered_cosmoja_windows_stay_under_the_window_over_them() {
    use crate::frame::{ImageSource, ImageStore};
    use crate::paint::{Painter, layer};
    use crate::render::slide::Slides;
    use crate::render::{Ui, View, render};
    use zydra_proto::PixelRect as WirePixels;
    use zydra_proto::cosmoja::{Cosmoja, CosmojaSnapshot, CosmojaWindow, Geometry, Layout, content_rect, window_frame, work_area};
    use zydra_proto::scene::{Place, Rich, Scene, Window, window_flags};
    use zydra_proto::tile::{Damage, TileFormat};
    use zydra_proto::{Message, Tile};
    let screen = Screen { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
    let work = work_area(screen.cols, screen.rows);
    let small = Geometry { x: 80, y: 80, w: 240, h: 160 };
    let float = |handle: u32, state: WindowState, z: u32| CosmojaWindow { handle, geometry: small, frame: window_frame(small, state, work), z, state, group: 0, icon: 0 };
    let floats = vec![float(1, WindowState::NORMAL, 0), float(3, WindowState::NORMAL, 1), float(2, WindowState::MAXIMISED, 2)];
    let window = |placed: &CosmojaWindow, content: Content| Window {
        handle: placed.handle,
        id: format!("w{}", placed.handle),
        app: "app".into(),
        title: format!("window {}", placed.handle),
        place: Place { rect: content_rect(placed.frame), ..Place::default() },
        flags: 0,
        content,
    };
    let gui = window(&floats[0], Content::Pixels);
    let shell = window(&floats[1], Content::Cells { pane: 3 });
    let picture = Window { handle: 4, flags: window_flags::OVERLAY, place: Place { column: 3, ..shell.place.clone() }, content: Content::Pixels, ..shell.clone() };
    let top = window(&floats[2], Content::Cells { pane: 2 });
    let theme = Theme { foreground: [220, 220, 220], background: [0, 0, 0], accents: vec![[200, 0, 200]], ..Theme::default() };
    let scene = SceneSnapshot { revision: 1, screen, theme, windows: vec![gui, shell, picture, top], focus: Some(2), ..SceneSnapshot::default() };
    let cosmoja = Cosmoja { layout: Layout { mode: LayoutMode::COSMOJA, work_area: work, ..Layout::default() }, windows: floats, ..Cosmoja::default() };
    let damage = |window: u32| Damage { window, commit: 1, keyframe: true, last: true, width: 8, height: 8, rect: WirePixels { x: 0, y: 0, width: 2, height: 2 }, format: TileFormat::Rgba, data: vec![0; 16] };
    let mut mirror = Mirror::new();
    for message in [
        Message::Scene(Scene::CosmojaSnapshot(CosmojaSnapshot { scene, rich: Rich::default(), cosmoja, picture: None })),
        Message::Tile(Tile::Size { window: 1, width: 8, height: 8 }),
        Message::Tile(Tile::Damage(damage(1))),
        Message::Tile(Tile::Size { window: 4, width: 8, height: 8 }),
        Message::Tile(Tile::Damage(damage(4))),
    ] {
        assert!(mirror.apply(&message).resync.is_empty(), "{message:?}");
    }
    let ui = Ui::new(SourceId(0));
    let mut frame = render(&View { screen, mirror: &mirror, plain: false, painted: true, ui: &ui, phone: None }).expect("a scene");
    let mut images = ImageStore::default();
    let mut painter = Painter::default();
    painter.paint(&mut frame, SourceId(0), &mirror, &Slides::default(), None, None, None, &mut images);
    assert_eq!(painter.take_error(), None);
    let over = frame.images.iter().find(|placement| matches!(placement.source, ImageSource::Paint { layer: layer::WINDOW, tile: 2 })).expect("the maximised window's image").z;
    for window in [1, 4] {
        let pictures: Vec<i8> = frame.images.iter().filter(|placement| matches!(placement.source, ImageSource::Tile { window: placed, .. } if placed == window)).map(|placement| placement.z).collect();
        assert_eq!(pictures.len(), 1, "window {window}'s picture placed once: {pictures:?}");
        assert!(pictures[0] < over, "window {window}'s picture at z {}, over the maximised window's image at {over}", pictures[0]);
    }
}

/// A program's Kitty picture in a Tiling terminal (its pane's overlay)
/// lies under its window's frame: the content's last row is the frame's
/// bottom line, which a picture there covered, only the corners' curves
/// left (the owner's `zydra brain`, 2026-12-21). The picture stays in the
/// content, and the frame goes over the text, as over a pixel window's
/// picture: Kitty draws a picture shown through placeholders over every
/// image under the text, whatever its z.
#[test]
fn a_panes_picture_lies_under_its_windows_frame() {
    use crate::frame::{ImageSource, ImageStore};
    use crate::paint::{Painter, layer};
    use crate::render::slide::Slides;
    use zydra_proto::PixelRect as WirePixels;
    use zydra_proto::Tile;
    use zydra_proto::scene::window_flags;
    use zydra_proto::tile::{Damage, TileFormat};
    let screen = Screen { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
    let tile = Rect { left: 0, top: 0, width: 40, height: 12 };
    let content = Rect { left: 1, top: 1, width: 38, height: 11 };
    let terminal = shell(1, content, Some(Chrome { tile, corners: 0b1111, separator: false, accent: 0 }));
    // Down to the content's last row, the frame's bottom line.
    let rect = Rect { left: 1, top: 6, width: 20, height: 6 };
    let picture = Window { handle: 2, flags: window_flags::OVERLAY, content: Content::Pixels, place: Place { rect, column: 1, ..Place::default() }, ..shell(2, rect, None) };
    let scene = SceneSnapshot { revision: 1, screen, theme: theme(), windows: vec![terminal, picture], focus: Some(1), ..SceneSnapshot::default() };
    let damage = Damage { window: 2, commit: 1, keyframe: true, last: true, width: 8, height: 8, rect: WirePixels { x: 0, y: 0, width: 2, height: 2 }, format: TileFormat::Rgba, data: vec![0; 16] };
    let mirror = mirror(&[rich(scene), pane(1, GridSize { cols: 38, rows: 11 }, 0, 0, &["$ brain"]), Message::Tile(Tile::Size { window: 2, width: 8, height: 8 }), Message::Tile(Tile::Damage(damage))]);
    let ui = Ui::new(SourceId(0));
    let mut frame = render(&View { screen, mirror: &mirror, plain: false, painted: true, ui: &ui, phone: None }).expect("a scene");
    let mut images = ImageStore::default();
    let mut painter = Painter::default();
    painter.paint(&mut frame, SourceId(0), &mirror, &Slides::default(), None, None, None, &mut images);
    assert_eq!(painter.take_error(), None);
    let placed = frame.images.iter().find(|placement| matches!(placement.source, ImageSource::Tile { window: 2, .. })).expect("the picture");
    assert!(placed.cells.top + i32::from(placed.cells.height) <= content.top + i32::from(content.height), "inside the content: {:?}", placed.cells);
    let frames: Vec<i8> = frame.images.iter().filter(|placement| matches!(placement.source, ImageSource::Paint { layer: layer::CHROME, tile: 1 })).map(|placement| placement.z).collect();
    assert!(!frames.is_empty(), "the frame's strips");
    assert!(frames.iter().all(|z| placed.z < *z && crate::frame::z::band(*z) == crate::frame::z::Band::OverText), "the picture at z {} over the frame at {frames:?}", placed.z);
}

/// Under Cosmoja too, a program's Kitty picture in a terminal's last row
/// (its pane's overlay) lies under its window's frame: the body's stroke
/// goes over the text, as Tiling's frame does, since Kitty draws pictures
/// shown through placeholders over every image under the text and the
/// window's image (body and stroke) lies under it (the owner's
/// terminal-browser and `zydra brain` in Cosmoja, 2026-12-21). Not where
/// another window lies over the body: the stroke would cross it.
#[test]
fn a_cosmoja_windows_stroke_lies_over_its_panes_picture() {
    use crate::frame::{ImageSource, ImageStore};
    use crate::paint::Painter;
    use crate::render::slide::Slides;
    use zydra_proto::PixelRect as WirePixels;
    use zydra_proto::Tile;
    use zydra_proto::cosmoja::{content_rect, window_frame};
    use zydra_proto::scene::window_flags;
    use zydra_proto::tile::{Damage, TileFormat};
    let screen = Screen { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
    let work = work_area(screen.cols, screen.rows);
    let stroked = |over: Option<Geometry>| -> Vec<(Rect, i8)> {
        let geometry = Geometry { x: 40, y: 40, w: 400, h: 240 };
        let frame_at = window_frame(geometry, WindowState::NORMAL, work);
        let body = content_rect(frame_at);
        let content = Rect { left: body.left + 1, width: body.width - 2, ..body };
        let mut floats = vec![CosmojaWindow { handle: 1, geometry, frame: frame_at, z: 0, state: WindowState::NORMAL, group: 0, icon: 0 }];
        let mut windows = vec![shell(1, content, None)];
        // The picture down to the content's last row.
        let rect = Rect { top: content.top + i32::from(content.height) - 3, height: 3, width: 10, ..content };
        windows.push(Window { handle: 2, flags: window_flags::OVERLAY, content: Content::Pixels, place: Place { rect, column: 1, ..Place::default() }, ..shell(2, rect, None) });
        if let Some(geometry) = over {
            let frame_at = window_frame(geometry, WindowState::NORMAL, work);
            floats.push(CosmojaWindow { handle: 3, geometry, frame: frame_at, z: 1, state: WindowState::NORMAL, group: 0, icon: 0 });
            windows.push(shell(3, content_rect(frame_at), None));
        }
        let cosmoja = Cosmoja { layout: Layout { mode: LayoutMode::COSMOJA, work_area: work, ..Layout::default() }, windows: floats, ..Cosmoja::default() };
        let scene = SceneSnapshot { revision: 1, screen, theme: theme(), windows, focus: Some(1), ..SceneSnapshot::default() };
        let damage = Damage { window: 2, commit: 1, keyframe: true, last: true, width: 8, height: 8, rect: WirePixels { x: 0, y: 0, width: 2, height: 2 }, format: TileFormat::Rgba, data: vec![0; 16] };
        let mirror = mirror(&[
            Message::Scene(Scene::CosmojaSnapshot(CosmojaSnapshot { scene, rich: Rich::default(), cosmoja, picture: None })),
            Message::Tile(Tile::Size { window: 2, width: 8, height: 8 }),
            Message::Tile(Tile::Damage(damage)),
        ]);
        let ui = Ui::new(SourceId(0));
        let mut frame = render(&View { screen, mirror: &mirror, plain: false, painted: true, ui: &ui, phone: None }).expect("a scene");
        let mut images = ImageStore::default();
        let mut painter = Painter::default();
        painter.paint(&mut frame, SourceId(0), &mirror, &Slides::default(), None, None, None, &mut images);
        assert_eq!(painter.take_error(), None);
        assert!(frame.images.iter().any(|placement| matches!(placement.source, ImageSource::Tile { window: 2, .. })), "the picture");
        frame.images.iter().filter(|placement| matches!(placement.source, ImageSource::Paint { tile: 1, .. }) && crate::frame::z::band(placement.z) == crate::frame::z::Band::OverText).map(|placement| (placement.cells, placement.z)).collect()
    };
    let geometry = Geometry { x: 40, y: 40, w: 400, h: 240 };
    let body = content_rect(window_frame(geometry, WindowState::NORMAL, work));
    let over = stroked(None);
    assert_eq!(over.len(), 1, "the body's stroke over the text: {over:?}");
    assert_eq!(over[0].0, body);
    // A window over the body: no stroke over the text.
    assert_eq!(stroked(Some(Geometry { x: 200, y: 120, w: 400, h: 240 })), Vec::new());
}
