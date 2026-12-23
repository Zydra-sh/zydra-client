// SPDX-License-Identifier: AGPL-3.0-only
//! Tiling's mouse gestures, as the guest's `backend/src/ui/gestures.rs`
//! runs them, on the local desktop's plane: a drag on the gap between two
//! columns resizes them and a double click on it evens them out; Alt+drag
//! moves a window past its neighbours' middles (and to the row above or
//! below, or one more place while held in the screen edge's peek);
//! Alt+right or middle drag resizes its column (and, in a stack of two or
//! three, the boundary nearest the press); Alt+wheel moves the focus.
//!
//! Not here: the stack boundary as its own handle (the guest finds it only
//! with pixel pointer reports; the local server gets cells) and the lit
//! guide over a hovered gap (the guest paints it as an overlay image).
//! Under Cosmoja the server sends pointers to `cosmoja.rs` instead.

use std::time::{Duration, Instant};

use zydra_layout::{LAYOUT_SCALE, Plane, Viewport, place};
use zydra_proto::input::{Button, Pointer, PointerAction, Scroll, mods};
use zydra_term_input::keymap::Command;

use super::desktop::{Desktop, RowMeta};

/// A second press on the same gap within this long evens it out.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// A window held in the peek at the screen's edge moves one more place this
/// often while the pointer keeps moving there.
const EDGE_STEP: Duration = Duration::from_millis(350);

/// The gap between the column holding `left` and the next one, holding
/// `right`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Gap {
    left: u32,
    right: u32,
}

#[derive(Clone, Copy, Debug)]
enum Drag {
    /// The gap follows the pointer from `start`, where the pair was `size`
    /// milli wide and the gap's first column was at screen column `gap`.
    Gap { gap: Gap, start: f64, size: (u16, u16), at: f64 },
    /// Alt + drag: `app` moves with the pointer; `stepped` is when it last
    /// moved a place at the screen's edge or to another row.
    Move { app: u32, stepped: Option<Instant> },
    /// Alt + right or middle drag from `start`: `app`'s column was `width`
    /// milli wide and, in a stack, the window above the boundary nearest
    /// the press was `height` milli high.
    Resize { app: u32, start: (f64, f64), width: u16, stack: Option<(u32, u16)> },
}

#[derive(Debug, Default)]
pub struct Gestures {
    /// The running drag and the button that started it.
    drag: Option<(Drag, Button)>,
    /// The last press on a gap, for a double click.
    pressed: Option<(Gap, Instant)>,
}

/// The milli that put an edge `delta` whole cells from where `start` milli
/// put it, on an axis of `cells` cells (the guest's `cell_milli`).
fn cell_milli(start: u16, delta: f64, cells: u16) -> u16 {
    let cells = u32::from(cells.max(1));
    let scale = u32::from(LAYOUT_SCALE);
    let from = u32::from(start) * cells / scale;
    let to = (f64::from(from) + delta.round()).max(0.0) as u32;
    (to * scale).div_ceil(cells).min(u32::from(u16::MAX)) as u16
}

/// The rows a stack of `members` shares out by height, beyond one each.
fn stack_rows(viewport: Viewport, members: usize) -> u16 {
    viewport.rows.saturating_sub(u16::try_from(members).unwrap_or(u16::MAX)).max(1)
}

fn right(rect: zydra_layout::Rect) -> isize {
    rect.left + rect.width as isize
}

fn bottom(rect: zydra_layout::Rect) -> isize {
    rect.top + rect.height as isize
}

/// The widths of a gap's pair, while they are still neighbours.
fn gap_size(plane: &Plane<u32, RowMeta>, gap: Gap) -> Option<(u16, u16)> {
    let (row, column, _) = plane.locate(gap.left)?;
    let columns = &plane.rows[row].columns;
    let next = columns.get(column + 1)?;
    (next.windows.first()?.app_id == gap.right).then_some((columns[column].width_milli, next.width_milli))
}

/// Where the gap after `left`'s column shows once `plane` is laid out and
/// scrolled from `scroll`: its first column on screen, and the scroll the
/// layout keeps.
fn gap_on_screen(desktop: &Desktop, plane: &Plane<u32, RowMeta>, left: u32, scroll: f64) -> Option<(f64, f64)> {
    let size = desktop.size();
    let mut scene = Vec::new();
    place(plane, size, 0.0, 0.0, &mut scene);
    let rect = scene.iter().find(|window| window.id == left)?.rect;
    let scroll = zydra_layout::camera::horizontal_target(plane, &scene, scroll, size);
    Some((right(rect) as f64 - scroll.round(), scroll))
}

impl Gestures {
    /// A pointer event for the gestures: Some(whether the layout changed)
    /// when a gesture took it, None when it goes on to the click focus and
    /// the programs.
    pub fn pointer(&mut self, desktop: &mut Desktop, pointer: &Pointer, now: Instant) -> Option<bool> {
        self.pointer_at(desktop, pointer, (f64::from(pointer.pos.col), f64::from(pointer.pos.row)), now)
    }

    /// [`Self::pointer`] at `point`, in cells with their fractions (a
    /// terminal that reports pixels), as the guest reads a pixel pointer.
    pub fn pointer_at(&mut self, desktop: &mut Desktop, pointer: &Pointer, point: (f64, f64), now: Instant) -> Option<bool> {
        if let Some((drag, held)) = self.drag {
            match pointer.action {
                PointerAction::Release => self.drag = None,
                PointerAction::Move if pointer.button == held => return Some(self.drag_to(desktop, drag, point, now)),
                _ => {}
            }
            return Some(false);
        }
        if desktop.fullscreen.is_some() || pointer.action != PointerAction::Press {
            return None;
        }
        let alt = pointer.mods & mods::ALT != 0 && pointer.mods & (mods::CTRL | mods::SUPER) == 0;
        if pointer.button == Button::Left
            && !alt
            && let Some(gap) = self.gap_at(desktop, point)
        {
            let double = self.pressed.take().is_some_and(|(last, at)| last == gap && now.saturating_duration_since(at) <= DOUBLE_CLICK);
            let mut changed = false;
            if double {
                let size = desktop.size();
                changed = gap_size(&desktop.plane, gap).is_some() && desktop.plane.even_column_pair(gap.left, size);
                if changed {
                    desktop.relayout();
                }
            } else {
                self.pressed = Some((gap, now));
            }
            // The press holds the gap until the button goes up, after an
            // even-out too.
            if let Some(size) = gap_size(&desktop.plane, gap) {
                let at = gap_on_screen(desktop, &desktop.plane, gap.left, desktop.horizontal()).map_or(point.0, |(at, _)| at);
                self.drag = Some((Drag::Gap { gap, start: point.0, size, at }, Button::Left));
            }
            return Some(changed);
        }
        if alt && let Some(app) = desktop.hit(pointer.pos.col, pointer.pos.row) {
            let changed = desktop.focus(app);
            let drag = match pointer.button {
                Button::Left => Drag::Move { app, stepped: None },
                Button::Right | Button::Middle => self.resize_drag(desktop, app, point),
                _ => return Some(changed),
            };
            self.drag = Some((drag, pointer.button));
            return Some(changed);
        }
        None
    }

    /// Alt+wheel: up and left focus leftwards, down and right rightwards.
    /// Some(whether the layout changed) when it was the desktop's.
    pub fn scroll(&mut self, desktop: &mut Desktop, scroll: &Scroll) -> Option<bool> {
        if scroll.mods & mods::ALT == 0 || desktop.fullscreen.is_some() {
            return None;
        }
        let rightwards = scroll.dy < 0 || (scroll.dy == 0 && scroll.dx > 0);
        if scroll.dy == 0 && scroll.dx == 0 {
            return Some(false);
        }
        Some(desktop.tiling(if rightwards { Command::FocusRight } else { Command::FocusLeft }))
    }

    /// Ends any drag, as when the client goes.
    pub fn reset(&mut self) {
        self.drag = None;
        self.pressed = None;
    }

    /// The gap at `point` between two columns of the active row.
    fn gap_at(&self, desktop: &Desktop, point: (f64, f64)) -> Option<Gap> {
        let area = zydra_layout::fullscreen_rect(desktop.size());
        if point.1 < 0.0 || point.1 >= f64::from(area.height) {
            return None;
        }
        let plane = &desktop.plane;
        let placed = desktop.placed();
        // Each column's span on screen: its first window, left and right,
        // top and bottom.
        let spans: Vec<(u32, isize, isize, isize, isize)> = plane.rows[plane.active_row]
            .columns
            .iter()
            .filter_map(|column| {
                let rects: Vec<_> =
                    column.windows.iter().filter_map(|window| placed.iter().find(|entry| entry.id == window.app_id)).map(|entry| entry.rect).collect();
                let first = rects.first()?;
                let top = rects.iter().map(|rect| rect.top).min()?;
                let low = rects.iter().map(|rect| bottom(*rect)).max()?;
                Some((column.windows[0].app_id, first.left, right(*first), top, low))
            })
            .collect();
        spans.windows(2).find_map(|pair| {
            let (left, right) = (pair[0], pair[1]);
            let (top, low) = (left.3.min(right.3), left.4.max(right.4));
            // Boxy tiles touch: their facing edge cells are the handle.
            let (from, to) = if left.2 >= right.1 { (left.2 - 1, right.1 + 1) } else { (left.2, right.1) };
            let inside = point.0 >= from as f64 && point.0 < to as f64 && point.1 >= top as f64 && point.1 < low as f64;
            inside.then_some(Gap { left: left.0, right: right.0 })
        })
    }

    /// What an Alt + right drag from `point` on `app` starts from: its
    /// column's width and, in a stack of two or three, the boundary nearest
    /// the press.
    fn resize_drag(&self, desktop: &Desktop, app: u32, point: (f64, f64)) -> Drag {
        let plane = &desktop.plane;
        let Some((row, column, window)) = plane.locate(app) else {
            return Drag::Resize { app, start: point, width: 0, stack: None };
        };
        let column = &plane.rows[row].columns[column];
        let tile = desktop.placed().iter().find(|entry| entry.id == app).map(|entry| entry.rect);
        let upper_half = tile.is_some_and(|tile| point.1 * 2.0 < (tile.top * 2 + tile.height as isize) as f64);
        let members = column.windows.len();
        let upper = match (2..=3).contains(&members) {
            false => None,
            true if upper_half && window > 0 => Some(window - 1),
            true if window + 1 < members => Some(window),
            true => window.checked_sub(1),
        };
        Drag::Resize {
            app,
            start: point,
            width: column.width_milli,
            stack: upper.map(|upper| (column.windows[upper].app_id, column.windows[upper].height_milli)),
        }
    }

    /// A drag's motion; true when the layout changed.
    fn drag_to(&mut self, desktop: &mut Desktop, drag: Drag, point: (f64, f64), now: Instant) -> bool {
        if let Drag::Gap { gap, .. } = drag
            && gap_size(&desktop.plane, gap).is_none()
        {
            // The pair came apart under the drag.
            self.drag = None;
            return false;
        }
        let size = desktop.size();
        let viewport = Viewport::for_plane(&desktop.plane, size);
        // The height the window above a boundary takes when the boundary
        // moves `delta` rows from where it was at `height`.
        let boundary = |plane: &Plane<u32, RowMeta>, upper: u32, height: u16, delta: f64| {
            let Some((row, column, window)) = plane.locate(upper) else {
                return height;
            };
            let windows = &plane.rows[row].columns[column].windows;
            let above: u16 = windows[..window].iter().map(|window| window.height_milli).sum();
            cell_milli(above + height, delta, stack_rows(viewport, windows.len())).saturating_sub(above)
        };
        match drag {
            Drag::Gap { gap, start, size: widths, at } => self.drag_columns(desktop, gap.left, widths, at, point.0 - start),
            Drag::Resize { app, start, width, stack } => {
                let mut candidate = desktop.plane.clone();
                let mut changed = candidate.set_column_width(app, cell_milli(width, point.0 - start.0, viewport.cols), size);
                if let Some((upper, height)) = stack {
                    let height = boundary(&candidate, upper, height, point.1 - start.1);
                    changed |= candidate.set_stack_boundary(upper, height, size);
                }
                changed && self.commit(desktop, candidate)
            }
            Drag::Move { app, stepped } => self.drag_move(desktop, app, stepped, point, now),
        }
    }

    /// Takes `candidate` when it puts any window elsewhere on screen
    /// (milli finer than a cell change nothing).
    fn commit(&mut self, desktop: &mut Desktop, candidate: Plane<u32, RowMeta>) -> bool {
        let size = desktop.size();
        let (mut before, mut after) = (Vec::new(), Vec::new());
        place(&desktop.plane, size, 0.0, 0.0, &mut before);
        place(&candidate, size, 0.0, 0.0, &mut after);
        if before == after {
            return false;
        }
        desktop.plane = candidate;
        desktop.relayout();
        // A press that dragged starts no double click.
        self.pressed = None;
        true
    }

    /// A column gap dragged `delta` columns from where it was pressed. Of
    /// the widths that move it (the pair keeping its total, the left column
    /// alone, the right one alone), each with the view kept or scrolled so
    /// the far edges stay put, the one that puts the gap on screen nearest
    /// the pointer (the guest's `drag_columns`).
    fn drag_columns(&mut self, desktop: &mut Desktop, left: u32, (a, b): (u16, u16), gap: f64, delta: f64) -> bool {
        let size = desktop.size();
        let cols = Viewport::for_plane(&desktop.plane, size).cols;
        let grown = cell_milli(a, delta, cols);
        let shrunk = cell_milli(b, -delta, cols);
        let target = gap + delta.round();
        let scroll = desktop.horizontal();
        let mut best = (gap_on_screen(desktop, &desktop.plane, left, scroll).map_or(f64::INFINITY, |(shown, _)| (shown - target).abs()), None);
        for widths in [None, Some((grown, b)), Some((a, shrunk))] {
            let mut candidate = desktop.plane.clone();
            match widths {
                None => {
                    candidate.set_column_widths(left, (a, b), size);
                    candidate.set_column_pair(left, grown, size);
                }
                Some(widths) => {
                    candidate.set_column_widths(left, widths, size);
                }
            }
            if candidate == desktop.plane {
                continue;
            }
            let Some((shown, kept)) = gap_on_screen(desktop, &candidate, left, scroll) else { continue };
            for hint in [kept, kept + shown - target] {
                let Some((shown, hint)) = gap_on_screen(desktop, &candidate, left, hint) else { continue };
                let missed = (shown - target).abs();
                if missed < best.0 {
                    best = (missed, Some((candidate.clone(), hint)));
                }
            }
        }
        let Some((candidate, hint)) = best.1 else { return false };
        desktop.plane = candidate;
        desktop.hold_horizontal(hint);
        self.pressed = None;
        true
    }

    /// Alt + drag: the window takes the place of the column whose middle
    /// the pointer passed, or of the next one while held in the screen
    /// edge's peek, or moves to the row above or below.
    fn drag_move(&mut self, desktop: &mut Desktop, app: u32, stepped: Option<Instant>, point: (f64, f64), now: Instant) -> bool {
        let plane = &desktop.plane;
        let Some((row, column, _)) = plane.locate(app) else {
            self.drag = None;
            return false;
        };
        if row != plane.active_row || plane.active() != Some(app) {
            // Keys moved the focus away: the drag lets go.
            self.drag = None;
            return false;
        }
        let size = desktop.size();
        let viewport = Viewport::for_plane(plane, size);
        let columns = &plane.rows[row].columns;
        // Where the columns are once the camera settles: the local desktop
        // places them at the settled camera already.
        let middle = |index: usize| {
            let first = columns.get(index)?.windows.first()?.app_id;
            let rect = desktop.placed().iter().find(|window| window.id == first)?.rect;
            Some(rect.left as f64 + f64::from(rect.width) / 2.0)
        };
        let (left_edge, right_edge) = (f64::from(viewport.inset_x), f64::from(size.cols.saturating_sub(viewport.inset_x)));
        let ready = stepped.is_none_or(|at| now.saturating_duration_since(at) >= EDGE_STEP);
        let (top, low) = (f64::from(viewport.inset_y), f64::from(viewport.inset_y + viewport.rows));
        // Above or below the row, only another row is the target; inside
        // it, the columns beside.
        let step = if point.1 < top {
            (row > 0 && ready).then_some((Command::MoveUp, true))
        } else if point.1 >= low {
            (row + 1 < plane.rows.len() && ready).then_some((Command::MoveDown, true))
        } else {
            match (column.checked_sub(1).and_then(middle), middle(column + 1)) {
                (_, Some(next)) if point.0 >= next && next <= right_edge => Some((Command::MoveRight, false)),
                (_, Some(next)) if next > right_edge && point.0 >= right_edge && ready => Some((Command::MoveRight, true)),
                (Some(previous), _) if point.0 < previous && previous >= left_edge => Some((Command::MoveLeft, false)),
                (Some(previous), _) if previous < left_edge && point.0 < left_edge && ready => Some((Command::MoveLeft, true)),
                _ => None,
            }
        };
        let Some((command, gated)) = step else { return false };
        let changed = desktop.tiling(command);
        if gated && let Some((Drag::Move { stepped, .. }, _)) = &mut self.drag {
            *stepped = Some(now);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use zydra_proto::Screen;
    use zydra_proto::input::PointerPos;

    use super::*;

    fn desktop() -> Desktop {
        Desktop::new(Screen { cols: 120, rows: 40, cell_width: 10, cell_height: 20 })
    }

    fn pointer(col: u16, row: u16, button: Button, action: PointerAction, mods: u8) -> Pointer {
        Pointer { pos: PointerPos { col, row, px: None }, button, action, mods }
    }

    fn widths(desktop: &Desktop) -> Vec<u16> {
        desktop.plane.rows[desktop.plane.active_row].columns.iter().map(|column| column.width_milli).collect()
    }

    /// The first screen column of the gap after `left`'s tile.
    fn gap_col(desktop: &Desktop, left: u32) -> u16 {
        let rect = desktop.placed().iter().find(|entry| entry.id == left).unwrap().rect;
        right(rect) as u16
    }

    #[test]
    fn a_double_click_on_a_gap_evens_the_pair_and_a_drag_moves_it() {
        let mut desktop = desktop();
        desktop.insert(1);
        desktop.insert(2);
        let mut gestures = Gestures::default();
        let now = Instant::now();
        let col = gap_col(&desktop, 1);
        for _ in 0..2 {
            assert!(gestures.pointer(&mut desktop, &pointer(col, 5, Button::Left, PointerAction::Press, 0), now).is_some());
            assert_eq!(gestures.pointer(&mut desktop, &pointer(col, 5, Button::Left, PointerAction::Release, 0), now), Some(false));
        }
        let even = widths(&desktop);
        assert_eq!(even[0], even[1], "{even:?}");
        assert!(even[0] < LAYOUT_SCALE);
        let col = gap_col(&desktop, 1);
        let later = now + Duration::from_secs(1);
        assert_eq!(gestures.pointer(&mut desktop, &pointer(col, 5, Button::Left, PointerAction::Press, 0), later), Some(false));
        assert_eq!(gestures.pointer(&mut desktop, &pointer(col + 6, 5, Button::Left, PointerAction::Move, 0), later), Some(true));
        let dragged = widths(&desktop);
        assert!(dragged[0] > even[0], "{dragged:?}");
        assert_eq!(gap_col(&desktop, 1), col + 6, "the gap follows the pointer");
    }

    /// Boxy tiles have no gap: the two cells either side of the line
    /// between columns are the handle, so a double click there evens the
    /// pair as it does on a gap.
    #[test]
    fn boxy_tiles_resize_on_the_line_between_them() {
        let boxy = || {
            let mut desktop = desktop();
            desktop.insert(1);
            desktop.insert(2);
            desktop.set_boxy(true);
            desktop
        };
        let mut gestures = Gestures::default();
        let now = Instant::now();
        let line = gap_col(&boxy(), 1);
        assert_eq!(boxy().placed().iter().find(|entry| entry.id == 2).unwrap().rect.left, line as isize, "the tiles touch");
        // The line may sit on the screen's left edge (the second window
        // focused, full width): then only its right cell shows.
        let cols: Vec<u16> = if line > 0 { vec![line - 1, line] } else { vec![line] };
        for col in cols {
            let mut fresh = boxy();
            for _ in 0..2 {
                assert!(gestures.pointer(&mut fresh, &pointer(col, 5, Button::Left, PointerAction::Press, 0), now).is_some(), "column {col}");
                gestures.pointer(&mut fresh, &pointer(col, 5, Button::Left, PointerAction::Release, 0), now);
            }
            let even = widths(&fresh);
            assert_eq!(even[0], even[1], "column {col}: {even:?}");
            gestures.reset();
        }
    }

    #[test]
    fn alt_drag_moves_a_window_past_its_neighbour_and_alt_wheel_moves_the_focus() {
        let mut desktop = desktop();
        for handle in 1..=3 {
            desktop.insert(handle);
        }
        // Three half-width columns, the last focused.
        for handle in [1, 2] {
            desktop.focus(handle);
            desktop.tiling(Command::EvenPair);
        }
        desktop.focus(2);
        let mut gestures = Gestures::default();
        let now = Instant::now();
        let tile = desktop.placed().iter().find(|entry| entry.id == 2).unwrap().rect;
        let (col, row) = ((tile.left + 2) as u16, (tile.top + 2) as u16);
        assert!(gestures.pointer(&mut desktop, &pointer(col, row, Button::Left, PointerAction::Press, mods::ALT), now).is_some());
        let next = desktop.placed().iter().find(|entry| entry.id == 3).unwrap().rect;
        let past = (next.left + next.width as isize / 2 + 1) as u16;
        assert_eq!(gestures.pointer(&mut desktop, &pointer(past, row, Button::Left, PointerAction::Move, mods::ALT), now), Some(true));
        assert_eq!(desktop.plane.locate(2).map(|(_, column, _)| column), Some(2));
        gestures.pointer(&mut desktop, &pointer(past, row, Button::Left, PointerAction::Release, mods::ALT), now);
        let wheel = Scroll { pos: PointerPos { col, row, px: None }, dx: 0, dy: 3, mods: mods::ALT };
        assert_eq!(gestures.scroll(&mut desktop, &wheel), Some(true));
        assert_eq!(desktop.active(), Some(3), "wheel up focuses leftwards");
    }
}
