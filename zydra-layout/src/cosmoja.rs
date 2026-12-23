// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja's floating windows. From the guest's
//! `window_manager/workspace_cosmoja.rs` and what it uses of `cosmoja.rs`.
//!
//! Each row keeps a [`FloatWindow`] per window it holds, in thousandths of
//! the work area (`zydra_proto::cosmoja`), also while the desktop tiles, so
//! a switch back restores where the user left them. A window's row is the
//! row whose columns hold it: the plane stays the record of which windows
//! there are and where, and [`Floats`] only adds their floating places.
//! Groups are not stored: windows that share an edge form one ([`groups`]).

use serde::{Deserialize, Serialize};
pub use zydra_proto::cosmoja::snap::{share_edge, split_for_new};
pub use zydra_proto::cosmoja::{Geometry, SCALE, clamp, metrics, min_size};

use crate::geometry::{Placed, Viewport, signed};
use crate::plane::{Column, LAYOUT_SCALE, MIN_COLUMN_WIDTH, Plane, StackWindow, rebalance};
use crate::{AppSize, CornerMask, Rect};

/// How far each window of a cascade lies right of and below the one
/// before, in cells: past the title bar buttons, and the title bar and a
/// row of the window under it.
const CASCADE_STEP: (u16, u16) = (3, 2);
/// The least step across when many windows share a row: one more than the
/// gap a frame on the work area's left edge keeps, so each frame still
/// starts right of the one before.
const CASCADE_LEAST_STEP: u16 = metrics::GAP_COLS + 1;
/// The cells a cascade's windows may cover together, in screens: a window's
/// image is as large as it, and the terminal keeps every one.
const CASCADE_SCREENS: u32 = 6;
/// At most this many windows of a row come over from tiling side by side;
/// more cascade.
const SIDE_BY_SIDE: usize = 3;

/// Which layout the desktop uses. Records from before Cosmoja load as Tiling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutMode {
    #[default]
    Tiling,
    Cosmoja,
}

impl LayoutMode {
    pub fn is_tiling(&self) -> bool {
        *self == Self::Tiling
    }

    pub fn wire(self) -> zydra_proto::cosmoja::LayoutMode {
        match self {
            Self::Tiling => zydra_proto::cosmoja::LayoutMode::TILING,
            Self::Cosmoja => zydra_proto::cosmoja::LayoutMode::COSMOJA,
        }
    }

    /// The wire's mode; unknown values read as `Tiling`.
    pub fn from_wire(mode: zydra_proto::cosmoja::LayoutMode) -> Self {
        if mode == zydra_proto::cosmoja::LayoutMode::COSMOJA { Self::Cosmoja } else { Self::Tiling }
    }
}

/// A floating window's state. Maximised and minimised windows keep their
/// normal geometry to go back to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloatState {
    #[default]
    Normal,
    Maximised,
    Minimised,
}

impl FloatState {
    pub fn wire(self) -> zydra_proto::cosmoja::WindowState {
        use zydra_proto::cosmoja::WindowState;
        match self {
            Self::Normal => WindowState::NORMAL,
            Self::Maximised => WindowState::MAXIMISED,
            Self::Minimised => WindowState::MINIMISED,
        }
    }
}

/// One window's place on its row's Cosmoja space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloatWindow<W> {
    pub app_id: W,
    /// The normal geometry, title bar included.
    pub geometry: Geometry,
    /// Stacking order in the row, higher in front. Unique within a row.
    pub z: u32,
    #[serde(default)]
    pub state: FloatState,
}

impl<W> FloatWindow<W> {
    /// Where it is drawn: the whole work area while maximised.
    pub fn shown(&self) -> Geometry {
        match self.state {
            FloatState::Maximised => Geometry::FULL,
            _ => self.geometry,
        }
    }

    pub fn visible(&self) -> bool {
        self.state != FloatState::Minimised
    }
}

/// The mode and every window's floating place. The guest saves these two
/// fields inside its `CosmojaLayout` (flattened, under the same names).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Floats<W> {
    #[serde(default)]
    pub mode: LayoutMode,
    #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<FloatWindow<W>>,
}

impl<W> Default for Floats<W> {
    fn default() -> Self {
        Self { mode: LayoutMode::Tiling, windows: Vec::new() }
    }
}

impl<W: Copy + Eq> Floats<W> {
    pub fn is_cosmoja(&self) -> bool {
        self.mode == LayoutMode::Cosmoja
    }

    pub fn window(&self, id: W) -> Option<&FloatWindow<W>> {
        self.windows.iter().find(|window| window.app_id == id)
    }

    pub fn window_mut(&mut self, id: W) -> Option<&mut FloatWindow<W>> {
        self.windows.iter_mut().find(|window| window.app_id == id)
    }

    pub fn float_state(&self, id: W) -> Option<FloatState> {
        self.window(id).map(|window| window.state)
    }

    /// Drops the places of windows that are gone and repeats of one window,
    /// and keeps each geometry usable. True when something changed.
    pub fn repair(&mut self, exists: impl Fn(W) -> bool) -> bool {
        let before = self.windows.len();
        let mut seen = Vec::with_capacity(before);
        self.windows.retain(|window| {
            let keep = exists(window.app_id) && !seen.contains(&window.app_id);
            seen.push(window.app_id);
            keep
        });
        let mut changed = self.windows.len() != before;
        for window in &mut self.windows {
            let fixed = clamp(window.geometry, 1, 1);
            changed |= fixed != window.geometry;
            window.geometry = fixed;
        }
        changed
    }

    /// The floating windows of plane row `row`, back to front.
    pub fn in_row<M>(&self, plane: &Plane<W, M>, row: usize) -> Vec<FloatWindow<W>> {
        let mut floats: Vec<FloatWindow<W>> = self
            .windows
            .iter()
            .filter(|window| plane.rows.get(row).is_some_and(|plane_row| plane_row.contains(window.app_id)))
            .copied()
            .collect();
        floats.sort_by_key(|window| window.z);
        floats
    }

    /// Each floating window's group number in its row (0 for none), row
    /// by row, numbers unique across rows.
    pub fn groups_by_window<M>(&self, plane: &Plane<W, M>) -> Vec<(W, u32)> {
        let mut result = Vec::with_capacity(self.windows.len());
        for row in 0..plane.rows.len() {
            let floats = self.in_row(plane, row);
            let base = result.iter().map(|(_, group)| *group).max().unwrap_or(0);
            for (window, group) in floats.iter().zip(groups(&floats)) {
                result.push((window.app_id, if group == 0 { 0 } else { base + group }));
            }
        }
        result
    }

    /// Focuses a window as the guest's `focus_app` does: on the plane, and
    /// under Cosmoja brought to the front.
    pub fn focus<M: Default>(&mut self, plane: &mut Plane<W, M>, id: W) -> bool {
        if !plane.focus(id) {
            return false;
        }
        if self.is_cosmoja() {
            self.raise(id);
        }
        true
    }

    /// Alt+Shift+C both ways. To Cosmoja, a window with a saved place goes
    /// back there and the focused one comes to the front; the caller then
    /// runs [`Self::place_unplaced`] and [`Self::settle`] for the rest, as
    /// the guest's desktop does. To Tiling, each row's windows become
    /// columns ordered by x, and windows of one width at one x stack in one
    /// column (a snapped quarter pair); the floating places stay saved.
    /// False when the mode was already `mode`.
    pub fn set_layout_mode<M: Default>(&mut self, plane: &mut Plane<W, M>, mode: LayoutMode) -> bool {
        if self.mode == mode {
            return false;
        }
        match mode {
            LayoutMode::Cosmoja => {
                self.mode = LayoutMode::Cosmoja;
                if let Some(focused) = plane.focused {
                    self.raise(focused);
                }
            }
            LayoutMode::Tiling => {
                for row in 0..plane.rows.len() {
                    self.columns_from_floats(plane, row);
                }
                self.mode = LayoutMode::Tiling;
            }
        }
        debug_assert!(plane.is_valid());
        true
    }

    /// Rebuilds row `row`'s columns from its windows' floating places.
    /// Windows without one keep their order after the placed ones.
    fn columns_from_floats<M: Default>(&self, plane: &mut Plane<W, M>, row: usize) {
        let ids: Vec<W> = plane.rows[row].windows().collect();
        if ids.is_empty() {
            return;
        }
        let mut placed: Vec<(W, Geometry)> = ids.iter().filter_map(|&id| self.window(id).map(|window| (id, window.geometry))).collect();
        placed.sort_by_key(|(_, geometry)| (geometry.x, geometry.y));
        let unplaced = ids.iter().filter(|&&id| self.window(id).is_none());
        let mut columns: Vec<(i16, u16, Vec<(W, u16)>)> = Vec::new();
        for (id, geometry) in &placed {
            match columns.iter_mut().find(|(x, w, stack)| *x == geometry.x && *w == geometry.w && stack.len() < 3) {
                Some((_, _, stack)) => stack.push((*id, geometry.h)),
                None => columns.push((geometry.x, geometry.w, vec![(*id, geometry.h)])),
            }
        }
        for &id in unplaced {
            columns.push((i16::MAX, LAYOUT_SCALE / 2, vec![(id, LAYOUT_SCALE)]));
        }
        let anchor = plane.rows[row].anchor_x;
        let focused = plane.focused;
        let mut focus_x = None;
        let mut result = Vec::with_capacity(columns.len());
        for (index, (_, width, stack)) in columns.into_iter().enumerate() {
            let virtual_x = anchor.saturating_add(index as i64);
            if stack.iter().any(|(id, _)| Some(*id) == focused) {
                focus_x = Some(virtual_x);
            }
            let mut column = Column {
                virtual_x,
                width_milli: width.clamp(MIN_COLUMN_WIDTH, LAYOUT_SCALE),
                windows: stack.into_iter().map(|(app_id, h)| StackWindow { app_id, height_milli: h.max(1) }).collect(),
            };
            rebalance(&mut column);
            result.push(column);
        }
        let row = &mut plane.rows[row];
        row.columns = result;
        row.anchor_x = focus_x.unwrap_or(anchor);
    }

    /// Drops the places of windows that left the plane and, under Cosmoja,
    /// gives each window without one a place, in the plane's order: the
    /// first window of a row takes the work area; later ones split the
    /// largest visible window of the row while the halves stay large
    /// (`split_for_new`, down to quarters), else open at their own size one
    /// step right of and below the front window. `cols` and `rows` are the
    /// work area in cells. True when something changed.
    pub fn settle<M>(&mut self, plane: &Plane<W, M>, cols: u16, rows: u16) -> bool {
        let order: Vec<W> = plane.windows().collect();
        self.settle_in_order(plane, &order, cols, rows)
    }

    /// [`Self::settle`] with new windows placed in `order` (the guest's app
    /// list); windows of the plane missing from `order` get no place.
    pub fn settle_in_order<M>(&mut self, plane: &Plane<W, M>, order: &[W], cols: u16, rows: u16) -> bool {
        let before = self.windows.len();
        self.windows.retain(|window| plane.contains(window.app_id));
        let mut changed = before != self.windows.len();
        if !self.is_cosmoja() {
            return changed;
        }
        let missing: Vec<W> = order.iter().copied().filter(|&id| self.window(id).is_none()).collect();
        for id in missing {
            let Some((row, _, _)) = plane.locate(id) else { continue };
            let shown: Vec<FloatWindow<W>> =
                self.in_row(plane, row).into_iter().filter(|window| window.state == FloatState::Normal).collect();
            let largest = shown.iter().max_by_key(|window| (u32::from(window.geometry.w) * u32::from(window.geometry.h), window.z));
            let geometry = match largest.and_then(|largest| Some((largest.app_id, split_for_new(largest.geometry, cols, rows)?))) {
                Some((largest, (old, new))) => {
                    if let Some(window) = self.window_mut(largest) {
                        window.geometry = old;
                    }
                    new
                }
                None => match shown.last() {
                    Some(front) => opened_after(front.geometry, cols, rows),
                    None => Geometry::FULL,
                },
            };
            let z = self.top_z() + 1;
            self.windows.push(FloatWindow { app_id: id, geometry, z, state: FloatState::Normal });
            changed = true;
        }
        changed
    }

    /// Places every window that has no floating place yet, under Cosmoja:
    /// what switching from Tiling brings over. A row with no placed window
    /// and at most three to place gets them side by side in equal columns,
    /// in Tiling order; otherwise the row's windows cascade under the ones
    /// placed already, the focused one last, so every title bar's start
    /// shows. `cols` and `rows` are the work area in cells. True when
    /// something changed.
    pub fn place_unplaced<M>(&mut self, plane: &Plane<W, M>, cols: u16, rows: u16) -> bool {
        if !self.is_cosmoja() {
            return false;
        }
        let (cols, rows) = (cols.max(1), rows.max(1));
        let unplaced: Vec<Vec<W>> =
            plane.rows.iter().map(|row| row.windows().filter(|&id| self.window(id).is_none()).collect()).collect();
        let total: usize = unplaced.iter().map(Vec::len).sum();
        if total == 0 {
            return false;
        }
        // Under every window placed so far, the first placed lowest.
        let count = u32::try_from(total).unwrap_or(u32::MAX);
        for window in &mut self.windows {
            window.z = window.z.saturating_add(count);
        }
        let focused = plane.focused;
        let mut z = 0;
        for (row, mut ids) in unplaced.into_iter().enumerate() {
            if ids.is_empty() {
                continue;
            }
            let alone = self.in_row(plane, row).is_empty();
            let fits = usize::from(cols) / ids.len() >= usize::from(metrics::MIN_FRAME_COLS + metrics::GAP_COLS);
            let geometries = if alone && ids.len() <= SIDE_BY_SIDE && fits {
                side_by_side(ids.len())
            } else {
                if let Some(at) = ids.iter().position(|id| Some(*id) == focused) {
                    let id = ids.remove(at);
                    ids.push(id);
                }
                cascade(ids.len(), total, cols, rows)
            };
            for (id, geometry) in ids.into_iter().zip(geometries) {
                z += 1;
                self.windows.push(FloatWindow { app_id: id, geometry, z, state: FloatState::Normal });
            }
        }
        if let Some(focused) = focused {
            self.raise(focused);
        }
        true
    }

    fn top_z(&self) -> u32 {
        self.windows.iter().map(|window| window.z).max().unwrap_or(0)
    }

    /// Puts window `id` in front of the others. True when it moved.
    pub fn raise(&mut self, id: W) -> bool {
        let top = self.top_z();
        let alone_on_top = self.windows.iter().filter(|other| other.z == top).count() == 1;
        let Some(window) = self.window_mut(id) else { return false };
        if window.z == top && alone_on_top {
            return false;
        }
        window.z = top + 1;
        // Keep the numbers small: renumber in order.
        let mut order: Vec<(u32, usize)> = self.windows.iter().enumerate().map(|(i, w)| (w.z, i)).collect();
        order.sort();
        for (z, (_, index)) in order.into_iter().enumerate() {
            self.windows[index].z = z as u32 + 1;
        }
        true
    }

    /// Sets window `id`'s normal geometry, kept usable (`clamp`) with frames
    /// of at least `min` thousandths. A maximised window becomes normal there.
    pub fn set_float_geometry(&mut self, id: W, geometry: Geometry, min: (u16, u16)) -> bool {
        let Some(window) = self.window_mut(id) else { return false };
        let geometry = clamp(geometry, min.0, min.1);
        let state = if window.state == FloatState::Maximised { FloatState::Normal } else { window.state };
        if window.geometry == geometry && window.state == state {
            return false;
        }
        window.geometry = geometry;
        window.state = state;
        true
    }

    /// Sets the geometries of several windows at once (a shared edge's
    /// group), unclamped: the caller kept them within their minimums.
    pub fn set_float_geometries(&mut self, geometries: &[(W, Geometry)]) -> bool {
        let mut changed = false;
        for (id, geometry) in geometries {
            if let Some(window) = self.window_mut(*id)
                && window.geometry != *geometry
            {
                window.geometry = *geometry;
                changed = true;
            }
        }
        changed
    }

    /// Maximises, minimises or restores window `id`. Minimising the focused
    /// window moves focus to the frontmost visible window of its row;
    /// restoring raises and focuses it.
    pub fn set_float_state<M: Default>(&mut self, plane: &mut Plane<W, M>, id: W, state: FloatState) -> bool {
        let Some(window) = self.window_mut(id) else { return false };
        if window.state == state {
            return false;
        }
        window.state = state;
        match state {
            FloatState::Minimised => {
                if plane.focused == Some(id)
                    && let Some((row, _, _)) = plane.locate(id)
                    && let Some(next) = self.in_row(plane, row).into_iter().rev().find(|window| window.visible())
                {
                    self.focus(plane, next.app_id);
                }
            }
            FloatState::Normal | FloatState::Maximised => {
                self.focus(plane, id);
                self.raise(id);
            }
        }
        true
    }

    /// The active row's visible windows by position, left to right then top
    /// to bottom: what focus left and right cycle through.
    pub fn floats_by_position<M>(&self, plane: &Plane<W, M>) -> Vec<W> {
        let mut floats: Vec<FloatWindow<W>> = self.in_row(plane, plane.active_row).into_iter().filter(FloatWindow::visible).collect();
        floats.sort_by_key(|window| (window.shown().x, window.shown().y, window.z));
        floats.into_iter().map(|window| window.app_id).collect()
    }

    /// The active row's visible windows front to back: what cycling by
    /// recency (Alt+Tab) goes through. Focusing raises, so this is the order
    /// they were last used in.
    pub fn floats_by_recency<M>(&self, plane: &Plane<W, M>) -> Vec<W> {
        let mut floats: Vec<FloatWindow<W>> = self.in_row(plane, plane.active_row).into_iter().filter(FloatWindow::visible).collect();
        floats.sort_by_key(|window| std::cmp::Reverse(window.z));
        floats.into_iter().map(|window| window.app_id).collect()
    }
}

/// Windows that share an edge, transitively: each visible, normal window's
/// group number, 0 for one that shares no edge. Two windows share an edge
/// when one's right (bottom) edge is the other's left (top) edge, exactly,
/// and their spans along it overlap.
pub fn groups<W>(windows: &[FloatWindow<W>]) -> Vec<u32> {
    let n = windows.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(parent: &mut [usize], mut at: usize) -> usize {
        while parent[at] != at {
            parent[at] = parent[parent[at]];
            at = parent[at];
        }
        at
    }
    let grouped = |w: &FloatWindow<W>| w.state == FloatState::Normal;
    let mut shares = vec![false; n];
    for a in 0..n {
        for b in a + 1..n {
            if !grouped(&windows[a]) || !grouped(&windows[b]) {
                continue;
            }
            if share_edge(windows[a].geometry, windows[b].geometry).is_some() {
                shares[a] = true;
                shares[b] = true;
                let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
                parent[ra] = rb;
            }
        }
    }
    let mut numbers: Vec<(usize, u32)> = Vec::new();
    (0..n)
        .map(|at| {
            if !shares[at] {
                return 0;
            }
            let r = root(&mut parent, at);
            match numbers.iter().find(|(held, _)| *held == r) {
                Some((_, number)) => *number,
                None => {
                    let number = numbers.len() as u32 + 1;
                    numbers.push((r, number));
                    number
                }
            }
        })
        .collect()
}

/// `count` equal columns across the work area, full height, in
/// thousandths. Frames that share an edge keep the gap between them
/// (`zydra_proto::cosmoja::frame_halves`).
pub fn side_by_side(count: usize) -> Vec<Geometry> {
    let count = u32::try_from(count.max(1)).unwrap_or(u32::MAX);
    let scale = u32::from(SCALE);
    (0..count)
        .map(|index| {
            let (left, right) = (index * scale / count, (index + 1) * scale / count);
            Geometry { x: left as i16, y: 0, w: (right - left) as u16, h: SCALE }
        })
        .collect()
}

/// Where a new window opens that does not split another: three fifths of
/// the work area across and seven tenths down, one step right of and below
/// the front window `front`, back to the work area's left or top edge where
/// it would pass the right or bottom one. `cols` by `rows` is the work area
/// in cells.
fn opened_after(front: Geometry, cols: u16, rows: u16) -> Geometry {
    let (cols, rows) = (u32::from(cols.max(1)), u32::from(rows.max(1)));
    let width = (cols * 3 / 5).max(u32::from(metrics::MIN_FRAME_COLS)).min(cols);
    let height = (rows * 7 / 10).max(u32::from(metrics::MIN_FRAME_ROWS)).min(rows);
    let cell = |milli: i16, of: u32| (u32::from(milli.max(0).unsigned_abs()) * of + u32::from(SCALE) / 2) / u32::from(SCALE);
    let (step_x, step_y) = (u32::from(CASCADE_STEP.0), u32::from(CASCADE_STEP.1));
    let mut x = cell(front.x, cols) + step_x;
    let mut y = cell(front.y, rows) + step_y;
    if x + width > cols {
        x = 0;
    }
    if y + height > rows {
        y = 0;
    }
    let milli = |cells: u32, of: u32| ((cells * u32::from(SCALE) + of / 2) / of) as u16;
    let (left, top) = (milli(x, cols), milli(y, rows));
    let (right, bottom) = (milli(x + width, cols), milli(y + height, rows));
    Geometry { x: left as i16, y: top as i16, w: right - left, h: bottom - top }
}

/// A cascade of `count` windows of one row, back to front, on a work area
/// of `cols` by `rows` cells, with `total` windows placed in all: three
/// fifths of the work area across and seven tenths down, smaller when many
/// share [`CASCADE_SCREENS`] (never under the least frame), each one step
/// right of and below the one before, a new run from the top when one would
/// leave the work area. Every frame lies inside the work area, and each
/// starts right of every earlier one, so no later window covers a title
/// bar's start: when the steps would run past the right edge the windows
/// get narrower, then the steps smaller (down to [`CASCADE_LEAST_STEP`]).
/// Only in a row with more windows than those steps fit does a start wrap
/// round to the left edge again.
pub fn cascade(count: usize, total: usize, cols: u16, rows: u16) -> Vec<Geometry> {
    let (cols, rows) = (cols.max(1), rows.max(1));
    let (full_width, full_height) = (u32::from(cols) * 3 / 5, u32::from(rows) * 7 / 10);
    let share = CASCADE_SCREENS * u32::from(cols) * u32::from(rows) / u32::try_from(total.max(1)).unwrap_or(u32::MAX);
    let scale = (f64::from(share) / f64::from((full_width * full_height).max(1))).sqrt().min(1.0);
    let mut width = ((f64::from(full_width) * scale) as u16).max(metrics::MIN_FRAME_COLS).min(cols);
    let height = ((f64::from(full_height) * scale) as u16).max(metrics::MIN_FRAME_ROWS).min(rows);
    let (mut step_x, step_y) = CASCADE_STEP;
    let later = u32::try_from(count.saturating_sub(1)).unwrap_or(u32::MAX);
    if later * u32::from(step_x) + u32::from(width) > u32::from(cols) {
        let room = u32::from(cols).saturating_sub(later * u32::from(step_x));
        width = (room as u16).max(metrics::MIN_FRAME_COLS).min(cols);
        step_x = (u32::from(cols - width) / later.max(1)).clamp(u32::from(CASCADE_LEAST_STEP), u32::from(step_x)) as u16;
    }
    let room_x = u32::from(cols - width) + 1;
    let run = u32::from((rows - height) / step_y + 1);
    // Thousandths rounded to the nearest, so the frame's cells are the
    // cells asked for; the far edge on its own, so it never passes 1000.
    let milli = |cells: u32, of: u16| ((cells * u32::from(SCALE) + u32::from(of) / 2) / u32::from(of)) as u16;
    (0..u32::try_from(count).unwrap_or(u32::MAX))
        .map(|index| {
            let x = index * u32::from(step_x) % room_x;
            let y = index % run * u32::from(step_y);
            let (left, top) = (milli(x, cols), milli(y, rows));
            let (right, bottom) = (milli(x + u32::from(width), cols), milli(y + u32::from(height), rows));
            Geometry { x: left as i16, y: top as i16, w: right - left, h: bottom - top }
        })
        .collect()
}

/// The Cosmoja work area of a screen in desktop cells: below the top bar,
/// above the dock.
pub fn work_area(size: AppSize) -> zydra_proto::common::Rect {
    zydra_proto::cosmoja::work_area(size.cols, size.rows)
}

/// Where a floating window shows on a screen of `size`, its frame in
/// desktop cells on row 0's space: the work area while maximised.
pub fn frame(geometry: Geometry, state: FloatState, size: AppSize) -> Rect {
    let frame = zydra_proto::cosmoja::window_frame(geometry, state.wire(), work_area(size));
    Rect::new(frame.left as isize, frame.top as isize, frame.width, frame.height)
}

/// The rows of a Cosmoja desktop are separate spaces a screen apart, so
/// switching rows slides one away and none peeks at another.
pub fn row_stride(size: AppSize) -> u16 {
    size.rows.max(1)
}

/// The viewport under Cosmoja (the guest's `Viewport::for_workspace` of a
/// Cosmoja workspace): the work area, rows a screen apart.
pub fn viewport(size: AppSize) -> Viewport {
    let area = work_area(size);
    Viewport {
        inset_x: 0,
        inset_y: area.top.max(0) as u16,
        cols: area.width,
        rows: area.height,
        gap_x: metrics::GAP_COLS,
        row_stride: row_stride(size),
        boxy: false,
    }
}

/// Where the camera should be vertically under Cosmoja: the active row's
/// space. Sideways it stays at 0.
pub fn vertical_target<W, M>(plane: &Plane<W, M>, size: AppSize) -> f64 {
    isize::try_from(plane.active_row).unwrap_or(isize::MAX).saturating_mul(signed(row_stride(size))) as f64
}

/// Cosmoja's scene (the guest's `cosmoja_scene_into`): each row's windows
/// at their floating frames, back to front within the row. A minimised
/// window, and one not placed yet, is out of sight past the right edge.
/// Clears `out` first.
pub fn place<W: Copy + Eq, M>(plane: &Plane<W, M>, floats: &Floats<W>, size: AppSize, row_offset: f64, out: &mut Vec<Placed<W>>) {
    out.clear();
    let row_offset = row_offset.round() as isize;
    let stride = signed(row_stride(size));
    for (row_index, row) in plane.rows.iter().enumerate() {
        let shift = isize::try_from(row_index).unwrap_or(isize::MAX).saturating_mul(stride).saturating_sub(row_offset);
        let in_row = floats.in_row(plane, row_index);
        let hidden = |id| Placed {
            id,
            row: row_index,
            rect: Rect::new(signed(size.cols), shift, 1, 1),
            corners: CornerMask::ALL,
            separator_top: false,
            content_visible: false,
            title_only: false,
        };
        out.extend(row.windows().filter(|id| !in_row.iter().any(|float| float.app_id == *id)).map(hidden));
        for float in &in_row {
            if !float.visible() {
                out.push(hidden(float.app_id));
                continue;
            }
            let mut rect = frame(float.geometry, float.state, size);
            rect.top = rect.top.saturating_add(shift);
            out.push(Placed {
                id: float.app_id,
                row: row_index,
                rect,
                corners: CornerMask::ALL,
                separator_top: false,
                content_visible: true,
                title_only: false,
            });
        }
    }
}
