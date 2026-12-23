// SPDX-License-Identifier: AGPL-3.0-only
//! The local menu on Alt+Shift+Z, the client's local escape chord.
//! In `ssh zydra.sh` the chord is the front door's (the workspace
//! dialog); in the client it opens this menu: Detach, Reconnect, Classic
//! session, Sources and All sources (the mixed view, `render::mixed`) when
//! the client keeps more than one desktop (`crate::sources`), the `--plain` switch, Copy diagnostics and, in the plain view,
//! the numbered window list, for accessibility. On the local desktop
//! ([`set_desk`]) it has no Reconnect and no Classic session; on another
//! machine's local desktop (`zydra ssh`) it has Reconnect (ssh again) but
//! no Classic session.
//! While it is open it takes every key and click; closed, everything but
//! the chord goes to the desktop.
//!
//! Keys: the item's letter or digit picks it, Up, Down and Tab move,
//! Enter picks, Esc, Ctrl+C or the chord again closes. The pointer: a
//! hovered item is selected, a click picks it, a click outside closes.
//! Window titles are the server's and reach the frame as [`CellText`].

use zydra_proto::input::{Button, Key, KeyAction, PointerAction, mods};
use zydra_proto::mirror::Mirror;
use zydra_proto::Rect;

use crate::cli::Desk;
use crate::frame::{CellText, Frame, ImageStore};
use crate::side::{self, Card, Hint, Look, Placed, Side, Tone};
use crate::term::input::Event;

/// What a pick asks the app to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuAction {
    /// Quit here; the desktop keeps running.
    Detach,
    Reconnect,
    /// A terminal session, as `ssh zydra.sh` opens it.
    Classic,
    /// The plain view on (`true`) or off.
    Plain(bool),
    /// Focus this window (the plain view's list).
    Focus(u32),
    /// Open the sources' picker (`crate::sources`).
    Sources,
    /// Every source in one view (`render::mixed`) on (`true`) or off.
    Mixed(bool),
}

/// What the menu shows when it opens.
pub struct MenuContext {
    pub plain: bool,
    /// The scene's windows, front first, with their titles; listed in the
    /// plain view.
    pub windows: Vec<(u32, CellText)>,
    /// A newer zydra was released (`crate::update::nudge`): the line shown
    /// under the items until another note replaces it.
    pub update: Option<CellText>,
}

thread_local! {
    /// The desktop the UI thread shows: the local desktop's menu (`zydra`)
    /// leaves out Reconnect and Classic session, `zydra ssh`'s Classic
    /// session.
    static DESK: std::cell::Cell<Desk> = const { std::cell::Cell::new(Desk::Cloud) };
    /// The sources the client keeps; see [`set_sources`].
    static SOURCES: std::cell::Cell<usize> = const { std::cell::Cell::new(1) };
    /// The mixed view is on; see [`set_mixed`].
    static MIXED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Called on the UI thread, which opens the menu.
pub fn set_desk(desk: Desk) {
    DESK.set(desk);
}

/// How many sources the client keeps (`crate::sources`): with more than
/// one the menu has Sources, which opens their picker.
pub fn set_sources(count: usize) {
    SOURCES.set(count);
}

/// Whether the mixed view (`render::mixed`) is on: the menu's "All
/// sources" says so and turns it the other way.
pub fn set_mixed(on: bool) {
    MIXED.set(on);
}

/// The windows the plain view lists, front first, at most nine.
pub fn windows(mirror: &Mirror) -> Vec<(u32, CellText)> {
    let Some(scene) = mirror.scene() else { return Vec::new() };
    scene
        .windows
        .iter()
        .rev()
        .take(9)
        .map(|window| {
            let title = if window.title.trim().is_empty() { &window.app } else { &window.title };
            (window.handle, CellText::new(title))
        })
        .collect()
}

/// Alt+Shift+Z, the chord that opens and closes the menu.
pub fn is_menu_key(key: &Key) -> bool {
    key.action != KeyAction::Release
        && key.mods & (mods::CTRL | mods::ALT | mods::SHIFT | mods::SUPER) == mods::ALT | mods::SHIFT
        && (key.code == "KeyZ" || key.key.eq_ignore_ascii_case("z"))
}

/// What one input did to the menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// The menu is closed; the input is not the menu's.
    Closed,
    /// Taken by the menu, nothing to do.
    Taken,
    Action(MenuAction),
    /// Copy diagnostics: the menu stays open and shows [`Menu::note`].
    CopyDiagnostics,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Pick {
    Action(MenuAction),
    CopyDiagnostics,
}

struct Item {
    key: char,
    label: CellText,
    /// Muted, after the label.
    note: &'static str,
    pick: Pick,
}

struct Open {
    items: Vec<Item>,
    selected: usize,
    note: Option<CellText>,
    /// Where the last draw put the card and its items; clicks are read
    /// against them.
    placed: Option<Placed>,
}

#[derive(Default)]
pub struct Menu {
    open: Option<Open>,
}

const VERSION: &str = concat!("client ", env!("CARGO_PKG_VERSION"));

impl Menu {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn open(&mut self, context: MenuContext) {
        let desk = DESK.get();
        let item = |key, label: &str, note, pick| Item { key, label: CellText::new(label), note, pick };
        let mut items = vec![item('d', "Detach", "the desktop keeps running", Pick::Action(MenuAction::Detach))];
        if desk != Desk::Local {
            items.push(item('r', "Reconnect", "", Pick::Action(MenuAction::Reconnect)));
        }
        if desk == Desk::Cloud {
            items.push(item('c', "Classic session", "as ssh zydra.sh", Pick::Action(MenuAction::Classic)));
        }
        if SOURCES.get() > 1 {
            items.push(item('s', "Sources", "alt \u{21E7} d shows the next", Pick::Action(MenuAction::Sources)));
            let mixed = MIXED.get();
            items.push(item('a', "All sources", if mixed { "on: one view" } else { "off" }, Pick::Action(MenuAction::Mixed(!mixed))));
        }
        items.extend([
            item('p', "Plain view", if context.plain { "on" } else { "off" }, Pick::Action(MenuAction::Plain(!context.plain))),
            item('y', "Copy diagnostics", "", Pick::CopyDiagnostics),
        ]);
        if context.plain {
            for ((window, title), key) in context.windows.into_iter().zip('1'..='9') {
                items.push(Item { key, label: title, note: "", pick: Pick::Action(MenuAction::Focus(window)) });
            }
        }
        self.open = Some(Open { items, selected: 0, note: context.update, placed: None });
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    /// A line under the items until the menu closes.
    pub fn note(&mut self, note: CellText) {
        if let Some(open) = &mut self.open {
            open.note = Some(note);
        }
    }

    /// Takes `event` while the menu is open.
    pub fn input(&mut self, event: &Event) -> Outcome {
        let Some(open) = &mut self.open else { return Outcome::Closed };
        let pick = match event {
            Event::Key(key) if key.action == KeyAction::Release => None,
            Event::Key(key) if is_menu_key(key) || key.key == "Escape" || is_ctrl_c(key) => {
                self.open = None;
                return Outcome::Taken;
            }
            Event::Key(key) => match key.key.as_str() {
                "ArrowUp" => {
                    open.selected = (open.selected + open.items.len() - 1) % open.items.len();
                    None
                }
                "ArrowDown" | "Tab" => {
                    let step = if key.key == "Tab" && key.mods & mods::SHIFT != 0 { open.items.len() - 1 } else { 1 };
                    open.selected = (open.selected + step) % open.items.len();
                    None
                }
                "Home" => {
                    open.selected = 0;
                    None
                }
                "End" => {
                    open.selected = open.items.len() - 1;
                    None
                }
                "Enter" => Some(open.selected),
                _ if key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == 0 => {
                    let mut chars = key.key.chars();
                    match (chars.next(), chars.next()) {
                        (Some(char), None) => open.items.iter().position(|item| item.key == char.to_ascii_lowercase()),
                        _ => None,
                    }
                }
                _ => None,
            },
            Event::Mouse(mouse) => {
                let placed = open.placed.as_ref();
                let item = placed.and_then(|placed| placed.items.iter().position(|rect| contains(*rect, mouse.pos.col, mouse.pos.row)));
                let inside = placed.is_some_and(|placed| contains(placed.card, mouse.pos.col, mouse.pos.row));
                match (mouse.action, mouse.button) {
                    (PointerAction::Press, Button::Left) if item.is_some() => item,
                    (PointerAction::Press, _) if !inside => {
                        self.open = None;
                        return Outcome::Taken;
                    }
                    (PointerAction::Move, _) => {
                        if let Some(item) = item {
                            open.selected = item;
                        }
                        None
                    }
                    _ => None,
                }
            }
            Event::Text { .. } | Event::Wheel(_) | Event::Focus(_) => None,
        };
        let Some(index) = pick else { return Outcome::Taken };
        open.selected = index;
        match open.items[index].pick {
            Pick::CopyDiagnostics => Outcome::CopyDiagnostics,
            Pick::Action(action) => {
                self.open = None;
                Outcome::Action(action)
            }
        }
    }

    /// Draws the open menu as the client's own card (`crate::side`),
    /// centred over the desktop, which it dims; the cursor hides.
    pub fn draw(&mut self, frame: &mut Frame, side: &mut Side, look: &Look, images: &mut ImageStore) {
        let Some(open) = &mut self.open else { return };
        side.frozen(frame, look, images);
        let card = Card {
            title: "Zydra".into(),
            aside: VERSION.into(),
            lines: open.note.iter().map(|note| (note.as_str().to_owned(), Tone::Body)).collect(),
            items: open
                .items
                .iter()
                .enumerate()
                .map(|(index, item)| side::Item { key: item.key, label: item.label.as_str().to_owned(), note: item.note.to_owned(), selected: index == open.selected })
                .collect(),
            hints: vec![Hint::new(&["\u{21B5}"], "pick"), Hint::new(&["\u{2191}", "\u{2193}"], "move"), Hint::new(&["esc"], "close")],
            ..Card::default()
        };
        open.placed = side.card(frame, look, &card, images);
    }
}

fn is_ctrl_c(key: &Key) -> bool {
    key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == mods::CTRL && (key.code == "KeyC" || key.key.eq_ignore_ascii_case("c"))
}

fn contains(area: Rect, col: u16, row: u16) -> bool {
    let (col, row) = (i32::from(col), i32::from(row));
    (area.left..area.left + i32::from(area.width)).contains(&col) && (area.top..area.top + i32::from(area.height)).contains(&row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zydra_proto::Screen;

    use crate::frame::{Cell, CursorPlace, DEFAULT_BG, ImageKey, ImageSource, Placement, SourceId, z};
    use crate::term::input::{Mouse, Pos};

    fn key(name: &str, code: &str, mods: u8) -> Event {
        Event::Key(Key { key: name.into(), code: code.into(), mods, text: String::new(), action: KeyAction::Press })
    }

    fn click(col: u16, row: u16, action: PointerAction, button: Button) -> Event {
        Event::Mouse(Mouse { pos: Pos { col, row, pixel: None }, button, action, mods: 0 })
    }

    fn screen() -> Screen {
        Screen { cols: 80, rows: 24, ..Screen::default() }
    }

    /// The menu as the text tier draws it.
    fn draw(menu: &mut Menu, frame: &mut Frame) {
        let mut images = ImageStore::default();
        menu.draw(frame, &mut Side::default(), &Look::new(None, false), &mut images);
    }

    fn text(frame: &Frame) -> String {
        (0..frame.screen.rows)
            .map(|row| frame.row(row).unwrap().iter().map(|cell| if cell.text.is_empty() { " " } else { cell.text.as_str() }).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn opened(plain: bool) -> Menu {
        let mut menu = Menu::default();
        let windows = vec![(7, CellText::new("one\u{1b}]2;evil\u{7}")), (3, CellText::new("two"))];
        menu.open(MenuContext { plain, windows, update: None });
        menu
    }

    #[test]
    fn the_chord_toggles_and_letters_pick() {
        let chord = key("Z", "KeyZ", mods::ALT | mods::SHIFT);
        let Event::Key(chord_key) = &chord else { unreachable!() };
        assert!(is_menu_key(chord_key));
        let mut menu = Menu::default();
        assert_eq!(menu.input(&key("d", "KeyD", 0)), Outcome::Closed);
        menu = opened(false);
        assert_eq!(menu.input(&chord), Outcome::Taken);
        assert!(!menu.is_open());
        for (letter, outcome) in [
            ("d", Outcome::Action(MenuAction::Detach)),
            ("R", Outcome::Action(MenuAction::Reconnect)),
            ("c", Outcome::Action(MenuAction::Classic)),
            ("p", Outcome::Action(MenuAction::Plain(true))),
        ] {
            let mut menu = opened(false);
            assert_eq!(menu.input(&key(letter, "", 0)), outcome, "{letter}");
            assert!(!menu.is_open());
        }
        let mut menu = opened(false);
        assert_eq!(menu.input(&key("y", "KeyY", 0)), Outcome::CopyDiagnostics);
        assert!(menu.is_open(), "copying keeps the menu open");
        // Window digits only in the plain view; other keys are taken.
        assert_eq!(menu.input(&key("1", "Digit1", 0)), Outcome::Taken);
        assert_eq!(menu.input(&key("d", "KeyD", mods::CTRL)), Outcome::Taken);
        assert_eq!(menu.input(&key("c", "KeyC", mods::CTRL)), Outcome::Taken);
        assert!(!menu.is_open(), "Ctrl+C closes");
        let mut menu = opened(true);
        assert_eq!(menu.input(&key("2", "Digit2", 0)), Outcome::Action(MenuAction::Focus(3)));
        let mut menu = opened(true);
        assert_eq!(menu.input(&key("p", "KeyP", 0)), Outcome::Action(MenuAction::Plain(false)));
    }

    #[test]
    fn the_local_desktop_has_no_reconnect_or_classic_session() {
        set_desk(Desk::Local);
        let mut menu = opened(false);
        let labels: Vec<&str> = menu.open.as_ref().unwrap().items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["Detach", "Plain view", "Copy diagnostics"]);
        assert_eq!(menu.input(&key("r", "KeyR", 0)), Outcome::Taken);
        assert_eq!(menu.input(&key("c", "KeyC", 0)), Outcome::Taken);
        assert_eq!(menu.input(&key("d", "KeyD", 0)), Outcome::Action(MenuAction::Detach));
        // Through `zydra ssh`, Reconnect runs ssh again.
        set_desk(Desk::Own);
        let mut menu = opened(false);
        let labels: Vec<&str> = menu.open.as_ref().unwrap().items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["Detach", "Reconnect", "Plain view", "Copy diagnostics"]);
        assert_eq!(menu.input(&key("r", "KeyR", 0)), Outcome::Action(MenuAction::Reconnect));
        set_desk(Desk::Cloud);
    }

    #[test]
    fn arrows_move_and_enter_picks() {
        let mut menu = opened(false);
        assert_eq!(menu.input(&key("ArrowUp", "ArrowUp", 0)), Outcome::Taken);
        assert_eq!(menu.input(&key("Enter", "Enter", 0)), Outcome::CopyDiagnostics);
        assert_eq!(menu.input(&key("ArrowDown", "ArrowDown", 0)), Outcome::Taken);
        assert_eq!(menu.input(&key("Tab", "Tab", 0)), Outcome::Taken);
        assert_eq!(menu.input(&key("Enter", "Enter", 0)), Outcome::Action(MenuAction::Reconnect));
        let mut menu = opened(false);
        assert_eq!(menu.input(&key("Escape", "Escape", 0)), Outcome::Taken);
        assert!(!menu.is_open());
    }

    #[test]
    fn it_draws_centred_with_titles_as_text_and_takes_clicks() {
        let mut menu = opened(true);
        let mut frame = Frame::new(screen(), &Cell::default());
        frame.cursor = Some(CursorPlace { col: 40, row: 12, ..CursorPlace::default() });
        menu.note(CellText::new("Copied."));
        draw(&mut menu, &mut frame);
        let drawn = text(&frame);
        assert!(drawn.contains("Zydra") && drawn.contains(concat!("client ", env!("CARGO_PKG_VERSION"))), "{drawn}");
        assert!(drawn.contains("Detach \u{B7} the desktop keeps running"), "{drawn}");
        assert!(drawn.contains("[d]") && drawn.contains("one]2;evil") && drawn.contains("[1]"), "{drawn}");
        assert!(drawn.contains("two"), "{drawn}");
        assert!(drawn.contains("Copied."), "{drawn}");
        assert!(drawn.contains("[\u{21B5}] pick"), "{drawn}");
        assert_eq!(frame.cursor, None, "the cursor does not blink inside the menu");
        assert!(frame.cells.iter().all(|cell| !cell.text.as_str().chars().any(char::is_control)));

        // The second item's row: hover selects, a click picks.
        let second = menu.open.as_ref().unwrap().placed.as_ref().unwrap().items[1];
        let (col, row) = ((second.left + 3) as u16, second.top as u16);
        assert_eq!(menu.input(&click(col, row, PointerAction::Move, Button::None)), Outcome::Taken);
        assert_eq!(menu.open.as_ref().unwrap().selected, 1);
        assert_eq!(menu.input(&click(col, row, PointerAction::Press, Button::Left)), Outcome::Action(MenuAction::Reconnect));
        // A click outside closes; one on the border does nothing.
        let mut menu = opened(false);
        draw(&mut menu, &mut Frame::new(screen(), &Cell::default()));
        let area = menu.open.as_ref().unwrap().placed.as_ref().unwrap().card;
        assert_eq!(menu.input(&click(area.left as u16, area.top as u16, PointerAction::Press, Button::Left)), Outcome::Taken);
        assert!(menu.is_open());
        assert_eq!(menu.input(&click(0, 0, PointerAction::Press, Button::Left)), Outcome::Taken);
        assert!(!menu.is_open());
    }

    #[test]
    fn its_cells_hide_the_pictures_under_the_cells() {
        let placement = Placement { key: ImageKey(1), cells: Rect { left: 0, top: 0, width: 80, height: 24 }, z: z::PICTURE, source: ImageSource::Tile { source: SourceId(0), window: 1, commit: 1 }, rounded: None };
        let mut frame = Frame::new(screen(), &Cell { attrs: DEFAULT_BG, ..Cell::default() });
        frame.images = vec![placement];
        let mut menu = opened(false);
        draw(&mut menu, &mut frame);
        let area = menu.open.as_ref().unwrap().placed.as_ref().unwrap().card;
        assert_eq!(frame.images, [placement], "the picture stays placed");
        for row in 0..24 {
            for col in 0..80 {
                let inside = contains(area, col, row);
                assert_eq!(frame.cell(i32::from(col), i32::from(row)).unwrap().shows_under(), !inside, "cell {col},{row}");
            }
        }
    }

    #[test]
    fn a_tiny_screen_draws_what_fits() {
        let mut menu = opened(true);
        for (cols, rows) in [(1, 1), (5, 3), (20, 4), (300, 2)] {
            let mut frame = Frame::new(Screen { cols, rows, ..Screen::default() }, &Cell::default());
            draw(&mut menu, &mut frame);
            assert_eq!(frame.cells.len(), usize::from(cols) * usize::from(rows));
        }
    }
}
