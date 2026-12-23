// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop's host menus run by the client ([`crate::view`],
//! `Capability::VIEW_MENUS`): what the server sent, which page is open,
//! the selected item, the filter typed, and switches flipped while their
//! invoke is on its way. The web app (through `proto-web`) and the native
//! client both drive their menus through [`Menus`], so a key does the same
//! on both, and neither sends anything until an item acts.
//!
//! Keys while a menu is open, as on the desktop's own menu: Up, Shift+Tab
//! and Alt+K move up, Down, Tab and Alt+J down (both wrap), Home and End to
//! the ends, Enter and a click act, Right opens a page, Esc, Backspace and
//! Left go back (Esc and Backspace first clear a filter), and an item's own
//! key acts on it at once. On a page whose items have no keys, typing
//! filters: only the items whose label or note holds the text stay
//! selectable, and the model leaves the rest out. `/` starts a filter on
//! any page. Every key goes nowhere else while a menu is open; a chord
//! bound to the menu closes it.
//!
//! What [`Menus::drawn`] gives is the panel to draw: the page's panel with
//! its selection on the selected item, its detail with the one
//! `Decoration::Selection` moved there and switches shown flipped, and its
//! model filtered.

use alloc::string::String;
use alloc::vec::Vec;

use crate::common::Rect;
use crate::input::mods;
use crate::mirror::{detail_fits, image_fits, model_fits, panel_fits};
use crate::scene::{Check, Decoration, EntryKind, Graphic, Image, MAX_IMAGE_SIDE, MAX_IMAGES, Panel, PanelDetail, PanelModel};
use crate::view::{
    Act, Binding, Invoke, KeyMap, Layout, MAX_BINDINGS, MAX_CHORD_TEXT, MAX_CHORDS, MAX_ITEMS, MAX_PAGES, MenuDelta, MenuOpen, MenuPage,
    MenuTree, Outcome, View,
};

/// Bytes of a typed filter.
pub const MAX_FILTER: usize = 64;

/// What a call asks of the caller.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Step {
    /// The key or click was the menu's: it goes nowhere else.
    pub handled: bool,
    /// The menu changed: draw it again, or take it away once closed.
    pub redraw: bool,
    /// Send this as `View::Invoke`.
    pub invoke: Option<Invoke>,
    /// Send `View::Resync`: the tree held is not the server's.
    pub resync: bool,
}

/// The menu as it is drawn now.
#[derive(Clone, Debug, PartialEq)]
pub struct Drawn<'a> {
    pub page: u32,
    pub selected: u32,
    /// The typed filter, empty for none.
    pub filter: &'a str,
    /// `/` was typed: the filter shows, even while it is empty.
    pub filtering: bool,
    /// The page's panel, `selected` set to the selected item.
    pub panel: Panel,
    pub detail: Option<PanelDetail>,
    pub model: Option<PanelModel>,
    /// The tree's images, which details and models name by id.
    pub images: &'a [Image],
}

#[derive(Clone, Debug, Default)]
struct Open {
    page: u32,
    selected: u32,
    filter: String,
    /// `/` was typed: letters filter even where items have keys.
    filtering: bool,
}

/// A chord of the key map, as the client's key events are compared with it.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Chord {
    mods: u8,
    key: ChordKey,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ChordKey {
    Char(char),
    Named(&'static str),
}

/// The key names a binding may use, and the web's `KeyboardEvent.key` for each.
const NAMED: [(&str, &str); 10] = [
    ("left", "ArrowLeft"),
    ("right", "ArrowRight"),
    ("up", "ArrowUp"),
    ("down", "ArrowDown"),
    ("escape", "Escape"),
    ("esc", "Escape"),
    ("enter", "Enter"),
    ("tab", "Tab"),
    ("backspace", "Backspace"),
    ("space", " "),
];

/// One connection's host menus.
#[derive(Clone, Debug, Default)]
pub struct Menus {
    /// A tree is held.
    held: bool,
    rev: u64,
    pages: Vec<MenuPage>,
    images: Vec<Image>,
    bindings: Vec<Binding>,
    chords: Vec<(Chord, u32)>,
    open: Option<Open>,
    seq: u32,
    /// Switches flipped here whose invoke the server has not answered with
    /// their page: (page, item).
    flipped: Vec<(u32, u32)>,
    /// This viewer's Tiling plane (`VIEW_LAYOUT`).
    layout: Option<Layout>,
}

impl Menus {
    pub fn new() -> Self {
        Self::default()
    }

    /// The tree's revision, 0 before one came.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn pages(&self) -> &[MenuPage] {
        &self.pages
    }

    pub fn page(&self, id: u32) -> Option<&MenuPage> {
        self.pages.iter().find(|page| page.id == id)
    }

    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// The open page and its selected item.
    pub fn open_page(&self) -> Option<(u32, u32)> {
        self.open.as_ref().map(|open| (open.page, open.selected))
    }

    /// Takes one view message from the server. Client messages are ignored.
    pub fn apply(&mut self, view: &View) -> Step {
        match view {
            View::KeyMap(map) => {
                self.set_key_map(map);
                Step::default()
            }
            View::Menus(tree) => self.set_tree(tree),
            View::MenuDelta(delta) => self.apply_delta(delta),
            View::Open(MenuOpen { page, selected }) => {
                let redraw = self.open(*page, *selected);
                Step { redraw, ..Step::default() }
            }
            View::Invoked(invoked) => {
                if invoked.outcome != Outcome::STAY && invoked.outcome != Outcome::REFUSED && self.open.is_some() {
                    self.open = None;
                    return Step { redraw: true, ..Step::default() };
                }
                Step::default()
            }
            View::Layout(layout) => {
                self.layout = layout.fits().then(|| layout.clone());
                Step::default()
            }
            View::Invoke(_) | View::Resync => Step::default(),
        }
    }

    /// The viewer's Tiling plane the desktop sent last, if it fits.
    pub fn layout(&self) -> Option<&Layout> {
        self.layout.as_ref()
    }

    /// The command whose chord a key press is (any binding of the key map,
    /// not only the menus'): its stable name ("focus-left").
    pub fn command(&self, key: &str, code: &str, modifiers: u8) -> Option<&str> {
        self.bindings
            .iter()
            .find(|binding| binding.chords.iter().filter_map(|text| Chord::parse(text)).any(|chord| chord.matches(key, code, modifiers)))
            .map(|binding| binding.command.as_str())
    }

    /// Opens page `page` with `selected` (0: the page's own). False when the
    /// tree holds no such page: the caller then asks the desktop the old way.
    pub fn open(&mut self, page: u32, selected: u32) -> bool {
        let Some(shown) = self.page(page) else { return false };
        let selected = Self::pick(shown, selected);
        self.open = Some(Open { page, selected, ..Open::default() });
        true
    }

    pub fn close(&mut self) -> bool {
        self.open.take().is_some()
    }

    /// A key press, with the web's `KeyboardEvent.key` and `.code` and the
    /// protocol's modifier bits. While a menu is closed only a chord that
    /// opens a page the tree holds is taken; while one is open every key is.
    pub fn key(&mut self, key: &str, code: &str, modifiers: u8) -> Step {
        let opens = self.chords.iter().find(|(chord, _)| chord.matches(key, code, modifiers)).map(|(_, page)| *page);
        let Some(open) = self.open.clone() else {
            return match opens {
                Some(page) if self.open(page, 0) => Step { handled: true, redraw: true, ..Step::default() },
                _ => Step::default(),
            };
        };
        let handled = Step { handled: true, ..Step::default() };
        if opens.is_some() {
            self.open = None;
            return Step { redraw: true, ..handled };
        }
        let Some(page) = self.page(open.page).cloned() else {
            self.open = None;
            return Step { redraw: true, ..handled };
        };
        let command = modifiers & (mods::ALT | mods::CTRL | mods::SUPER) != 0;
        let shift = modifiers & mods::SHIFT != 0;
        let alt_only = modifiers & !mods::SHIFT == mods::ALT;
        let letter = |want: char| code == letter_code(want) || key.eq_ignore_ascii_case(want.encode_utf8(&mut [0; 4]));
        match key {
            "ArrowUp" if !command => self.step(&page, false),
            "ArrowDown" if !command => self.step(&page, true),
            "Tab" if !command => self.step(&page, !shift),
            _ if alt_only && letter('k') => self.step(&page, false),
            _ if alt_only && letter('j') => self.step(&page, true),
            "Home" | "End" if !command => {
                let visible = self.visible(&page);
                let target = if key == "Home" { visible.first() } else { visible.last() };
                self.select(target.copied())
            }
            "Enter" if !command => self.act(open.selected),
            "ArrowRight" if !command => match page.item(open.selected) {
                Some(item) if item.act == Act::PAGE => self.act(open.selected),
                _ => handled,
            },
            "Escape" | "Backspace" if !command && (open.filtering || !open.filter.is_empty()) => {
                let open = self.open.as_mut().expect("open");
                if key == "Escape" || open.filter.is_empty() {
                    open.filter.clear();
                    open.filtering = false;
                } else {
                    open.filter.pop();
                }
                self.refilter(&page)
            }
            "Escape" | "Backspace" | "ArrowLeft" if !command => {
                if key == "ArrowLeft" && page.parent == 0 {
                    return handled;
                }
                self.back(&page)
            }
            _ if !command && key.chars().count() == 1 => {
                let typed = key.chars().next().expect("one char");
                if typed.is_control() {
                    return handled;
                }
                if !open.filtering
                    && open.filter.is_empty()
                    && let Some(item) = page.items.iter().find(|item| item.key.contains(typed))
                {
                    return self.act(item.id);
                }
                // Filtering matches the model's labels: a page without one
                // takes no filter.
                if page.model.is_none() {
                    return handled;
                }
                let keyed = page.items.iter().any(|item| !item.key.is_empty());
                let open = self.open.as_mut().expect("open");
                if typed == '/' && open.filter.is_empty() && !open.filtering {
                    open.filtering = true;
                    return Step { redraw: true, ..handled };
                }
                if (keyed && !open.filtering) || open.filter.len() + typed.len_utf8() > MAX_FILTER || (typed == ' ' && open.filter.is_empty()) {
                    return handled;
                }
                open.filter.push(typed);
                self.refilter(&page)
            }
            _ => handled,
        }
    }

    /// The pointer is on item `item` of the open page: it is selected, as
    /// on the desktop. True when that changed what is drawn.
    pub fn hover(&mut self, item: u32) -> bool {
        let Some(open) = &self.open else { return false };
        if open.selected == item {
            return false;
        }
        let Some(page) = self.page(open.page) else { return false };
        if page.item(item).is_none() || !self.visible(page).contains(&item) {
            return false;
        }
        self.open.as_mut().expect("open").selected = item;
        true
    }

    /// A click on item `item` of the open page.
    pub fn click(&mut self, item: u32) -> Step {
        let Some(open) = &self.open else { return Step::default() };
        let Some(page) = self.page(open.page) else { return Step::default() };
        let Some(button) = page.item(item).map(|clicked| clicked.act.is_button()) else {
            return Step { handled: true, ..Step::default() };
        };
        // A dialog's button leaves the selected row as it is: "Do it" acts
        // on it.
        if !button {
            self.open.as_mut().expect("open").selected = item;
        }
        let mut step = self.act(item);
        step.redraw = true;
        step
    }

    /// The item under screen cell `col`, `row` of the open page: the
    /// topmost target there. None off the page's targets.
    pub fn item_at(&self, col: i32, row: i32) -> Option<u32> {
        let open = self.open.as_ref()?;
        let page = self.page(open.page)?;
        let rect = page.panel.rect;
        let (col, row) = (col - i32::from(rect.left), row - i32::from(rect.top));
        page.panel.targets.iter().rev().find(|target| holds(&target.rect, col, row)).map(|target| target.action)
    }

    /// The open menu as it is drawn now.
    pub fn drawn(&self) -> Option<Drawn<'_>> {
        let open = self.open.as_ref()?;
        let page = self.page(open.page)?;
        let mut panel = page.panel.clone();
        panel.selected = (open.selected != 0).then_some(open.selected);
        let target = page.panel.targets.iter().find(|target| target.action == open.selected).map(|target| target.rect);
        let flipped: Vec<u32> = self.flipped.iter().filter(|(at, _)| *at == open.page).map(|(_, item)| *item).collect();
        let detail = page.detail.clone().map(|mut detail| {
            if let Some(rect) = target {
                for decoration in &mut detail.decorations {
                    if let Decoration::Selection { rect: selection, .. } = decoration {
                        *selection = rect;
                    }
                }
            }
            for item in &flipped {
                let Some(rect) = page.panel.targets.iter().find(|target| target.action == *item).map(|target| target.rect) else { continue };
                for graphic in &mut detail.graphics {
                    let inside = i32::from(graphic.row) >= i32::from(rect.top) && i32::from(graphic.row) < i32::from(rect.top) + i32::from(rect.height);
                    if let Graphic::Check { checked } = &mut graphic.graphic
                        && inside
                    {
                        *checked = !*checked;
                    }
                }
            }
            detail
        });
        let visible = self.visible(page);
        let model = page.model.clone().map(|mut model| {
            for entry in &mut model.entries {
                if flipped.contains(&entry.action) {
                    entry.check = match entry.check {
                        Check::ON => Check::OFF,
                        Check::OFF => Check::ON,
                        other => other,
                    };
                }
            }
            if !open.filter.is_empty() {
                model.entries.retain(|entry| entry.kind == EntryKind::ITEM && visible.contains(&entry.action));
            }
            model
        });
        Some(Drawn { page: open.page, selected: open.selected, filter: &open.filter, filtering: open.filtering, panel, detail, model, images: &self.images })
    }

    fn set_key_map(&mut self, map: &KeyMap) {
        let fits = map.bindings.len() <= MAX_BINDINGS
            && map.bindings.iter().all(|binding| {
                binding.command.len() <= MAX_CHORD_TEXT
                    && binding.chords.len() <= MAX_CHORDS
                    && binding.chords.iter().all(|chord| chord.len() <= MAX_CHORD_TEXT)
            });
        if !fits {
            return;
        }
        self.bindings = map.bindings.clone();
        self.chords = map
            .bindings
            .iter()
            .filter(|binding| binding.opens != 0)
            .flat_map(|binding| binding.chords.iter().filter_map(|text| Chord::parse(text)).map(|chord| (chord, binding.opens)))
            .collect();
    }

    fn set_tree(&mut self, tree: &MenuTree) -> Step {
        let fits = tree.pages.len() <= MAX_PAGES
            && tree.images.len() <= MAX_IMAGES
            && tree.pages.iter().all(page_fits)
            && tree.images.iter().all(icon_fits);
        if !fits {
            self.drop_tree();
            return Step { redraw: true, resync: true, ..Step::default() };
        }
        self.held = true;
        self.rev = tree.rev;
        self.pages = tree.pages.clone();
        self.images = tree.images.clone();
        self.flipped.clear();
        Step { redraw: self.settle(), ..Step::default() }
    }

    fn apply_delta(&mut self, delta: &MenuDelta) -> Step {
        if !self.held || delta.base != self.rev {
            return Step { resync: true, ..Step::default() };
        }
        let fits = delta.pages.len() <= MAX_PAGES
            && delta.images.len() <= MAX_IMAGES
            && delta.pages.iter().all(page_fits)
            && delta.images.iter().all(icon_fits);
        if !fits {
            self.drop_tree();
            return Step { redraw: true, resync: true, ..Step::default() };
        }
        let open = self.open.as_ref().map(|open| open.page);
        let mut redraw = false;
        for id in &delta.removed {
            self.pages.retain(|page| page.id != *id);
            self.flipped.retain(|(page, _)| page != id);
            redraw |= open == Some(*id);
        }
        for page in &delta.pages {
            self.flipped.retain(|(at, _)| *at != page.id);
            redraw |= open == Some(page.id);
            match self.pages.iter_mut().find(|held| held.id == page.id) {
                Some(held) => *held = page.clone(),
                None => self.pages.push(page.clone()),
            }
        }
        for image in &delta.images {
            match self.images.iter_mut().find(|held| held.id == image.id) {
                Some(held) => *held = image.clone(),
                None => self.images.push(image.clone()),
            }
        }
        let used = self.used_images();
        self.images.retain(|image| used.contains(&image.id));
        if self.pages.len() > MAX_PAGES || self.images.len() > MAX_IMAGES {
            self.drop_tree();
            return Step { redraw: true, resync: true, ..Step::default() };
        }
        self.rev = delta.rev;
        redraw |= self.settle();
        Step { redraw, ..Step::default() }
    }

    fn drop_tree(&mut self) {
        self.held = false;
        self.rev = 0;
        self.pages.clear();
        self.images.clear();
        self.flipped.clear();
        self.open = None;
    }

    /// After a change of the tree: an open page that went closes the menu,
    /// a selected item that went gives way to the page's own, and a filter
    /// keeps its selection among what matches. True when the open menu
    /// changed.
    fn settle(&mut self) -> bool {
        let Some(open) = &self.open else { return false };
        let Some(page) = self.page(open.page).cloned() else {
            self.open = None;
            return true;
        };
        if page.item(open.selected).is_none() {
            let selected = Self::pick(&page, 0);
            self.open.as_mut().expect("open").selected = selected;
        }
        self.refilter(&page);
        true
    }

    fn used_images(&self) -> Vec<u32> {
        let mut used = Vec::new();
        for page in &self.pages {
            for graphic in page.detail.iter().flat_map(|detail| &detail.graphics) {
                if let Graphic::Image { image, .. } = graphic.graphic {
                    used.push(image);
                }
            }
            used.extend(page.model.iter().flat_map(|model| &model.entries).map(|entry| entry.image).filter(|image| *image != 0));
        }
        used
    }

    /// `selected` when the page has it, else the page's own, else its first
    /// row that is not a dialog's button.
    fn pick(page: &MenuPage, selected: u32) -> u32 {
        [selected, page.selected]
            .into_iter()
            .find(|id| *id != 0 && page.item(*id).is_some())
            .or_else(|| page.items.iter().find(|item| !item.act.is_button()).map(|item| item.id))
            .unwrap_or(0)
    }

    /// The items the keys move through: all of the page's but a dialog's
    /// buttons, or those that match the filter.
    fn visible(&self, page: &MenuPage) -> Vec<u32> {
        let filter = self.open.as_ref().map_or("", |open| open.filter.as_str());
        let keyed = page.items.iter().filter(|item| !item.act.is_button());
        if filter.is_empty() {
            return keyed.map(|item| item.id).collect();
        }
        let needle = filter.to_lowercase();
        let Some(model) = &page.model else { return Vec::new() };
        keyed
            .filter(|item| {
                model.entries.iter().any(|entry| {
                    entry.kind == EntryKind::ITEM
                        && entry.action == item.id
                        && (entry.label.to_lowercase().contains(&needle) || entry.note.to_lowercase().contains(&needle))
                })
            })
            .map(|item| item.id)
            .collect()
    }

    fn step(&mut self, page: &MenuPage, forward: bool) -> Step {
        let visible = self.visible(page);
        if visible.is_empty() {
            return Step { handled: true, ..Step::default() };
        }
        let selected = self.open.as_ref().map_or(0, |open| open.selected);
        let next = match visible.iter().position(|id| *id == selected) {
            Some(at) if forward => visible[(at + 1) % visible.len()],
            Some(at) => visible[(at + visible.len() - 1) % visible.len()],
            None if forward => visible[0],
            None => visible[visible.len() - 1],
        };
        self.select(Some(next))
    }

    fn select(&mut self, item: Option<u32>) -> Step {
        let handled = Step { handled: true, ..Step::default() };
        let (Some(item), Some(open)) = (item, self.open.as_mut()) else { return handled };
        if open.selected == item {
            return handled;
        }
        open.selected = item;
        Step { redraw: true, ..handled }
    }

    /// After the filter changed: the selection stays when it still
    /// matches, else goes to the first item that does.
    fn refilter(&mut self, page: &MenuPage) -> Step {
        let visible = self.visible(page);
        let open = self.open.as_mut().expect("open");
        if !visible.contains(&open.selected)
            && let Some(first) = visible.first()
        {
            open.selected = *first;
        }
        Step { handled: true, redraw: true, ..Step::default() }
    }

    fn back(&mut self, page: &MenuPage) -> Step {
        let handled = Step { handled: true, redraw: true, ..Step::default() };
        if page.parent == 0 || !self.open(page.parent, page.back_to) {
            self.open = None;
        }
        handled
    }

    /// Item `item` of the open page acts.
    fn act(&mut self, item: u32) -> Step {
        let handled = Step { handled: true, ..Step::default() };
        let Some(open) = &self.open else { return handled };
        let Some(page) = self.page(open.page).cloned() else { return handled };
        let Some(entry) = page.item(item).cloned() else { return handled };
        if !entry.act.is_button() && !self.visible(&page).contains(&item) {
            return handled;
        }
        let selected = open.selected;
        match entry.act {
            // "Do it": the selected row acts, as Enter makes it.
            Act::DEFAULT => match page.item(selected) {
                Some(chosen) if !chosen.act.is_button() => self.act(selected),
                _ => handled,
            },
            Act::CANCEL => {
                self.open = None;
                Step { redraw: true, ..handled }
            }
            Act::PAGE => {
                if !self.open(entry.page, 0) {
                    return handled;
                }
                Step { redraw: true, ..handled }
            }
            Act::BACK => self.back(&page),
            Act::INVOKE | Act::HANDOFF => {
                let invoke = self.invoke(page.id, item);
                self.open = None;
                Step { redraw: true, invoke: Some(invoke), ..handled }
            }
            Act::STAY => Step { invoke: Some(self.invoke(page.id, item)), ..handled },
            Act::TOGGLE => {
                let invoke = self.invoke(page.id, item);
                match self.flipped.iter().position(|flip| *flip == (page.id, item)) {
                    Some(at) => {
                        self.flipped.remove(at);
                    }
                    None => self.flipped.push((page.id, item)),
                }
                Step { redraw: true, invoke: Some(invoke), ..handled }
            }
            _ => handled,
        }
    }

    fn invoke(&mut self, page: u32, item: u32) -> Invoke {
        self.seq = self.seq.wrapping_add(1);
        Invoke { seq: self.seq, rev: self.rev, page, item }
    }
}

/// A menu shows icons only, never a chat's pictures.
fn icon_fits(image: &Image) -> bool {
    image.width <= MAX_IMAGE_SIDE && image.height <= MAX_IMAGE_SIDE && image_fits(image)
}

fn page_fits(page: &MenuPage) -> bool {
    page.id != 0
        && page.items.len() <= MAX_ITEMS
        && page.items.iter().all(|item| item.key.len() <= 4)
        && panel_fits(&page.panel)
        && page.detail.as_ref().is_none_or(detail_fits)
        && page.model.as_ref().is_none_or(model_fits)
}

fn holds(rect: &Rect, col: i32, row: i32) -> bool {
    let (left, top) = (i32::from(rect.left), i32::from(rect.top));
    col >= left && col < left + i32::from(rect.width) && row >= top && row < top + i32::from(rect.height)
}

/// The web's `KeyboardEvent.code` of a letter key ("KeyJ"), empty for
/// anything else.
fn letter_code(letter: char) -> &'static str {
    const CODES: [&str; 26] = [
        "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM", "KeyN", "KeyO",
        "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
    ];
    match letter.to_ascii_lowercase() {
        lower @ 'a'..='z' => CODES[usize::from(lower as u8 - b'a')],
        _ => "",
    }
}

impl Chord {
    /// Reads a binding's chord text (`view::Binding::chords`).
    fn parse(text: &str) -> Option<Self> {
        let (modifiers, key) = match text.strip_suffix("++") {
            Some(rest) => (rest, "+"),
            None if text == "+" => ("", "+"),
            None => text.rsplit_once('+').unwrap_or(("", text)),
        };
        let mut bits = 0;
        for name in modifiers.split('+').filter(|name| !name.is_empty()) {
            bits |= match name {
                "alt" => mods::ALT,
                "ctrl" => mods::CTRL,
                "super" => mods::SUPER,
                "shift" => mods::SHIFT,
                _ => return None,
            };
        }
        let mut chars = key.chars();
        let first = chars.next()?;
        let key = if chars.next().is_none() {
            ChordKey::Char(first.to_ascii_lowercase())
        } else {
            ChordKey::Named(NAMED.iter().find(|(name, _)| *name == key)?.1)
        };
        Some(Self { mods: bits, key })
    }

    /// Whether a key press is this chord. Letters and digits compare by
    /// their physical key where the event names one (a Mac's Option+M types
    /// µ) and with Shift; other characters by what the key typed, whatever
    /// Shift did to make it.
    fn matches(&self, key: &str, code: &str, modifiers: u8) -> bool {
        let modifiers = modifiers & mods::ALL;
        match self.key {
            ChordKey::Named(name) => key == name && modifiers == self.mods,
            ChordKey::Char(want) if want.is_ascii_alphanumeric() => {
                let physical = code
                    .strip_prefix("Key")
                    .or_else(|| code.strip_prefix("Digit"))
                    .filter(|rest| rest.len() == 1)
                    .and_then(|rest| rest.chars().next())
                    .map(|c| c.to_ascii_lowercase());
                let typed = || {
                    let mut chars = key.chars();
                    chars.next().filter(|_| chars.next().is_none()).map(|c| c.to_ascii_lowercase())
                };
                physical.or_else(typed) == Some(want) && modifiers == self.mods
            }
            ChordKey::Char(want) => {
                let mut chars = key.chars();
                chars.next() == Some(want) && chars.next().is_none() && modifiers & !mods::SHIFT == self.mods & !mods::SHIFT
            }
        }
    }
}

#[cfg(test)]
#[path = "menus_tests.rs"]
mod tests;
