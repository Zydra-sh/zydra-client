// SPDX-License-Identifier: AGPL-3.0-only
//! The native window's pane model in pixels: one source's windows and
//! docks in a `zydra_layout::panes` tree placed in units of the font's
//! cell, turned into device-pixel boxes (a 22 px tab strip on top, a 1 px
//! hairline toward each neighbour, the content under the strip with whole
//! text cells and the rest as padding), plus what the desktop is told
//! (`Provide`, `Hide`, `Focus`) and where input goes. No OS calls: the
//! tests drive it as the window does.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use zydra_layout::LAYOUT_SCALE;
use zydra_layout::panes::{Axis, Direction, PaneId, Panes, Placement, Side, Style};
use zydra_proto::input::{Button, Key, KeyAction, Pointer, PointerAction, PointerPos, Scroll, mods};
use zydra_proto::ClipboardTarget;
use zydra_proto::mirror::Mirror;
use zydra_proto::pane::CellPos;
use zydra_proto::provider::{DOCK_TOGGLE, Provide, ProvidedWindow, Provider, ProviderSnapshot, WINDOW_CLOSE, WindowEvent, WindowInput, WindowSize, dock_kind, window_flags};
use zydra_proto::scene::Content;

use super::clip::Ask;
use super::fb::PxRect;
use super::select::Marked;
use crate::render::mixed::{Chord, chord};

/// The side chat's width and the Feed's, in cells (Cosmoja v2's).
pub const CHAT_COLS: u16 = 52;
pub const FEED_COLS: u16 = 40;
const DOCK_ROWS: u16 = 12;
/// Sizes go to the desktop at most this often while an edge is dragged.
const DRAG_SIZES: Duration = Duration::from_millis(100);
/// One step of an edge drag, in thousandths.
const DRAG_STEP: i16 = 5;
/// The widest a tab gets, in cells.
const TAB_COLS: u32 = 28;
/// A boxy pane model: no gaps, no border cells (the hairlines are pixels).
const NATIVE: Style = Style { gap_pixels: 0, rounded: false, border: 0 };

/// Sizes in device pixels at a scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub scale: f64,
    pub cell: (u32, u32),
    pub top_bar: u32,
    pub strip: u32,
    pub hair: u32,
    /// Text's inset from a terminal's content edge.
    pub pad: u32,
    /// How far either side of a hairline a press grabs it.
    pub grab: u32,
}

impl Metrics {
    pub fn new(scale: f64, cell: (u32, u32)) -> Self {
        let px = |logical: f64| (logical * scale).round().max(1.0) as u32;
        Self { scale, cell, top_bar: px(24.0), strip: px(22.0), hair: scale.floor().max(1.0) as u32, pad: px(6.0), grab: px(3.0) }
    }
}

/// A tab in a strip.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Tab {
    pub window: u32,
    pub title: String,
    pub rect: PxRect,
    /// The shown tab's ×.
    pub close: Option<PxRect>,
    pub shown: bool,
}

/// A pane or a dock, as drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct Boxed {
    /// The window (a pane's shown tab) or the dock's handle.
    pub window: u32,
    pub pane: Option<PaneId>,
    pub dock: Option<(Side, u16)>,
    pub focused: bool,
    pub rect: PxRect,
    pub strip: PxRect,
    /// Under the strip, inside the hairlines: everything the window draws.
    pub content: PxRect,
    /// The text grid's origin and its whole cells.
    pub text: PxRect,
    pub cols: u16,
    pub rows: u16,
    pub tabs: Vec<Tab>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Grip {
    /// The right or bottom edge of a pane.
    Pane { pane: PaneId, axis: Axis },
    /// A dock's inner edge.
    Dock(Side),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    pub top_bar: PxRect,
    pub boxes: Vec<Boxed>,
    pub hairlines: Vec<PxRect>,
    /// Grab zones of the edges that drag.
    pub grips: Vec<(PxRect, Grip)>,
    /// The desktop's cards over everything, last on top.
    pub cards: Vec<CardBox>,
    /// Device px per logical px.
    pub scale: f64,
}

/// A card (a permission question, the launcher, a dialog) as drawn: over
/// its window's content, or the panes' middle for the whole desktop's.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct CardBox {
    pub window: Option<u32>,
    pub panel: u32,
    pub rect: PxRect,
    pub title: String,
    /// Wrapped body lines, each a text row.
    pub lines: Vec<(PxRect, String)>,
    /// Label, note, the action a click sends (none for a heading).
    pub entries: Vec<(PxRect, String, String, Option<u32>)>,
    pub buttons: Vec<(PxRect, String, u32)>,
}

/// The pointer's shape the view wants.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Cursor {
    #[default]
    Default,
    ColResize,
    RowResize,
    Text,
    /// Over something that clicks.
    Pointer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Capture {
    Window(u32),
    Grip(Grip),
    /// Text of a pane is being marked ([`View::marked`]).
    Mark,
}

pub struct View {
    panes: Panes<u32, u32>,
    placement: Placement<u32>,
    metrics: Metrics,
    size: (u32, u32),
    pub layout: Layout,
    /// What each shown window and dock was last provided.
    provided: HashMap<u32, WindowSize>,
    focus_sent: Option<Option<u32>>,
    /// The dock that has the keys.
    dock_focus: Option<u32>,
    /// Docks the desktop said have the keys, last time.
    hinted: Vec<u32>,
    /// The desktop has caught up with the focus last sent: its reports of
    /// which dock has the keys are about that focus, not an older one.
    acked: bool,
    capture: Option<Capture>,
    sized_at: Option<Instant>,
    seen: bool,
    pub cursor: Cursor,
    /// Text marked in a pane.
    pub marked: Option<Marked>,
    /// What the pointer and the keys asked of the clipboard; the window
    /// takes them.
    pub clip: Vec<Ask>,
}

impl View {
    pub fn new(metrics: Metrics, size: (u32, u32)) -> Self {
        Self {
            panes: Panes::new(NATIVE),
            placement: Placement::default(),
            metrics,
            size,
            layout: Layout::default(),
            provided: HashMap::new(),
            focus_sent: None,
            dock_focus: None,
            hinted: Vec::new(),
            acked: true,
            capture: None,
            sized_at: None,
            seen: false,
            cursor: Cursor::Default,
            marked: None,
            clip: Vec::new(),
        }
    }

    pub fn metrics(&self) -> Metrics {
        self.metrics
    }

    /// A new connection: the desktop knows nothing of what this one was
    /// told, so every size and the focus go again.
    pub fn forget(&mut self) {
        self.provided.clear();
        self.focus_sent = None;
        self.acked = true;
        self.sized_at = None;
    }

    /// The window was resized or its scale (and so the cell) changed.
    pub fn resize(&mut self, metrics: Metrics, size: (u32, u32), provider: Option<&ProviderSnapshot>) {
        self.metrics = metrics;
        self.size = size;
        self.place(provider);
    }

    /// The pane model's grid: whole cells under the top bar.
    fn grid(&self) -> (u16, u16) {
        let (cell_w, cell_h) = self.metrics.cell;
        let cols = self.size.0 / cell_w.max(1);
        let rows = self.size.1.saturating_sub(self.metrics.top_bar) / cell_h.max(1);
        (cols.min(u32::from(u16::MAX)) as u16, rows.min(u32::from(u16::MAX)) as u16)
    }

    /// The desktop's windows and docks into the tree: new windows split the
    /// focused pane along its longer side, closed ones leave; ZPKM's
    /// calendar and Brain stack, the calendar above; the side chat docks
    /// left, the Feed right.
    pub fn sync(&mut self, provider: &ProviderSnapshot) {
        let wanted: Vec<u32> = provider.windows.iter().filter(|window| in_tree(window)).map(|window| window.handle).collect();
        let gone: Vec<u32> = self.panes.history.iter().copied().filter(|window| !wanted.contains(window)).collect();
        for window in gone {
            self.panes.remove(window);
        }
        self.place(Some(provider));
        let view_of = |handle: u32| provider.window(handle).and_then(zpkm_view);
        for &window in &wanted {
            if self.panes.contains(window) {
                continue;
            }
            let before = self.panes.focused_window();
            // The calendar's partner, already placed: the new one goes
            // under it (Brain) or over it (the calendar).
            let partner = |wanted: ZpkmView| self.panes.history.iter().copied().find(|placed| view_of(*placed) == Some(wanted));
            let (anchor, toward) = match view_of(window) {
                Some(ZpkmView::Brain) => (partner(ZpkmView::Calendar), Direction::Down),
                Some(ZpkmView::Calendar) => (partner(ZpkmView::Brain), Direction::Up),
                None => (None, Direction::Right),
            };
            let toward = match anchor {
                Some(anchor) => {
                    self.panes.focus_window(anchor);
                    toward
                }
                None => self.split_toward(),
            };
            if !self.panes.split(window, toward) {
                self.panes.add_tab(window);
            }
            if !self.seen
                && let Some(before) = before
            {
                self.panes.focus_window(before);
            }
            self.place(Some(provider));
        }
        // At the start, the calendar has the focus, as on the desktop.
        if !self.seen
            && let Some(calendar) = wanted.iter().copied().find(|window| view_of(*window) == Some(ZpkmView::Calendar))
        {
            self.panes.focus_window(calendar);
            self.place(Some(provider));
        }
        self.seen |= !wanted.is_empty();
        // Docks.
        let docks: Vec<(u32, u16)> = provider.docks.iter().map(|dock| (dock.handle, dock.kind)).collect();
        let closed: Vec<Side> = self.panes.docks.iter().filter(|dock| !docks.iter().any(|(handle, _)| *handle == dock.panel)).map(|dock| dock.side).collect();
        for side in closed {
            self.panes.close_dock(side);
        }
        for &(handle, kind) in &docks {
            if self.panes.docks.iter().any(|dock| dock.panel == handle) {
                continue;
            }
            let (side, cells) = match kind {
                dock_kind::SIDE_CHAT => (Side::Left, CHAT_COLS),
                dock_kind::FEED => (Side::Right, FEED_COLS),
                _ => (Side::Bottom, DOCK_ROWS),
            };
            if let Some(free) = [side, Side::Left, Side::Right, Side::Bottom].into_iter().find(|side| self.panes.dock(*side).is_none()) {
                let cells = if (free == Side::Bottom) == (side == Side::Bottom) { cells } else if free == Side::Bottom { DOCK_ROWS } else { FEED_COLS };
                self.panes.set_dock(free, handle, cells);
            }
        }
        let hinted: Vec<u32> = provider.docks.iter().filter(|dock| dock.focused).map(|dock| dock.handle).collect();
        for handle in &hinted {
            if !self.hinted.contains(handle) {
                self.dock_focus = Some(*handle);
            }
        }
        // A report from before the desktop saw the focus last sent (a click
        // in the dock right after one in a pane) says nothing about it.
        let agrees = match self.focus_sent {
            Some(Some(window)) if window >= zydra_proto::provider::DOCK_HANDLES => hinted.contains(&window),
            Some(_) => hinted.is_empty(),
            None => true,
        };
        let dropped = |focus: u32| self.acked && self.hinted.contains(&focus) && !hinted.contains(&focus);
        if let Some(focus) = self.dock_focus
            && (!docks.iter().any(|(handle, _)| *handle == focus) || dropped(focus))
        {
            self.dock_focus = None;
        }
        self.acked |= agrees;
        self.hinted = hinted;
        self.place(Some(provider));
    }

    fn split_toward(&self) -> Direction {
        let (cell_w, cell_h) = self.metrics.cell;
        match self.placement.panes.iter().find(|placed| placed.focused) {
            Some(placed) if u32::from(placed.rect.width) * cell_w < u32::from(placed.rect.height) * cell_h => Direction::Down,
            _ => Direction::Right,
        }
    }

    /// The tree placed on the grid, then turned into pixel boxes.
    pub fn place(&mut self, provider: Option<&ProviderSnapshot>) {
        let (cols, rows) = self.grid();
        self.panes.place(zydra_layout::Rect::new(0, 0, cols, rows), self.metrics.cell, &mut self.placement);
        self.layout = self.boxes(provider);
    }

    fn boxes(&self, provider: Option<&ProviderSnapshot>) -> Layout {
        let m = self.metrics;
        let (width, height) = self.size;
        let (cols, rows) = self.grid();
        let (cell_w, cell_h) = (m.cell.0 as i32, m.cell.1 as i32);
        // Grid lines to pixels; the grid's last line is the window's edge.
        let x = |col: isize| if col >= cols as isize { width as i32 } else { col as i32 * cell_w };
        let y = |row: isize| if row >= rows as isize { height as i32 } else { m.top_bar as i32 + row as i32 * cell_h };
        let to_px = |rect: zydra_layout::Rect| PxRect::from_edges(x(rect.left), y(rect.top), x(rect.right()), y(rect.bottom()));
        let hair = m.hair as i32;
        let mut layout = Layout { width, height, top_bar: PxRect::new(0, 0, width, m.top_bar.min(height)), scale: m.scale, ..Layout::default() };
        // A box's hairlines: on its right and bottom where a neighbour is.
        let add = |layout: &mut Layout, rect: PxRect, window: u32, pane: Option<PaneId>, dock: Option<(Side, u16)>, focused: bool, tabs: Vec<(u32, String)>, shown: u32| {
            let right = rect.right() < width as i32;
            let bottom = rect.bottom() < height as i32;
            let inner = PxRect::from_edges(rect.x, rect.y, rect.right() - if right { hair } else { 0 }, rect.bottom() - if bottom { hair } else { 0 });
            if right {
                layout.hairlines.push(PxRect::from_edges(inner.right(), rect.y, rect.right(), rect.bottom()));
            }
            if bottom {
                layout.hairlines.push(PxRect::from_edges(rect.x, inner.bottom(), rect.right(), rect.bottom()));
            }
            let strip = PxRect::new(inner.x, inner.y, inner.w, m.strip.min(inner.h));
            let content = PxRect::from_edges(inner.x, strip.bottom(), inner.right(), inner.bottom());
            let pad = m.pad as i32;
            let text_w = (content.w as i32 - pad).max(0) as u32;
            let text_h = (content.h as i32 - pad / 2).max(0) as u32;
            let (cols, rows) = ((text_w / m.cell.0.max(1)) as u16, (text_h / m.cell.1.max(1)) as u16);
            let text = PxRect::new(content.x + pad, content.y + pad / 2, u32::from(cols) * m.cell.0, u32::from(rows) * m.cell.1);
            let tabs = tab_strip(strip, &tabs, shown, m);
            layout.boxes.push(Boxed { window, pane, dock, focused, rect, strip, content, text, cols, rows, tabs });
        };
        for placed in &self.placement.docks {
            let Some(dock) = self.panes.dock(placed.side) else { continue };
            let kind = provider.and_then(|provider| provider.dock(dock.panel)).map_or(0, |dock| dock.kind);
            let title = provider.and_then(|provider| provider.dock(dock.panel)).map_or_else(String::new, |dock| dock.title.clone());
            let rect = to_px(placed.rect);
            add(&mut layout, rect, dock.panel, None, Some((placed.side, kind)), self.dock_focus == Some(dock.panel), vec![(dock.panel, title)], dock.panel);
            let grip = match placed.side {
                Side::Left => PxRect::from_edges(rect.right() - hair - m.grab as i32, rect.y, rect.right() + m.grab as i32, rect.bottom()),
                Side::Right => PxRect::from_edges(rect.x - m.grab as i32 - hair, rect.y, rect.x + m.grab as i32, rect.bottom()),
                Side::Bottom => PxRect::from_edges(rect.x, rect.y - 2 * m.grab as i32 - hair, rect.right(), rect.y),
            };
            layout.grips.push((grip, Grip::Dock(placed.side)));
        }
        let tree = self.placement.tree;
        for placed in &self.placement.panes {
            let Some(pane) = self.panes.pane(placed.pane) else { continue };
            let rect = to_px(placed.rect);
            let tabs = pane.tabs.iter().map(|&window| (window, title(provider, window))).collect();
            let focused = placed.focused && self.dock_focus.is_none();
            add(&mut layout, rect, placed.shown, Some(placed.pane), None, focused, tabs, placed.shown);
            if placed.rect.right() < tree.right() {
                layout.grips.push((PxRect::from_edges(rect.right() - hair - m.grab as i32, rect.y, rect.right() + m.grab as i32, rect.bottom()), Grip::Pane { pane: placed.pane, axis: Axis::Horizontal }));
            }
            if placed.rect.bottom() < tree.bottom() {
                // Upward only: the strip under the hairline keeps its clicks.
                layout.grips.push((PxRect::from_edges(rect.x, rect.bottom() - hair - 2 * m.grab as i32, rect.right(), rect.bottom()), Grip::Pane { pane: placed.pane, axis: Axis::Vertical }));
            }
        }
        layout.cards = self.cards(provider, &layout);
        layout
    }

    /// Each card as wide as its lines need (30 to 80 cells), centred over
    /// its window's content or the panes, kept inside the window.
    fn cards(&self, provider: Option<&ProviderSnapshot>, layout: &Layout) -> Vec<CardBox> {
        let Some(provider) = provider else { return Vec::new() };
        let (cell_w, cell_h) = (self.metrics.cell.0 as i32, self.metrics.cell.1 as i32);
        let whole = PxRect::from_edges(0, layout.top_bar.bottom(), layout.width as i32, layout.height as i32);
        let mut out = Vec::new();
        for card in &provider.cards {
            let model = &card.model;
            let over = card.window.and_then(|window| layout.boxes.iter().find(|boxed| boxed.window == window || boxed.tabs.iter().any(|tab| tab.window == window))).map_or(whole, |boxed| boxed.content);
            let entries: Vec<_> = model.entries.iter().filter(|entry| !entry.label.is_empty()).collect();
            let widest = model
                .body
                .iter()
                .map(|line| super::font::Fonts::columns(line))
                .chain(entries.iter().map(|entry| super::font::Fonts::columns(&entry.label) + 2 + super::font::Fonts::columns(&entry.note)))
                .chain([super::font::Fonts::columns(&model.title)])
                .max()
                .unwrap_or(0);
            let max_cols = ((whole.w as i32 / cell_w.max(1)) - 2).max(10) as u32;
            let cols = (widest + 4).clamp(30, 80).min(max_cols);
            let inner = cols.saturating_sub(4);
            let mut lines = Vec::new();
            for paragraph in &model.body {
                lines.extend(wrap(paragraph, inner));
            }
            let room = (whole.h as i32 / cell_h.max(1) - 6).max(1) as usize;
            let entries = &entries[..entries.len().min(room)];
            let keep = room.saturating_sub(entries.len());
            if lines.len() > keep {
                lines.drain(..lines.len() - keep);
            }
            let skip = usize::from(model.title.is_empty());
            let rows = 3 - skip + lines.len() + entries.len() + usize::from(!model.buttons.is_empty()) * 2;
            let (w, h) = (cols as i32 * cell_w, rows as i32 * cell_h);
            let x = (over.x + (over.w as i32 - w) / 2).clamp(whole.x, (whole.right() - w).max(whole.x));
            let y = (over.y + (over.h as i32 - h) / 2).clamp(whole.y, (whole.bottom() - h).max(whole.y));
            let rect = PxRect::new(x, y, w as u32, h as u32);
            let left = x + 2 * cell_w;
            let row = |index: usize| y + cell_h + index as i32 * cell_h;
            let text_w = (inner as i32 * cell_w) as u32;
            let body: Vec<(PxRect, String)> = lines.into_iter().enumerate().map(|(index, line)| (PxRect::new(left, row(index + 1 - skip), text_w, cell_h as u32), line)).collect();
            let first = body.len() + 1 - skip;
            let entry_rows = entries
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    let action = (entry.action != 0 && entry.enabled).then_some(entry.action);
                    (PxRect::new(x + cell_w, row(first + index), (w - 2 * cell_w) as u32, cell_h as u32), entry.label.clone(), entry.note.clone(), action)
                })
                .collect();
            let mut at = left;
            let mut buttons = Vec::new();
            let button_row = y + h - 2 * cell_h;
            for button in &model.buttons {
                let label = button.label.clone();
                let width = (super::font::Fonts::columns(&label) as i32 + 2) * cell_w;
                if at + width > rect.right() - cell_w {
                    break;
                }
                buttons.push((PxRect::new(at, button_row, width as u32, cell_h as u32), label, button.action));
                at += width + cell_w;
            }
            out.push(CardBox { window: card.window, panel: model.panel, rect, title: model.title.clone(), lines: body, entries: entry_rows, buttons });
        }
        out
    }

    /// Typed or pasted text, to whatever has the keys.
    pub fn text(&mut self, text: &str, paste: bool, provider: Option<&ProviderSnapshot>, mirror: &Mirror) -> Vec<Provider> {
        let Some(window) = self.key_target(provider) else { return Vec::new() };
        input(provider, mirror, window, WindowEvent::Text { text: text.to_owned(), paste }).into_iter().collect()
    }

    /// Whether a dock has the keys.
    pub fn docked(&self) -> bool {
        self.dock_focus.is_some()
    }

    /// The window or dock that has the keys.
    pub fn keyboard(&self) -> Option<u32> {
        self.dock_focus.or_else(|| self.panes.focused_window())
    }

    /// Where typed keys go: what has the keys, but the focused pane's
    /// window while the desktop shows a card of its own (the launcher,
    /// a menu), which takes its keys through a window.
    fn key_target(&self, provider: Option<&ProviderSnapshot>) -> Option<u32> {
        if provider.is_some_and(|provider| provider.cards.iter().any(|card| card.window.is_none())) {
            return self.panes.focused_window().or(self.dock_focus);
        }
        self.keyboard()
    }

    pub fn focused_window(&self) -> Option<u32> {
        self.panes.focused_window()
    }

    /// What the desktop is to be told after this placement: each shown
    /// window's and dock's size, the windows no longer shown, the keyboard.
    /// While an edge is dragged the sizes go at most every 100 ms.
    pub fn sends(&mut self, provider: Option<&ProviderSnapshot>, now: Instant) -> Vec<Provider> {
        let mut out = Vec::new();
        let Some(provider) = provider else { return out };
        let keyboard = self.keyboard();
        if self.focus_sent != Some(keyboard) {
            self.focus_sent = Some(keyboard);
            self.acked = false;
            out.push(Provider::Focus { window: keyboard });
        }
        let dragging = matches!(self.capture, Some(Capture::Grip(_)));
        if dragging && self.sized_at.is_some_and(|at| now.duration_since(at) < DRAG_SIZES) {
            return out;
        }
        self.sized_at = Some(now);
        let (cell_w, cell_h) = self.metrics.cell;
        let mut shown = Vec::new();
        for boxed in &self.layout.boxes {
            if boxed.content.is_empty() {
                continue;
            }
            let cells = provider.window(boxed.window).is_none_or(|window| matches!(window.content, Content::Cells { .. }));
            let size = if cells {
                WindowSize { cols: boxed.cols.max(1), rows: boxed.rows.max(1), width_px: u32::from(boxed.cols) * cell_w, height_px: u32::from(boxed.rows) * cell_h }
            } else {
                WindowSize { cols: (boxed.content.w / cell_w.max(1)).max(1) as u16, rows: (boxed.content.h / cell_h.max(1)).max(1) as u16, width_px: boxed.content.w, height_px: boxed.content.h }
            };
            shown.push(boxed.window);
            if self.provided.insert(boxed.window, size) != Some(size) {
                out.push(Provider::Provide(Provide { window: boxed.window, size }));
            }
        }
        let left: Vec<u32> = self.provided.keys().copied().filter(|window| !shown.contains(window)).collect();
        for window in left {
            self.provided.remove(&window);
            if provider.window(window).is_some() {
                out.push(Provider::Hide { window });
            }
        }
        out
    }

    fn box_at(&self, x: i32, y: i32) -> Option<&Boxed> {
        self.layout.boxes.iter().find(|boxed| boxed.rect.contains(x, y))
    }

    fn grip_at(&self, x: i32, y: i32) -> Option<Grip> {
        self.layout.grips.iter().find(|(rect, _)| rect.contains(x, y)).map(|(_, grip)| *grip)
    }

    /// A pointer event at device pixel `x`, `y`.
    #[allow(clippy::too_many_arguments)]
    pub fn pointer(&mut self, x: i32, y: i32, action: PointerAction, button: Button, mods: u8, provider: Option<&ProviderSnapshot>, mirror: &Mirror) -> Vec<Provider> {
        match self.capture {
            Some(Capture::Grip(grip)) => {
                if action == PointerAction::Release {
                    self.capture = None;
                    self.sized_at = None;
                } else {
                    self.drag(grip, x, y, provider);
                }
                return Vec::new();
            }
            Some(Capture::Window(window)) => {
                if action == PointerAction::Release {
                    self.capture = None;
                }
                return self.to_window(window, x, y, action, button, mods, provider, mirror);
            }
            Some(Capture::Mark) => {
                self.mark_to(x, y, mirror);
                if action == PointerAction::Release {
                    self.capture = None;
                    self.mark_end(mirror);
                }
                return Vec::new();
            }
            None => {}
        }
        let grip = self.grip_at(x, y);
        if action == PointerAction::Move {
            self.cursor = match grip {
                Some(Grip::Pane { axis: Axis::Horizontal, .. } | Grip::Dock(Side::Left | Side::Right)) => Cursor::ColResize,
                Some(Grip::Pane { axis: Axis::Vertical, .. } | Grip::Dock(Side::Bottom)) => Cursor::RowResize,
                None => Cursor::Default,
            };
        }
        if action == PointerAction::Press {
            if let Some(card) = self.layout.cards.iter().rev().find(|card| card.rect.contains(x, y)) {
                let hit = card.buttons.iter().map(|(rect, _, action)| (*rect, Some(*action))).chain(card.entries.iter().map(|(rect, _, _, action)| (*rect, *action))).find(|(rect, _)| rect.contains(x, y));
                return match hit {
                    Some((_, Some(action))) => vec![Provider::CardAction { window: card.window, panel: card.panel, action }],
                    _ => Vec::new(),
                };
            }
            if let Some(grip) = grip {
                self.capture = Some(Capture::Grip(grip));
                return Vec::new();
            }
            let Some(boxed) = self.box_at(x, y).cloned() else { return Vec::new() };
            if boxed.strip.contains(x, y) {
                return self.strip_press(&boxed, x, y, provider);
            }
            if !boxed.content.contains(x, y) {
                return Vec::new();
            }
            match boxed.dock {
                Some(_) => self.dock_focus = Some(boxed.window),
                None => {
                    self.dock_focus = None;
                    if self.panes.focus_window(boxed.window) {
                        self.place(provider);
                    }
                }
            }
            // The program's mouse when it reads it and Shift is up, else the
            // window's own: marking text, pasting what is marked elsewhere.
            if let Some(pane) = text_pane(provider, boxed.window)
                && let Some(state) = mirror.pane(pane)
                && (!state.modes().mouse || mods & mods::SHIFT != 0)
            {
                match button {
                    Button::Left => {
                        let at = self.cell_edge(&boxed, x, y, state.top());
                        self.marked = Some(Marked { window: boxed.window, pane, from: at, to: at, text: String::new() });
                        self.capture = Some(Capture::Mark);
                        return Vec::new();
                    }
                    Button::Middle => {
                        self.clip.push(Ask::Paste(ClipboardTarget::Primary));
                        return Vec::new();
                    }
                    _ => {}
                }
            }
            self.capture = Some(Capture::Window(boxed.window));
            return self.to_window(boxed.window, x, y, action, button, mods, provider, mirror);
        }
        match self.box_at(x, y) {
            Some(boxed) if boxed.content.contains(x, y) => {
                let window = boxed.window;
                self.to_window(window, x, y, action, button, mods, provider, mirror)
            }
            _ => Vec::new(),
        }
    }

    /// The edge between cells nearest to `x` in the row at `y`.
    fn cell_edge(&self, boxed: &Boxed, x: i32, y: i32, top: u64) -> CellPos {
        let (cell_w, cell_h) = (self.metrics.cell.0.max(1) as i32, self.metrics.cell.1.max(1) as i32);
        let row = ((y - boxed.text.y).div_euclid(cell_h)).clamp(0, i32::from(boxed.rows.max(1)) - 1);
        let col = ((x - boxed.text.x + cell_w / 2).div_euclid(cell_w)).clamp(0, i32::from(boxed.cols));
        CellPos { row: top + row as u64, col: col as u16 }
    }

    fn mark_to(&mut self, x: i32, y: i32, mirror: &Mirror) {
        let Some(mut marked) = self.marked.take() else { return };
        if let (Some(boxed), Some(pane)) = (self.layout.boxes.iter().find(|boxed| boxed.window == marked.window), mirror.pane(marked.pane)) {
            marked.to = self.cell_edge(boxed, x, y, pane.top());
        }
        self.marked = Some(marked);
    }

    /// The button is up: what is marked goes to the primary selection.
    fn mark_end(&mut self, mirror: &Mirror) {
        let Some(mut marked) = self.marked.take() else { return };
        marked.text = mirror.pane(marked.pane).map_or_else(String::new, |pane| marked.read(pane));
        if !marked.text.is_empty() {
            self.clip.push(Ask::Copy(ClipboardTarget::Primary, marked.text.clone()));
            self.marked = Some(marked);
        }
    }

    /// Drops the mark once the pane shows something else there.
    pub fn check_mark(&mut self, mirror: &Mirror) {
        if self.capture != Some(Capture::Mark)
            && self.marked.as_ref().is_some_and(|marked| mirror.pane(marked.pane).is_none_or(|pane| marked.read(pane) != marked.text))
        {
            self.marked = None;
        }
    }

    fn strip_press(&mut self, boxed: &Boxed, x: i32, y: i32, provider: Option<&ProviderSnapshot>) -> Vec<Provider> {
        let Some(tab) = boxed.tabs.iter().find(|tab| tab.rect.contains(x, y)) else {
            return Vec::new();
        };
        if tab.close.is_some_and(|close| close.contains(x, y)) {
            return match boxed.dock {
                Some((_, kind)) => vec![Provider::CardAction { window: None, panel: DOCK_TOGGLE, action: u32::from(kind) }],
                None => vec![Provider::CardAction { window: Some(tab.window), panel: WINDOW_CLOSE, action: 0 }],
            };
        }
        match boxed.dock {
            Some(_) => self.dock_focus = Some(boxed.window),
            None => {
                self.dock_focus = None;
                if self.panes.focus_window(tab.window) {
                    self.place(provider);
                }
            }
        }
        self.place(provider);
        Vec::new()
    }

    /// A wheel step over the window or dock at `x`, `y`.
    #[allow(clippy::too_many_arguments)]
    pub fn wheel(&mut self, x: i32, y: i32, dx: i16, dy: i16, mods: u8, provider: Option<&ProviderSnapshot>, mirror: &Mirror) -> Vec<Provider> {
        let Some(boxed) = self.box_at(x, y).filter(|boxed| boxed.content.contains(x, y)) else { return Vec::new() };
        let pos = self.position(boxed, x, y, provider);
        let window = boxed.window;
        input(provider, mirror, window, WindowEvent::Scroll(Scroll { pos, dx, dy, mods })).into_iter().collect()
    }

    /// Where `x`, `y` is in `boxed`'s window: its cell, and its surface
    /// pixel (a pixel window's picture starts at the content's corner, a
    /// terminal's grid at the text's).
    fn position(&self, boxed: &Boxed, x: i32, y: i32, provider: Option<&ProviderSnapshot>) -> PointerPos {
        let (cell_w, cell_h) = (self.metrics.cell.0 as i32, self.metrics.cell.1 as i32);
        let pixels = provider.and_then(|provider| provider.window(boxed.window)).is_some_and(|window| window.content == Content::Pixels);
        let origin = if pixels { boxed.content } else { boxed.text };
        let (px, py) = ((x - origin.x).max(0), (y - origin.y).max(0));
        let col = (px / cell_w.max(1)).clamp(0, i32::from(boxed.cols.max(1)) - 1) as u16;
        let row = (py / cell_h.max(1)).clamp(0, i32::from(boxed.rows.max(1)) - 1) as u16;
        PointerPos { col, row, px: Some((px as u32, py as u32)) }
    }

    #[allow(clippy::too_many_arguments)]
    fn to_window(&self, window: u32, x: i32, y: i32, action: PointerAction, button: Button, mods: u8, provider: Option<&ProviderSnapshot>, mirror: &Mirror) -> Vec<Provider> {
        let Some(boxed) = self.layout.boxes.iter().find(|boxed| boxed.window == window) else { return Vec::new() };
        let pos = self.position(boxed, x, y, provider);
        input(provider, mirror, window, WindowEvent::Pointer(Pointer { pos, button, action, mods })).into_iter().collect()
    }

    /// A key: a pane chord acts here (and takes the keys back from a dock),
    /// anything else goes to the window or dock that has the keys.
    pub fn key(&mut self, key: &Key, provider: Option<&ProviderSnapshot>, mirror: &Mirror) -> Vec<Provider> {
        // Alt+Shift+S: the side chat opens or closes (spec 4.4).
        if key.mods == mods::ALT | mods::SHIFT && (key.code == "KeyS" || key.key.eq_ignore_ascii_case("s")) {
            if key.action == KeyAction::Press {
                return vec![Provider::CardAction { window: None, panel: DOCK_TOGGLE, action: u32::from(dock_kind::SIDE_CHAT) }];
            }
            return Vec::new();
        }
        if let Some(chord) = chord(key) {
            if key.action != KeyAction::Release {
                self.dock_focus = None;
                self.act(chord, provider);
            }
            return Vec::new();
        }
        let Some(window) = self.key_target(provider) else { return Vec::new() };
        input(provider, mirror, window, WindowEvent::Key(key.clone())).into_iter().collect()
    }

    pub fn act(&mut self, chord: Chord, provider: Option<&ProviderSnapshot>) -> bool {
        let changed = match chord {
            Chord::Focus(toward) => self.panes.focus_toward(toward, &self.placement),
            Chord::Move(toward) => {
                let Some(window) = self.panes.focused_window() else { return false };
                let mut probe = self.panes.clone();
                match probe.focus_toward(toward, &self.placement).then_some(probe.focused).flatten() {
                    Some(to) => self.panes.move_tab(window, to),
                    None => false,
                }
            }
            Chord::Recent => self.panes.alt_tab(),
            Chord::Tab(step) => self.panes.cycle_tab(step),
            Chord::Split(toward) => match self.panes.focused_window() {
                Some(window) => {
                    let tabs = self.panes.pane_of(window).and_then(|pane| self.panes.pane(pane)).map_or(0, |pane| pane.tabs.len());
                    tabs >= 2 && self.panes.remove(window) && self.panes.split(window, toward)
                }
                None => false,
            },
            Chord::Grow(axis, delta) => match self.panes.focused {
                Some(pane) => self.panes.resize(pane, axis, delta),
                None => false,
            },
        };
        self.place(provider);
        changed
    }

    /// Moves a dragged edge to the pointer: a pane edge to the nearest
    /// grid line, a dock's inner edge likewise.
    fn drag(&mut self, grip: Grip, x: i32, y: i32, provider: Option<&ProviderSnapshot>) {
        let (cell_w, cell_h) = (self.metrics.cell.0 as i32, self.metrics.cell.1 as i32);
        let col = ((x + cell_w / 2) / cell_w.max(1)) as isize;
        let row = ((y - self.metrics.top_bar as i32 + cell_h / 2) / cell_h.max(1)) as isize;
        match grip {
            Grip::Dock(side) => {
                let (cols, rows) = self.grid();
                let cells = match side {
                    Side::Left => col,
                    Side::Right => cols as isize - col,
                    Side::Bottom => rows as isize - row,
                };
                if self.panes.set_dock_size(side, cells.clamp(0, u16::MAX as isize) as u16) {
                    self.place(provider);
                }
            }
            Grip::Pane { pane, axis } => {
                let target = if axis == Axis::Horizontal { col } else { row };
                let edge = |placement: &Placement<u32>| {
                    let rect = placement.panes.iter().find(|placed| placed.pane == pane)?.rect;
                    Some(if axis == Axis::Horizontal { rect.right() } else { rect.bottom() })
                };
                for _ in 0..200 {
                    let Some(at) = edge(&self.placement) else { return };
                    if at == target {
                        break;
                    }
                    let nearer = |now: isize| (target - now).abs() < (target - at).abs();
                    let before = self.panes.clone();
                    let mut moved = false;
                    'ways: for sign in [1, -1] {
                        let mut delta = DRAG_STEP;
                        while delta <= LAYOUT_SCALE as i16 {
                            self.panes = before.clone();
                            if !self.panes.resize(pane, axis, sign * delta) {
                                break;
                            }
                            let (cols, rows) = self.grid();
                            self.panes.place(zydra_layout::Rect::new(0, 0, cols, rows), self.metrics.cell, &mut self.placement);
                            match edge(&self.placement) {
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
                        break;
                    }
                }
                self.place(provider);
            }
        }
    }

    /// Whether `x`, `y` grabs an edge that drags.
    pub fn on_grip(&self, x: i32, y: i32) -> bool {
        self.grip_at(x, y).is_some()
    }

    /// Gives dock `handle` the keys (a click in it the GUI took).
    pub fn focus_dock(&mut self, handle: u32) {
        self.dock_focus = Some(handle);
    }

    /// A press the view took is still down: every pointer event is the
    /// view's until its release, wherever it goes.
    pub fn captured(&self) -> bool {
        self.capture.is_some()
    }

    /// The edge being dragged, if any.
    pub fn dragging(&self) -> bool {
        matches!(self.capture, Some(Capture::Grip(_)))
    }
}

/// The pane of a terminal window.
fn text_pane(provider: Option<&ProviderSnapshot>, window: u32) -> Option<u32> {
    match provider?.window(window)?.content {
        Content::Cells { pane } => Some(pane),
        _ => None,
    }
}

/// A window's or dock's input, naming the revisions drawn.
fn input(provider: Option<&ProviderSnapshot>, mirror: &Mirror, window: u32, event: WindowEvent) -> Option<Provider> {
    let provider = provider?;
    let pane = provider
        .window(window)
        .and_then(|window| match window.content {
            Content::Cells { pane } => mirror.pane(pane).map(|state| state.revision()),
            _ => None,
        })
        .unwrap_or(0);
    Some(Provider::Input(WindowInput { window, revision: provider.revision, pane, event }))
}

/// ZPKM's views the window stacks: the calendar above Brain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ZpkmView {
    Calendar,
    Brain,
}

/// Which ZPKM view a window is, by the app the desktop names it
/// (`calendar` for the Emacs calendar view, `brain` for `zydra brain`).
fn zpkm_view(window: &ProvidedWindow) -> Option<ZpkmView> {
    match window.app.as_str() {
        "calendar" => Some(ZpkmView::Calendar),
        "brain" => Some(ZpkmView::Brain),
        _ => None,
    }
}

/// Windows that get a pane: not a pane's pictures, not a dialog.
fn in_tree(window: &ProvidedWindow) -> bool {
    window.flags & window_flags::OVERLAY == 0 && window.parent.is_none()
}

/// A window's title as its desktop sends it (its app's name when empty).
pub fn title(provider: Option<&ProviderSnapshot>, window: u32) -> String {
    match provider.and_then(|provider| provider.window(window)) {
        Some(window) if window.title.trim().is_empty() => window.app.clone(),
        Some(window) => window.title.clone(),
        None => String::new(),
    }
}

/// The tabs left to right in `strip`: ` title ` (the shown one with its
/// × after), as many as fit.
fn tab_strip(strip: PxRect, tabs: &[(u32, String)], shown: u32, m: Metrics) -> Vec<Tab> {
    let cell_w = m.cell.0 as i32;
    let mut at = strip.x;
    let mut out = Vec::new();
    for (window, title) in tabs {
        let is_shown = *window == shown;
        let room = (strip.right() - at) / cell_w.max(1);
        let close_cells = if is_shown { 2 } else { 0 };
        if room < 4 + close_cells {
            break;
        }
        let label = fit(title, (TAB_COLS as i32).min(room - 2 - close_cells).max(1) as u32);
        let cells = super::font::Fonts::columns(&label) as i32 + 2 + close_cells;
        let rect = PxRect::new(at, strip.y, (cells * cell_w + cell_w / 2) as u32, strip.h);
        let close = is_shown.then(|| PxRect::new(rect.right() - 2 * cell_w - cell_w / 2, strip.y, (2 * cell_w) as u32, strip.h));
        out.push(Tab { window: *window, title: label, rect, close, shown: is_shown });
        at = rect.right();
    }
    out
}

/// Words to lines of at most `cols` cells.
fn wrap(paragraph: &str, cols: u32) -> Vec<String> {
    let width = |text: &str| super::font::Fonts::columns(text);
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

/// `text` cut to `cols` cells with an ellipsis.
pub fn fit(text: &str, cols: u32) -> String {
    use unicode_width::UnicodeWidthChar;
    let total = super::font::Fonts::columns(text);
    if total <= cols {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for character in text.chars() {
        let width = character.width().unwrap_or(0) as u32;
        if used + width + 1 > cols {
            break;
        }
        out.push(character);
        used += width;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests;
