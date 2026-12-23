// SPDX-License-Identifier: AGPL-3.0-only
//! The overview's grid, as the desktop lays it out for a terminal
//! (`frontend/src/app/overview.ts`, from the guest's `ui/overview.rs`):
//! one scale for the whole arrangement, the largest that fits and never
//! under a fifth; each window's slot is its tile and the title row above
//! it; a card keeps a column clear before its right neighbour and takes its
//! window's shape. A grid too large pans just far enough to show the
//! selected window whole. The grid stops above the status bar and, on a
//! desktop of [`HINT_MIN_ROWS`] rows or more, above the key hint's row.
//!
//! The renderer draws the cards' cells and hits from it, the painter their
//! pictures, and both the zoom between the desktop and the grid
//! ([`super::slide::Zoom`]).

use zydra_proto::cosmoja::{LayoutMode, WindowState};
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{Overview, window_flags};
use zydra_proto::{Rect, Screen};

/// The grid never shrinks below this; a larger one pans.
const MIN_SCALE: f64 = 0.2;
/// Cells kept clear around the grid.
const EDGE: i32 = 1;
/// Cells kept clear between neighbouring cards, at least.
const GAP: i32 = 1;
/// The hint's row needs at least this many desktop rows
/// (`ui/overview.rs` `HINT_MIN_ROWS`).
const HINT_MIN_ROWS: u16 = 6;

pub struct Slot {
    pub handle: u32,
    /// Its title row and card, before panning.
    pub rect: Rect,
}

/// One window in the open overview, panned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Card {
    pub handle: u32,
    /// Its title row and card.
    pub rect: Rect,
    /// Its tile on the desktop, as the scene places it (a Boxy tile's
    /// inside, see [`cards`]): what its copy shows, where the zoom starts
    /// from and ends at.
    pub tile: Rect,
    /// A window that is only a title has no card under its title row.
    pub title_only: bool,
}

impl Card {
    /// The card under the title row; a title-only window's is its row.
    pub fn card(&self) -> Rect {
        if self.title_only || self.rect.height < 2 {
            return self.rect;
        }
        Rect { top: self.rect.top + 1, height: self.rect.height - 1, ..self.rect }
    }
}

/// The cells the grid has on `screen`: every row above the status bar but
/// the hint's (`overview_area`).
pub fn area(screen: Screen) -> (i32, i32) {
    let rows = screen.rows.saturating_sub(1).max(1);
    let hint = u16::from(rows >= HINT_MIN_ROWS);
    (i32::from(screen.cols), i32::from(rows - hint))
}

/// The cards of the mirror's windows on `screen` with `overview`'s
/// selection shown whole, back to front. Under Cosmoja each window is at
/// its floating frame and a minimised one, which the dock holds, has none
/// (`overview_base`). Boxy tiles touch, with no gap row for a card's title
/// above them nor gap columns between them as rounded tiles keep: a Boxy
/// tile is laid out as its inside, so its title row is its own top line,
/// and its side lines keep its neighbours' cards a column away.
pub fn cards(mirror: &Mirror, screen: Screen, overview: Overview) -> Vec<Card> {
    let Some(scene) = mirror.scene() else { return Vec::new() };
    let floating = mirror.cosmoja().filter(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA);
    // A local pane's pictures (`OVERLAY`) belong to its card.
    let base: Vec<(u32, Rect, bool)> = scene
        .windows
        .iter()
        .filter(|window| window.flags & window_flags::OVERLAY == 0)
        .filter_map(|window| match floating {
            Some(cosmoja) => {
                let float = cosmoja.windows.iter().find(|float| float.handle == window.handle)?;
                (float.state != WindowState::MINIMISED).then_some((window.handle, float.frame, false))
            }
            None => {
                let tile = window.place.chrome.map_or(window.place.rect, |chrome| chrome.tile);
                let title_only = window.flags & window_flags::TITLE_ONLY != 0;
                let boxy = window.place.chrome.is_some_and(|chrome| chrome.corners >> 4 != 0);
                let tile = if boxy && !title_only && tile.width >= 3 && tile.height >= 2 {
                    Rect { left: tile.left + 1, top: tile.top + 1, width: tile.width - 2, height: tile.height - 1 }
                } else {
                    tile
                };
                Some((window.handle, tile, title_only))
            }
        })
        .filter(|(_, rect, _)| rect.width > 0 && rect.height > 0)
        .collect();
    let area = area(screen);
    let slots = layout(&base, area);
    let pan = reveal(overview.selected, &slots, area);
    slots
        .iter()
        .zip(&base)
        .map(|(slot, &(_, tile, title_only))| Card { handle: slot.handle, rect: Rect { left: slot.rect.left - pan.0, top: slot.rect.top - pan.1, ..slot.rect }, tile, title_only })
        .collect()
}

/// `from` on its way to `to` at `progress` (0 to 1), in whole cells.
pub fn between(from: Rect, to: Rect, progress: f64) -> Rect {
    let at = |a: f64, b: f64| (a + (b - a) * progress).round();
    let (left, top) = (at(f64::from(from.left), f64::from(to.left)), at(f64::from(from.top), f64::from(to.top)));
    let right = at(f64::from(from.left) + f64::from(from.width), f64::from(to.left) + f64::from(to.width));
    let bottom = at(f64::from(from.top) + f64::from(from.height), f64::from(to.top) + f64::from(to.height));
    Rect { left: left as i32, top: top as i32, width: (right - left).max(1.0) as u16, height: (bottom - top).max(1.0) as u16 }
}

/// The overview's slots for windows with these tiles on the plane, in an
/// area of `cols` by `rows` (`overviewLayout`).
pub fn layout(base: &[(u32, Rect, bool)], (cols, rows): (i32, i32)) -> Vec<Slot> {
    if base.is_empty() {
        return Vec::new();
    }
    let left = base.iter().map(|(_, rect, _)| rect.left).min().unwrap_or(0);
    let top = base.iter().map(|(_, rect, _)| rect.top - 1).min().unwrap_or(0);
    let right = base.iter().map(|(_, rect, _)| rect.left + i32::from(rect.width)).max().unwrap_or(0);
    let bottom = base.iter().map(|(_, rect, _)| rect.top + i32::from(rect.height)).max().unwrap_or(0);
    let (width, height) = (f64::from((right - left).max(1)), f64::from((bottom - top).max(1)));
    let room = (f64::from((cols - EDGE * 2).max(1)), f64::from((rows - EDGE * 2).max(1)));
    let scale = (room.0 / width).min(room.1 / height).clamp(MIN_SCALE, 1.0);
    let offset = |room: f64, extent: f64| EDGE + ((room - (extent * scale).floor()) / 2.0).max(0.0).floor() as i32;
    let (origin_x, origin_y) = (offset(room.0, width), offset(room.1, height));
    let at = |value: i32, start: i32| (f64::from(value - start) * scale).floor() as i32;
    let slots: Vec<[i32; 4]> = base
        .iter()
        .map(|(_, rect, _)| {
            [
                origin_x + at(rect.left, left),
                origin_x + at(rect.left + i32::from(rect.width), left),
                origin_y + at(rect.top - 1, top),
                origin_y + at(rect.top + i32::from(rect.height), top),
            ]
        })
        .collect();
    base.iter()
        .zip(&slots)
        .map(|((handle, rect, title_only), &[x0, x1, y0, y1])| {
            let (mut slot_right, mut slot_bottom) = (x1, y1);
            for &[u0, u1, v0, v1] in &slots {
                if u0 > x0 && v0 < y1 && y0 < v1 {
                    slot_right = slot_right.min(u0 - GAP);
                }
                if v0 > y0 && u0 < x1 && x0 < u1 {
                    slot_bottom = slot_bottom.min(v0);
                }
            }
            let tile = Rect {
                left: x0,
                top: y0,
                width: (slot_right - x0).max(3) as u16,
                height: (slot_bottom - y0).max(if *title_only { 1 } else { 2 }) as u16,
            };
            Slot { handle: *handle, rect: if *title_only { tile } else { card_in_shape(tile, *rect) } }
        })
        .collect()
}

/// `tile` (a title row, then the card) narrowed or shortened so the card
/// has the shape of the window's tile, to the nearest cell.
fn card_in_shape(tile: Rect, window: Rect) -> Rect {
    let (columns, rows) = (i64::from(tile.width), i64::from(tile.height) - 1);
    let (width, height) = (i64::from(window.width), i64::from(window.height));
    if rows < 1 || width == 0 || height == 0 {
        return tile;
    }
    if columns * height > rows * width {
        let fitted = ((2 * rows * width + height) / (2 * height)).clamp(columns.min(3), columns);
        return Rect { left: tile.left + ((columns - fitted) / 2) as i32, width: fitted as u16, ..tile };
    }
    let fitted = ((2 * columns * height + width) / (2 * width)).clamp(1, rows);
    Rect { height: (fitted + 1) as u16, ..tile }
}

/// The pan that shows `selected` whole, starting from none (`revealPan`
/// from a resting grid), kept within the grid's ends.
fn reveal(selected: Option<u32>, slots: &[Slot], (cols, rows): (i32, i32)) -> (i32, i32) {
    if slots.is_empty() {
        return (0, 0);
    }
    let bounds = |start: i32, end: i32, cells: i32| (0.min(start - EDGE), 0.max(end - 0.max(cells - EDGE)));
    let x = bounds(slots.iter().map(|slot| slot.rect.left).min().unwrap_or(0), slots.iter().map(|slot| slot.rect.left + i32::from(slot.rect.width)).max().unwrap_or(0), cols);
    let y = bounds(slots.iter().map(|slot| slot.rect.top).min().unwrap_or(0), slots.iter().map(|slot| slot.rect.top + i32::from(slot.rect.height)).max().unwrap_or(0), rows);
    let Some(slot) = slots.iter().find(|slot| Some(slot.handle) == selected) else { return (0, 0) };
    let axis = |start: i32, extent: u16, cells: i32| {
        let most = start - EDGE;
        let least = start + i32::from(extent) - 0.max(cells - EDGE);
        if least <= most { most.min(least.max(0)) } else { most }
    };
    let pan = (axis(slot.rect.left, slot.rect.width, cols), axis(slot.rect.top, slot.rect.height, rows));
    (pan.0.clamp(x.0, x.1), pan.1.clamp(y.0, y.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_tiles_side_by_side_fit_the_screen_and_keep_a_gap() {
        let base = [(1, Rect { left: 0, top: 1, width: 60, height: 30 }, false), (2, Rect { left: 60, top: 1, width: 60, height: 30 }, false)];
        let slots = layout(&base, (120, 35));
        assert_eq!(slots.len(), 2);
        let (a, b) = (slots[0].rect, slots[1].rect);
        assert!(a.left >= EDGE && a.left + i32::from(a.width) < b.left, "{a:?} {b:?}");
        assert!(b.left + i32::from(b.width) <= 120 - EDGE + 1);
        assert_eq!(reveal(Some(2), &slots, (120, 35)), (0, 0), "a grid that fits does not pan");
    }

    #[test]
    fn a_grid_wider_than_the_screen_pans_to_the_selection() {
        let base: Vec<_> = (0..8).map(|index| (index, Rect { left: index as i32 * 200, top: 1, width: 200, height: 40 }, false)).collect();
        let slots = layout(&base, (80, 24));
        let last = slots.last().unwrap().rect;
        let pan = reveal(Some(7), &slots, (80, 24));
        assert!(last.left - pan.0 >= 0 && last.left + i32::from(last.width) - pan.0 <= 80, "{last:?} {pan:?}");
    }

    #[test]
    fn the_grid_stops_above_the_status_bar_and_the_hint_row() {
        // The guest's `overview_area`: the desktop's rows, less the hint's
        // when there are six or more.
        assert_eq!(area(Screen { cols: 177, rows: 50, cell_width: 9, cell_height: 20 }), (177, 48));
        assert_eq!(area(Screen { cols: 40, rows: 6, cell_width: 0, cell_height: 0 }), (40, 5));
    }

    #[test]
    fn the_zoom_runs_from_one_rect_to_the_other_in_whole_cells() {
        let from = Rect { left: 0, top: 0, width: 100, height: 40 };
        let to = Rect { left: 10, top: 5, width: 20, height: 8 };
        assert_eq!(between(from, to, 0.0), from);
        assert_eq!(between(from, to, 1.0), to);
        assert_eq!(between(from, to, 0.5), Rect { left: 5, top: 3, width: 60, height: 24 });
    }
}
