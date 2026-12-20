// SPDX-License-Identifier: AGPL-3.0-only
//! The gaps between Tiling's columns on screen, as the guest's
//! `ui/gestures.rs` finds them (`column_spans`, `gap_at`): the pointer on
//! one lights it up and a drag on it resizes both columns (the desktop runs
//! the drag; the client draws the guide, `zydra_desktop_paint::guide`).

use zydra_proto::Rect;
use zydra_proto::cosmoja::LayoutMode;
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{PanelKind, SceneSnapshot, Window};

/// The gap between the column holding window `left` and the next one of
/// its row, holding `right` (each column's first window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gap {
    pub left: u32,
    pub right: u32,
}

/// One column of the active row on screen: its first window and its
/// windows' tiles (with their corner bits), top to bottom.
struct Column {
    first: u32,
    tiles: Vec<(Rect, u8)>,
}

impl Column {
    fn span(&self) -> (i32, i32, i32, i32) {
        let left = self.tiles.iter().map(|(tile, _)| tile.left).min().unwrap_or(0);
        let right = self.tiles.iter().map(|(tile, _)| tile.left + i32::from(tile.width)).max().unwrap_or(0);
        let top = self.tiles.iter().map(|(tile, _)| tile.top).min().unwrap_or(0);
        let bottom = self.tiles.iter().map(|(tile, _)| tile.top + i32::from(tile.height)).max().unwrap_or(0);
        (left, right, top, bottom)
    }
}

/// The active row's framed windows by column, left to right, as `windows`
/// shows them.
fn columns<'a>(scene: &SceneSnapshot, windows: impl IntoIterator<Item = &'a Window>) -> Vec<Column> {
    let mut placed: Vec<(u32, u32, u32, Rect, u8)> = windows
        .into_iter()
        .filter(|window| window.place.workspace == scene.active_workspace)
        .filter_map(|window| window.place.chrome.map(|chrome| (window.place.column, window.place.stack, window.handle, chrome.tile, chrome.corners)))
        .collect();
    placed.sort_by_key(|&(column, stack, ..)| (column, stack));
    let mut columns: Vec<(u32, Column)> = Vec::new();
    for (column, _, handle, tile, corners) in placed {
        match columns.last_mut() {
            Some((number, held)) if *number == column => held.tiles.push((tile, corners)),
            _ => columns.push((column, Column { first: handle, tiles: vec![(tile, corners)] })),
        }
    }
    columns.into_iter().map(|(_, column)| column).collect()
}

/// The gap under cell `(col, row)`, above the status bar.
pub fn gap_at<'a>(scene: &SceneSnapshot, windows: impl IntoIterator<Item = &'a Window>, (col, row): (u16, u16)) -> Option<Gap> {
    if u32::from(row) + 1 >= u32::from(scene.screen.rows) {
        return None;
    }
    let (col, row) = (i32::from(col), i32::from(row));
    let columns = columns(scene, windows);
    columns.windows(2).find_map(|pair| {
        let ((_, right, top, bottom), (next, _, next_top, next_bottom)) = (pair[0].span(), pair[1].span());
        // Boxy tiles touch: their facing edge cells are the handle.
        let (from, to) = if right >= next { (right - 1, next + 1) } else { (right, next) };
        (col >= from && col < to && row >= top.min(next_top) && row < bottom.max(next_bottom)).then_some(Gap { left: pair[0].first, right: pair[1].first })
    })
}

/// The Tiling gap at `cell` while nothing covers the desktop (a panel other
/// than the status bar or a toast, the overview, Cosmoja), as the guest's
/// gestures find it.
pub fn gap_under(mirror: &Mirror, cell: (u16, u16)) -> Option<Gap> {
    let scene = mirror.scene()?;
    if mirror.cosmoja().is_some_and(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA) || mirror.rich().is_some_and(|rich| rich.overview.is_some()) {
        return None;
    }
    if !scene.panels.iter().all(|panel| matches!(panel.kind, PanelKind::STATUS_BAR | PanelKind::TOAST)) {
        return None;
    }
    gap_at(scene, &scene.windows, cell)
}

/// The tiles before `gap` and after it, while the two are still neighbours.
pub fn sides<'a>(scene: &SceneSnapshot, windows: impl IntoIterator<Item = &'a Window>, gap: Gap) -> Option<(Vec<(Rect, u8)>, Vec<(Rect, u8)>)> {
    let columns = columns(scene, windows);
    let at = columns.iter().position(|column| column.first == gap.left)?;
    let next = columns.get(at + 1).filter(|column| column.first == gap.right)?;
    Some((columns[at].tiles.clone(), next.tiles.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zydra_proto::Screen;
    use zydra_proto::scene::{Chrome, Place};

    fn window(handle: u32, column: u32, stack: u32, tile: Rect) -> Window {
        Window { handle, place: Place { rect: tile, workspace: 0, column, stack, chrome: Some(Chrome { tile, corners: 15, ..Chrome::default() }) }, ..Window::default() }
    }

    #[test]
    fn the_gap_between_two_columns_is_found_and_its_sides_are_their_tiles() {
        let scene = SceneSnapshot { screen: Screen { cols: 100, rows: 40, ..Screen::default() }, ..SceneSnapshot::default() };
        let windows = [
            window(1, 0, 0, Rect { left: 2, top: 1, width: 40, height: 37 }),
            window(2, 1, 0, Rect { left: 44, top: 1, width: 50, height: 18 }),
            window(3, 1, 1, Rect { left: 44, top: 19, width: 50, height: 19 }),
        ];
        assert_eq!(gap_at(&scene, &windows, (42, 10)), Some(Gap { left: 1, right: 2 }));
        assert_eq!(gap_at(&scene, &windows, (43, 30)), Some(Gap { left: 1, right: 2 }));
        assert_eq!(gap_at(&scene, &windows, (41, 10)), None, "on the left tile");
        assert_eq!(gap_at(&scene, &windows, (44, 10)), None, "on the right tile");
        assert_eq!(gap_at(&scene, &windows, (42, 39)), None, "the status bar");
        let (before, after) = sides(&scene, &windows, Gap { left: 1, right: 2 }).unwrap();
        assert_eq!((before.len(), after.len()), (1, 2));
        assert_eq!(sides(&scene, &windows, Gap { left: 2, right: 1 }), None);
    }
}
