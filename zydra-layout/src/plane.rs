// SPDX-License-Identifier: AGPL-3.0-only
//! Tiling's plane: rows stacked vertically, each a strip of columns, each
//! column a stack of windows. From the guest's `window_manager/workspace.rs`
//! (`WorkspaceRow`, `WorkspaceColumn`, `StackWindow` and the operations on
//! them); the guest's `Workspace` keeps its apps and holds a
//! `Plane<Uuid, GuestRow>`.
//!
//! Directions are `-1` (left, up) and `1` (right, down). Every operation
//! returns whether the plane changed, and leaves it as it was when it did not.

use serde::{Deserialize, Serialize};

use crate::AppSize;
use crate::geometry::{Viewport, place};

/// Widths and stack heights are thousandths of the viewport.
pub const LAYOUT_SCALE: u16 = 1000;
/// The narrowest a column gets, in thousandths of the viewport.
pub const MIN_COLUMN_WIDTH: u16 = 250;

/// The smallest height a window of a stack of `members` may take when the
/// stack shares `rows` rows, or None when such a stack does not resize: only
/// stacks of two or three resize, and each member keeps at least two rows.
fn stack_min_height(rows: u16, members: usize) -> Option<u16> {
    let members = u16::try_from(members).ok().filter(|members| (2..=3).contains(members))?;
    let distributable = rows.saturating_sub(members);
    (distributable >= 2 * members).then(|| {
        MIN_COLUMN_WIDTH.max((2_u32 * u32::from(LAYOUT_SCALE)).div_ceil(u32::from(distributable)) as u16)
    })
}

/// One window of a column's stack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackWindow<W> {
    pub app_id: W,
    /// Its share of the column's height, in thousandths.
    pub height_milli: u16,
}

/// One column of a row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column<W> {
    pub virtual_x: i64,
    /// In thousandths of the viewport's width.
    pub width_milli: u16,
    pub windows: Vec<StackWindow<W>>,
}

impl<W> Column<W> {
    /// A full-width column holding one window.
    pub fn single(virtual_x: i64, app_id: W) -> Self {
        Self { virtual_x, width_milli: LAYOUT_SCALE, windows: vec![StackWindow { app_id, height_milli: LAYOUT_SCALE }] }
    }
}

/// One workspace row. `meta` is what the desktop keeps beside the plane
/// (the guest's id, name, accent and repository; the local server's name
/// and accent); it is flattened, so a row saves as one JSON object with
/// the guest's field names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row<W, M> {
    #[serde(flatten)]
    pub meta: M,
    /// A row made by [`Plane::create_row`] is not established until a
    /// window lands in it; an empty row that is not established goes when
    /// the user leaves it ([`Plane::remove_empty_active_row`]). Only an
    /// established row may hold windows.
    pub established: bool,
    pub remembered_focus: Option<W>,
    #[serde(default)]
    pub anchor_x: i64,
    pub columns: Vec<Column<W>>,
}

impl<W, M> Row<W, M> {
    /// An established row with no windows.
    pub fn empty(meta: M, anchor_x: i64) -> Self {
        Self { meta, established: true, remembered_focus: None, anchor_x, columns: Vec::new() }
    }

    pub fn contains(&self, id: W) -> bool
    where
        W: Copy + Eq,
    {
        self.columns.iter().any(|column| column.windows.iter().any(|window| window.app_id == id))
    }

    /// Its windows, column by column, top to bottom.
    pub fn windows(&self) -> impl Iterator<Item = W> + '_
    where
        W: Copy,
    {
        self.columns.iter().flat_map(|column| column.windows.iter().map(|window| window.app_id))
    }
}

/// Every row, the active one and the focused window. The focused window
/// may sit in another row while the active row is empty; it is None only
/// when the plane holds no window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plane<W, M> {
    pub rows: Vec<Row<W, M>>,
    pub active_row: usize,
    pub focused: Option<W>,
    /// Boxy, a Tiling setting: tiles meet edge to edge, square, one
    /// thin line between neighbours ([`crate::geometry::place`]). The
    /// owner of the plane sets it from its settings; it is not saved
    /// with the plane.
    #[serde(skip)]
    pub boxy: bool,
}

/// What [`Plane::step_row`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowStep {
    /// Focus (or the focused window) went to the neighbouring row.
    Moved,
    /// Past the last row a new one opened. `above`: it opened above the
    /// first row, so every row moved down by one row stride and the caller
    /// shifts its camera by as much to keep the view still.
    Created { above: bool },
    /// Nothing there: the caller bounces.
    Edge,
}

fn adjacent_index(index: usize, len: usize, direction: i8) -> Option<usize> {
    match direction {
        -1 => index.checked_sub(1),
        1 => index.checked_add(1).filter(|&next| next < len),
        _ => None,
    }
}

fn column_center<W>(column: &Column<W>) -> i128 {
    i128::from(column.virtual_x) * i128::from(LAYOUT_SCALE) * 2 + i128::from(column.width_milli)
}

fn column_insertion_index<W>(columns: &[Column<W>], center: i128) -> usize {
    columns.iter().position(|column| column_center(column) > center).unwrap_or(columns.len())
}

/// Brings a column's heights back to a sum of [`LAYOUT_SCALE`], each at
/// least 1, keeping their proportions. Returns whether any changed.
pub fn rebalance<W>(column: &mut Column<W>) -> bool {
    let mut changed = false;
    let total = column.windows.iter().map(|window| u64::from(window.height_milli)).sum::<u64>();
    let mut assigned = 0_u64;
    for window in &mut column.windows {
        let height = u64::from(window.height_milli) * u64::from(LAYOUT_SCALE) / total;
        changed |= u64::from(window.height_milli) != height;
        window.height_milli = height as u16;
        assigned += height;
    }
    let remainder = usize::try_from(u64::from(LAYOUT_SCALE) - assigned).expect("layout remainder fits usize");
    for window in column.windows.iter_mut().take(remainder) {
        window.height_milli += 1;
        changed = true;
    }

    let mut missing = 0_u16;
    for window in &mut column.windows {
        if window.height_milli == 0 {
            window.height_milli = 1;
            missing += 1;
            changed = true;
        }
    }
    for window in &mut column.windows {
        let deduction = window.height_milli.saturating_sub(1).min(missing);
        window.height_milli -= deduction;
        missing -= deduction;
        if missing == 0 {
            break;
        }
    }
    changed
}

impl<W: Copy + Eq, M: Default> Default for Plane<W, M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<W: Copy + Eq, M: Default> Plane<W, M> {
    /// One empty established row, nothing focused.
    pub fn new() -> Self {
        Self { rows: vec![Row::empty(M::default(), 0)], active_row: 0, focused: None, boxy: false }
    }

    /// A new row above (-1) or below (1) the active one holding `left` and
    /// `right` side by side at half width each, `right` focused (the guest's
    /// `insert_pair_in_new_row`; the caller names the row).
    pub fn insert_pair_in_new_row(&mut self, direction: i8, left: W, right: W) -> bool {
        if !matches!(direction, -1 | 1) || left == right || self.contains(left) || self.contains(right) {
            return false;
        }
        if !self.create_row(direction, false) {
            return false;
        }
        let row = &mut self.rows[self.active_row];
        row.established = true;
        row.remembered_focus = Some(right);
        let anchor = row.anchor_x;
        row.columns = vec![
            Column { virtual_x: anchor, width_milli: LAYOUT_SCALE / 2, windows: vec![StackWindow { app_id: left, height_milli: LAYOUT_SCALE }] },
            Column {
                virtual_x: anchor.saturating_add(1),
                width_milli: LAYOUT_SCALE / 2,
                windows: vec![StackWindow { app_id: right, height_milli: LAYOUT_SCALE }],
            },
        ];
        row.anchor_x = anchor.saturating_add(1);
        self.focused = Some(right);
        debug_assert!(self.is_valid());
        true
    }

    /// Alt+J/K and Alt+Shift+J/K as the guest's `change_row` runs them:
    /// focus (or, with `carry`, move the focused window) to the neighbouring
    /// row; past the first or last row a new row opens when the active row
    /// keeps a window. `origin` is the window focus came from into this row
    /// (the guest's return target); it wins in the row it is in.
    pub fn step_row(&mut self, direction: i8, carry: bool, origin: Option<W>) -> RowStep {
        if !matches!(direction, -1 | 1) {
            return RowStep::Edge;
        }
        let missing = match direction {
            -1 => self.active_row == 0,
            _ => self.active_row.saturating_add(1) >= self.rows.len(),
        };
        let previous_focus = self.active();
        let changed =
            if carry { self.move_focused_to_row(direction) } else { self.focus_row_returning(direction, origin) };
        if changed {
            return RowStep::Moved;
        }
        let row_windows: usize = self.rows[self.active_row].columns.iter().map(|column| column.windows.len()).sum();
        let keeps_window = if carry { previous_focus.is_some() && row_windows > 1 } else { row_windows > 0 };
        let previous_rows = self.rows.len();
        if missing && keeps_window && self.create_row(direction, carry) {
            return RowStep::Created { above: direction < 0 && self.rows.len() > previous_rows };
        }
        RowStep::Edge
    }

    /// A new row above (-1) or below (1) the active one, focused: empty and
    /// not established, or holding the focused window when `move_focused`.
    /// Its `meta` is `M::default()`; the caller names it.
    pub fn create_row(&mut self, direction: i8, move_focused: bool) -> bool {
        if self.active_row >= self.rows.len() {
            return false;
        }
        let departed = self.active_row;
        let insertion_index = match direction {
            -1 => self.active_row,
            1 => self.active_row + 1,
            _ => return false,
        };
        let focused_location = self.focused.and_then(|id| self.locate(id));
        let anchor_x = focused_location
            .filter(|&(row_index, _, _)| row_index == self.active_row)
            .map(|(_, column_index, _)| self.rows[self.active_row].columns[column_index].virtual_x)
            .unwrap_or(self.rows[self.active_row].anchor_x);

        let columns = if move_focused {
            let Some((source_row, source_column, source_window)) = focused_location else {
                return false;
            };
            if source_row != self.active_row {
                return false;
            }
            let width_milli = self.rows[source_row].columns[source_column].width_milli;
            let window = self.take_window(source_row, source_column, source_window);
            vec![Column { virtual_x: anchor_x, width_milli, windows: vec![window] }]
        } else {
            Vec::new()
        };
        self.rows.insert(
            insertion_index,
            Row { meta: M::default(), established: !columns.is_empty(), remembered_focus: None, anchor_x, columns },
        );
        self.active_row = insertion_index;
        let departed = if insertion_index <= departed { departed + 1 } else { departed };
        self.remember_focus();
        self.prune_departed_row(departed);
        debug_assert!(self.is_valid());
        true
    }
}

impl<W: Copy + Eq, M> Plane<W, M> {
    /// Every window, row by row, column by column, top to bottom.
    pub fn windows(&self) -> impl Iterator<Item = W> + '_ {
        self.rows.iter().flat_map(Row::windows)
    }

    pub fn contains(&self, id: W) -> bool {
        self.locate(id).is_some()
    }

    /// The window's row, column and place in the stack.
    pub fn locate(&self, id: W) -> Option<(usize, usize, usize)> {
        self.rows.iter().enumerate().find_map(|(row_index, row)| {
            row.columns.iter().enumerate().find_map(|(column_index, column)| {
                column
                    .windows
                    .iter()
                    .position(|window| window.app_id == id)
                    .map(|window_index| (row_index, column_index, window_index))
            })
        })
    }

    /// The focused window when it is in the active row (the guest's
    /// `active_app_id`): the one keys go to and the camera follows.
    pub fn active(&self) -> Option<W> {
        let focused = self.focused?;
        self.locate(focused).is_some_and(|(row, _, _)| row == self.active_row).then_some(focused)
    }

    /// The plane's invariants (the guest's `layout_is_valid` less its app
    /// list): rows and the active row exist, an empty-established rule,
    /// remembered focus inside its row, widths in range, heights summing
    /// to [`LAYOUT_SCALE`], every window once, the focus in the active row
    /// unless that row is empty, and a focus whenever there is a window.
    pub fn is_valid(&self) -> bool {
        if self.rows.is_empty() || self.active_row >= self.rows.len() {
            return false;
        }
        if self.rows.iter().any(|row| {
            (!row.established && !row.columns.is_empty()) || row.remembered_focus.is_some_and(|id| !row.contains(id))
        }) {
            return false;
        }
        let mut placed: Vec<W> = Vec::new();
        for column in self.rows.iter().flat_map(|row| &row.columns) {
            if !(MIN_COLUMN_WIDTH..=LAYOUT_SCALE).contains(&column.width_milli)
                || column.windows.is_empty()
                || column.windows.iter().map(|window| u64::from(window.height_milli)).sum::<u64>() != u64::from(LAYOUT_SCALE)
            {
                return false;
            }
            for window in &column.windows {
                if window.height_milli == 0 || placed.contains(&window.app_id) {
                    return false;
                }
                placed.push(window.app_id);
            }
        }
        match self.focused {
            None => placed.is_empty(),
            Some(focused) => {
                placed.contains(&focused)
                    && (self.rows[self.active_row].columns.is_empty()
                        || self.locate(focused).is_some_and(|(row, _, _)| row == self.active_row))
            }
        }
    }

    fn remember_focus(&mut self) -> bool {
        let focused = self.focused;
        let active = self.active_row;
        let mut changed = false;
        for (index, row) in self.rows.iter_mut().enumerate() {
            let remembered = if index == active && focused.is_some_and(|id| row.contains(id)) {
                focused
            } else {
                row.remembered_focus.filter(|&id| row.contains(id))
            };
            changed |= row.remembered_focus != remembered;
            row.remembered_focus = remembered;
        }
        changed
    }

    /// Workspaces are never sparse: a row left empty collapses as soon as
    /// focus leaves it. `departed` is the index the row focus left has now.
    fn prune_departed_row(&mut self, departed: usize) {
        if departed == self.active_row || self.rows.len() == 1 {
            return;
        }
        if self.rows.get(departed).is_some_and(|row| row.columns.is_empty()) {
            self.rows.remove(departed);
            if departed < self.active_row {
                self.active_row -= 1;
            }
        }
    }

    /// Focuses the window and the row it is on; the row scrolls to it.
    pub fn focus(&mut self, id: W) -> bool {
        let Some((row, column, _)) = self.locate(id) else {
            return false;
        };
        let departed = self.active_row;
        self.focused = Some(id);
        self.active_row = row;
        self.rows[row].anchor_x = self.rows[row].columns[column].virtual_x;
        self.remember_focus();
        self.prune_departed_row(departed);
        debug_assert!(self.is_valid());
        true
    }

    /// A new full-width column right of the focused one (or the first of an
    /// empty active row, at its anchor), focused (the guest's
    /// `insert_app_near_focus`).
    pub fn insert_near_focus(&mut self, id: W) -> bool {
        if self.contains(id) {
            return false;
        }
        let active = self.active_row;
        let (column_index, virtual_x) = if self.rows[active].columns.is_empty() {
            (0, self.rows[active].anchor_x)
        } else {
            let Some((row_index, focused_column, _)) = self.focused.and_then(|focused| self.locate(focused)) else {
                return false;
            };
            if row_index != active {
                return false;
            }
            (focused_column + 1, self.rows[row_index].columns[focused_column].virtual_x.saturating_add(1))
        };
        let row = &mut self.rows[active];
        row.columns.insert(column_index, Column::single(virtual_x, id));
        row.anchor_x = virtual_x;
        row.established = true;
        row.remembered_focus = Some(id);
        self.focused = Some(id);
        debug_assert!(self.is_valid());
        true
    }

    /// Takes the window out. When it had the focus, the focus goes to its
    /// stack neighbour below (else above), else the first window of the next
    /// column, else of the one before; else to the first window left in the
    /// plane. See [`Self::remove_or`].
    pub fn remove(&mut self, id: W) -> bool {
        self.remove_or(id, |plane| plane.windows().next())
    }

    /// [`Self::remove`] with the caller's last resort for the focus, asked
    /// after the window is out: the guest gives the app at the removed app's
    /// index in its app list.
    pub fn remove_or(&mut self, id: W, fallback: impl FnOnce(&Self) -> Option<W>) -> bool {
        let Some((row, column, window)) = self.locate(id) else {
            return false;
        };
        let previous_focus = self.focused.filter(|&focused| focused != id);
        let source_focus = (self.focused == Some(id) && row == self.active_row)
            .then(|| {
                let columns = &self.rows[row].columns;
                let windows = &columns[column].windows;
                windows
                    .get(window + 1)
                    .or_else(|| window.checked_sub(1).and_then(|index| windows.get(index)))
                    .map(|window| window.app_id)
                    .or_else(|| columns.get(column + 1).and_then(|column| column.windows.first()).map(|window| window.app_id))
                    .or_else(|| {
                        column
                            .checked_sub(1)
                            .and_then(|index| columns.get(index))
                            .and_then(|column| column.windows.first())
                            .map(|window| window.app_id)
                    })
            })
            .flatten();
        let windows = &mut self.rows[row].columns[column].windows;
        windows.remove(window);
        if windows.is_empty() {
            self.rows[row].columns.remove(column);
        } else {
            rebalance(&mut self.rows[row].columns[column]);
        }
        self.focused = source_focus.or(previous_focus).or_else(|| fallback(self)).filter(|&focused| self.contains(focused));
        if !self.rows[self.active_row].columns.is_empty()
            && let Some((row, _, _)) = self.focused.and_then(|focused| self.locate(focused))
        {
            self.active_row = row;
        }
        self.remember_focus();
        debug_assert!(self.is_valid());
        true
    }

    /// Alt+H/L: focus the column to the left or right, the member of its
    /// stack whose middle is nearest the focused window's (the guest's
    /// `move_focus`). False when nothing is focused in the active row or no
    /// column lies that way: the caller bounces.
    pub fn focus_column(&mut self, direction: i8, size: AppSize) -> bool {
        let Some(focused) = self.active() else {
            return false;
        };
        let Some((row, column, _)) = self.locate(focused) else {
            return false;
        };
        let columns = &self.rows[row].columns;
        let Some(next_column) = adjacent_index(column, columns.len(), direction) else {
            return false;
        };
        let mut scene = Vec::new();
        place(self, size, 0.0, 0.0, &mut scene);
        let center = |rect: crate::Rect| rect.top.saturating_mul(2).saturating_add(rect.height as isize);
        let Some(source_center) = scene.iter().find(|placed| placed.id == focused).map(|placed| center(placed.rect)) else {
            return false;
        };
        let next = columns[next_column]
            .windows
            .iter()
            .filter_map(|window| scene.iter().find(|placed| placed.id == window.app_id))
            .min_by_key(|placed| center(placed.rect).abs_diff(source_center))
            .map(|placed| placed.id);
        next.is_some_and(|next| self.focus(next))
    }

    /// Alt+Shift+H/L: the guest's `MoveLeft`/`MoveRight`, which is
    /// [`Self::extract_focused`]: a lone window swaps columns with its
    /// neighbour, a stacked one leaves its stack for a new column that way.
    pub fn move_column(&mut self, direction: i8) -> bool {
        self.extract_focused(direction)
    }

    /// Moves one row up (-1) or down (1).
    pub fn focus_row(&mut self, direction: i8) -> bool {
        self.focus_row_returning(direction, None)
    }

    /// Moves one row up (-1) or down (1). `origin` is the window the focused
    /// one was reached from; it wins when it is in the target row. The
    /// target row's last focused window is the fallback, then the nearest
    /// column.
    pub fn focus_row_returning(&mut self, direction: i8, origin: Option<W>) -> bool {
        if self.active_row >= self.rows.len() {
            return false;
        }
        let Some(target_row) = adjacent_index(self.active_row, self.rows.len(), direction) else {
            return false;
        };
        self.focus_row_index(target_row, origin)
    }

    /// Goes to row `index`, however far (the guest's `focus_row_id`, a
    /// click on a row). False when it is the active row or not there.
    pub fn focus_row_at(&mut self, index: usize) -> bool {
        index != self.active_row && index < self.rows.len() && self.focus_row_index(index, None)
    }

    fn focus_row_index(&mut self, target_row: usize, origin: Option<W>) -> bool {
        let departed = self.active_row;
        if let Some(id) = origin
            .filter(|&id| self.locate(id).is_some_and(|(row, _, _)| row == target_row))
            .or(self.rows[target_row].remembered_focus)
        {
            return self.focus(id);
        }
        let source_center = self
            .focused
            .and_then(|id| self.locate(id))
            .filter(|&(row_index, _, _)| row_index == self.active_row)
            .map(|(_, column_index, _)| column_center(&self.rows[self.active_row].columns[column_index]))
            .unwrap_or_else(|| {
                i128::from(self.rows[self.active_row].anchor_x) * i128::from(LAYOUT_SCALE) * 2 + i128::from(LAYOUT_SCALE)
            });

        let mut best = None;
        for column in &self.rows[target_row].columns {
            let Some(window) = column.windows.first() else {
                continue;
            };
            let distance = (column_center(column) - source_center).abs();
            if best.as_ref().is_none_or(|&(best_distance, _, _)| distance < best_distance) {
                best = Some((distance, window.app_id, column.virtual_x));
            }
        }
        let Some((_, app_id, anchor_x)) = best else {
            self.active_row = target_row;
            self.prune_departed_row(departed);
            debug_assert!(self.is_valid());
            return true;
        };
        self.focused = Some(app_id);
        self.rows[target_row].anchor_x = anchor_x;
        self.active_row = target_row;
        self.remember_focus();
        self.prune_departed_row(departed);
        debug_assert!(self.is_valid());
        true
    }

    /// Deletes row `index`; its windows move to the end of the row above
    /// it, or below it for the first row, in their order. The neighbour
    /// becomes the active row when the deleted one was. False for the only
    /// row or an index past the last (the guest's `remove_row`).
    pub fn remove_row(&mut self, index: usize) -> bool {
        if index >= self.rows.len() || self.rows.len() == 1 {
            return false;
        }
        let neighbour = if index > 0 { index - 1 } else { index + 1 };
        let removed = std::mem::take(&mut self.rows[index].columns);
        let target = &mut self.rows[neighbour];
        if !removed.is_empty() {
            let base = target.columns.iter().map(|column| column.virtual_x).max().map_or(target.anchor_x, |x| x.saturating_add(1));
            let first = removed.iter().map(|column| column.virtual_x).min().unwrap_or(0);
            for mut column in removed {
                column.virtual_x = base.saturating_add(column.virtual_x.saturating_sub(first));
                target.columns.push(column);
            }
            target.established = true;
        }
        let was_active = index == self.active_row;
        self.rows.remove(index);
        let neighbour = if neighbour > index { neighbour - 1 } else { neighbour };
        if index < self.active_row {
            self.active_row -= 1;
        }
        if was_active {
            self.active_row = neighbour;
        }
        // The focus stays in the active row: the moved focused window, the
        // row's last focused one, else its first.
        let active = self.active_row;
        let row = &self.rows[active];
        if !self.focused.is_some_and(|id| row.contains(id)) {
            let next = row
                .remembered_focus
                .filter(|&id| row.contains(id))
                .or_else(|| row.columns.first().and_then(|column| column.windows.first()).map(|window| window.app_id));
            if next.is_some() {
                self.focused = next;
            }
        }
        if was_active && let Some((_, column, _)) = self.focused.and_then(|id| self.locate(id)).filter(|(row, _, _)| *row == active) {
            self.rows[active].anchor_x = self.rows[active].columns[column].virtual_x;
        }
        self.remember_focus();
        debug_assert!(self.is_valid());
        true
    }

    /// Leaves the active row when it is empty and was never established,
    /// for the row below, else the one above.
    pub fn remove_empty_active_row(&mut self) -> bool {
        if self.rows.len() == 1 || self.rows[self.active_row].established || !self.rows[self.active_row].columns.is_empty() {
            return false;
        }
        let direction = if self.active_row + 1 < self.rows.len() { 1 } else { -1 };
        self.focus_row(direction)
    }

    /// Alt+Shift+J/K: the focused window (alone, out of its stack) to the
    /// neighbouring row, at its column's place and width.
    pub fn move_focused_to_row(&mut self, direction: i8) -> bool {
        let Some(target_row) = adjacent_index(self.active_row, self.rows.len(), direction) else {
            return false;
        };
        let Some(app_id) = self.focused else {
            return false;
        };
        let Some((source_row, source_column, source_window)) = self.locate(app_id) else {
            return false;
        };
        if source_row != self.active_row {
            return false;
        }

        let source = &self.rows[source_row].columns[source_column];
        let virtual_x = source.virtual_x;
        let width_milli = source.width_milli;
        let destination_index = column_insertion_index(&self.rows[target_row].columns, column_center(source));
        let window = self.take_window(source_row, source_column, source_window);
        self.rows[target_row].columns.insert(destination_index, Column { virtual_x, width_milli, windows: vec![window] });
        self.rows[target_row].established = true;
        self.rows[target_row].anchor_x = virtual_x;
        let departed = self.active_row;
        self.active_row = target_row;
        self.remember_focus();
        self.prune_departed_row(departed);
        debug_assert!(self.is_valid());
        true
    }

    /// Takes a window out of its column (the column goes when it was its
    /// last), full height.
    fn take_window(&mut self, row: usize, column: usize, window: usize) -> StackWindow<W> {
        let columns = &mut self.rows[row].columns;
        let mut taken = if columns[column].windows.len() == 1 {
            columns.remove(column).windows.remove(window)
        } else {
            let taken = columns[column].windows.remove(window);
            rebalance(&mut columns[column]);
            taken
        };
        taken.height_milli = LAYOUT_SCALE;
        taken
    }

    /// The narrowest a column may be at `size` (a quarter of the viewport,
    /// and at least four cells) and the width two neighbours fit in side by
    /// side (the viewport less the gap between them), in milli.
    fn width_limits(&self, size: AppSize) -> Option<(u16, u16)> {
        let viewport = Viewport::for_plane(self, size);
        if viewport.cols == 0 {
            return None;
        }
        let minimum = MIN_COLUMN_WIDTH
            .max((4_u32 * u32::from(LAYOUT_SCALE)).div_ceil(u32::from(viewport.cols)).min(u32::from(u16::MAX)) as u16);
        let gap = (u32::from(viewport.gap_x) * u32::from(LAYOUT_SCALE))
            .div_ceil(u32::from(viewport.cols))
            .min(u32::from(u16::MAX)) as u16;
        (minimum <= LAYOUT_SCALE).then_some((minimum, LAYOUT_SCALE.saturating_sub(gap)))
    }

    /// Sets the width of the column holding `id`, kept between the
    /// narrowest width and the whole viewport.
    pub fn set_column_width(&mut self, id: W, width: u16, size: AppSize) -> bool {
        let Some((minimum, _)) = self.width_limits(size) else {
            return false;
        };
        let Some((row, column, _)) = self.locate(id) else {
            return false;
        };
        let width = width.clamp(minimum, LAYOUT_SCALE);
        let current = &mut self.rows[row].columns[column].width_milli;
        if *current == width {
            return false;
        }
        *current = width;
        debug_assert!(self.is_valid());
        true
    }

    /// Moves the gap after the column holding `left`: that column takes
    /// `width` and the next column of its row the rest of the pair's total,
    /// each kept between the narrowest width and the whole viewport.
    pub fn set_column_pair(&mut self, left: W, width: u16, size: AppSize) -> bool {
        let Some((minimum, _)) = self.width_limits(size) else {
            return false;
        };
        let Some((row, column, _)) = self.locate(left) else {
            return false;
        };
        let columns = &mut self.rows[row].columns;
        if column + 1 >= columns.len() {
            return false;
        }
        let total = columns[column].width_milli + columns[column + 1].width_milli;
        let low = minimum.max(total.saturating_sub(LAYOUT_SCALE));
        let high = LAYOUT_SCALE.min(total.saturating_sub(minimum));
        if low > high {
            return false;
        }
        let width = width.clamp(low, high);
        if columns[column].width_milli == width {
            return false;
        }
        columns[column].width_milli = width;
        columns[column + 1].width_milli = total - width;
        debug_assert!(self.is_valid());
        true
    }

    /// Sets the column holding `left` to `widths.0` and the next column of
    /// its row to `widths.1`, each kept between the narrowest width and the
    /// whole viewport.
    pub fn set_column_widths(&mut self, left: W, widths: (u16, u16), size: AppSize) -> bool {
        let Some((minimum, _)) = self.width_limits(size) else {
            return false;
        };
        let Some((row, column, _)) = self.locate(left) else {
            return false;
        };
        let columns = &mut self.rows[row].columns;
        if column + 1 >= columns.len() {
            return false;
        }
        let widths = (widths.0.clamp(minimum, LAYOUT_SCALE), widths.1.clamp(minimum, LAYOUT_SCALE));
        if (columns[column].width_milli, columns[column + 1].width_milli) == widths {
            return false;
        }
        columns[column].width_milli = widths.0;
        columns[column + 1].width_milli = widths.1;
        debug_assert!(self.is_valid());
        true
    }

    /// Alt+N and a double-click on a gap: the column holding `left` and the
    /// next one get equal widths, half their total, or half the viewport
    /// when they are too wide to show side by side.
    pub fn even_column_pair(&mut self, left: W, size: AppSize) -> bool {
        let Some((_, available)) = self.width_limits(size) else {
            return false;
        };
        let Some((row, column, _)) = self.locate(left) else {
            return false;
        };
        let columns = &self.rows[row].columns;
        let Some(next) = columns.get(column + 1) else {
            return false;
        };
        let total = columns[column].width_milli + next.width_milli;
        let (half, room) = if total > available { (available / 2, available) } else { (total / 2, total) };
        self.set_column_widths(left, (half, room - half), size)
    }

    /// Moves the boundary below stacked window `upper`: it takes `height` and
    /// the window below it the rest of their total, each kept at the stack's
    /// smallest height or more. Only stacks of two or three resize.
    pub fn set_stack_boundary(&mut self, upper: W, height: u16, size: AppSize) -> bool {
        let rows = Viewport::for_plane(self, size).rows;
        let Some((row, column, window)) = self.locate(upper) else {
            return false;
        };
        let windows = &mut self.rows[row].columns[column].windows;
        let Some(minimum) = stack_min_height(rows, windows.len()) else {
            return false;
        };
        if window + 1 >= windows.len() {
            return false;
        }
        let total = windows[window].height_milli + windows[window + 1].height_milli;
        if total < minimum * 2 {
            return false;
        }
        let height = height.clamp(minimum, total - minimum);
        if windows[window].height_milli == height {
            return false;
        }
        windows[window].height_milli = height;
        windows[window + 1].height_milli = total - height;
        debug_assert!(self.is_valid());
        true
    }

    /// The focused window's column and its neighbour `partner`'s (the window
    /// focused before) both take half the viewport when together they are
    /// wider than it.
    pub fn normalize_focused_pair(&mut self, partner: Option<W>, size: AppSize) -> bool {
        let Some((minimum, available)) = self.width_limits(size) else {
            return false;
        };
        let width = available / 2;
        if width < minimum {
            return false;
        }
        let Some(focused) = self.focused else {
            return false;
        };
        let Some(partner) = partner.filter(|&partner| partner != focused) else {
            return false;
        };
        let Some((focused_row, focused_column, _)) = self.locate(focused) else {
            return false;
        };
        let Some((partner_row, partner_column, _)) = self.locate(partner) else {
            return false;
        };
        if focused_row != self.active_row || partner_row != self.active_row || focused_column.abs_diff(partner_column) != 1 {
            return false;
        }
        let columns = &self.rows[focused_row].columns;
        if u32::from(columns[focused_column].width_milli) + u32::from(columns[partner_column].width_milli) <= u32::from(width) * 2 {
            return false;
        }
        self.rows[focused_row].columns[focused_column].width_milli = width;
        self.rows[focused_row].columns[partner_column].width_milli = width;
        debug_assert!(self.is_valid());
        true
    }

    /// Stack mode's h/l: the focused window onto the neighbouring column's
    /// stack (at its bottom from the right, its top from the left).
    pub fn stack_focused(&mut self, direction: i8) -> bool {
        let Some(app_id) = self.focused else {
            return false;
        };
        let Some((row_index, source_column, source_window)) = self.locate(app_id) else {
            return false;
        };
        if row_index != self.active_row {
            return false;
        }
        let columns = &self.rows[row_index].columns;
        let Some(target_column) = adjacent_index(source_column, columns.len(), direction) else {
            return false;
        };
        if columns[target_column].windows.len() >= usize::from(LAYOUT_SCALE) {
            return false;
        }
        let target_anchor = columns[target_column].virtual_x;
        let target_window = if direction < 0 { columns[target_column].windows.len() } else { 0 };
        let remove_column = columns[source_column].windows.len() == 1;

        let window = if remove_column {
            self.rows[row_index].columns.remove(source_column).windows.remove(source_window)
        } else {
            self.rows[row_index].columns[source_column].windows.remove(source_window)
        };
        if !remove_column {
            rebalance(&mut self.rows[row_index].columns[source_column]);
        }
        let target_column = if remove_column && target_column > source_column { target_column - 1 } else { target_column };
        self.rows[row_index].columns[target_column].windows.insert(target_window, window);
        self.rows[row_index].anchor_x = target_anchor;
        rebalance(&mut self.rows[row_index].columns[target_column]);
        debug_assert!(self.is_valid());
        true
    }

    /// Stack mode's j/k: focus the stack member above or below.
    pub fn focus_stack_member(&mut self, direction: i8) -> bool {
        let Some(app_id) = self.focused else {
            return false;
        };
        let Some((row_index, column_index, window_index)) = self.locate(app_id) else {
            return false;
        };
        if row_index != self.active_row {
            return false;
        }
        let windows = &self.rows[row_index].columns[column_index].windows;
        let Some(target_window) = adjacent_index(window_index, windows.len(), direction) else {
            return false;
        };
        let target_id = windows[target_window].app_id;
        let anchor_x = self.rows[row_index].columns[column_index].virtual_x;
        self.focused = Some(target_id);
        self.active_row = row_index;
        self.rows[row_index].anchor_x = anchor_x;
        self.remember_focus();
        debug_assert!(self.is_valid());
        true
    }

    /// Stack mode's Shift+H/L and Alt+Shift+H/L: a window alone in its
    /// column swaps places with the neighbouring column; a stacked one
    /// leaves the stack for a new column of the same width that way.
    pub fn extract_focused(&mut self, direction: i8) -> bool {
        if !matches!(direction, -1 | 1) {
            return false;
        }
        let Some(app_id) = self.focused else {
            return false;
        };
        let Some((row_index, column_index, window_index)) = self.locate(app_id) else {
            return false;
        };
        if row_index != self.active_row {
            return false;
        }
        let column = &self.rows[row_index].columns[column_index];
        let virtual_x = column.virtual_x;
        let width_milli = column.width_milli;

        if column.windows.len() == 1 {
            let Some(target_column) = adjacent_index(column_index, self.rows[row_index].columns.len(), direction) else {
                return false;
            };
            let target_virtual_x = self.rows[row_index].columns[target_column].virtual_x;
            let columns = &mut self.rows[row_index].columns;
            columns.swap(column_index, target_column);
            columns[column_index].virtual_x = virtual_x;
            columns[target_column].virtual_x = target_virtual_x;
            self.rows[row_index].anchor_x = target_virtual_x;
            debug_assert!(self.is_valid());
            return true;
        }

        let mut window = self.rows[row_index].columns[column_index].windows.remove(window_index);
        rebalance(&mut self.rows[row_index].columns[column_index]);
        window.height_milli = LAYOUT_SCALE;
        let virtual_x = virtual_x.saturating_add(i64::from(direction));
        let insertion_index = if direction < 0 { column_index } else { column_index + 1 };
        self.rows[row_index].columns.insert(insertion_index, Column { virtual_x, width_milli, windows: vec![window] });
        self.rows[row_index].anchor_x = virtual_x;
        debug_assert!(self.is_valid());
        true
    }
}
