// SPDX-License-Identifier: AGPL-3.0-only
//! A terminal pane in a rect: its rows (or, scrolled back, the history
//! rows the mirror holds, blank where it holds none yet), the selection,
//! the focused pane's cursor, and "Jump to live" while scrolled
//! (`frontend/src/app/render/panes.ts`).

use zydra_proto::Rect;
use zydra_proto::mirror::PaneMirror;
use zydra_proto::pane::Selection;

use super::{Colors, View, draw_row, place_cursor, text, width};
use crate::local::links::PaneLinks;
use crate::frame::{Cell, CellText, CursorPlace, Frame, Hit, PaneKey};

/// The label of the button that ends scrolling back.
pub const JUMP: &str = " ↓ Jump to live ";

#[allow(clippy::too_many_arguments)]
pub fn draw(frame: &mut Frame, view: &View, colors: &Colors, window: u32, pane: u32, rect: Rect, focused: bool) {
    let blank = Cell::blank(colors.foreground, colors.background);
    frame.fill(rect, &blank);
    let source = view.ui.source();
    let Some(state) = view.mirror.pane(pane) else {
        frame.hits.push(rect, Hit::Window { source, window });
        return;
    };
    let key = PaneKey { source, pane };
    frame.drawn.panes.push((key, state.revision()));
    frame.hits.push(rect, Hit::Pane { source, window, pane });
    let size = state.size();
    let (cols, rows) = (rect.width.min(size.cols), rect.height.min(size.rows));
    let first = view.ui.first_row(key, state);
    let mut links = PaneLinks::new(state.links());
    for slot in 0..rows {
        let index = first + u64::from(slot);
        let top = rect.top + i32::from(slot);
        if let Some(row) = state.row(index) {
            draw_row(frame, row, colors, &mut links, rect.left, top, cols, colors.background);
        }
        if let Some(selection) = state.selection() {
            select(frame, colors, selection, index, rect.left, top, cols);
        }
    }
    if first < state.top() {
        jump(frame, colors, key, rect);
        return;
    }
    // The predicted echo (`super::predict`), underlined, and the cursor
    // where it put it.
    let predicted = if focused { view.ui.predicted(key) } else { None };
    let cursor = state.cursor();
    let (mut cursor_row, mut cursor_col) = (cursor.row, cursor.col);
    if let Some((cells, moved)) = predicted {
        // A program that hides the cursor and draws its own as an inverse
        // cell where the hidden one is (Claude Code): that cell moves with
        // the predicted cursor.
        let real = (rect.left + i32::from(cursor.col), rect.top + i32::from(cursor.row));
        let own = !cursor.visible && cursor.col < cols && cursor.row < rows && frame.cell(real.0, real.1).is_some_and(|cell| cell.attrs & zydra_proto::attrs::REVERSE != 0);
        for cell in cells {
            let Some(slot) = cell.index.checked_sub(first).filter(|slot| *slot < u64::from(rows)) else { continue };
            if cell.col >= cols {
                continue;
            }
            let blank = cell.text.trim().is_empty();
            let (text, attrs) = if blank { (CellText::default(), 0) } else { (CellText::new(&cell.text), zydra_proto::attrs::UNDERLINE) };
            if let Some(target) = frame.cell_mut(rect.left + i32::from(cell.col), rect.top + slot as i32) {
                *target = Cell { text, fg: colors.foreground, bg: colors.background, attrs, link: None };
            }
        }
        if let Some((index, col)) = moved
            && let Some(row) = index.checked_sub(first).and_then(|row| u16::try_from(row).ok())
        {
            (cursor_row, cursor_col) = (row, col);
            let to = (rect.left + i32::from(col), rect.top + i32::from(row));
            if own && to != real && col < cols && row < rows {
                for (at, reverse) in [(real, false), (to, true)] {
                    if let Some(cell) = frame.cell_mut(at.0, at.1)
                        && (cell.attrs & zydra_proto::attrs::REVERSE != 0) != reverse
                    {
                        std::mem::swap(&mut cell.fg, &mut cell.bg);
                        cell.attrs ^= zydra_proto::attrs::REVERSE;
                        cell.attrs &= !crate::frame::DEFAULT_BG;
                    }
                }
            }
        }
    }
    if focused && cursor.visible && cursor_col < cols && cursor_row < rows {
        frame.cursor = place_cursor(frame, rect.left + i32::from(cursor_col), rect.top + i32::from(cursor_row))
            .map(|place| CursorPlace { shape: cursor.shape, blink: cursor.blink, ..place });
    }
}

/// The first row a pane shows: its screen's, or the scrolled-back one.
pub fn first_row(anchor: Option<u64>, state: &PaneMirror) -> u64 {
    match anchor {
        Some(anchor) => anchor.max(state.first_existing()).min(state.top()),
        None => state.top(),
    }
}

/// The selected cells of row `index`, drawn in the theme's selection
/// colour.
fn select(frame: &mut Frame, colors: &Colors, selection: &Selection, index: u64, left: i32, top: i32, cols: u16) {
    let (mut start, mut end) = (selection.start, selection.end);
    if (start.row, start.col) > (end.row, end.col) {
        std::mem::swap(&mut start, &mut end);
    }
    if index < start.row || index > end.row || cols == 0 {
        return;
    }
    let (from, to) = if selection.rectangular {
        (start.col.min(end.col), start.col.max(end.col))
    } else {
        (if index == start.row { start.col } else { 0 }, if index == end.row { end.col } else { cols - 1 })
    };
    let fg = colors.on(colors.selection);
    for col in from..=to.min(cols - 1) {
        if let Some(cell) = frame.cell_mut(left + i32::from(col), top) {
            cell.bg = colors.selection;
            cell.fg = fg;
        }
    }
}

/// "Jump to live" at the pane's bottom right.
fn jump(frame: &mut Frame, colors: &Colors, pane: PaneKey, rect: Rect) {
    let cells = width(JUMP).min(rect.width);
    if cells == 0 || rect.height == 0 {
        return;
    }
    let left = rect.left + i32::from(rect.width - cells);
    let top = rect.top + i32::from(rect.height) - 1;
    let bg = colors.accent(0);
    text(frame, JUMP, left, top, cells, colors.on(bg), bg, zydra_proto::attrs::BOLD);
    frame.hits.push(Rect { left, top, width: cells, height: 1 }, Hit::Live { source: pane.source, pane: pane.pane });
}
