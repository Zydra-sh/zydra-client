// SPDX-License-Identifier: AGPL-3.0-only
//! The mixed view (ZPKM phase 5b, `DESIGN-5b.md`, "The client"): the
//! windows of every source in one layout the client places itself.
//!
//! Each source that granted `WINDOW_PROVIDER` sends its windows without
//! places (`Mirror::provider`). [`Mixed`] keeps them in one
//! `zydra_layout::panes` tree keyed by [`WindowKey`] (source and handle),
//! places it under a one-row bar, and draws each pane with the window's own
//! mirror and the source's own [`Ui`]: borders, tab chips and the bar's
//! chips come from the source the bytes arrived on, never from a title
//! (spec 8.4). After each placement each source is told the content size
//! of each window it shows (`Provide`) and which ones left the screen
//! (`Hide`).
//!
//! A source without the grant (an older desktop) still sends its scene: it
//! takes one pane, [`WHOLE`], laid out by the source at that pane's size
//! (`Command::Viewer`) and drawn as its own frame there.
//!
//! The client keeps its pane chords ([`chord`]); every other key goes to the
//! focused window as `WindowInput`. Pointer input goes to the window under
//! it in that window's own cells and pixels; a press on a pane's edge drags
//! it, on a tab chip shows that tab.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use zydra_layout::LAYOUT_SCALE;
use zydra_layout::panes::{Axis, Direction, PaneId, Panes, Placement, Style};
use zydra_proto::input::{Key, KeyAction, Pointer, PointerAction, PointerPos, Scroll, mods};
use zydra_proto::mirror::Mirror;
use zydra_proto::provider::{CardCells, Provide, ProvidedWindow, Provider, ProviderSnapshot, WindowEvent, WindowInput, WindowSize, window_flags};
use zydra_proto::scene::{Content, PanelModel};
use zydra_proto::{Rect, Screen};

use super::{BACKGROUND, Colors, FOREGROUND, Ui, View, fit, outline, panes, render_with_menu, text, width};
use crate::paint::PaneChrome;
use zydra_desktop_paint::palette::Colors as DeskColors;
use zydra_desktop_paint::canvas::{TagChip, tag_chips_layout};
use zydra_desktop_paint::chrome::{chrome_geometry, chrome_tag_line};
use crate::frame::{Cell, CursorPlace, DEFAULT_BG, Frame, Hit, HitMap, ImageKey, ImageSource, Placement as Picture, Rgb, SourceId, WindowKey, z};
use crate::term::input::{Event, Mouse, Wheel};

/// The window that stands for an older source's whole desktop.
pub const WHOLE: u32 = u32::MAX;
/// One step of an edge drag, in thousandths of the split.
const DRAG_STEP: i16 = 10;
/// A chord's resize, in thousandths.
const RESIZE_STEP: i16 = 50;
/// While an edge is dragged, sizes go to the sources at most this often
/// (a Wayland app acks each configure before its next frame).
const DRAG_SIZES: Duration = Duration::from_millis(100);
/// A painted pane's shown tab's chip and the others'.
const SHOWN_TAB: Rgb = Rgb { r: 0x34, g: 0x34, b: 0x34 };
const OTHER_TAB: Rgb = Rgb { r: 0x1c, g: 0x1c, b: 0x1c };
/// A painted pane's corners: Tiling's rounded ones, or Boxy's square
/// edges (`zydra_proto::scene::corner_bits`).
const ROUNDED: u8 = 0b1111;
const BOXY_EDGES: u8 = 0b1111_0000;
/// A card's least and greatest width, in cells.
const CARD_COLS: (u16, u16) = (30, 80);
/// The bar's panel id, apart from any desktop's (`Hit::Panel`).
pub const BAR_PANEL: u32 = u32::MAX - 1;
/// The client's menu chord (`local::menu::is_menu_key`) and the source's
/// launcher (Alt+P, sent to the focused window), as the bar shows them.
const MENU_KEYS: [&str; 3] = ["alt", "\u{21E7}", "z"];
const APPS_KEYS: [&str; 2] = ["alt", "p"];
/// The widest a tab chip gets, in cells.
const TAB_COLS: u16 = 24;
/// Cell pixels assumed when the terminal reports none.
const CELL: (u32, u32) = (8, 16);

/// One source as the mixed view sees it while drawing.
pub struct Part<'a> {
    pub source: SourceId,
    /// The name the user gave it (`config.toml`), never one it sends.
    pub name: &'a str,
    /// Its kind's fixed colour (`sources::Kind::color`).
    pub color: Rgb,
    pub mirror: &'a Mirror,
    pub ui: &'a Ui,
    /// Its connection is past the Welcome.
    pub live: bool,
}

impl Part<'_> {
    fn provider(&self) -> Option<&ProviderSnapshot> {
        self.mirror.provider().filter(|_| self.live)
    }
}

/// What the app sends on the mixed view's behalf.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// A provider message to the source.
    Provider(SourceId, Provider),
    /// An older source's viewer size: its pane's content.
    Viewer(SourceId, Screen),
    /// Input for an older source's desktop, in its pane's cells: the app
    /// runs it through that source's [`Ui`] against [`Mixed::whole`].
    Whole(SourceId, Event),
    /// A card's button.
    Card { source: SourceId, window: Option<u32>, panel: u32, action: u32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Drag {
    pane: PaneId,
    edge: Edge,
}

/// A pane chord of the mixed view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Chord {
    Focus(Direction),
    /// The focused window to the neighbouring pane.
    Move(Direction),
    Recent,
    Tab(i8),
    /// The focused tab out into a pane of its own.
    Split(Direction),
    Grow(Axis, i16),
}

/// The mixed view's chords: Alt+h/j/k/l and the arrows focus, with Shift
/// they move the window to the neighbour pane; Alt+Tab (Alt+`) the window
/// before; Alt+[ and Alt+] the tabs; Alt+v and Alt+b split the tab out
/// right and down; Alt+= and Alt+- resize across, with Shift up and down.
pub fn chord(key: &Key) -> Option<Chord> {
    let held = key.mods & (mods::CTRL | mods::ALT | mods::SHIFT | mods::SUPER);
    let shift = match held {
        mods::ALT => false,
        _ if held == mods::ALT | mods::SHIFT => true,
        _ => return None,
    };
    let name = match key.code.as_str() {
        "" => key.key.to_lowercase(),
        code => code.strip_prefix("Key").map_or_else(|| code.to_owned(), str::to_lowercase),
    };
    let direction = match name.as_str() {
        "h" | "ArrowLeft" | "arrowleft" => Some(Direction::Left),
        "l" | "ArrowRight" | "arrowright" => Some(Direction::Right),
        "k" | "ArrowUp" | "arrowup" => Some(Direction::Up),
        "j" | "ArrowDown" | "arrowdown" => Some(Direction::Down),
        _ => None,
    };
    if let Some(direction) = direction {
        return Some(if shift { Chord::Move(direction) } else { Chord::Focus(direction) });
    }
    let grow = |delta| Chord::Grow(if shift { Axis::Vertical } else { Axis::Horizontal }, delta);
    match (name.as_str(), shift) {
        ("Equal" | "=" | "+", _) => Some(grow(RESIZE_STEP)),
        ("Minus" | "-" | "_", _) => Some(grow(-RESIZE_STEP)),
        ("Tab" | "tab" | "Backquote" | "`", false) => Some(Chord::Recent),
        ("BracketLeft" | "[", false) => Some(Chord::Tab(-1)),
        ("BracketRight" | "]", false) => Some(Chord::Tab(1)),
        ("v", false) => Some(Chord::Split(Direction::Right)),
        ("b", false) => Some(Chord::Split(Direction::Down)),
        _ => None,
    }
}

/// The mixed view's own state between frames.
pub struct Mixed {
    panes: Panes<WindowKey, ()>,
    placement: Placement<WindowKey>,
    screen: Screen,
    /// Sources whose first windows were placed: later ones are new and
    /// take the focus; a source's first ones leave it where it is.
    seen: HashSet<SourceId>,
    /// The size each shown window was last provided at.
    provided: HashMap<WindowKey, WindowSize>,
    /// The focus each provider source was last told.
    focus_sent: HashMap<SourceId, Option<u32>>,
    /// The viewer size each older source was last told.
    viewers: HashMap<SourceId, Screen>,
    /// Each older source's pane content and its frame as drawn there.
    whole: HashMap<SourceId, (Rect, Frame)>,
    /// A press went to this window: its moves and release follow it.
    captured: Option<(WindowKey, Rect)>,
    drag: Option<Drag>,
    /// When the last sizes went, while a drag runs.
    sized_at: Option<Instant>,
    /// Tab chips and card buttons as drawn.
    tabs: Vec<(Rect, WindowKey)>,
    /// In the Kitty tier, each pane's chrome for the painter
    /// (`Painter::paint_panes`), as the last draw laid it out.
    chromes: Vec<PaneChrome>,
    buttons: Vec<(Rect, Out)>,
}

impl Default for Mixed {
    fn default() -> Self {
        Self::new(Style::TILING)
    }
}

impl Mixed {
    pub fn new(style: Style) -> Self {
        Self {
            panes: Panes::new(style),
            placement: Placement::default(),
            screen: Screen::default(),
            seen: HashSet::new(),
            provided: HashMap::new(),
            focus_sent: HashMap::new(),
            viewers: HashMap::new(),
            whole: HashMap::new(),
            captured: None,
            drag: None,
            sized_at: None,
            tabs: Vec::new(),
            chromes: Vec::new(),
            buttons: Vec::new(),
        }
    }

    /// The focused pane's shown window.
    pub fn focused(&self) -> Option<WindowKey> {
        self.panes.focused_window()
    }

    /// Alt+Shift+D: the most recent window of the next source in the
    /// layout.
    pub fn next_source(&mut self) -> bool {
        let mut sources: Vec<SourceId> = self.panes.history.iter().map(|key| key.source).collect();
        sources.sort_unstable();
        sources.dedup();
        let current = self.panes.focused_window().map(|key| key.source);
        let Some(next) = sources.iter().copied().find(|source| Some(*source) > current).or_else(|| sources.first().copied()) else { return false };
        let Some(window) = self.panes.history.iter().copied().find(|key| key.source == next) else { return false };
        let changed = self.panes.focus_window(window);
        if changed {
            self.place();
        }
        changed
    }

    /// Whether a clipboard copy from `source` reaches the clipboard: only
    /// the focused window's source may copy (spec 8.4), so a source the
    /// user is not working in cannot fill it.
    pub fn copies_from(&self, source: SourceId) -> bool {
        self.panes.focused_window().is_some_and(|key| key.source == source)
    }

    /// Each pane's painted chrome as the last draw laid it out (Kitty).
    pub fn chromes(&self) -> &[PaneChrome] {
        &self.chromes
    }

    /// Every window in the layout, most recently focused first.
    pub fn windows(&self) -> &[WindowKey] {
        &self.panes.history
    }

    /// Source `source` connects again: what it was told is told again.
    /// Its windows keep their panes until its new scene says otherwise.
    pub fn forget(&mut self, source: SourceId) {
        self.provided.retain(|key, _| key.source != source);
        self.focus_sent.remove(&source);
        self.viewers.remove(&source);
        self.whole.remove(&source);
    }

    /// The viewer sizes go again (the terminal was resized, and every
    /// source was told its whole size).
    pub fn forget_viewers(&mut self) {
        self.viewers.clear();
    }

    /// An older source's pane content and frame as drawn, for its input.
    pub fn whole(&self, source: SourceId) -> Option<&(Rect, Frame)> {
        self.whole.get(&source)
    }

    /// Puts every live source's windows in the layout and takes out those
    /// that closed. A source that is not live keeps its panes.
    pub fn sync(&mut self, parts: &[Part], screen: Screen) {
        self.screen = screen;
        let mut wanted = Vec::new();
        for part in parts.iter().filter(|part| part.live) {
            match part.mirror.provider() {
                Some(provider) => wanted.extend(provider.windows.iter().filter(|window| in_tree(window)).map(|window| WindowKey { source: part.source, window: window.handle })),
                None if part.mirror.scene().is_some() => wanted.push(WindowKey { source: part.source, window: WHOLE }),
                None => {}
            }
        }
        let gone: Vec<WindowKey> = self
            .panes
            .history
            .iter()
            .copied()
            .filter(|key| !wanted.contains(key) && parts.iter().find(|part| part.source == key.source).is_none_or(|part| part.live))
            .collect();
        for key in gone {
            self.panes.remove(key);
        }
        self.place();
        for key in wanted {
            if self.panes.contains(key) {
                continue;
            }
            let before = self.panes.focused_window();
            let toward = self.split_toward();
            if !self.panes.split(key, toward) {
                self.panes.add_tab(key);
            }
            if !self.seen.contains(&key.source)
                && let Some(before) = before
            {
                self.panes.focus_window(before);
            }
            self.place();
        }
        for part in parts.iter().filter(|part| part.live && (part.mirror.provider().is_some() || part.mirror.scene().is_some())) {
            self.seen.insert(part.source);
        }
    }

    /// A new window splits the focused pane along its longer side.
    fn split_toward(&self) -> Direction {
        let (cell_width, cell_height) = cell(self.screen);
        match self.placement.panes.iter().find(|placed| placed.focused) {
            Some(placed) if u32::from(placed.rect.width) * cell_width < u32::from(placed.rect.height) * cell_height => Direction::Down,
            _ => Direction::Right,
        }
    }

    fn place(&mut self) {
        let screen = self.screen;
        let area = zydra_layout::Rect::new(0, 0, screen.cols, screen.rows.saturating_sub(1));
        self.panes.place(area, cell(screen), &mut self.placement);
    }

    /// What each source is to be told after this placement: the size of
    /// each window it shows (`Provide`), the ones it stopped showing
    /// (`Hide`), an older source's viewer, and the focus. While an edge is
    /// dragged the sizes go at most every [`DRAG_SIZES`].
    pub fn sends(&mut self, parts: &[Part], now: Instant) -> Vec<Out> {
        let mut out = self.focus(parts);
        if self.drag.is_some() && self.sized_at.is_some_and(|at| now.duration_since(at) < DRAG_SIZES) {
            return out;
        }
        self.sized_at = Some(now);
        let (cell_width, cell_height) = cell(self.screen);
        let size = |cols: u16, rows: u16| WindowSize {
            cols: cols.clamp(1, 1024),
            rows: rows.clamp(1, 512),
            width_px: (u32::from(cols) * cell_width).min(32767),
            height_px: (u32::from(rows) * cell_height).min(32767),
        };
        let mut shown = HashSet::new();
        let mut provide = |provided: &mut HashMap<WindowKey, WindowSize>, out: &mut Vec<Out>, key: WindowKey, size: WindowSize| {
            shown.insert(key);
            if provided.insert(key, size) != Some(size) {
                out.push(Out::Provider(key.source, Provider::Provide(Provide { window: key.window, size })));
            }
        };
        for placed in &self.placement.panes {
            let key = placed.shown;
            let content = content_rect(placed.rect, self.panes.style.border);
            if content.width == 0 || content.height == 0 {
                continue;
            }
            if key.window == WHOLE {
                let viewer = Screen { cols: content.width, rows: content.height, ..self.screen };
                if self.viewers.insert(key.source, viewer) != Some(viewer) {
                    out.push(Out::Viewer(key.source, viewer));
                }
                continue;
            }
            let Some(provider) = parts.iter().find(|part| part.source == key.source).and_then(Part::provider) else { continue };
            provide(&mut self.provided, &mut out, key, size(content.width, content.height));
            // Its dialogs float over it at their own size, within it.
            for dialog in provider.windows.iter().filter(|window| window.parent == Some(key.window) && window.flags & window_flags::OVERLAY == 0) {
                let dialog_size = size(dialog.size.cols.min(content.width), dialog.size.rows.min(content.height));
                provide(&mut self.provided, &mut out, WindowKey { source: key.source, window: dialog.handle }, dialog_size);
            }
        }
        let left: Vec<WindowKey> = self.provided.keys().filter(|key| !shown.contains(key)).copied().collect();
        for key in left {
            self.provided.remove(&key);
            let open = parts.iter().find(|part| part.source == key.source).and_then(Part::provider).is_some_and(|provider| provider.window(key.window).is_some());
            if open {
                out.push(Out::Provider(key.source, Provider::Hide { window: key.window }));
            }
        }
        out
    }

    /// Each provider source told the window that has the keyboard: its
    /// own when the focused window is one of its, else none.
    fn focus(&mut self, parts: &[Part]) -> Vec<Out> {
        let focused = self.panes.focused_window().filter(|key| key.window != WHOLE);
        let mut out = Vec::new();
        for part in parts.iter().filter(|part| part.provider().is_some()) {
            let window = focused.filter(|key| key.source == part.source).map(|key| key.window);
            if self.focus_sent.insert(part.source, window) != Some(window) {
                out.push(Out::Provider(part.source, Provider::Focus { window }));
            }
        }
        out
    }

    /// A key: a pane chord acts here, anything else goes to the focused
    /// window.
    pub fn key(&mut self, key: &Key, parts: &[Part]) -> Vec<Out> {
        if let Some(chord) = chord(key) {
            if key.action != KeyAction::Release {
                self.act(chord);
            }
            return Vec::new();
        }
        self.to_focused(parts, WindowEvent::Key(key.clone()), Event::Key(key.clone()))
    }

    /// Typed or pasted text, to the focused window.
    pub fn text(&mut self, text: &str, paste: bool, parts: &[Part]) -> Vec<Out> {
        self.to_focused(parts, WindowEvent::Text { text: text.to_owned(), paste }, Event::Text { text: text.to_owned(), paste })
    }

    fn to_focused(&self, parts: &[Part], event: WindowEvent, whole: Event) -> Vec<Out> {
        let Some(key) = self.panes.focused_window() else { return Vec::new() };
        if key.window == WHOLE {
            return vec![Out::Whole(key.source, whole)];
        }
        let Some(part) = parts.iter().find(|part| part.source == key.source && part.provider().is_some()) else { return Vec::new() };
        vec![Out::Provider(key.source, Provider::Input(input(part, key.window, event)))]
    }

    pub fn act(&mut self, chord: Chord) -> bool {
        let changed = match chord {
            Chord::Focus(toward) => self.panes.focus_toward(toward, &self.placement),
            Chord::Move(toward) => {
                let Some(window) = self.panes.focused_window() else { return false };
                let mut probe = self.panes.clone();
                match probe.focus_toward(toward, &self.placement).then_some(probe.focused).flatten() {
                    Some(to) => self.panes.move_tab(window, to),
                    None => self.split_out(window, toward),
                }
            }
            Chord::Recent => self.panes.alt_tab(),
            Chord::Tab(step) => self.panes.cycle_tab(step),
            Chord::Split(toward) => match self.panes.focused_window() {
                Some(window) => self.split_out(window, toward),
                None => false,
            },
            Chord::Grow(axis, delta) => match self.panes.focused {
                Some(pane) => self.panes.resize(pane, axis, delta),
                None => false,
            },
        };
        if changed {
            self.place();
        }
        changed
    }

    /// `window` out of its tabs into a pane of its own toward `toward`.
    fn split_out(&mut self, window: WindowKey, toward: Direction) -> bool {
        let tabs = self.panes.pane_of(window).and_then(|pane| self.panes.pane(pane)).map_or(0, |pane| pane.tabs.len());
        if tabs < 2 {
            return false;
        }
        self.panes.remove(window);
        self.panes.split(window, toward)
    }

    /// A press, move or release; `hits` is the last frame's.
    pub fn mouse(&mut self, mouse: &Mouse, hits: &HitMap, parts: &[Part]) -> Vec<Out> {
        let (col, row) = (mouse.pos.col, mouse.pos.row);
        if let Some(drag) = self.drag {
            match mouse.action {
                PointerAction::Release => {
                    self.drag = None;
                    self.sized_at = None;
                }
                _ => self.drag_to(drag, col, row),
            }
            return Vec::new();
        }
        if let Some((key, rect)) = self.captured {
            if mouse.action == PointerAction::Release {
                self.captured = None;
            }
            return self.pointer(key, rect, mouse, parts);
        }
        if mouse.action == PointerAction::Press {
            if let Some((_, out)) = self.buttons.iter().find(|(rect, _)| contains(*rect, col, row)) {
                return vec![out.clone()];
            }
            if let Some(&(_, key)) = self.tabs.iter().find(|(rect, _)| contains(*rect, col, row)) {
                if self.panes.focus_window(key) {
                    self.place();
                }
                return Vec::new();
            }
            if let Some(drag) = self.edge_at(col, row) {
                self.drag = Some(drag);
                return Vec::new();
            }
        }
        let Some((rect, key)) = window_at(hits, col, row) else { return Vec::new() };
        if mouse.action == PointerAction::Press {
            if let Some(tree) = self.tree_window(key, parts)
                && self.panes.focus_window(tree)
            {
                self.place();
            }
            self.captured = Some((key, rect));
        }
        self.pointer(key, rect, mouse, parts)
    }

    /// A wheel notch, to the window under the pointer.
    pub fn wheel(&mut self, wheel: &Wheel, hits: &HitMap, parts: &[Part]) -> Vec<Out> {
        let Some((rect, key)) = window_at(hits, wheel.pos.col, wheel.pos.row) else { return Vec::new() };
        let pos = self.relative(rect, wheel.pos);
        if key.window == WHOLE {
            return vec![Out::Whole(key.source, Event::Wheel(Wheel { pos: whole_pos(rect, wheel.pos, self.screen), ..*wheel }))];
        }
        let Some(part) = parts.iter().find(|part| part.source == key.source && part.provider().is_some()) else { return Vec::new() };
        vec![Out::Provider(key.source, Provider::Input(input(part, key.window, WindowEvent::Scroll(Scroll { pos, dx: wheel.dx, dy: wheel.dy, mods: wheel.mods }))))]
    }

    fn pointer(&self, key: WindowKey, rect: Rect, mouse: &Mouse, parts: &[Part]) -> Vec<Out> {
        if key.window == WHOLE {
            return vec![Out::Whole(key.source, Event::Mouse(Mouse { pos: whole_pos(rect, mouse.pos, self.screen), ..*mouse }))];
        }
        let Some(part) = parts.iter().find(|part| part.source == key.source && part.provider().is_some()) else { return Vec::new() };
        let pointer = Pointer { pos: self.relative(rect, mouse.pos), button: mouse.button, action: mouse.action, mods: mouse.mods };
        vec![Out::Provider(key.source, Provider::Input(input(part, key.window, WindowEvent::Pointer(pointer))))]
    }

    /// A screen position in the window drawn at `rect`: its cell, and its
    /// surface pixel (the cell's middle when the terminal reports none).
    fn relative(&self, rect: Rect, pos: crate::term::input::Pos) -> PointerPos {
        let (cell_width, cell_height) = cell(self.screen);
        let col = u16::try_from((i64::from(pos.col) - i64::from(rect.left)).max(0)).unwrap_or(u16::MAX).min(rect.width.saturating_sub(1));
        let row = u16::try_from((i64::from(pos.row) - i64::from(rect.top)).max(0)).unwrap_or(u16::MAX).min(rect.height.saturating_sub(1));
        let left = u32::try_from(rect.left).unwrap_or(0) * cell_width;
        let top = u32::try_from(rect.top).unwrap_or(0) * cell_height;
        let px = match pos.pixel {
            Some((x, y)) => (x.saturating_sub(left), y.saturating_sub(top)),
            None => (u32::from(col) * cell_width + cell_width / 2, u32::from(row) * cell_height + cell_height / 2),
        };
        PointerPos { col, row, px: Some(px) }
    }

    /// The layout's window for `key`: itself, or a dialog's or overlay's
    /// parent.
    fn tree_window(&self, key: WindowKey, parts: &[Part]) -> Option<WindowKey> {
        if self.panes.contains(key) {
            return Some(key);
        }
        let parent = parts.iter().find(|part| part.source == key.source)?.provider()?.window(key.window)?.parent?;
        Some(WindowKey { source: key.source, window: parent }).filter(|parent| self.panes.contains(*parent))
    }

    /// The pane edge at a cell, if a neighbour lies beyond it: the border
    /// cell and, with gaps, the gap after it.
    fn edge_at(&self, col: u16, row: u16) -> Option<Drag> {
        let (col, row) = (col as isize, row as isize);
        let tree = self.placement.tree;
        let (gap_x, gap_y) = gaps(&self.panes.style, self.screen);
        self.placement.panes.iter().find_map(|placed| {
            let rect = placed.rect;
            let across_rows = (rect.top..rect.bottom()).contains(&row);
            let across_cols = (rect.left..rect.right()).contains(&col);
            let edge = if across_rows && rect.right() < tree.right() && (rect.right() - 1..rect.right() + gap_x).contains(&col) {
                Edge::Right
            } else if across_rows && rect.left > tree.left && col == rect.left {
                Edge::Left
            } else if across_cols && rect.bottom() < tree.bottom() && (rect.bottom() - 1..rect.bottom() + gap_y).contains(&row) {
                Edge::Bottom
            } else if across_cols && rect.top > tree.top && row == rect.top {
                Edge::Top
            } else {
                return None;
            };
            Some(Drag { pane: placed.pane, edge })
        })
    }

    fn edge_position(&self, drag: Drag) -> Option<isize> {
        let rect = self.placement.panes.iter().find(|placed| placed.pane == drag.pane)?.rect;
        Some(match drag.edge {
            Edge::Left => rect.left,
            Edge::Right => rect.right() - 1,
            Edge::Top => rect.top,
            Edge::Bottom => rect.bottom() - 1,
        })
    }

    /// Moves the dragged edge to the pointer's column (row) in steps,
    /// keeping each step that brings it nearer.
    fn drag_to(&mut self, drag: Drag, col: u16, row: u16) {
        let (axis, target) = match drag.edge {
            Edge::Left | Edge::Right => (Axis::Horizontal, col as isize),
            Edge::Top | Edge::Bottom => (Axis::Vertical, row as isize),
        };
        for _ in 0..200 {
            let Some(at) = self.edge_position(drag) else { return };
            if at == target {
                return;
            }
            let nearer = |now: isize| (target - now).abs() < (target - at).abs();
            let before = self.panes.clone();
            let mut moved = false;
            // A step smaller than a cell moves nothing: each way grows until
            // the edge moves, and the way that brings it nearer stays.
            'ways: for sign in [1, -1] {
                let mut delta = DRAG_STEP;
                while delta <= LAYOUT_SCALE as i16 {
                    self.panes = before.clone();
                    if !self.panes.resize(drag.pane, axis, sign * delta) {
                        break;
                    }
                    self.place();
                    match self.edge_position(drag) {
                        Some(now) if now == at => delta *= 2,
                        Some(now) if nearer(now) => {
                            moved = true;
                            break 'ways;
                        }
                        _ => break,
                    }
                }
            }
            if !moved {
                self.panes = before;
                self.place();
                return;
            }
        }
    }

    /// Draws the bar, every pane with its window, the dialogs and overlays
    /// over them, and the sources' cards on top.
    /// `theme`: the terminal's colours, which the bar is drawn in.
    pub fn draw(&mut self, frame: &mut Frame, parts: &[Part], painted: bool, theme: &DeskColors) {
        self.tabs.clear();
        self.chromes.clear();
        self.buttons.clear();
        let focused = self.panes.focused_window();
        bar(frame, parts, focused, theme, painted);
        let rounded = self.panes.style.rounded;
        let border = self.panes.style.border;
        for placed in self.placement.panes.clone() {
            let key = placed.shown;
            let part = parts.iter().find(|part| part.source == key.source);
            let color = part.map_or(muted(), |part| part.color);
            let rect = cells(placed.rect);
            frame.fill(rect, &Cell::blank(FOREGROUND, BACKGROUND));
            let tabs = self.panes.pane(placed.pane).map(|pane| pane.tabs.clone()).unwrap_or_default();
            if painted {
                let index = self.chromes.len();
                self.paint_chrome(frame, parts, &tabs, key, rect, color, placed.focused, index);
            } else {
                outline(frame, rect, if placed.focused { color } else { dim(color) }, [rounded; 4]);
                self.chips(frame, parts, &tabs, key, rect, color, placed.focused);
            }
            let content = content_rect(placed.rect, border);
            match part {
                // Its own chrome as cells: the painter paints only the mixed view's.
                Some(part) if part.live && key.window == WHOLE => self.draw_whole(frame, part, content, false),
                Some(part) if part.live => {
                    if let Some(provider) = part.mirror.provider() {
                        draw_window(frame, part, provider, key.window, content, placed.focused, painted);
                    }
                }
                _ => {
                    let name = part.map_or("", |part| part.name);
                    centered(frame, content, &format!("Connecting to {name}\u{2026}"), muted());
                }
            }
        }
        self.dialogs(frame, parts, painted);
        self.cards(frame, parts, painted);
    }

    /// The painted chrome of the pane at `rect` (Kitty): its ring and the
    /// row its tag straddles show the painter's image (their cells blank
    /// with the default background), and its chips' places are the tabs'
    /// hit areas.
    #[allow(clippy::too_many_arguments)]
    fn paint_chrome(&mut self, frame: &mut Frame, parts: &[Part], tabs: &[WindowKey], shown: WindowKey, rect: Rect, color: Rgb, focused: bool, index: usize) {
        let boxy = !self.panes.style.rounded;
        let accent = if focused { color } else { dim(color) };
        let name = parts.iter().find(|part| part.source == shown.source).map_or("", |part| part.name);
        let rgb = |color: Rgb| [color.r, color.g, color.b];
        let mut chips = vec![TagChip { text: name.to_owned(), fill: rgb(accent), ink: rgb(BACKGROUND) }];
        for &tab in tabs {
            let (fill, ink) = if tab == shown { (SHOWN_TAB, FOREGROUND) } else { (OTHER_TAB, muted()) };
            chips.push(TagChip { text: title(parts, tab), fill: rgb(fill), ink: rgb(ink) });
        }
        // The ring, and the row above it where the tag straddles the line
        // (a Boxy tag hangs inside it, and the row above is a neighbour's).
        let blank = Cell { attrs: DEFAULT_BG, ..Cell::blank(FOREGROUND, BACKGROUND) };
        let content = Rect { left: rect.left + 1, top: rect.top + 1, width: rect.width.saturating_sub(2), height: rect.height.saturating_sub(2) };
        for row in rect.top..rect.top + i32::from(rect.height) {
            for col in rect.left..rect.left + i32::from(rect.width) {
                if !contains_cell(content, col, row) && let Some(cell) = frame.cell_mut(col, row) {
                    *cell = blank.clone();
                }
            }
        }
        if !boxy && rect.top >= 1 {
            frame.fill(Rect { top: rect.top - 1, height: 1, ..rect }, &blank);
        }
        let corners = if boxy { self.boxy_edges(rect, focused) << 4 } else { ROUNDED };
        let screen = frame.screen;
        let cell = crate::paint::cell_px(screen);
        let area = zydra_desktop_paint::frame::AppSize {
            cols: screen.cols,
            rows: screen.rows,
            pixel_width: (u32::from(screen.cols) * cell.0).min(u32::from(u16::MAX)) as u16,
            pixel_height: (u32::from(screen.rows) * cell.1).min(u32::from(u16::MAX)) as u16,
        };
        let geometry = chrome_geometry(zydra_desktop_paint::layout::Rect::new(rect.left as isize, rect.top as isize, rect.width, rect.height), area);
        zydra_desktop_paint::canvas::set_font(crate::paint::FONT).expect("the vendored font parses");
        let line = chrome_tag_line(geometry.border_y, crate::frame::corner_mask(corners), geometry.cell);
        let placed = tag_chips_layout(&chips, geometry.width, line, geometry.cell.0, geometry.cell.1);
        let (cell_width, cell_height) = (geometry.cell.0.max(1), geometry.cell.1.max(1));
        for ((chip, _), &tab) in placed.iter().skip(1).zip(tabs) {
            let left = geometry.rect.left as i32 + (chip.x / cell_width) as i32;
            let right = geometry.rect.left as i32 + chip.x.saturating_add(chip.width).div_ceil(cell_width) as i32;
            let row = geometry.rect.top as i32 + ((chip.y + chip.height / 2) / cell_height) as i32;
            self.tabs.push((Rect { left, top: row, width: u16::try_from(right - left).unwrap_or(0), height: 1 }, tab));
        }
        self.chromes.push(PaneChrome { pane: shown_pane(&self.panes, shown), tile: rect, corners, accent, chips, index });
    }

    /// Boxy's edges for the pane at `rect` (`Edges` bits): the line two
    /// neighbours share is drawn once, by the right or lower pane unless
    /// the other holds the focus; the focused pane draws all four, as the
    /// local Tiling's Boxy does.
    fn boxy_edges(&self, rect: Rect, focused: bool) -> u8 {
        if focused {
            return 0b1111;
        }
        let others: Vec<(Rect, bool)> = self.placement.panes.iter().map(|placed| (cells(placed.rect), placed.focused)).filter(|(other, _)| *other != rect).collect();
        let (right, bottom) = (rect.left + i32::from(rect.width) - 1, rect.top + i32::from(rect.height) - 1);
        let rows = |other: &Rect| other.top <= bottom && rect.top <= other.top + i32::from(other.height) - 1;
        let cols = |other: &Rect| other.left <= right && rect.left <= other.left + i32::from(other.width) - 1;
        let mut edges = 0;
        if !others.iter().any(|(other, focused)| *focused && other.left + i32::from(other.width) - 1 == rect.left && rows(other)) {
            edges |= 1;
        }
        if !others.iter().any(|(other, _)| other.left == right && rows(other)) {
            edges |= 4;
        }
        if !others.iter().any(|(other, focused)| *focused && other.top + i32::from(other.height) - 1 == rect.top && cols(other)) {
            edges |= 2;
        }
        if !others.iter().any(|(other, _)| other.top == bottom && cols(other)) {
            edges |= 8;
        }
        edges
    }

    /// The tab chips on the pane's top border (the shown one filled with
    /// the source's colour), and the source's name at its right end.
    #[allow(clippy::too_many_arguments)]
    fn chips(&mut self, frame: &mut Frame, parts: &[Part], tabs: &[WindowKey], shown: WindowKey, rect: Rect, color: Rgb, focused: bool) {
        if rect.width < 6 {
            return;
        }
        let right = rect.left + i32::from(rect.width) - 2;
        let name = parts.iter().find(|part| part.source == shown.source).map_or("", |part| part.name);
        let label = fit(&format!(" {name} "), rect.width / 3);
        let label_left = right - i32::from(width(&label));
        text(frame, &label, label_left, rect.top, width(&label), if focused { color } else { dim(color) }, BACKGROUND, zydra_proto::attrs::BOLD);
        let mut left = rect.left + 2;
        for &tab in tabs {
            let room = u16::try_from(label_left - 1 - left).unwrap_or(0);
            if room < 4 {
                break;
            }
            let title = fit(&format!(" {} ", title(parts, tab)), TAB_COLS.min(room));
            let (fg, bg, attrs) = if tab == shown { (BACKGROUND, color, zydra_proto::attrs::BOLD) } else { (dim(color), BACKGROUND, 0) };
            let used = text(frame, &title, left, rect.top, room, fg, bg, attrs);
            self.tabs.push((Rect { left, top: rect.top, width: used, height: 1 }, tab));
            left += i32::from(used) + 1;
        }
    }

    /// An older source's desktop, laid out by it at its pane's size.
    fn draw_whole(&mut self, frame: &mut Frame, part: &Part, content: Rect, painted: bool) {
        let screen = Screen { cols: content.width, rows: content.height, ..frame.screen };
        let view = View { screen, mirror: part.mirror, plain: false, painted, ui: part.ui, phone: None };
        let Some(drawn) = render_with_menu(&view, None) else { return };
        for row in 0..content.height {
            for col in 0..content.width {
                let index = usize::from(row) * usize::from(screen.cols) + usize::from(col);
                if let (Some(cell), Some(from)) = (frame.cell_mut(content.left + i32::from(col), content.top + i32::from(row)), drawn.cells.get(index)) {
                    *cell = from.clone();
                }
            }
        }
        for picture in &drawn.images {
            let mut picture = picture.clone();
            picture.cells.left += content.left;
            picture.cells.top += content.top;
            frame.images.push(picture);
        }
        if let Some(cursor) = drawn.cursor {
            let place = |at: i32, by: u16| u16::try_from(at + i32::from(by)).ok();
            if let (Some(col), Some(row)) = (place(content.left, cursor.col), place(content.top, cursor.row)) {
                frame.cursor = Some(CursorPlace { col, row, ..cursor });
            }
        }
        frame.hits.push(content, Hit::Window { source: part.source, window: WHOLE });
        self.whole.insert(part.source, (content, drawn));
    }

    /// Each shown window's dialogs, centred over it in a frame of the
    /// source's colour.
    fn dialogs(&self, frame: &mut Frame, parts: &[Part], painted: bool) {
        for placed in &self.placement.panes {
            let key = placed.shown;
            let Some(part) = parts.iter().find(|part| part.source == key.source) else { continue };
            let Some(provider) = part.provider() else { continue };
            let content = content_rect(placed.rect, self.panes.style.border);
            for dialog in provider.windows.iter().filter(|window| window.parent == Some(key.window) && window.flags & window_flags::OVERLAY == 0) {
                let Some(size) = self.provided.get(&WindowKey { source: key.source, window: dialog.handle }) else { continue };
                let (cols, rows) = (size.cols.min(content.width), size.rows.min(content.height));
                let left = content.left + i32::from((content.width - cols) / 2);
                let top = content.top + i32::from((content.height - rows) / 2);
                let inner = Rect { left, top, width: cols, height: rows };
                let around = Rect { left: left - 1, top: top - 1, width: cols + 2, height: rows + 2 };
                outline(frame, around, part.color, [self.panes.style.rounded; 4]);
                draw_window(frame, part, provider, dialog.handle, inner, Some(key) == self.panes.focused_window(), painted);
            }
        }
    }

    /// The sources' cards over everything, each labelled with its source's
    /// name in its colour; a card for a window sits over that window. A
    /// card the desktop drew (its chat) shows its cells, else its items.
    fn cards(&mut self, frame: &mut Frame, parts: &[Part], painted: bool) {
        for part in parts {
            let Some(provider) = part.provider() else { continue };
            for card in &provider.cards {
                let over = card.window.and_then(|window| self.content_of(WindowKey { source: part.source, window })).unwrap_or(Rect {
                    left: 0,
                    top: 0,
                    width: frame.screen.cols,
                    height: frame.screen.rows.saturating_sub(1),
                });
                match &card.cells {
                    Some(cells) => self.drawn_card(frame, part, provider, card.window, cells, over, painted),
                    None => self.card(frame, part, card.window, &card.model, over),
                }
            }
        }
    }

    /// A card as its desktop drew it, in a ring of the source's colour
    /// with its name on top, against `over`'s left and bottom edges: a
    /// window's side chat docks at the left of its pane, the pane's full
    /// height, and the prompt box sits at the window's foot. Kept on the
    /// screen above the bar; too tall, its newest rows show.
    #[allow(clippy::too_many_arguments)]
    fn drawn_card(&mut self, frame: &mut Frame, part: &Part, provider: &ProviderSnapshot, window: Option<u32>, cells: &CardCells, over: Rect, painted: bool) {
        let screen = frame.screen;
        let room = screen.rows.saturating_sub(1);
        let (w, h) = (cells.panel.rect.width, cells.panel.rect.height);
        let ring = Rect { left: 0, top: 0, width: w.saturating_add(2).min(screen.cols), height: h.saturating_add(2).min(room) };
        if ring.width < 12 || ring.height < 3 {
            return;
        }
        let left = (over.left - 1).clamp(0, i32::from(screen.cols - ring.width));
        let bottom = (over.top + i32::from(over.height) + 1).min(i32::from(room));
        let top = (bottom - i32::from(ring.height)).max(0);
        let ring = Rect { left, top, ..ring };
        let rect = Rect { left: left + 1, top: top + i32::from(ring.height) - 1 - i32::from(h), width: w, height: h };
        let panel = zydra_proto::scene::Panel { rect, ..cells.panel.clone() };
        super::panels::draw_panel(frame, &Colors::new(&provider.theme), &panel, cells.detail.as_ref(), None, painted);
        let inside = Rect { left: ring.left + 1, top: ring.top + 1, width: ring.width - 2, height: ring.height - 2 };
        // Later targets lie on top; the first button found takes a click.
        for target in panel.targets.iter().rev() {
            let area = Rect { left: rect.left + target.rect.left, top: rect.top + target.rect.top, ..target.rect };
            if let Some(area) = intersect(area, inside) {
                self.buttons.push((area, Out::Card { source: part.source, window, panel: panel.id, action: target.action }));
            }
        }
        outline(frame, ring, part.color, [self.panes.style.rounded; 4]);
        let base = frame.cell(ring.left, ring.top).map_or(BACKGROUND, |cell| cell.bg);
        text(frame, &format!(" {} ", part.name), ring.left + 2, ring.top, ring.width.saturating_sub(4), part.color, base, zydra_proto::attrs::BOLD);
        frame.hits.push(ring, Hit::Panel { panel: panel.id, action: None });
    }

    /// Where window `key` (or the pane holding it as a hidden tab) shows.
    fn content_of(&self, key: WindowKey) -> Option<Rect> {
        let pane = self.panes.pane_of(key)?;
        let placed = self.placement.panes.iter().find(|placed| placed.pane == pane)?;
        Some(content_rect(placed.rect, self.panes.style.border))
    }

    /// One card, as wide as its lines need (a desktop sends them wrapped
    /// to its own panel), centred over `over` and kept on the screen. A
    /// desktop's side chat for a window docks at the left of that window's
    /// pane instead, the pane's full height, as the desktop docks it.
    fn card(&mut self, frame: &mut Frame, part: &Part, window: Option<u32>, card: &PanelModel, over: Rect) {
        let docked = card.panel == zydra_agent_ui::side::SIDE_PANEL && window.is_some();
        let screen = frame.screen;
        let entries: Vec<&zydra_proto::scene::ModelEntry> = card.entries.iter().filter(|entry| !entry.label.is_empty()).collect();
        let widest = card
            .body
            .iter()
            .map(|line| width(line))
            .chain(entries.iter().map(|entry| width(&entry.label) + 2 + width(&entry.note)))
            .chain([width(part.name) + 2 + width(&card.title)])
            .max()
            .unwrap_or(0);
        let cols = widest.saturating_add(4).clamp(CARD_COLS.0, CARD_COLS.1).min(screen.cols.saturating_sub(2));
        if cols < 12 || screen.rows < 7 {
            return;
        }
        let inner = cols - 4;
        let mut lines: Vec<String> = Vec::new();
        for paragraph in &card.body {
            lines.extend(wrap(paragraph, inner));
        }
        let buttons = u16::from(!card.buttons.is_empty());
        let tallest = over.height.min(screen.rows.saturating_sub(1));
        let room = usize::from(if docked { tallest.saturating_sub(4 + buttons) } else { screen.rows.saturating_sub(7) });
        // A menu's entries (a launcher's apps), each a row a click picks.
        let entries = &entries[..entries.len().min(room)];
        // The newest lines stay (an answer streams in at the bottom).
        let keep = room - entries.len();
        if lines.len() > keep {
            lines.drain(..lines.len() - keep);
        }
        let height = u16::try_from(lines.len() + entries.len()).unwrap_or(0) + 4 + buttons;
        let centred = |start: i32, span: u16, size: u16, limit: u16| (start + i32::from(span) / 2 - i32::from(size) / 2).clamp(0, i32::from(limit.saturating_sub(size + 1)).max(0));
        let (left, top, height) = if docked {
            let height = height.max(tallest);
            let at = |start: i32, size: u16, limit: u16| start.clamp(0, i32::from(limit.saturating_sub(size)).max(0));
            (at(over.left, cols, screen.cols), at(over.top, height, screen.rows.saturating_sub(1)), height)
        } else {
            (centred(over.left, over.width, cols, screen.cols), centred(over.top, over.height, height, screen.rows), height)
        };
        let rect = Rect { left, top, width: cols, height };
        let base = Rgb { r: 0x16, g: 0x16, b: 0x16 };
        frame.fill(rect, &Cell::blank(FOREGROUND, base));
        outline(frame, rect, part.color, [self.panes.style.rounded; 4]);
        let used = text(frame, part.name, left + 2, top + 1, inner, part.color, base, zydra_proto::attrs::BOLD);
        text(frame, &card.title, left + 2 + i32::from(used) + 2, top + 1, inner.saturating_sub(used + 2), FOREGROUND, base, 0);
        for (index, line) in lines.iter().enumerate() {
            text(frame, line, left + 2, top + 2 + i32::try_from(index).unwrap_or(0), inner, FOREGROUND, base, 0);
        }
        let first = top + 2 + i32::try_from(lines.len()).unwrap_or(0);
        for (index, entry) in entries.iter().enumerate() {
            let row = first + i32::try_from(index).unwrap_or(0);
            let used = text(frame, &entry.label, left + 2, row, inner, if entry.enabled { FOREGROUND } else { muted() }, base, 0);
            if !entry.note.is_empty() {
                text(frame, &entry.note, left + 2 + i32::from(used) + 2, row, inner.saturating_sub(used + 2), muted(), base, 0);
            }
            if entry.action != 0 && entry.enabled {
                self.buttons.push((Rect { left: left + 1, top: row, width: cols - 2, height: 1 }, Out::Card { source: part.source, window, panel: card.panel, action: entry.action }));
            }
        }
        let mut at = left + 2;
        let row = top + i32::from(height) - 2;
        for button in &card.buttons {
            let label = format!(" {} ", button.label);
            let room = u16::try_from(left + i32::from(cols) - 2 - at).unwrap_or(0);
            if room < 3 {
                break;
            }
            let used = text(frame, &label, at, row, room, BACKGROUND, part.color, zydra_proto::attrs::BOLD);
            self.buttons.push((Rect { left: at, top: row, width: used, height: 1 }, Out::Card { source: part.source, window, panel: card.panel, action: button.action }));
            at += i32::from(used) + 2;
        }
        frame.hits.push(rect, Hit::Panel { panel: card.panel, action: None });
    }
}

/// Where `a` and `b` overlap, if they do.
fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let left = a.left.max(b.left);
    let top = a.top.max(b.top);
    let right = (a.left + i32::from(a.width)).min(b.left + i32::from(b.width));
    let bottom = (a.top + i32::from(a.height)).min(b.top + i32::from(b.height));
    (right > left && bottom > top).then(|| Rect { left, top, width: u16::try_from(right - left).unwrap_or(0), height: u16::try_from(bottom - top).unwrap_or(0) })
}

/// The id of the pane showing `window`, 0 when none does.
fn shown_pane(panes: &Panes<WindowKey, ()>, window: WindowKey) -> u32 {
    panes.pane_of(window).unwrap_or(0)
}

fn contains_cell(rect: Rect, col: i32, row: i32) -> bool {
    (rect.left..rect.left + i32::from(rect.width)).contains(&col) && (rect.top..rect.top + i32::from(rect.height)).contains(&row)
}

/// Windows that get a pane: not a pane's pictures, not a dialog.
fn in_tree(window: &ProvidedWindow) -> bool {
    window.flags & window_flags::OVERLAY == 0 && window.parent.is_none()
}

/// Input to `window` of `part`, naming the revisions drawn.
fn input(part: &Part, window: u32, event: WindowEvent) -> WindowInput {
    let provider = part.mirror.provider();
    let pane = provider
        .and_then(|provider| provider.window(window))
        .and_then(|window| match window.content {
            Content::Cells { pane } => part.mirror.pane(pane).map(|state| state.revision()),
            _ => None,
        })
        .unwrap_or(0);
    WindowInput { window, revision: provider.map_or(0, |provider| provider.revision), pane, event }
}

/// One provider window's content in `rect`, its pictures over it.
fn draw_window(frame: &mut Frame, part: &Part, provider: &ProviderSnapshot, handle: u32, rect: Rect, focused: bool, painted: bool) {
    let Some(window) = provider.window(handle) else { return };
    let colors = Colors::new(&provider.theme);
    match window.content {
        Content::Cells { pane } => {
            let view = View { screen: frame.screen, mirror: part.mirror, plain: false, painted, ui: part.ui, phone: None };
            panes::draw(frame, &view, &colors, handle, pane, rect, focused);
        }
        Content::Pixels | Content::Empty => {
            picture(frame, part, &colors, window, rect);
            frame.hits.push(rect, Hit::Window { source: part.source, window: handle });
        }
    }
    for overlay in provider.windows.iter().filter(|overlay| overlay.parent == Some(handle) && overlay.flags & window_flags::OVERLAY != 0) {
        let left = rect.left + i32::from(overlay.at.col);
        let top = rect.top + i32::from(overlay.at.row);
        let cols = overlay.size.cols.min(u16::try_from(rect.left + i32::from(rect.width) - left).unwrap_or(0));
        let rows = overlay.size.rows.min(u16::try_from(rect.top + i32::from(rect.height) - top).unwrap_or(0));
        if let Some(commit) = part.mirror.tile(overlay.handle).and_then(|tile| tile.last_commit()) {
            frame.images.push(Picture {
                key: ImageKey::tile(part.source, overlay.handle, commit),
                cells: Rect { left, top, width: cols, height: rows },
                z: z::PICTURE,
                source: ImageSource::Tile { source: part.source, window: overlay.handle, commit },
                rounded: None,
            });
        }
    }
}

/// A pixel window's picture under its cells, or its title on a quiet fill
/// until a commit shows.
fn picture(frame: &mut Frame, part: &Part, colors: &Colors, window: &ProvidedWindow, rect: Rect) {
    let fill = colors.surface();
    let commit = (window.content == Content::Pixels && window.flags & window_flags::CONTENT_HIDDEN == 0).then(|| part.mirror.tile(window.handle).and_then(|tile| tile.last_commit())).flatten();
    match commit {
        Some(commit) => {
            frame.fill(rect, &Cell { attrs: DEFAULT_BG, ..Cell::blank(colors.muted(), fill) });
            frame.images.push(Picture {
                key: ImageKey::tile(part.source, window.handle, commit),
                cells: rect,
                z: z::PICTURE,
                source: ImageSource::Tile { source: part.source, window: window.handle, commit },
                rounded: None,
            });
        }
        None => {
            frame.fill(rect, &Cell::blank(colors.muted(), fill));
            let label = if window.content == Content::Empty { format!("{} (starting)", window.title) } else { window.title.clone() };
            centered(frame, rect, &label, colors.muted());
        }
    }
}

/// The bar, the desktop's own status bar at the bottom row (`footer`, as
/// the local desktop and the guest draw it): the focused window's source
/// in the workspace segment's place, in its source's colour, then
/// `› title`, the apps hint and the client's menu (Alt+Shift+Z). It is one
/// panel, so its key chips and the segment's arrow are painted in Kitty.
fn bar(frame: &mut Frame, parts: &[Part], focused: Option<WindowKey>, theme: &DeskColors, painted: bool) {
    use zydra_desktop_paint::palette::ThemeColors;
    use zydra_desktop_paint::status::{FooterColors, FooterInput, footer, glass_tint};
    let screen = frame.screen;
    if screen.rows == 0 {
        return;
    }
    let part = focused.and_then(|key| parts.iter().find(|part| part.source == key.source)).or_else(|| parts.first());
    let mut colors = FooterColors::new(theme);
    if let Some(part) = part {
        // The segment in the source's colour, never a workspace accent.
        colors.accent = [part.color.r, part.color.g, part.color.b];
        colors.accent_text = zydra_desktop_paint::palette::text_on(colors.base, colors.accent);
    }
    let title = focused.map(|key| title(parts, key));
    let input = FooterInput {
        cols: screen.cols,
        label: part.map_or("", |part| part.name),
        editor: None,
        focused: title.as_deref(),
        focused_phone: false,
        name: None,
        avatar: None,
        maintenance: None,
        agent_warning: None,
        hint: None,
        menu_keys: &MENU_KEYS,
        launcher_keys: &APPS_KEYS,
        bindings_keys: &[],
        overview_keys: &[],
        timeline: None,
        timeline_bar: None,
        agent: None,
        connection: None,
        update_waiting: false,
        covered: 0,
        published: None,
    };
    let content = footer(&input, &colors);
    let rows = std::slice::from_ref(&content.row);
    let detail = super::cell_rows::detail(BAR_PANEL, rows, glass_tint(theme.canvas()), colors.base, None, Vec::new());
    let rect = Rect { left: 0, top: i32::from(screen.rows) - 1, width: screen.cols, height: 1 };
    let panel = zydra_proto::scene::Panel { id: BAR_PANEL, kind: zydra_proto::scene::PanelKind::STATUS_BAR, rect, rows: vec![super::cell_rows::row(&content.row)], ..zydra_proto::scene::Panel::default() };
    let colors = Colors::new(&zydra_proto::scene::Theme { foreground: theme.foreground(), background: theme.canvas(), ..zydra_proto::scene::Theme::default() });
    super::panels::draw_panel(frame, &colors, &panel, Some(&detail), None, painted);
}

/// A window's title as its source sends it (its app's name when empty).
fn title(parts: &[Part], key: WindowKey) -> String {
    let part = parts.iter().find(|part| part.source == key.source);
    if key.window == WHOLE {
        return part.map_or_else(String::new, |part| format!("{} desktop", part.name));
    }
    match part.and_then(|part| part.mirror.provider()).and_then(|provider| provider.window(key.window)) {
        Some(window) if window.title.trim().is_empty() => window.app.clone(),
        Some(window) => window.title.clone(),
        None => String::new(),
    }
}

/// The window drawn under a cell, and where.
fn window_at(hits: &HitMap, col: u16, row: u16) -> Option<(Rect, WindowKey)> {
    match hits.area(col, row)? {
        (rect, Hit::Pane { source, window, .. } | Hit::Window { source, window }) => Some((rect, WindowKey { source, window })),
        _ => None,
    }
}

/// A position in an older source's pane, in that desktop's own screen.
fn whole_pos(rect: Rect, pos: crate::term::input::Pos, screen: Screen) -> crate::term::input::Pos {
    let (cell_width, cell_height) = cell(screen);
    let shift = |at: u16, by: i32| u16::try_from(i32::from(at) - by).unwrap_or(0);
    let pixel = pos.pixel.map(|(x, y)| {
        (x.saturating_sub(u32::try_from(rect.left).unwrap_or(0) * cell_width), y.saturating_sub(u32::try_from(rect.top).unwrap_or(0) * cell_height))
    });
    crate::term::input::Pos { col: shift(pos.col, rect.left), row: shift(pos.row, rect.top), pixel }
}

fn contains(rect: Rect, col: u16, row: u16) -> bool {
    let (col, row) = (i32::from(col), i32::from(row));
    (rect.left..rect.left + i32::from(rect.width)).contains(&col) && (rect.top..rect.top + i32::from(rect.height)).contains(&row)
}

fn cell(screen: Screen) -> (u32, u32) {
    if screen.cell_width > 0 && screen.cell_height > 0 { (u32::from(screen.cell_width), u32::from(screen.cell_height)) } else { CELL }
}

/// The gaps the style leaves, in cells, as `Panes::place` rounds them.
fn gaps(style: &Style, screen: Screen) -> (isize, isize) {
    if style.gap_pixels == 0 {
        return (0, 0);
    }
    let (cell_width, cell_height) = cell(screen);
    let round = |size: u32| isize::try_from(((style.gap_pixels + size / 2) / size).max(1)).unwrap_or(1);
    (round(cell_width), round(cell_height))
}

fn cells(rect: zydra_layout::Rect) -> Rect {
    let clamp = |value: isize| i32::try_from(value).unwrap_or(if value < 0 { i32::MIN } else { i32::MAX });
    Rect { left: clamp(rect.left), top: clamp(rect.top), width: rect.width, height: rect.height }
}

/// A pane's rect without its border (the tab chips sit on the top one).
fn content_rect(rect: zydra_layout::Rect, border: u16) -> Rect {
    let rect = cells(rect);
    Rect {
        left: rect.left + i32::from(border),
        top: rect.top + i32::from(border),
        width: rect.width.saturating_sub(2 * border),
        height: rect.height.saturating_sub(2 * border),
    }
}

fn centered(frame: &mut Frame, rect: Rect, label: &str, fg: Rgb) {
    if rect.height == 0 {
        return;
    }
    let used = width(label).min(rect.width);
    let left = rect.left + i32::from((rect.width - used) / 2);
    let bg = frame.cell_mut(left, rect.top).map_or(BACKGROUND, |cell| cell.bg);
    text(frame, label, left, rect.top + i32::from(rect.height / 2), rect.width, fg, bg, 0);
}

/// Words to lines of at most `cols` cells.
fn wrap(paragraph: &str, cols: u16) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in paragraph.split_whitespace() {
        if !line.is_empty() && width(&line) + 1 + width(word) > cols {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(fit(&line, cols));
    }
    lines
}

fn muted() -> Rgb {
    dim(FOREGROUND)
}

/// Half way to the background: an unfocused pane's border.
fn dim(color: Rgb) -> Rgb {
    let half = |a: u8, b: u8| ((u16::from(a) + u16::from(b)) / 2) as u8;
    Rgb { r: half(color.r, BACKGROUND.r), g: half(color.g, BACKGROUND.g), b: half(color.b, BACKGROUND.b) }
}

#[cfg(test)]
mod tests;
