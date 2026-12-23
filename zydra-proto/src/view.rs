// SPDX-License-Identifier: AGPL-3.0-only
//! Family 6: views the client keeps and runs itself (spec "Local
//! rendering", section 6). Version 1 carries the desktop's host menus: the
//! Zydra menu's pages and the windows' menus, each as the panel the desktop
//! would draw for this viewer, its detail and its items, so the client
//! opens, moves through, filters and closes them without a round trip.
//!
//! Only to a client granted [`crate::Capability::VIEW_MENUS`]. The server
//! sends the host's key bindings ([`View::KeyMap`]) and every menu page
//! ([`View::Menus`]) at the start and again when they change
//! ([`View::MenuDelta`]: whole pages, inserted or replaced by id). Pages
//! whose content changes (the windows and workspaces, the timeline's rows,
//! a switch's state) change by delta while the menu is closed, so opening
//! one shows what is there now.
//!
//! The client sends nothing while the person moves through a menu. An item
//! that does something goes back as [`View::Invoke`], naming the tree
//! revision the client drew, the page and the item. The server runs it
//! through the same code a click on the desktop's own menu runs, after it
//! checked the item against the trees it sent: a revision it never sent,
//! or a page or item it holds no more or never held, is refused
//! ([`Outcome::REFUSED`]) and the client gets the whole tree again. The
//! server remains the authority for what an item does: it answers every
//! invoke with [`View::Invoked`] (the menu closes or stays) and sends the
//! changed pages after.
//!
//! A page drawn as cells keeps the panel's coordinates: `panel.rect` is
//! where the desktop would put it on this viewer's screen. Each hit target's
//! `action` and each model entry's `action` is an item id of the page. The
//! detail's one `Decoration::Selection` marks the item selected when the
//! page opens; the client moves it onto the selected item's target.
//!
//! Clients without the capability, and `ssh zydra.sh`, keep the desktop's
//! own menus, which it opens, moves and draws as before.
//!
//! A client granted [`crate::Capability::VIEW_LAYOUT`] as well gets this
//! viewer's Tiling plane ([`View::Layout`]) at the start and whenever it
//! changes: rows, columns, stacks, widths, focus and the camera the desktop
//! settled on. With the key bindings it runs a navigation chord (focus,
//! workspace, move) on its own copy of the plane at once, draws the
//! result, and still sends the key: the desktop stays the authority, and
//! its next scene replaces the guess (the same places change nothing on
//! the screen).

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::scene::{Image, Panel, PanelDetail, PanelModel};

pub const FAMILY: u8 = 6;
pub const VERSION: u8 = 1;

/// Pages one tree holds: the Zydra menu's and one per window.
pub const MAX_PAGES: usize = 128;
/// Items one page holds.
pub const MAX_ITEMS: usize = 256;
/// Key bindings, and chords per binding.
pub const MAX_BINDINGS: usize = 64;
pub const MAX_CHORDS: usize = 8;
/// Bytes of a binding's command name and of one chord's text.
pub const MAX_CHORD_TEXT: usize = 32;
/// Rows, columns and windows one [`Layout`] holds.
pub const MAX_LAYOUT_ROWS: usize = 64;
pub const MAX_LAYOUT_COLUMNS: usize = 1024;
pub const MAX_LAYOUT_WINDOWS: usize = 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum View {
    /// Server: the host's key bindings, replacing those held.
    KeyMap(KeyMap),
    /// Server: every page, replacing everything held.
    Menus(MenuTree),
    /// Server: pages changed since revision `base`.
    MenuDelta(MenuDelta),
    /// Server: open the menu at a page. Something other than the client's
    /// own key or click asked for it (a status bar click, a key the client
    /// forwarded, the Workspaces page's "This window…").
    Open(MenuOpen),
    /// Server: what became of an [`Invoke`].
    Invoked(Invoked),
    /// Client: an item acts.
    Invoke(Invoke),
    /// Client: send the whole tree and key map again. The client asks when
    /// a delta's `base` is not the revision it holds.
    Resync,
    /// Server: this viewer's Tiling plane, replacing the one held (only to
    /// a client granted `VIEW_LAYOUT`).
    Layout(Layout),
}

/// A viewer's Tiling plane as the desktop holds it for that viewer: the
/// guest's `WorkspaceRow`s with window handles for app ids. Under Cosmoja
/// the desktop sends none (the client predicts nothing there).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    /// The scene revision it goes with: a guess is made only on a scene of
    /// this revision or later that holds the same windows.
    pub scene: u64,
    pub rows: Vec<LayoutRow>,
    pub active_row: u32,
    /// The focused window; None when the plane holds none.
    pub focused: Option<u32>,
    /// The window over the whole desktop area (Alt+F), if any.
    pub fullscreen: Option<u32>,
    /// Where the desktop's camera settles, in thousandths of a cell: the
    /// plane's cell at the screen's top-left corner.
    pub camera_x_milli: i64,
    pub camera_y_milli: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LayoutRow {
    pub established: bool,
    pub remembered_focus: Option<u32>,
    pub anchor_x: i64,
    pub columns: Vec<LayoutColumn>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LayoutColumn {
    pub virtual_x: i64,
    /// In thousandths of the viewport's width.
    pub width_milli: u16,
    /// Top to bottom: each window's handle and its share of the column's
    /// height in thousandths.
    pub windows: Vec<(u32, u16)>,
}

impl Layout {
    /// Within the limits, every window once, the active row there.
    pub fn fits(&self) -> bool {
        let windows: Vec<u32> = self.rows.iter().flat_map(|row| row.columns.iter().flat_map(|column| column.windows.iter().map(|(window, _)| *window))).collect();
        let columns: usize = self.rows.iter().map(|row| row.columns.len()).sum();
        let mut unique = windows.clone();
        unique.sort_unstable();
        unique.dedup();
        self.rows.len() <= MAX_LAYOUT_ROWS
            && columns <= MAX_LAYOUT_COLUMNS
            && windows.len() <= MAX_LAYOUT_WINDOWS
            && unique.len() == windows.len()
            && (self.active_row as usize) < self.rows.len().max(1)
            && self.focused.is_none_or(|focused| windows.contains(&focused))
    }
}

impl View {
    /// Whether a client sends it.
    pub fn from_client(&self) -> bool {
        matches!(self, Self::Invoke(_) | Self::Resync)
    }
}

/// Page ids the client opens without asking: the menu key and the top bar
/// open [`page::MAIN`], the top bar's app name [`page::WORKSPACES`] (when
/// the tree has it), its update item [`page::UPDATES`], a window's title
/// bar menu [`page::window`]. A page the tree does not hold is opened the
/// old way: the client sends the key or the click.
pub mod page {
    pub const MAIN: u32 = 1;
    pub const SETTINGS: u32 = 2;
    pub const LOOK: u32 = 3;
    pub const UPDATES: u32 = 4;
    pub const WORKSPACES: u32 = 5;
    pub const PERMISSIONS: u32 = 6;
    /// The classic two-column main page, with the code for a phone: what
    /// the drop-down's "Continue on your phone" opens.
    pub const PHONE: u32 = 7;
    /// A window's menu is this bit with the window's scene handle.
    pub const WINDOW: u32 = 1 << 31;

    /// Window `handle`'s menu.
    pub const fn window(handle: u32) -> u32 {
        WINDOW | handle
    }

    /// The window a menu page belongs to.
    pub const fn window_of(page: u32) -> Option<u32> {
        if page & WINDOW != 0 { Some(page & !WINDOW) } else { None }
    }
}

/// The host's key bindings (the desktop's key list, with the account's own
/// changes). A binding whose `opens` is a page the tree holds opens that
/// page in the client, which then sends nothing; any other host chord goes
/// to the desktop as a key, as before.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct KeyMap {
    pub bindings: Vec<Binding>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    /// The command's stable name, as the account's settings save it
    /// ("menu", "launcher", "focus-left").
    pub command: String,
    /// Its chords as the key list writes them: modifiers in the order
    /// `ctrl+`, `alt+`, `super+`, `shift+`, then the key: a character
    /// (lower case, or the shifted symbol: "alt+?" and never
    /// "alt+shift+/"), or a name (`left`, `right`, `up`, `down`, `tab`,
    /// `esc`, `space`, `enter`, `backspace`).
    pub chords: Vec<String>,
    /// The page it opens in the client; 0 for none.
    pub opens: u32,
}

/// Every page.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MenuTree {
    /// Counts up from 1 per change of any page; an [`Invoke`] names it.
    pub rev: u64,
    pub pages: Vec<MenuPage>,
    /// The images the pages' details and models show (an avatar), by id,
    /// replacing those held. Their ids are the tree's own, apart from the
    /// scene's.
    pub images: Vec<Image>,
}

/// Pages that changed since `base`, in place of a whole tree.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MenuDelta {
    pub base: u64,
    pub rev: u64,
    /// Inserted, or replacing the page with the same id.
    pub pages: Vec<MenuPage>,
    pub removed: Vec<u32>,
    /// Inserted or replaced by id; the images no page uses any more go.
    pub images: Vec<Image>,
}

/// One page of a menu.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MenuPage {
    pub id: u32,
    /// Where Esc, Backspace and its Back item go: a page id, or 0 to close.
    pub parent: u32,
    /// The parent's item selected on the way back to it.
    pub back_to: u32,
    /// The panel as the desktop draws it for this viewer, at the place it
    /// would open. Its `id` is 0: the client gives it the id it draws local
    /// panels under. Targets' actions are item ids.
    pub panel: Panel,
    /// What it paints besides its rows, for a client granted `RICH_SCENE`;
    /// its `panel` is 0.
    pub detail: Option<PanelDetail>,
    /// Its items, as `PANEL_MODEL` sends them; entries' actions are item
    /// ids, 0 for separators and headings. Its `panel` is 0.
    pub model: Option<PanelModel>,
    /// What each item does, in keyboard order: the arrows and Tab move
    /// through these.
    pub items: Vec<MenuItem>,
    /// The item selected when the page opens; 0 for none.
    pub selected: u32,
}

/// One item of a page: an item id is unique within its page.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MenuItem {
    pub id: u32,
    pub act: Act,
    /// The page [`Act::PAGE`] opens.
    pub page: u32,
    /// The characters that act on it at once, as on the desktop's own
    /// menu ("l" Launch, "R" Restart, "s," Settings: either one); empty
    /// for none. While any item of a page has one, typing on that page
    /// acts instead of filtering (but after `/`).
    pub key: String,
}

/// What an item does. Unknown values read as `NONE`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Act(pub u8);

impl Act {
    /// Nothing: a muted row, a field.
    pub const NONE: Self = Self(0);
    /// Sends `Invoke` and closes the menu.
    pub const INVOKE: Self = Self(1);
    /// Sends `Invoke` and keeps the menu open: the page changes by delta.
    pub const STAY: Self = Self(2);
    /// A switch: sends `Invoke`, keeps the menu open and shows the switch
    /// flipped until the server's delta confirms or reverts it.
    pub const TOGGLE: Self = Self(3);
    /// Opens page `page` in the client.
    pub const PAGE: Self = Self(4);
    /// Goes to the page's parent in the client.
    pub const BACK: Self = Self(5);
    /// Sends `Invoke` and closes the menu: the desktop opens its own menu
    /// for what comes next (a text field, the GitHub flow, a page with a
    /// code), which the client draws and answers as before.
    pub const HANDOFF: Self = Self(6);
    /// A dialog's default button ("Do it"): acts on the page's selected
    /// item, as Enter does. Not in the keyboard order: the arrows and Tab
    /// move through the other items only.
    pub const DEFAULT: Self = Self(7);
    /// A dialog's Cancel button: closes the page as Esc does. Not in the
    /// keyboard order either.
    pub const CANCEL: Self = Self(8);

    /// A dialog's button, outside the keyboard order.
    pub fn is_button(self) -> bool {
        self == Self::DEFAULT || self == Self::CANCEL
    }
}

/// The server asks the client to open its menu.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MenuOpen {
    pub page: u32,
    /// The item to select; 0 for the page's own.
    pub selected: u32,
}

/// An item acted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Invoke {
    /// Counts up per invoke on the connection; [`Invoked`] names it.
    pub seq: u32,
    /// The tree revision the client drew.
    pub rev: u64,
    pub page: u32,
    pub item: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Invoked {
    pub seq: u32,
    pub outcome: Outcome,
}

/// Unknown values read as `CLOSE`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Outcome(pub u8);

impl Outcome {
    /// It ran and the menu closes.
    pub const CLOSE: Self = Self(0);
    /// It ran and the menu stays open; changed pages follow.
    pub const STAY: Self = Self(1);
    /// Stale or unknown: nothing ran. The whole tree follows.
    pub const REFUSED: Self = Self(2);
}

impl MenuPage {
    pub fn item(&self, id: u32) -> Option<&MenuItem> {
        self.items.iter().find(|item| item.id == id)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use crate::scene::{Check, Decoration, HitTarget, ModelEntry, Tone};
    use crate::{ClientError, Frame, FrameReader, Message, ServerError, ValidationError};

    fn every_view() -> Vec<View> {
        let page = MenuPage {
            id: page::window(7),
            parent: 0,
            back_to: 0,
            panel: Panel { targets: vec![HitTarget { action: 3, ..HitTarget::default() }], ..Panel::default() },
            detail: Some(PanelDetail { decorations: vec![Decoration::Selection { rect: Default::default(), tone: Tone::ACCENT, pressed: false }], ..PanelDetail::default() }),
            model: Some(PanelModel { entries: vec![ModelEntry { action: 3, label: "Close".into(), check: Check::NONE, ..ModelEntry::default() }], ..PanelModel::default() }),
            items: vec![MenuItem { id: 3, act: Act::INVOKE, page: 0, key: "c".into() }],
            selected: 3,
        };
        vec![
            View::KeyMap(KeyMap { bindings: vec![Binding { command: "menu".into(), chords: vec!["alt+m".into()], opens: page::MAIN }] }),
            View::Menus(MenuTree { rev: 1, pages: vec![page.clone()], images: vec![Image { id: 1, width: 1, height: 1, rgba: vec![1, 2, 3, 4] }] }),
            View::MenuDelta(MenuDelta { base: 1, rev: 2, pages: vec![page], removed: vec![page::LOOK], images: Vec::new() }),
            View::Open(MenuOpen { page: page::WORKSPACES, selected: 0 }),
            View::Invoked(Invoked { seq: 4, outcome: Outcome::REFUSED }),
            View::Invoke(Invoke { seq: 4, rev: 2, page: page::MAIN, item: 9 }),
            View::Resync,
        ]
    }

    fn frame_of(view: &View) -> Vec<u8> {
        Message::View(view.clone()).to_frame().unwrap()
    }

    fn read(bytes: &[u8]) -> Frame<'_> {
        let mut input = bytes;
        let mut reader = FrameReader::new();
        let frame = reader.read(&mut input).unwrap().unwrap();
        Frame { family: frame.family, version: frame.version, body: &bytes[bytes.len() - frame.body.len()..] }
    }

    #[test]
    fn every_view_message_round_trips_in_family_six() {
        for view in every_view() {
            let bytes = frame_of(&view);
            let frame = read(&bytes);
            assert_eq!((frame.family, frame.version), (FAMILY, VERSION));
            assert_eq!(Message::decode(&frame).unwrap(), Some(Message::View(view.clone())), "{view:?}");
        }
    }

    #[test]
    fn each_side_refuses_the_others_view_messages() {
        for view in every_view() {
            let bytes = frame_of(&view);
            let frame = read(&bytes);
            if view.from_client() {
                assert_eq!(Message::decode_from_client(&frame).unwrap(), Some(Message::View(view.clone())));
                assert_eq!(Message::decode_from_server(&frame), Err(ServerError::NotFromServer), "{view:?}");
            } else {
                assert_eq!(Message::decode_from_client(&frame), Err(ClientError::Invalid(ValidationError::NotFromClient)), "{view:?}");
                assert_eq!(Message::decode_from_server(&frame).unwrap(), Some(Message::View(view.clone())));
            }
        }
    }

    #[test]
    fn window_pages_carry_their_handle() {
        assert_eq!(page::window_of(page::window(42)), Some(42));
        assert_eq!(page::window_of(page::MAIN), None);
    }
}
