// SPDX-License-Identifier: AGPL-3.0-only
//! A page the client runs draws the cells, hits and marks the guest's own
//! overlay panel for the same page draws: the classic panel under Tiling,
//! the drop-down under Cosmoja, with the selection moved locally and the
//! pointer's hover.

use std::time::Instant;

use unicode_width::UnicodeWidthStr;
use zydra_proto::cosmoja::{Cosmoja, CosmojaSnapshot, Layout, LayoutMode, work_area};
use zydra_proto::input::{Button, PointerAction};
use zydra_proto::menus::Menus;
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{
    Decoration, EntryKind, Graphic, HitTarget, ModelEntry, ModelKind, Panel, PanelDetail, PanelGraphic, PanelKind, PanelModel, Rich, RichSnapshot, Scene,
    SceneDelta, SceneOp, SceneSnapshot, Symbol, Theme, Tone,
};
use zydra_proto::view::{Act, MenuItem, MenuPage, MenuTree, View as ViewMessage, page};
use zydra_proto::{Message, Rect, Row, Run, Screen, Style};

use super::PANEL;
use crate::frame::{Frame, Hit, SourceId};
use crate::render::{Ui, View, render, render_with_menu};
use crate::term::input::{Event, Mouse, Pos};

const SCREEN: Screen = Screen { cols: 80, rows: 24, cell_width: 0, cell_height: 0 };
/// The guest's id for its menu panel.
const GUEST: u32 = 7;
const LABELS: [&str; 3] = ["Launch", "Settings", "Restart"];

fn theme() -> Theme {
    Theme { foreground: [220, 220, 220], background: [10, 10, 10], selection: [60, 60, 120], accents: vec![[0, 120, 200]], ..Theme::default() }
}

fn row(text: &str) -> Row {
    Row { runs: vec![Run { style: Style::default(), text: text.into(), cols: UnicodeWidthStr::width(text) as u16, link: 0 }], wrapped: false }
}

/// The menu as the guest draws it for this viewer, `selected` highlighted:
/// three rows with an icon each, a target per row.
fn panel(id: u32, selected: u32) -> Panel {
    let rect = Rect { left: 10, top: 5, width: 24, height: 3 };
    let targets = (0..3).map(|at| HitTarget { rect: Rect { left: 0, top: at, width: 24, height: 1 }, action: at as u32 + 1 }).collect();
    let rows = LABELS.iter().map(|label| row(&format!(" \u{2261}  {label}"))).collect();
    Panel { id, kind: PanelKind::MENU, rect, rows, targets, selected: Some(selected), ..Panel::default() }
}

fn detail(panel: u32, selected: u32) -> PanelDetail {
    let selection = Decoration::Selection { rect: Rect { left: 0, top: selected as i32 - 1, width: 24, height: 1 }, tone: Tone::ACCENT, pressed: false };
    let graphics = (0..3).map(|at| PanelGraphic { row: at, col: 1, cols: 2, rows: 1, graphic: Graphic::Icon { symbol: Symbol::GEAR } }).collect();
    PanelDetail { panel, graphics, decorations: vec![selection], base: [30, 30, 40, 255], ..PanelDetail::default() }
}

fn model(panel: u32) -> PanelModel {
    let item = |action: u32| ModelEntry { kind: EntryKind::ITEM, action, label: LABELS[action as usize - 1].into(), icon: Symbol::GEAR, enabled: true, ..ModelEntry::default() };
    let entries = vec![item(1), item(2), ModelEntry { kind: EntryKind::SEPARATOR, ..ModelEntry::default() }, item(3)];
    PanelModel { panel, kind: ModelKind::MENU, entries, ..PanelModel::default() }
}

/// The scene, under Cosmoja or Tiling, with the guest's menu panel (its
/// detail and model) or without it.
fn mirror(cosmoja: bool, guest: Option<u32>) -> Mirror {
    let panels = guest.map(|selected| panel(GUEST, selected)).into_iter().collect();
    let details = guest.map(|selected| detail(GUEST, selected)).into_iter().collect();
    let scene = SceneSnapshot { revision: 1, screen: SCREEN, theme: theme(), panels, ..SceneSnapshot::default() };
    let rich = Rich { details, ..Rich::default() };
    let snapshot = if cosmoja {
        let layout = Layout { mode: LayoutMode::COSMOJA, work_area: work_area(SCREEN.cols, SCREEN.rows), ..Layout::default() };
        Scene::CosmojaSnapshot(CosmojaSnapshot { scene, rich, cosmoja: Cosmoja { layout, ..Cosmoja::default() }, picture: None })
    } else {
        Scene::RichSnapshot(RichSnapshot { scene, rich })
    };
    let mut messages = vec![Message::Scene(snapshot)];
    if guest.is_some() {
        messages.push(Message::Scene(Scene::Delta(SceneDelta { revision: 2, ops: vec![SceneOp::Model(model(GUEST))] })));
    }
    let mut mirror = Mirror::new();
    for message in &messages {
        assert!(mirror.apply(message).resync.is_empty(), "{message:?}");
    }
    mirror
}

/// The same menu as the main page of a tree, selected on its first row.
fn menus() -> Menus {
    let page = MenuPage {
        id: page::MAIN,
        panel: Panel { id: 0, ..panel(0, 1) },
        detail: Some(detail(0, 1)),
        model: Some(model(0)),
        items: (1..=3).map(|id| MenuItem { id, act: Act::INVOKE, page: 0, key: String::new() }).collect(),
        selected: 1,
        ..MenuPage::default()
    };
    let mut menus = Menus::new();
    menus.apply(&ViewMessage::Menus(MenuTree { rev: 1, pages: vec![page], images: Vec::new() }));
    assert!(menus.open(page::MAIN, 0));
    menus
}

fn view<'a>(mirror: &'a Mirror, ui: &'a Ui) -> View<'a> {
    View { screen: SCREEN, mirror, plain: false, painted: false, ui, phone: None }
}

/// `frame`'s hit at every cell, the local menu's id read as the guest's.
fn hits(frame: &Frame) -> Vec<Option<Hit>> {
    let mut hits = Vec::new();
    for row in 0..SCREEN.rows {
        for col in 0..SCREEN.cols {
            hits.push(frame.hits.at(col, row).map(|at| match at.hit {
                Hit::Panel { panel: PANEL, action } => Hit::Panel { panel: GUEST, action },
                hit => hit,
            }));
        }
    }
    hits
}

/// The guest's panel with `selected` against the local page after the
/// keys moved to it, with the pointer at `pointer`.
fn same(cosmoja: bool, selected: u32, pointer: Option<(u16, u16)>) {
    let mut ui = Ui::new(SourceId(0));
    let guest = mirror(cosmoja, Some(selected));
    if let Some((col, row)) = pointer {
        let blank = render(&view(&guest, &ui)).unwrap();
        let moved = Event::Mouse(Mouse { pos: Pos { col, row, pixel: None }, button: Button::None, action: PointerAction::Move, mods: 0 });
        // What the move sends (the hover to the desktop) is not this test's.
        let _ = ui.event(moved, &blank, &guest, Instant::now());
    }
    let theirs = render(&view(&guest, &ui)).unwrap();
    let bare = mirror(cosmoja, None);
    let mut menus = menus();
    for _ in 1..selected {
        assert!(menus.key("ArrowDown", "ArrowDown", 0).redraw);
    }
    let mut drawn = menus.drawn().unwrap();
    let ours = render_with_menu(&view(&bare, &ui), Some(&mut drawn)).unwrap();
    assert_eq!(drawn.panel.id, PANEL);
    assert_eq!(ours.cells, theirs.cells, "cosmoja {cosmoja}, selected {selected}");
    assert_eq!(hits(&ours), hits(&theirs));
    assert_eq!(ours.pointer, theirs.pointer);
    // The local menu's marks and areas are the guest's panel's, under the
    // local id; the rest of the screen's (the empty workspace's) are the
    // same.
    let ids = |id: u32| if id == PANEL { GUEST } else { id };
    let marks = |frame: &Frame| frame.marks.iter().map(|mark| (ids(mark.panel), mark.cells, mark.shape.clone())).collect::<Vec<_>>();
    assert_eq!(marks(&ours), marks(&theirs));
    assert!(ours.marks.iter().all(|mark| mark.panel != GUEST));
    let panels = |frame: &Frame| frame.panels.iter().map(|(id, rect)| (ids(*id), *rect)).collect::<Vec<_>>();
    assert_eq!(panels(&ours), panels(&theirs));
    assert!(ours.panels.iter().any(|(id, _)| *id == PANEL) && ours.panels.iter().all(|(id, _)| *id != GUEST));
}

#[test]
fn under_tiling_a_local_page_draws_the_guests_classic_panel() {
    same(false, 1, None);
    // Moved here: the selection decoration and Panel::selected follow.
    same(false, 3, None);
    // The pointer over a row lights it as over the guest's.
    same(false, 2, Some((14, 7)));
}

#[test]
fn under_cosmoja_a_local_page_drops_down_as_the_guests() {
    same(true, 1, None);
    same(true, 2, None);
    same(true, 3, Some((8, 3)));
}

/// Row `row` of `frame` as text.
fn line(frame: &Frame, row: u16) -> String {
    frame.row(row).unwrap().iter().map(|cell| if cell.text.is_empty() { " " } else { cell.text.as_str() }).collect()
}

/// The typed filter, `/` first, shows with the caret after it: under
/// Tiling in the classic panel's last row (the key hints' row), under
/// Cosmoja atop the drop-down. Esc takes it away and the page stays; `/`
/// alone shows too, and Esc then leaves the filter, not the page.
#[test]
fn a_typed_filter_shows_with_its_caret() {
    for cosmoja in [false, true] {
        let ui = Ui::new(SourceId(0));
        let bare = mirror(cosmoja, None);
        let mut menus = menus();
        let shown = |menus: &Menus| {
            let mut drawn = menus.drawn().expect("open");
            render_with_menu(&view(&bare, &ui), Some(&mut drawn)).unwrap()
        };
        let find = |frame: &Frame, text: &str| (0..SCREEN.rows).find_map(|row| line(frame, row).find(text).map(|at| (line(frame, row)[..at].chars().count() as u16, row)));
        assert!(menus.key("/", "Slash", 0).redraw);
        let frame = shown(&menus);
        let (col, row) = find(&frame, "/").unwrap_or_else(|| panic!("cosmoja {cosmoja}: no / in\n{}", (0..SCREEN.rows).map(|row| line(&frame, row)).collect::<Vec<_>>().join("\n")));
        assert_eq!(frame.cursor.map(|cursor| (cursor.col, cursor.row)), Some((col + 1, row)), "cosmoja {cosmoja}");
        for key in ["s", "e"] {
            assert!(menus.key(key, key, 0).redraw);
        }
        let frame = shown(&menus);
        let (col, row) = find(&frame, "/se").unwrap_or_else(|| panic!("cosmoja {cosmoja}: no /se"));
        assert_eq!(frame.cursor.map(|cursor| (cursor.col, cursor.row)), Some((col + 3, row)), "cosmoja {cosmoja}");
        assert!(menus.key("Escape", "Escape", 0).redraw);
        let frame = shown(&menus);
        assert_eq!(find(&frame, "/"), None, "cosmoja {cosmoja}");
        assert_eq!(frame.cursor, None, "cosmoja {cosmoja}");
        // `/` and Esc: the filter goes, the page stays.
        menus.key("/", "Slash", 0);
        assert!(menus.key("Escape", "Escape", 0).redraw);
        assert!(menus.drawn().is_some(), "cosmoja {cosmoja}: Esc after / closed the page");
        assert_eq!(find(&shown(&menus), "/"), None, "cosmoja {cosmoja}");
    }
}
