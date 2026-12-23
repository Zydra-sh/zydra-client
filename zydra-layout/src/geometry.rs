// SPDX-License-Identifier: AGPL-3.0-only
//! Where Tiling puts each window: from the guest's
//! `window_manager/layout.rs` (`Viewport`, `ContentInset`, `scene_into`,
//! `WindowLayout`, `fullscreen_rect`).

use zydra_desktop_paint::cells::cell_pixels;
use zydra_desktop_paint::layout::desktop_area;

use crate::plane::{LAYOUT_SCALE, Plane, Row};
use crate::{AppSize, CornerMask, Edges, Rect};

/// The gap between tiles and at the screen edges.
pub(crate) const GAP_PIXELS: u32 = 16;
/// How much of a neighbouring tile shows past the edge gap.
const PEEK_PIXELS: u32 = 24;
/// Peeks never squeeze the focused tile below this many columns and rows.
const MIN_PEEKED_CONTENT: (u16, u16) = (10, 6);

/// The tiles' area of the screen: the gaps and peeks around it in cells,
/// the size every tile shares, the step between rows. Gaps and peeks are
/// chosen in pixels from the client's cell size, then rounded to whole
/// cells per axis. Tiny terminals drop peeks before gaps. Rows count from
/// the top of the desktop area, which ends above the status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    pub inset_x: u16,
    pub inset_y: u16,
    pub cols: u16,
    pub rows: u16,
    /// Columns between neighbouring tiles of a row.
    pub gap_x: u16,
    pub row_stride: u16,
    /// Boxy: each column ends where the running total of widths rounds
    /// to ([`column_end`]), so the columns fill the screen exactly.
    pub boxy: bool,
}

impl Viewport {
    /// The viewport of a Tiling plane of `row_count` rows. A single row has
    /// no neighbour to peek at, so its tiles keep only the gap above and
    /// below. All rows of a taller plane share one tile height, so moving
    /// between rows never resizes windows.
    /// Boxy has no gaps, peeks or margins: the tiles fill the desktop area.
    pub fn for_rows(row_count: usize, size: AppSize, boxy: bool) -> Self {
        let area_rows = desktop_area(size).rows;
        if boxy {
            return Self { inset_x: 0, inset_y: 0, cols: size.cols, rows: area_rows, gap_x: 0, row_stride: area_rows, boxy: true };
        }
        let (cell_width, cell_height) = cell_pixels(size);
        let (gap_x, gap_y) = gap_cells(GAP_PIXELS, cell_width, cell_height);
        let edge = |axis: u16, gap: u16, peek: u16, min_content: u16| {
            if u32::from(axis) >= 2 * u32::from(gap + peek) + u32::from(min_content) {
                gap + peek
            } else if axis > 2 * gap {
                gap
            } else {
                0
            }
        };
        let peek_y = if row_count > 1 { peek_cells(cell_height) } else { 0 };
        let inset_x = edge(size.cols, gap_x, peek_cells(cell_width), MIN_PEEKED_CONTENT.0);
        let inset_y = edge(area_rows, gap_y, peek_y, MIN_PEEKED_CONTENT.1);
        let cols = size.cols.saturating_sub(inset_x * 2);
        let rows = area_rows.saturating_sub(inset_y * 2);
        Self { inset_x, inset_y, cols, rows, gap_x, row_stride: rows.saturating_add(gap_y), boxy: false }
    }

    /// The viewport of `plane`, with its Boxy setting.
    pub fn for_plane<W, M>(plane: &Plane<W, M>, size: AppSize) -> Self {
        Self::for_rows(plane.rows.len(), size, plane.boxy)
    }

    /// Where a tile filling row `row_index` sits before scrolling: the
    /// rectangle a new window in an empty row gets.
    pub fn row_slot(self, row_index: usize) -> Rect {
        let top = isize::try_from(row_index)
            .unwrap_or(isize::MAX)
            .saturating_mul(signed(self.row_stride))
            .saturating_add(signed(self.inset_y));
        Rect::new(signed(self.inset_x), top, self.cols, self.rows)
    }

    /// The first and last column a row's tiles cover before scrolling.
    pub fn content_extent<W, M>(self, row: &Row<W, M>) -> (isize, isize) {
        let start = signed(self.inset_x);
        if self.boxy {
            let total = row.columns.iter().map(|column| u32::from(column.width_milli)).sum();
            return (start, start.saturating_add(column_end(self.cols, total)));
        }
        let width = row.columns.iter().fold(0_isize, |width, column| {
            width.saturating_add(signed(scale_axis(self.cols, column.width_milli))).saturating_add(signed(self.gap_x))
        });
        (start, start.saturating_add(width.saturating_sub(if row.columns.is_empty() { 0 } else { signed(self.gap_x) })))
    }

    /// The horizontal offset that shows `focus` whole, moving as little as
    /// it can from `current`, never past the row's ends.
    pub fn horizontal_target<W, M>(self, row: &Row<W, M>, focus: Rect, current: f64) -> f64 {
        let (start, end) = self.content_extent(row);
        let max_scroll = (end - start - signed(self.cols)).max(0) as f64;
        let low = (focus.right() - signed(self.inset_x) - signed(self.cols)) as f64;
        let high = (focus.left - signed(self.inset_x)) as f64;
        current.clamp(low.min(high), low.max(high)).clamp(0.0, max_scroll)
    }
}

/// Columns and rows of a gap of `pixels`. The coarser cell axis rounds
/// first; the finer axis then matches its pixels, so gaps look equal both
/// ways. At least one cell.
pub(crate) fn gap_cells(pixels: u32, cell_width: u32, cell_height: u32) -> (u16, u16) {
    let coarse = cell_width.max(cell_height);
    let fine = cell_width.min(cell_height);
    let coarse_cells = nearest_cells(pixels, coarse, true);
    let fine_cells = nearest_cells(u32::from(coarse_cells) * coarse, fine, true);
    if cell_width >= cell_height { (coarse_cells, fine_cells) } else { (fine_cells, coarse_cells) }
}

/// Peek cells on one axis. Ties round down: the peek only hints at a neighbour.
fn peek_cells(cell: u32) -> u16 {
    nearest_cells(PEEK_PIXELS, cell, false)
}

fn nearest_cells(pixels: u32, cell: u32, ties_up: bool) -> u16 {
    let cell = cell.max(1);
    let half = if ties_up { cell / 2 } else { (cell - 1) / 2 };
    ((pixels + half) / cell).clamp(1, u32::from(u16::MAX / 4)) as u16
}

/// Cells kept clear between a tile's border and the window drawn inside it
/// (the guest's `ContentInset`, with the app kind reduced to these).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inset {
    /// Cell windows (shells, every local window): one column on both sides
    /// and one row on top, so text never touches the border.
    Cells,
    /// Pixel windows fill the tile and keep the border stroke clear themselves.
    Pixels,
    /// A cell window under Cosmoja: below its title bar, a column clear on
    /// each side.
    Cosmoja,
    /// A pixel window under Cosmoja: below its title bar, edge to edge.
    CosmojaPixels,
}

impl Inset {
    /// Left, top, right and bottom cells.
    pub fn edges(self) -> (u16, u16, u16, u16) {
        let title = zydra_proto::cosmoja::metrics::TITLE_BAR_ROWS;
        match self {
            Self::Cells => (1, 1, 1, 0),
            Self::Pixels => (0, 0, 0, 0),
            Self::Cosmoja => (1, title, 1, 0),
            Self::CosmojaPixels => (0, title, 0, 0),
        }
    }

    /// The same kind of window under Cosmoja.
    pub fn cosmoja(self) -> Self {
        match self {
            Self::Cells | Self::Cosmoja => Self::Cosmoja,
            Self::Pixels | Self::CosmojaPixels => Self::CosmojaPixels,
        }
    }

    /// The content rectangle of a tile. An axis that would keep no cell
    /// after the inset is left whole.
    pub fn apply(self, tile: Rect) -> Rect {
        let (left_cells, top_cells, right_cells, bottom_cells) = self.edges();
        let (left, width) = inset_axis(tile.left, tile.width, left_cells, right_cells);
        let (top, height) = inset_axis(tile.top, tile.height, top_cells, bottom_cells);
        Rect::new(left, top, width, height)
    }
}

fn inset_axis(start: isize, len: u16, before: u16, after: u16) -> (isize, u16) {
    match len.checked_sub(before.saturating_add(after)) {
        Some(rest) if rest > 0 => (start.saturating_add(signed(before)), rest),
        _ => (start, len),
    }
}

/// One window's place on the screen (the guest's `WindowLayout`, without
/// its phone rectangle, which stays in the guest).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed<W> {
    pub id: W,
    pub row: usize,
    /// The tile, border included; off-screen tiles are placed too.
    pub rect: Rect,
    pub corners: CornerMask,
    /// A stack member below the first draws a separator on its top edge.
    pub separator_top: bool,
    pub content_visible: bool,
    /// An accordion member that shows only its title.
    pub title_only: bool,
}

/// Tiling's scene: every window of every row at the camera's offsets (the
/// guest's `scene_into`), row by row, column by column, top to bottom.
/// Stacks of up to three share the column's height by their weights; four
/// or more are an accordion where only the focused member shows its
/// content. Clears `out` first.
pub fn place<W: Copy + Eq, M>(plane: &Plane<W, M>, size: AppSize, horizontal_offset: f64, row_offset: f64, out: &mut Vec<Placed<W>>) {
    out.clear();
    let horizontal_offset = horizontal_offset.round() as isize;
    let row_offset = row_offset.round() as isize;
    let focused_id = plane.focused;
    let viewport = Viewport::for_plane(plane, size);
    let inner_cols = viewport.cols;
    let inner_rows = viewport.rows;

    for (row_index, row) in plane.rows.iter().enumerate() {
        let row_start = out.len();
        let row_track = isize::try_from(row_index).unwrap_or(isize::MAX).saturating_mul(signed(viewport.row_stride));
        let row_top = row_track.saturating_add(signed(viewport.inset_y)).saturating_sub(row_offset);
        let mut left = signed(viewport.inset_x).saturating_sub(horizontal_offset);
        let mut milli = 0_u32;

        for column in &row.columns {
            let width = if viewport.boxy {
                let start = column_end(inner_cols, milli);
                milli += u32::from(column.width_milli);
                u16::try_from(column_end(inner_cols, milli) - start).unwrap_or(u16::MAX)
            } else {
                scale_axis(inner_cols, column.width_milli)
            };
            let window_count = column.windows.len();
            if window_count > 3 {
                let focused_window =
                    focused_id.and_then(|focused| column.windows.iter().position(|window| window.app_id == focused));
                let title_count = window_count.min(usize::from(inner_rows));
                let content_height = inner_rows.saturating_sub(u16::try_from(title_count).unwrap_or(inner_rows));
                let mut top = row_top;
                for (window_index, window) in column.windows.iter().enumerate() {
                    let title_height = u16::from(window_index < title_count);
                    let content_visible = focused_window == Some(window_index) && content_height != 0;
                    let height = title_height.saturating_add(if content_visible { content_height } else { 0 });
                    out.push(Placed {
                        id: window.app_id,
                        row: row_index,
                        rect: Rect::new(left, top, width, height),
                        corners: stack_corners(window_index, window_count),
                        separator_top: window_index != 0,
                        content_visible,
                        title_only: !content_visible,
                    });
                    top = top.saturating_add(signed(height));
                }
            } else if window_count != 0 {
                let total_weight = column.windows.iter().map(|window| u64::from(window.height_milli)).sum::<u64>();
                let minimum_height = u16::from(usize::from(inner_rows) >= window_count);
                let distributable = inner_rows.saturating_sub(
                    minimum_height.saturating_mul(u16::try_from(window_count).expect("non-accordion stack has at most three")),
                );
                let mut cumulative_weight = 0_u64;
                let mut assigned_height = 0_u16;
                for (window_index, window) in column.windows.iter().enumerate() {
                    cumulative_weight += u64::from(window.height_milli);
                    let next_height = if window_index + 1 == window_count {
                        inner_rows
                    } else {
                        minimum_height
                            .saturating_mul(u16::try_from(window_index + 1).expect("non-accordion stack has at most three"))
                            .saturating_add((u64::from(distributable) * cumulative_weight / total_weight) as u16)
                    };
                    let height = next_height.saturating_sub(assigned_height);
                    out.push(Placed {
                        id: window.app_id,
                        row: row_index,
                        rect: Rect::new(left, row_top.saturating_add(signed(assigned_height)), width, height),
                        corners: stack_corners(window_index, window_count),
                        separator_top: window_index != 0,
                        content_visible: true,
                        title_only: false,
                    });
                    assigned_height = next_height;
                }
            }
            left = left.saturating_add(signed(width)).saturating_add(signed(viewport.gap_x));
        }
        if plane.boxy {
            boxy_edges(row, focused_id, &mut out[row_start..]);
        }
    }
}

/// A fullscreen window's rectangle: the whole desktop area.
pub fn fullscreen_rect(size: AppSize) -> Rect {
    Rect::new(0, 0, size.cols, desktop_area(size).rows)
}

/// Where a Boxy column ends that `milli` of widths into its row: the
/// running total rounded down to a cell, so neighbours share the
/// rounding and fill the row to the cell.
fn column_end(axis: u16, milli: u32) -> isize {
    isize::try_from(u64::from(axis) * u64::from(milli) / u64::from(LAYOUT_SCALE)).unwrap_or(isize::MAX)
}

pub(crate) fn scale_axis(axis: u16, milli: u16) -> u16 {
    (u32::from(axis) * u32::from(milli) / u32::from(LAYOUT_SCALE)) as u16
}

pub(crate) fn signed(value: u16) -> isize {
    isize::try_from(value).expect("u16 layout dimensions fit isize")
}

fn stack_corners(index: usize, len: usize) -> CornerMask {
    CornerMask { top_left: index == 0, top_right: index == 0, bottom_right: index + 1 == len, bottom_left: index + 1 == len, edges: Default::default() }
}

/// Boxy's frames for one row's `placed` windows, in `row`'s column and
/// stack order: square, and the line two neighbours share drawn once. The
/// right or lower tile draws it, unless the left or upper one holds the
/// focus: the focused window draws all four of its edges, and the rest of
/// its column its right edge, so no line has a hole beside it.
fn boxy_edges<W: Copy + Eq, M>(row: &Row<W, M>, focused: Option<W>, placed: &mut [Placed<W>]) {
    let focus = focused.and_then(|focused| {
        row.columns.iter().enumerate().find_map(|(column, members)| {
            members.windows.iter().position(|window| window.app_id == focused).map(|index| (column, index))
        })
    });
    let last_column = row.columns.len().saturating_sub(1);
    let members = row.columns.iter().enumerate().flat_map(|(column, members)| {
        let count = members.windows.len();
        (0..count).map(move |index| (column, index, count))
    });
    for (window, (column, index, count)) in placed.iter_mut().zip(members) {
        let focused_column = focus.map(|(at, _)| at);
        let mut edges = 0;
        if column == 0 || focused_column != Some(column - 1) {
            edges |= Edges::LEFT;
        }
        if column == last_column || focused_column == Some(column) {
            edges |= Edges::RIGHT;
        }
        if index == 0 || focus != Some((column, index - 1)) {
            edges |= Edges::TOP;
        }
        if index + 1 == count || focus == Some((column, index)) {
            edges |= Edges::BOTTOM;
        }
        window.corners = CornerMask::boxy(Edges(edges));
        window.separator_top = false;
    }
}
