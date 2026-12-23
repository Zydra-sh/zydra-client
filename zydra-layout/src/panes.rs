// SPDX-License-Identifier: AGPL-3.0-only
//! The pane model (AgentHome v2 spec 8.2), generic over the window id `W`
//! and a dock's panel `D`. The client's pane view runs it (5b's mixed
//! panes and Cosmoja v2, `zydra-client/src/render/mixed.rs`).
//!
//! - A tree of splits and panes. A split lays its children side by side
//!   ([`Axis::Horizontal`]) or top to bottom, each with a share in
//!   thousandths ([`LAYOUT_SCALE`]); a split's child split always runs the
//!   other way. A pane holds one or more windows as tabs, one shown.
//! - Docks: one panel per [`Side`] with a size in cells (the side chat is
//!   the first, 40 columns).
//! - Focus: one focused pane, each pane's shown tab, and every window in
//!   the order it was last focused (Alt+Tab), the focused one first.
//! - [`Style`]: gaps, rounding and the border. Boxy has no gaps, square
//!   corners and one border cell neighbours share.
//!
//! Every operation returns whether the model changed and leaves it as it
//! was when it did not.

use serde::{Deserialize, Serialize};

use crate::geometry::{GAP_PIXELS, gap_cells, signed};
use crate::plane::LAYOUT_SCALE;
use crate::{CornerMask, Rect};

/// A pane's id, unique in its tree and kept while the pane lives.
pub type PaneId = u32;

/// The smallest share a resize leaves a split's child.
pub const MIN_SHARE: u16 = 50;
/// A new side dock's width (the side chat, spec 4.4).
pub const DOCK_COLS: u16 = 40;
/// A bottom dock's height when a dock moves there.
pub const DOCK_ROWS: u16 = 12;
/// A side dock is never narrower: a drag stops here, and a screen that
/// cannot give it this much while keeping [`TREE_MIN_COLS`] shows no dock.
pub const DOCK_MIN_COLS: u16 = 30;
/// The bottom dock's least height, as [`DOCK_MIN_COLS`].
pub const DOCK_MIN_ROWS: u16 = 5;
/// A dock covers at most this much of the screen's width (height for the
/// bottom dock), in thousandths.
pub const DOCK_MAX_MILLI: u16 = 600;
/// Columns the panes keep beside the side docks.
pub const TREE_MIN_COLS: u16 = 20;
/// Rows the panes keep above the bottom dock.
pub const TREE_MIN_ROWS: u16 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Axis {
    /// Children side by side, left to right.
    Horizontal,
    /// Children stacked, top to bottom.
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    fn axis(self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Horizontal,
            Self::Up | Self::Down => Axis::Vertical,
        }
    }

    fn forward(self) -> bool {
        matches!(self, Self::Right | Self::Down)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Left,
    Right,
    /// Between the side docks, under the panes.
    Bottom,
}

impl Side {
    fn min_cells(self) -> u16 {
        if self == Self::Bottom { DOCK_MIN_ROWS } else { DOCK_MIN_COLS }
    }
}

/// How panes and docks look, a setting of the same model (spec 8.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Style {
    /// The gap between neighbours and at the area's edges, rounded to
    /// cells per axis as Tiling's gaps are. With none, neighbours share
    /// their border: their rectangles overlap by `border` cells.
    pub gap_pixels: u32,
    /// Rounded corners on every pane and dock.
    pub rounded: bool,
    /// Border cells around a pane.
    pub border: u16,
}

impl Style {
    /// Today's Tiling look: 16 px gaps and rounded corners.
    pub const TILING: Self = Self { gap_pixels: GAP_PIXELS, rounded: true, border: 1 };
    /// Boxy: no gaps, square corners, one shared border.
    pub const BOXY: Self = Self { gap_pixels: 0, rounded: false, border: 1 };
}

impl Default for Style {
    fn default() -> Self {
        Self::TILING
    }
}

/// A leaf: windows as tabs, `shown` the one drawn (kept while another pane
/// has the focus).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane<W> {
    pub id: PaneId,
    pub tabs: Vec<W>,
    pub shown: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Node<W> {
    Pane(Pane<W>),
    /// Two or more children whose shares add up to [`LAYOUT_SCALE`].
    Split { axis: Axis, children: Vec<Child<W>> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Child<W> {
    /// Thousandths of the split's length, at least 1.
    pub share: u16,
    pub node: Node<W>,
}

/// A docked panel: `cells` columns wide (rows high at the bottom).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dock<D> {
    pub side: Side,
    pub cells: u16,
    pub panel: D,
}

/// One desktop's panes and docks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Panes<W, D> {
    pub root: Option<Node<W>>,
    /// At most one per side.
    pub docks: Vec<Dock<D>>,
    /// The focused pane; `None` only when there are no windows.
    pub focused: Option<PaneId>,
    /// Every window, most recently focused first: the focused pane's shown
    /// window, then Alt+Tab's order.
    pub history: Vec<W>,
    pub style: Style,
}

/// A pane's place on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedPane<W> {
    pub pane: PaneId,
    /// Border included; a tab bar, when `tabs` > 1, is the renderer's to
    /// take from it.
    pub rect: Rect,
    pub corners: CornerMask,
    pub shown: W,
    pub tabs: usize,
    pub focused: bool,
}

/// A dock's place on the screen; docks that got no room are left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedDock {
    pub side: Side,
    pub rect: Rect,
    pub corners: CornerMask,
}

/// The result of [`Panes::place`], kept by the caller between frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement<W> {
    /// What the docks leave the panes.
    pub tree: Rect,
    /// In tree order, left to right and top to bottom.
    pub panes: Vec<PlacedPane<W>>,
    pub docks: Vec<PlacedDock>,
}

impl<W> Default for Placement<W> {
    fn default() -> Self {
        Self { tree: Rect::new(0, 0, 0, 0), panes: Vec::new(), docks: Vec::new() }
    }
}

impl<W: Copy + Eq, D> Default for Panes<W, D> {
    fn default() -> Self {
        Self::new(Style::default())
    }
}

impl<W: Copy + Eq, D> Panes<W, D> {
    pub fn new(style: Style) -> Self {
        Self { root: None, docks: Vec::new(), focused: None, history: Vec::new(), style }
    }

    /// Every pane in tree order.
    pub fn panes(&self) -> Vec<&Pane<W>> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            root.visit(&mut |pane| out.push(pane));
        }
        out
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane<W>> {
        self.panes().into_iter().find(|pane| pane.id == id)
    }

    pub fn pane_of(&self, window: W) -> Option<PaneId> {
        self.panes().into_iter().find(|pane| pane.tabs.contains(&window)).map(|pane| pane.id)
    }

    pub fn contains(&self, window: W) -> bool {
        self.history.contains(&window)
    }

    /// The focused pane's shown window.
    pub fn focused_window(&self) -> Option<W> {
        self.history.first().copied()
    }

    /// Adds `window` as a tab of the focused pane, after its shown tab, and
    /// shows and focuses it; the first window becomes the only pane.
    pub fn add_tab(&mut self, window: W) -> bool {
        if self.contains(window) {
            return false;
        }
        let focused = self.focused;
        match focused.and_then(|id| self.root.as_mut().and_then(|root| root.pane_mut(id))) {
            Some(pane) => {
                pane.shown += 1;
                pane.tabs.insert(pane.shown, window);
            }
            None => {
                let id = self.fresh_id();
                self.root = Some(Node::Pane(Pane { id, tabs: vec![window], shown: 0 }));
                self.focused = Some(id);
            }
        }
        self.touch(window);
        true
    }

    /// Opens `window` in a new pane beside the focused one, toward
    /// `toward`, and focuses it. In a split of that axis the new pane takes
    /// half the focused pane's share; otherwise the two split the focused
    /// pane's place evenly. False when the window is already in the tree,
    /// or the split already holds [`LAYOUT_SCALE`] children.
    pub fn split(&mut self, window: W, toward: Direction) -> bool {
        if self.contains(window) {
            return false;
        }
        let id = self.fresh_id();
        let mut new = Some(Pane { id, tabs: vec![window], shown: 0 });
        match (self.focused, self.root.as_mut()) {
            (Some(target), Some(root)) => {
                if !insert_beside(root, target, toward.axis(), toward.forward(), &mut new) {
                    return false;
                }
            }
            _ => self.root = new.take().map(Node::Pane),
        }
        self.focused = Some(id);
        self.touch(window);
        true
    }

    /// Closes `window`. Its pane shows its most recently focused other
    /// tab; a pane left empty closes and its share goes to the child
    /// before it (after it when it was first), and a split left with one
    /// child gives way to it. When the focused pane closed, focus goes to
    /// the most recently focused window.
    pub fn remove(&mut self, window: W) -> bool {
        let Some(root) = self.root.as_mut() else { return false };
        let was_focused = self.history.first() == Some(&window);
        match detach(root, window, &self.history) {
            Detached::Missing => return false,
            Detached::Emptied => self.root = None,
            Detached::Kept => {}
        }
        self.history.retain(|&other| other != window);
        let focused_alive = self.focused.is_some_and(|id| self.pane(id).is_some());
        if !focused_alive {
            self.focused = None;
            if let Some(&recent) = self.history.first() {
                self.focus_window(recent);
            }
        } else if was_focused && let Some(shown) = self.focused.and_then(|id| self.pane(id)).map(|pane| pane.tabs[pane.shown]) {
            self.touch(shown);
        }
        true
    }

    /// Focuses `window`'s pane and shows it there.
    pub fn focus_window(&mut self, window: W) -> bool {
        let Some(id) = self.pane_of(window) else { return false };
        let changed = self.focused != Some(id) || self.history.first() != Some(&window);
        if let Some(pane) = self.root.as_mut().and_then(|root| root.pane_mut(id))
            && let Some(index) = pane.tabs.iter().position(|&tab| tab == window)
        {
            pane.shown = index;
        }
        self.focused = Some(id);
        self.touch(window);
        changed
    }

    /// Alt+Tab: the window focused before the current one.
    pub fn alt_tab(&mut self) -> bool {
        match self.history.get(1).copied() {
            Some(window) => self.focus_window(window),
            None => false,
        }
    }

    /// Shows the focused pane's next (`step` 1) or previous (-1) tab, wrapping.
    pub fn cycle_tab(&mut self, step: i8) -> bool {
        let focused = self.focused;
        let Some(pane) = focused.and_then(|id| self.root.as_mut().and_then(|root| root.pane_mut(id))) else { return false };
        let count = pane.tabs.len();
        if count < 2 || step == 0 {
            return false;
        }
        let count = isize::try_from(count).expect("tab count fits isize");
        let shown = isize::try_from(pane.shown).expect("tab index fits isize");
        pane.shown = usize::try_from((shown + isize::from(step)).rem_euclid(count)).expect("wrapped tab index is positive");
        let window = pane.tabs[pane.shown];
        self.touch(window);
        true
    }

    /// Moves `window` into pane `to` as its shown tab and focuses it; the
    /// pane it left closes when empty, as in [`Self::remove`].
    pub fn move_tab(&mut self, window: W, to: PaneId) -> bool {
        if self.pane(to).is_none() || self.pane_of(window).is_none_or(|from| from == to) {
            return false;
        }
        let Some(root) = self.root.as_mut() else { return false };
        // Another pane remains, so the root never empties here.
        detach(root, window, &self.history);
        if let Some(pane) = root.pane_mut(to) {
            pane.shown += 1;
            pane.tabs.insert(pane.shown, window);
        }
        self.focused = Some(to);
        self.touch(window);
        true
    }

    /// Moves `window` out of its pane into a new pane beside pane `to`,
    /// toward `toward`, and focuses it (a tab dropped on a pane's edge).
    /// The pane it left closes when empty. False when nothing changed: the
    /// only tab of `to` itself, a pane already there, or either unknown.
    pub fn move_beside(&mut self, window: W, to: PaneId, toward: Direction) -> bool {
        let Some(from) = self.pane_of(window) else { return false };
        let alone = self.pane(from).is_some_and(|pane| pane.tabs.len() == 1);
        if self.pane(to).is_none() || (from == to && alone) {
            return false;
        }
        let before = (self.root.clone(), self.focused, self.history.clone());
        let Some(root) = self.root.as_mut() else { return false };
        // `to` stays: it is another pane, or keeps its other tabs.
        detach(root, window, &self.history);
        let id = self.fresh_id();
        let Some(root) = self.root.as_mut() else { return false };
        let mut new = Some(Pane { id, tabs: vec![window], shown: 0 });
        if insert_beside(root, to, toward.axis(), toward.forward(), &mut new) {
            self.focused = Some(id);
        } else {
            // A split full of children: back in as a tab of `to`.
            if let Some(pane) = root.pane_mut(to) {
                pane.shown += 1;
                pane.tabs.insert(pane.shown, window);
            }
            self.focused = Some(to);
        }
        self.touch(window);
        (self.root.clone(), self.focused, self.history.clone()) != before
    }

    /// Grows `pane` by `delta` thousandths (shrinks when negative) along
    /// `axis`, in the nearest split of that axis around it, taking from the
    /// child after it (before it when it is last). Neither child goes
    /// below [`MIN_SHARE`].
    pub fn resize(&mut self, pane: PaneId, axis: Axis, delta: i16) -> bool {
        match self.root.as_mut() {
            Some(root) => matches!(resize_in(root, pane, axis, delta), Resized::Done(true)),
            None => false,
        }
    }

    /// Focuses the pane next to the focused one toward `toward` in
    /// `placement` (the last [`Self::place`]): of the panes beyond that
    /// edge that overlap it across, the nearest, then the one focused last.
    pub fn focus_toward(&mut self, toward: Direction, placement: &Placement<W>) -> bool {
        let Some(from) = placement.panes.iter().find(|placed| Some(placed.pane) == self.focused) else { return false };
        let slack = if self.style.gap_pixels == 0 { signed(self.style.border) } else { 0 };
        let across = |a: Rect, b: Rect| match toward.axis() {
            Axis::Horizontal => a.top < b.bottom() && b.top < a.bottom(),
            Axis::Vertical => a.left < b.right() && b.left < a.right(),
        };
        let recency = |window: W| self.history.iter().position(|&other| other == window).unwrap_or(usize::MAX);
        let best = placement
            .panes
            .iter()
            .filter(|placed| placed.pane != from.pane && across(placed.rect, from.rect))
            .filter_map(|placed| {
                let (to, at) = (placed.rect, from.rect);
                let distance = match toward {
                    Direction::Right => to.left - (at.right() - slack),
                    Direction::Left => (at.left + slack) - to.right(),
                    Direction::Down => to.top - (at.bottom() - slack),
                    Direction::Up => (at.top + slack) - to.bottom(),
                };
                (distance >= 0).then_some((distance, recency(placed.shown), placed.shown))
            })
            .min_by_key(|&(distance, recency, _)| (distance, recency));
        match best {
            Some((_, _, window)) => self.focus_window(window),
            None => false,
        }
    }

    /// Docks `panel` on `side` at `cells` (at least the side's minimum),
    /// handing back the panel it replaces.
    pub fn set_dock(&mut self, side: Side, panel: D, cells: u16) -> Option<D> {
        let dock = Dock { side, cells: cells.max(side.min_cells()), panel };
        match self.docks.iter_mut().find(|dock| dock.side == side) {
            Some(existing) => Some(std::mem::replace(existing, dock).panel),
            None => {
                self.docks.push(dock);
                None
            }
        }
    }

    pub fn close_dock(&mut self, side: Side) -> Option<D> {
        let index = self.docks.iter().position(|dock| dock.side == side)?;
        Some(self.docks.remove(index).panel)
    }

    pub fn dock(&self, side: Side) -> Option<&Dock<D>> {
        self.docks.iter().find(|dock| dock.side == side)
    }

    /// Moves the dock on `from` to `to`, swapping with a dock there. A dock
    /// that turns between a side and the bottom takes that place's
    /// default size ([`DOCK_COLS`], [`DOCK_ROWS`]).
    pub fn move_dock(&mut self, from: Side, to: Side) -> bool {
        if from == to || self.dock(from).is_none() {
            return false;
        }
        let turn = |dock: &mut Dock<D>, side: Side| {
            if (dock.side == Side::Bottom) != (side == Side::Bottom) {
                dock.cells = if side == Side::Bottom { DOCK_ROWS } else { DOCK_COLS };
            }
            dock.side = side;
        };
        for dock in &mut self.docks {
            if dock.side == from {
                turn(dock, to);
            } else if dock.side == to {
                turn(dock, from);
            }
        }
        true
    }

    /// A drag of the dock on `side`: its size, at least the side's minimum.
    /// The screen's limits apply when placing, so the size survives a
    /// smaller terminal.
    pub fn set_dock_size(&mut self, side: Side, cells: u16) -> bool {
        let Some(dock) = self.docks.iter_mut().find(|dock| dock.side == side) else { return false };
        let cells = cells.max(side.min_cells());
        let changed = dock.cells != cells;
        dock.cells = cells;
        changed
    }

    /// Every split with two or more children of the other axis and shares
    /// adding up to [`LAYOUT_SCALE`]; every pane with a shown tab and an id
    /// of its own; every window once; the focus on a pane; the history
    /// every window once, the focused pane's shown window first; one dock
    /// per side, none below its minimum.
    pub fn is_valid(&self) -> bool {
        let panes = self.panes();
        let structure = self.root.as_ref().is_none_or(|root| root.is_valid(None));
        let mut ids: Vec<PaneId> = panes.iter().map(|pane| pane.id).collect();
        ids.sort_unstable();
        ids.dedup();
        let windows: Vec<W> = panes.iter().flat_map(|pane| pane.tabs.iter().copied()).collect();
        let unique = |list: &[W]| list.iter().enumerate().all(|(index, window)| !list[index + 1..].contains(window));
        let focus = match self.focused.and_then(|id| panes.iter().find(|pane| pane.id == id)) {
            Some(pane) => self.history.first() == pane.tabs.get(pane.shown),
            None => self.focused.is_none() && self.root.is_none(),
        };
        let docks = self.docks.iter().enumerate().all(|(index, dock)| {
            dock.cells >= dock.side.min_cells() && self.docks[index + 1..].iter().all(|other| other.side != dock.side)
        });
        structure
            && ids.len() == panes.len()
            && unique(&windows)
            && unique(&self.history)
            && self.history.len() == windows.len()
            && windows.iter().all(|window| self.history.contains(window))
            && focus
            && docks
    }

    /// Places the docks and panes into `area` (the desktop's area, above
    /// any status bar) for cells of `cell` pixels (width, height). Side
    /// docks run the area's height, the bottom dock between them; each is
    /// at most [`DOCK_MAX_MILLI`] of the area and leaves the panes
    /// [`TREE_MIN_COLS`] and [`TREE_MIN_ROWS`], or is not placed. Clears
    /// `out` first.
    pub fn place(&self, area: Rect, cell: (u32, u32), out: &mut Placement<W>) {
        out.panes.clear();
        out.docks.clear();
        let (gap_x, gap_y) =
            if self.style.gap_pixels == 0 { (0, 0) } else { gap_cells(self.style.gap_pixels, cell.0, cell.1) };
        let shared = -signed(self.style.border);
        let step_x = if gap_x == 0 { shared } else { signed(gap_x) };
        let step_y = if gap_y == 0 { shared } else { signed(gap_y) };
        let corners = if self.style.rounded {
            CornerMask::ALL
        } else {
            CornerMask { top_left: false, top_right: false, bottom_right: false, bottom_left: false, ..CornerMask::ALL }
        };
        let (left, width) = edge_inset(area.left, area.width, gap_x);
        let (top, height) = edge_inset(area.top, area.height, gap_y);
        let mut tree = Rect::new(left, top, width, height);
        let outer = tree;

        for side in [Side::Left, Side::Right, Side::Bottom] {
            let Some(dock) = self.dock(side) else { continue };
            let (whole, room, step) = match side {
                Side::Bottom => (outer.height, signed(tree.height) - step_y - signed(TREE_MIN_ROWS), step_y),
                _ => (outer.width, signed(tree.width) - step_x - signed(TREE_MIN_COLS), step_x),
            };
            let most = (u32::from(whole) * u32::from(DOCK_MAX_MILLI) / u32::from(LAYOUT_SCALE)) as u16;
            let size = dock.cells.min(most);
            if size < side.min_cells() || signed(size) > room {
                continue;
            }
            let taken = u16::try_from(signed(size) + step).unwrap_or(0);
            let rect = match side {
                Side::Left => {
                    let rect = Rect::new(tree.left, tree.top, size, tree.height);
                    tree = Rect::new(tree.left + signed(taken), tree.top, tree.width - taken, tree.height);
                    rect
                }
                Side::Right => {
                    tree.width -= taken;
                    Rect::new(tree.right() + step, tree.top, size, tree.height)
                }
                Side::Bottom => {
                    tree.height -= taken;
                    Rect::new(tree.left, tree.bottom() + step, tree.width, size)
                }
            };
            out.docks.push(PlacedDock { side, rect, corners });
        }

        out.tree = tree;
        if let Some(root) = &self.root {
            root.place(tree, (step_x, step_y), corners, self.focused, &mut out.panes);
        }
    }

    /// One more than the largest pane id.
    fn fresh_id(&self) -> PaneId {
        self.panes().iter().map(|pane| pane.id).max().map_or(1, |id| id + 1)
    }

    /// Puts `window` first in the history.
    fn touch(&mut self, window: W) {
        self.history.retain(|&other| other != window);
        self.history.insert(0, window);
    }
}

/// The edges keep a gap when the axis has room for more than two of them.
fn edge_inset(start: isize, len: u16, gap: u16) -> (isize, u16) {
    if len > gap.saturating_mul(2) { (start + signed(gap), len - 2 * gap) } else { (start, len) }
}

impl<W: Copy + Eq> Node<W> {
    fn visit<'a>(&'a self, each: &mut impl FnMut(&'a Pane<W>)) {
        match self {
            Self::Pane(pane) => each(pane),
            Self::Split { children, .. } => children.iter().for_each(|child| child.node.visit(each)),
        }
    }

    fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane<W>> {
        match self {
            Self::Pane(pane) => (pane.id == id).then_some(pane),
            Self::Split { children, .. } => children.iter_mut().find_map(|child| child.node.pane_mut(id)),
        }
    }

    fn is_valid(&self, parent: Option<Axis>) -> bool {
        match self {
            Self::Pane(pane) => pane.shown < pane.tabs.len(),
            Self::Split { axis, children } => {
                children.len() >= 2
                    && parent != Some(*axis)
                    && children.iter().all(|child| child.share >= 1 && child.node.is_valid(Some(*axis)))
                    && children.iter().map(|child| u32::from(child.share)).sum::<u32>() == u32::from(LAYOUT_SCALE)
            }
        }
    }

    /// Lays the children along the split's axis: `steps` apart (negative:
    /// overlapping by a shared border), each at least one cell when there
    /// is room, the rest by share, rounding by running total so the last
    /// child ends at the rectangle's end.
    fn place(&self, rect: Rect, steps: (isize, isize), corners: CornerMask, focused: Option<PaneId>, out: &mut Vec<PlacedPane<W>>) {
        let (axis, children) = match self {
            Self::Pane(pane) => {
                out.push(PlacedPane {
                    pane: pane.id,
                    rect,
                    corners,
                    shown: pane.tabs[pane.shown],
                    tabs: pane.tabs.len(),
                    focused: focused == Some(pane.id),
                });
                return;
            }
            Self::Split { axis, children } => (*axis, children),
        };
        let (start, len, spaced) = match axis {
            Axis::Horizontal => (rect.left, rect.width, steps.0),
            Axis::Vertical => (rect.top, rect.height, steps.1),
        };
        let count = isize::try_from(children.len()).expect("child count fits isize");
        // Too cramped for a cell each between gaps: the children touch.
        let step = if signed(len) - spaced * (count - 1) >= count { spaced } else { 0 };
        let extent = signed(len) - step * (count - 1);
        let minimum = isize::from(extent >= count);
        let distributable = extent - minimum * count;
        let (mut cumulative, mut assigned, mut at) = (0_isize, 0_isize, start);
        for (index, child) in children.iter().enumerate() {
            cumulative += signed(child.share);
            let end = minimum * (isize::try_from(index).expect("child index fits isize") + 1)
                + distributable * cumulative / signed(LAYOUT_SCALE);
            let size = end - assigned;
            assigned = end;
            let cells = u16::try_from(size).unwrap_or(u16::MAX);
            let child_rect = match axis {
                Axis::Horizontal => Rect::new(at, rect.top, cells, rect.height),
                Axis::Vertical => Rect::new(rect.left, at, rect.width, cells),
            };
            child.node.place(child_rect, steps, corners, focused, out);
            at += size + step;
        }
    }
}

/// Puts `new` beside pane `target`: into `target`'s parent when it splits
/// along `axis`, else in a new split replacing `target`. `forward` puts it
/// after. Takes `new` only when it inserted.
fn insert_beside<W: Copy + Eq>(node: &mut Node<W>, target: PaneId, axis: Axis, forward: bool, new: &mut Option<Pane<W>>) -> bool {
    if matches!(node, Node::Pane(pane) if pane.id == target) {
        let Some(new) = new.take() else { return false };
        let old = std::mem::replace(node, Node::Split { axis, children: Vec::new() });
        let (first, second) = if forward { (old, Node::Pane(new)) } else { (Node::Pane(new), old) };
        *node = Node::Split {
            axis,
            children: vec![
                Child { share: LAYOUT_SCALE - LAYOUT_SCALE / 2, node: first },
                Child { share: LAYOUT_SCALE / 2, node: second },
            ],
        };
        return true;
    }
    let Node::Split { axis: own, children } = node else { return false };
    if *own == axis
        && let Some(index) = children.iter().position(|child| matches!(&child.node, Node::Pane(pane) if pane.id == target))
    {
        if children.len() >= usize::from(LAYOUT_SCALE) {
            return false;
        }
        let Some(new) = new.take() else { return false };
        let share = children[index].share;
        children[index].share = share - share / 2;
        children.insert(index + usize::from(forward), Child { share: share / 2, node: Node::Pane(new) });
        if share / 2 == 0 {
            even_shares(children);
        }
        return true;
    }
    children.iter_mut().any(|child| insert_beside(&mut child.node, target, axis, forward, new))
}

enum Detached {
    Missing,
    /// Taken out; the node is still there.
    Kept,
    /// The node was the window's pane and held nothing else.
    Emptied,
}

/// Takes `window` out of `node`'s tree, closing a pane it empties and a
/// split left with one child; `history` picks a pane's next shown tab.
fn detach<W: Copy + Eq>(node: &mut Node<W>, window: W, history: &[W]) -> Detached {
    match node {
        Node::Pane(pane) => {
            let Some(index) = pane.tabs.iter().position(|&tab| tab == window) else { return Detached::Missing };
            pane.tabs.remove(index);
            if pane.tabs.is_empty() {
                return Detached::Emptied;
            }
            if index == pane.shown {
                let recent = history.iter().find_map(|recent| pane.tabs.iter().position(|tab| tab == recent));
                pane.shown = recent.unwrap_or(index.min(pane.tabs.len() - 1));
            } else if index < pane.shown {
                pane.shown -= 1;
            }
            Detached::Kept
        }
        Node::Split { axis, children } => {
            let axis = *axis;
            let Some((index, detached)) = children.iter_mut().enumerate().find_map(|(index, child)| {
                match detach(&mut child.node, window, history) {
                    Detached::Missing => None,
                    detached => Some((index, detached)),
                }
            }) else {
                return Detached::Missing;
            };
            if let Detached::Kept = detached {
                flatten(axis, children, index);
                return Detached::Kept;
            }
            let gone = children.remove(index);
            let heir = index.saturating_sub(1);
            children[heir].share += gone.share;
            if children.len() == 1 {
                let only = children.remove(0).node;
                *node = only;
            }
            Detached::Kept
        }
    }
}

/// When child `index` of a split along `axis` is a split along the same
/// axis (its own split collapsed to it), its children take its place,
/// sharing its share by theirs.
fn flatten<W>(axis: Axis, children: &mut Vec<Child<W>>, index: usize) {
    if !matches!(&children[index].node, Node::Split { axis: inner, .. } if *inner == axis) {
        return;
    }
    let Child { share, node: Node::Split { children: inner, .. } } = children.remove(index) else { return };
    let (mut cumulative, mut assigned) = (0_u32, 0_u32);
    let scaled: Vec<Child<W>> = inner
        .into_iter()
        .map(|child| {
            cumulative += u32::from(child.share);
            let end = u32::from(share) * cumulative / u32::from(LAYOUT_SCALE);
            let part = end - assigned;
            assigned = end;
            Child { share: part as u16, node: child.node }
        })
        .collect();
    children.splice(index..index, scaled);
    if children.iter().any(|child| child.share == 0) {
        even_shares(children);
    }
}

/// Equal shares, the remainder to the last child.
fn even_shares<W>(children: &mut [Child<W>]) {
    let count = u16::try_from(children.len()).unwrap_or(u16::MAX).max(1);
    let each = LAYOUT_SCALE / count;
    for child in children.iter_mut() {
        child.share = each;
    }
    if let Some(last) = children.last_mut() {
        last.share += LAYOUT_SCALE - each * count;
    }
}

enum Resized {
    Missing,
    /// The pane is below; no split of the axis yet.
    Pending,
    Done(bool),
}

fn resize_in<W>(node: &mut Node<W>, pane: PaneId, axis: Axis, delta: i16) -> Resized {
    let (own, children) = match node {
        Node::Pane(leaf) => return if leaf.id == pane { Resized::Pending } else { Resized::Missing },
        Node::Split { axis, children } => (*axis, children),
    };
    for index in 0..children.len() {
        match resize_in(&mut children[index].node, pane, axis, delta) {
            Resized::Missing => continue,
            Resized::Pending if own == axis => {
                let other = if index + 1 < children.len() { index + 1 } else { index - 1 };
                let (share, neighbour) = (children[index].share, children[other].share);
                let total = share + neighbour;
                let low = MIN_SHARE.min(share);
                let high = total - MIN_SHARE.min(neighbour);
                let wanted = (i32::from(share) + i32::from(delta)).clamp(i32::from(low), i32::from(high)) as u16;
                children[index].share = wanted;
                children[other].share = total - wanted;
                return Resized::Done(wanted != share);
            }
            result => return result,
        }
    }
    Resized::Missing
}
