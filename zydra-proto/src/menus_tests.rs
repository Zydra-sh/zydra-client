// SPDX-License-Identifier: AGPL-3.0-only
use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

use super::*;
use crate::common::Rect;
use crate::scene::{HitTarget, ModelEntry, ModelKind, PanelGraphic, Tone};
use crate::view::{Invoked, MenuItem, page};

const LAUNCH: u32 = 10;
const SETTINGS: u32 = 11;
const RESTART: u32 = 12;
const MOTION: u32 = 20;
const LOOK: u32 = 21;
const AGENTS: u32 = 22;
const BACK: u32 = 23;
const LAYOUT: u32 = 30;

fn item(id: u32, act: Act, to: u32, key: &str) -> MenuItem {
    MenuItem { id, act, page: to, key: key.into() }
}

/// A page with one row per item, from row 1 at column 2 of a panel at
/// (10, 5), with the selection on `selected` and a check box on the rows of
/// `switches`.
fn menu_page(id: u32, parent: u32, back_to: u32, items: Vec<(MenuItem, &str)>, switches: &[u32]) -> MenuPage {
    let rect = |index: usize| Rect { left: 2, top: 1 + index as i32, width: 30, height: 1 };
    let targets = items.iter().enumerate().map(|(index, (item, _))| HitTarget { rect: rect(index), action: item.id }).collect();
    let selected = items[0].0.id;
    let mut graphics = Vec::new();
    for (index, (item, _)) in items.iter().enumerate() {
        if switches.contains(&item.id) {
            graphics.push(PanelGraphic { row: 1 + index as u16, col: 28, cols: 3, rows: 1, graphic: Graphic::Check { checked: false } });
        }
    }
    let detail = PanelDetail {
        panel: 0,
        graphics,
        decorations: vec![Decoration::Selection { rect: rect(0), tone: Tone::ACCENT, pressed: false }],
        ..PanelDetail::default()
    };
    let entries = items
        .iter()
        .map(|(item, label)| ModelEntry {
            action: item.id,
            label: (*label).into(),
            enabled: true,
            check: if switches.contains(&item.id) { Check::OFF } else { Check::NONE },
            submenu: item.act == Act::PAGE,
            ..ModelEntry::default()
        })
        .collect();
    let model = PanelModel { kind: ModelKind::MENU, title: format!("page {id}"), entries, ..PanelModel::default() };
    MenuPage {
        id,
        parent,
        back_to,
        panel: Panel { rect: Rect { left: 10, top: 5, width: 34, height: 2 + items.len() as u16 }, targets, ..Panel::default() },
        detail: Some(detail),
        model: Some(model),
        items: items.into_iter().map(|(item, _)| item).collect(),
        selected,
    }
}

fn tree(rev: u64) -> MenuTree {
    let main = menu_page(
        page::MAIN,
        0,
        0,
        vec![
            (item(LAUNCH, Act::INVOKE, 0, "l"), "Launch"),
            (item(SETTINGS, Act::PAGE, page::SETTINGS, "s,"), "Settings"),
            (item(RESTART, Act::INVOKE, 0, "R"), "Restart"),
        ],
        &[],
    );
    let settings = menu_page(
        page::SETTINGS,
        page::MAIN,
        SETTINGS,
        vec![
            (item(MOTION, Act::TOGGLE, 0, ""), "Reduced motion"),
            (item(LOOK, Act::PAGE, page::LOOK, ""), "Desktop look"),
            (item(AGENTS, Act::TOGGLE, 0, ""), "Let agents use the desktop"),
            (item(BACK, Act::BACK, 0, ""), "Back"),
        ],
        &[MOTION, AGENTS],
    );
    let look = menu_page(page::LOOK, page::SETTINGS, LOOK, vec![(item(LAYOUT, Act::TOGGLE, 0, ""), "Layout")], &[LAYOUT]);
    MenuTree { rev, pages: vec![main, settings, look], images: Vec::new() }
}

fn key_map() -> KeyMap {
    KeyMap {
        bindings: vec![
            Binding { command: "menu".into(), chords: vec!["alt+m".into(), "alt+shift+q".into()], opens: page::MAIN },
            Binding { command: "keys".into(), chords: vec!["alt+?".into()], opens: page::SETTINGS },
            Binding { command: "launcher".into(), chords: vec!["alt+p".into()], opens: 0 },
        ],
    }
}

fn menus() -> Menus {
    let mut menus = Menus::new();
    menus.apply(&View::KeyMap(key_map()));
    menus.apply(&View::Menus(tree(4)));
    menus
}

fn press(menus: &mut Menus, key: &str) -> Step {
    let code = match key {
        "j" | "k" | "l" | "s" | "R" => format!("Key{}", key.to_ascii_uppercase()),
        _ => String::new(),
    };
    menus.key(key, &code, 0)
}

#[test]
fn the_menu_chord_opens_the_main_page_and_esc_closes_it_without_a_word_to_the_desktop() {
    let mut menus = menus();
    assert_eq!(menus.key("p", "KeyP", mods::ALT), Step::default(), "a chord that opens no page is the desktop's");
    assert_eq!(menus.key("m", "KeyM", 0), Step::default(), "a plain key is the app's");
    // A Mac's Option+M types µ: the physical key counts.
    let step = menus.key("µ", "KeyM", mods::ALT);
    assert_eq!(step, Step { handled: true, redraw: true, ..Step::default() });
    assert_eq!(menus.open_page(), Some((page::MAIN, LAUNCH)));
    assert_eq!(press(&mut menus, "Escape"), Step { handled: true, redraw: true, ..Step::default() });
    assert!(!menus.is_open());
    assert!(menus.key("Q", "KeyQ", mods::ALT | mods::SHIFT).handled);
    assert!(menus.is_open());
    // The menu's own chord closes it again.
    assert!(menus.key("m", "KeyM", mods::ALT).handled);
    assert!(!menus.is_open());
    // A symbol compares by what it typed, Shift or not.
    assert!(menus.key("?", "Slash", mods::ALT | mods::SHIFT).handled);
    assert_eq!(menus.open_page(), Some((page::SETTINGS, MOTION)));
}

/// A navigation chord of the key map names its command (the client draws
/// its result from the layout); a layout that does not fit is dropped.
#[test]
fn chords_name_their_commands_and_the_layout_is_kept_when_it_fits() {
    use crate::view::{Layout, LayoutColumn, LayoutRow};
    let mut menus = menus();
    let mut map = key_map();
    map.bindings.push(Binding { command: "focus-left".into(), chords: vec!["alt+h".into(), "alt+left".into()], opens: 0 });
    menus.apply(&View::KeyMap(map));
    assert_eq!(menus.command("h", "KeyH", mods::ALT), Some("focus-left"));
    assert_eq!(menus.command("ArrowLeft", "ArrowLeft", mods::ALT), Some("focus-left"));
    assert_eq!(menus.command("m", "KeyM", mods::ALT), Some("menu"));
    assert_eq!(menus.command("h", "KeyH", 0), None);
    let column = |window| LayoutColumn { virtual_x: 0, width_milli: 1000, windows: vec![(window, 1000)] };
    let layout = Layout { scene: 3, rows: vec![LayoutRow { established: true, remembered_focus: Some(1), anchor_x: 0, columns: vec![column(1), column(2)] }], active_row: 0, focused: Some(2), ..Layout::default() };
    menus.apply(&View::Layout(layout.clone()));
    assert_eq!(menus.layout(), Some(&layout));
    let twice = Layout { rows: vec![LayoutRow { columns: vec![column(1), column(1)], ..layout.rows[0].clone() }], focused: Some(1), ..layout.clone() };
    menus.apply(&View::Layout(twice));
    assert_eq!(menus.layout(), None, "a window twice");
    menus.apply(&View::Layout(Layout { focused: Some(9), ..layout }));
    assert_eq!(menus.layout(), None, "focus on a window it does not hold");
}

#[test]
fn arrows_tab_and_alt_j_k_move_and_wrap() {
    let mut menus = menus();
    menus.open(page::MAIN, 0);
    assert_eq!(press(&mut menus, "ArrowDown"), Step { handled: true, redraw: true, ..Step::default() });
    assert_eq!(menus.open_page(), Some((page::MAIN, SETTINGS)));
    press(&mut menus, "Tab");
    assert_eq!(menus.open_page(), Some((page::MAIN, RESTART)));
    press(&mut menus, "ArrowDown");
    assert_eq!(menus.open_page(), Some((page::MAIN, LAUNCH)), "wraps");
    press(&mut menus, "ArrowUp");
    assert_eq!(menus.open_page(), Some((page::MAIN, RESTART)));
    menus.key("Tab", "Tab", mods::SHIFT);
    assert_eq!(menus.open_page(), Some((page::MAIN, SETTINGS)));
    menus.key("k", "KeyK", mods::ALT);
    assert_eq!(menus.open_page(), Some((page::MAIN, LAUNCH)));
    menus.key("j", "KeyJ", mods::ALT);
    assert_eq!(menus.open_page(), Some((page::MAIN, SETTINGS)));
    press(&mut menus, "End");
    assert_eq!(menus.open_page(), Some((page::MAIN, RESTART)));
    press(&mut menus, "Home");
    assert_eq!(menus.open_page(), Some((page::MAIN, LAUNCH)));
    assert_eq!(menus.key("w", "KeyW", mods::CTRL), Step { handled: true, ..Step::default() }, "every key is the menu's while it is open");
}

#[test]
fn pages_open_locally_and_back_returns_to_the_parent_on_its_item() {
    let mut menus = menus();
    menus.open(page::MAIN, 0);
    press(&mut menus, "ArrowDown");
    let step = press(&mut menus, "Enter");
    assert_eq!(step, Step { handled: true, redraw: true, ..Step::default() }, "nothing goes to the desktop");
    assert_eq!(menus.open_page(), Some((page::SETTINGS, MOTION)));
    press(&mut menus, "ArrowDown");
    press(&mut menus, "ArrowRight");
    assert_eq!(menus.open_page(), Some((page::LOOK, LAYOUT)));
    press(&mut menus, "Backspace");
    assert_eq!(menus.open_page(), Some((page::SETTINGS, LOOK)));
    press(&mut menus, "ArrowLeft");
    assert_eq!(menus.open_page(), Some((page::MAIN, SETTINGS)));
    press(&mut menus, "ArrowLeft");
    assert_eq!(menus.open_page(), Some((page::MAIN, SETTINGS)), "Left on the first page stays");
    menus.open(page::SETTINGS, BACK);
    assert_eq!(press(&mut menus, "Enter").invoke, None);
    assert_eq!(menus.open_page(), Some((page::MAIN, SETTINGS)));
    // Opened straight on a page (the top bar's app name), Esc still goes
    // to its parent, as the desktop's menu does.
    menus.open(page::LOOK, 0);
    press(&mut menus, "Escape");
    assert_eq!(menus.open_page(), Some((page::SETTINGS, LOOK)));
}

#[test]
fn an_item_that_acts_sends_one_invoke_with_the_tree_revision_and_closes() {
    let mut menus = menus();
    menus.open(page::MAIN, 0);
    let step = press(&mut menus, "Enter");
    assert_eq!(step.invoke, Some(Invoke { seq: 1, rev: 4, page: page::MAIN, item: LAUNCH }));
    assert!(step.handled && step.redraw && !menus.is_open());
    menus.open(page::MAIN, 0);
    let step = press(&mut menus, "R");
    assert_eq!(step.invoke, Some(Invoke { seq: 2, rev: 4, page: page::MAIN, item: RESTART }), "an item's key acts at once");
    menus.open(page::MAIN, 0);
    assert_eq!(press(&mut menus, "s").invoke, None);
    assert_eq!(menus.open_page(), Some((page::SETTINGS, MOTION)));
    // A click acts on the item it is on.
    menus.open(page::MAIN, 0);
    let step = menus.click(RESTART);
    assert_eq!(step.invoke.map(|invoke| invoke.item), Some(RESTART));
    assert!(!menus.is_open());
}

/// The desktop's own menu takes more than one character for an item
/// (Settings: "s" and ","), and sends them all as the item's key.
#[test]
fn every_character_of_an_items_key_acts_on_it() {
    for typed in ["s", ","] {
        let mut menus = menus();
        menus.open(page::MAIN, 0);
        assert_eq!(press(&mut menus, typed).invoke, None);
        assert_eq!(menus.open_page(), Some((page::SETTINGS, MOTION)), "typed {typed:?}");
    }
}

#[test]
fn a_switch_flips_at_once_until_the_desktop_answers_with_its_page() {
    let mut menus = menus();
    menus.open(page::SETTINGS, 0);
    let step = press(&mut menus, "Enter");
    assert_eq!(step.invoke, Some(Invoke { seq: 1, rev: 4, page: page::SETTINGS, item: MOTION }));
    assert!(menus.is_open(), "a switch keeps the menu open");
    let drawn = menus.drawn().unwrap();
    assert_eq!(drawn.model.as_ref().unwrap().entries[0].check, Check::ON);
    assert_eq!(drawn.detail.as_ref().unwrap().graphics[0].graphic, Graphic::Check { checked: true });
    assert_eq!(drawn.detail.as_ref().unwrap().graphics[1].graphic, Graphic::Check { checked: false }, "only its own row's");
    // The desktop's page replaces the guess, whatever it says.
    let mut settings = tree(5).pages[1].clone();
    settings.model.as_mut().unwrap().entries[0].check = Check::ON;
    menus.apply(&View::Invoked(Invoked { seq: 1, outcome: Outcome::STAY }));
    let step = menus.apply(&View::MenuDelta(MenuDelta { base: 4, rev: 5, pages: vec![settings], ..MenuDelta::default() }));
    assert_eq!(step, Step { redraw: true, ..Step::default() });
    let drawn = menus.drawn().unwrap();
    assert_eq!(drawn.model.as_ref().unwrap().entries[0].check, Check::ON, "not flipped twice");
    assert_eq!(menus.rev(), 5);
}

#[test]
fn the_selection_moves_onto_the_selected_items_target() {
    let mut menus = menus();
    menus.open(page::MAIN, 0);
    press(&mut menus, "ArrowDown");
    let drawn = menus.drawn().unwrap();
    assert_eq!(drawn.panel.selected, Some(SETTINGS));
    let selection = drawn.detail.as_ref().unwrap().decorations.iter().find_map(|decoration| match decoration {
        Decoration::Selection { rect, .. } => Some(*rect),
        _ => None,
    });
    assert_eq!(selection, Some(Rect { left: 2, top: 2, width: 30, height: 1 }));
    // The pointer selects what it is on, as on the desktop.
    assert_eq!(menus.item_at(12, 8), Some(RESTART));
    assert_eq!(menus.item_at(9, 8), None);
    assert!(menus.hover(RESTART));
    assert!(!menus.hover(RESTART));
    assert!(!menus.hover(999));
    assert_eq!(menus.open_page(), Some((page::MAIN, RESTART)));
}

#[test]
fn typing_filters_pages_without_keys_and_slash_filters_any_page() {
    let mut menus = menus();
    menus.open(page::SETTINGS, 0);
    for key in ["a", "g"] {
        assert_eq!(press(&mut menus, key), Step { handled: true, redraw: true, ..Step::default() });
    }
    let drawn = menus.drawn().unwrap();
    assert_eq!(drawn.filter, "ag");
    assert_eq!(drawn.selected, AGENTS);
    let labels: Vec<&str> = drawn.model.as_ref().unwrap().entries.iter().map(|entry| entry.label.as_str()).collect();
    assert_eq!(labels, ["Let agents use the desktop"]);
    press(&mut menus, "ArrowDown");
    assert_eq!(menus.open_page(), Some((page::SETTINGS, AGENTS)), "only the matches move");
    press(&mut menus, "Backspace");
    assert_eq!(menus.drawn().unwrap().filter, "a");
    press(&mut menus, "Escape");
    assert_eq!(menus.drawn().unwrap().filter, "", "Esc clears the filter first");
    assert_eq!(menus.open_page().map(|(page, _)| page), Some(page::SETTINGS));
    // On a page whose items have keys, letters act; after "/" they filter.
    menus.open(page::MAIN, 0);
    press(&mut menus, "/");
    for key in ["r", "e"] {
        press(&mut menus, key);
    }
    let drawn = menus.drawn().unwrap();
    assert_eq!((drawn.filter, drawn.selected), ("re", RESTART));
    assert_eq!(press(&mut menus, "Enter").invoke.map(|invoke| invoke.item), Some(RESTART));
    // A filter that matches nothing leaves nothing to act on.
    menus.open(page::SETTINGS, 0);
    for key in ["z", "z"] {
        press(&mut menus, key);
    }
    assert_eq!(menus.drawn().unwrap().model.unwrap().entries.len(), 0);
    assert_eq!(press(&mut menus, "Enter").invoke, None);
}

#[test]
fn the_desktop_opens_and_closes_the_menu_and_a_gap_asks_for_the_tree() {
    let mut menus = menus();
    assert!(menus.apply(&View::Open(MenuOpen { page: page::SETTINGS, selected: LOOK })).redraw);
    assert_eq!(menus.open_page(), Some((page::SETTINGS, LOOK)));
    assert!(menus.apply(&View::Invoked(Invoked { seq: 9, outcome: Outcome::CLOSE })).redraw);
    assert!(!menus.is_open());
    assert!(!menus.apply(&View::Open(MenuOpen { page: 77, selected: 0 })).redraw, "a page it does not hold");
    let step = menus.apply(&View::MenuDelta(MenuDelta { base: 3, rev: 9, ..MenuDelta::default() }));
    assert_eq!(step, Step { resync: true, ..Step::default() });
    assert_eq!(menus.rev(), 4, "a delta past a gap changes nothing");
    // A page removed under the open menu closes it.
    menus.open(page::LOOK, 0);
    let step = menus.apply(&View::MenuDelta(MenuDelta { base: 4, rev: 5, removed: vec![page::LOOK], ..MenuDelta::default() }));
    assert!(step.redraw && !menus.is_open());
    assert!(menus.page(page::LOOK).is_none());
}

#[test]
fn a_tree_past_the_caps_is_dropped_and_asked_for_again() {
    let mut menus = menus();
    menus.open(page::MAIN, 0);
    let mut over = tree(6);
    over.pages = (1..=MAX_PAGES as u32 + 1).map(|id| MenuPage { id, ..MenuPage::default() }).collect();
    assert_eq!(menus.apply(&View::Menus(over)), Step { redraw: true, resync: true, ..Step::default() });
    assert!(!menus.is_open() && menus.pages().is_empty());
    let mut zero = tree(6);
    zero.pages[0].id = 0;
    assert!(menus.apply(&View::Menus(zero)).resync, "page 0 is no page");
    let mut items = tree(6);
    items.pages[0].items = vec![MenuItem::default(); MAX_ITEMS + 1];
    assert!(menus.apply(&View::Menus(items)).resync);
    // A delta into a dropped tree asks again too.
    assert!(menus.apply(&View::MenuDelta(MenuDelta { base: 0, rev: 1, ..MenuDelta::default() })).resync);
    assert!(!menus.apply(&View::Menus(tree(7))).resync);
    assert_eq!(menus.rev(), 7);
}

/// A menu shows icons: an image past the icon side is no menu's, in a tree
/// or a delta, though a scene takes larger pictures.
#[test]
fn a_menu_image_past_the_icon_side_drops_the_tree() {
    use crate::scene::MAX_IMAGE_SIDE;
    let icon = |id: u32, side: u16| Image { id, width: side, height: side, rgba: vec![0; usize::from(side) * usize::from(side) * 4] };
    for (side, resync) in [(MAX_IMAGE_SIDE, false), (MAX_IMAGE_SIDE + 1, true)] {
        let mut menus = menus();
        assert_eq!(menus.apply(&View::Menus(MenuTree { images: vec![icon(3, side)], ..tree(6) })).resync, resync, "{side} in a tree");
        let mut menus = self::menus();
        assert_eq!(menus.apply(&View::MenuDelta(MenuDelta { base: 4, rev: 5, images: vec![icon(3, side)], ..MenuDelta::default() })).resync, resync, "{side} in a delta");
    }
}

#[test]
fn images_no_page_uses_go_with_a_delta() {
    let mut menus = menus();
    let image = |id| Image { id, width: 1, height: 1, rgba: vec![0; 4] };
    let mut main = tree(5).pages[0].clone();
    main.model.as_mut().unwrap().entries[0].image = 3;
    let step = menus.apply(&View::MenuDelta(MenuDelta { base: 4, rev: 5, pages: vec![main], images: vec![image(3), image(4)], ..MenuDelta::default() }));
    assert!(!step.resync);
    menus.open(page::MAIN, 0);
    assert_eq!(menus.drawn().unwrap().images.iter().map(|image| image.id).collect::<Vec<_>>(), [3]);
}

/// A window's menu is a dialog: its rows in the keyboard order, Cancel and
/// "Do it" outside it. "Do it" acts on the selected row; Cancel closes.
#[test]
fn a_dialogs_buttons_stay_out_of_the_keys_and_do_it_acts_on_the_selected_row() {
    const FULLSCREEN: u32 = 1;
    const CLOSE: u32 = 2;
    const CANCEL: u32 = 3;
    const DO_IT: u32 = 4;
    let window = page::window(7);
    let dialog = menu_page(
        window,
        0,
        0,
        vec![
            (item(FULLSCREEN, Act::INVOKE, 0, ""), "Fullscreen"),
            (item(CLOSE, Act::INVOKE, 0, ""), "Close"),
            (item(CANCEL, Act::CANCEL, 0, ""), "Cancel"),
            (item(DO_IT, Act::DEFAULT, 0, ""), "Do it"),
        ],
        &[],
    );
    let mut menus = menus();
    menus.apply(&View::MenuDelta(MenuDelta { base: 4, rev: 5, pages: vec![dialog], ..MenuDelta::default() }));
    assert!(menus.open(window, 0));
    press(&mut menus, "ArrowDown");
    press(&mut menus, "ArrowDown");
    assert_eq!(menus.open_page(), Some((window, FULLSCREEN)), "two rows, wrapping; no button");
    press(&mut menus, "End");
    assert_eq!(menus.open_page(), Some((window, CLOSE)));
    assert!(!menus.hover(CANCEL), "a button takes no selection");
    let step = menus.click(DO_IT);
    assert_eq!(step.invoke, Some(Invoke { seq: 1, rev: 5, page: window, item: CLOSE }));
    assert!(!menus.is_open());
    menus.open(window, 0);
    let step = menus.click(CANCEL);
    assert_eq!((step.invoke, menus.is_open()), (None, false));
}
