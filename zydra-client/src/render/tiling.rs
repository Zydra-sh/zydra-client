// SPDX-License-Identifier: AGPL-3.0-only
//! The Tiling desktop: every window's content at its `Place.rect`, back to
//! front, framed from `Place.chrome` (the tile with its border, rounded
//! corners, a connected stack's separator, the title tag in the
//! workspace's accent), as the guest's text-only frames look. A pixel
//! window's picture fills its whole tile under the title tag, its corners
//! rounded as the tile's, as the SSH compositor draws it (it draws a
//! picture at the tile, not at the content's inset).

use zydra_desktop_paint::placeholder::placeholder_fill;
use zydra_desktop_paint::status::FooterColors;
use zydra_proto::Rect;
use zydra_proto::scene::{Panel, PanelKind, Window, corner_bits, window_flags};

use super::{Colors, View, boxy_outline, cell_rows, content, empty, fit, outline, panels, picture_commit, text, width};
use crate::frame::{Cell, CellText, Frame, Hit};

pub fn draw(frame: &mut Frame, view: &View, colors: &Colors) {
    let Some(scene) = view.mirror.scene() else { return };
    for window in scene.windows.iter().filter(|window| !super::is_overlay(window)) {
        let focused = scene.focus == Some(window.handle);
        // Where it shows while it eases to its place.
        let shown = view.ui.slides().shown(window);
        let drawn = shown.as_ref().unwrap_or(window);
        draw_window(frame, view, colors, drawn, focused);
        // Its pictures over its text, moving with it.
        let shift = (drawn.place.rect.left - window.place.rect.left, drawn.place.rect.top - window.place.rect.top);
        super::overlays(frame, view, colors, scene, window.handle, shift);
    }
    if let Some(slot) = empty::slot(view.mirror, view.ui.slides()) {
        placeholder(frame, view, colors, &crate::paint::colors(&scene.theme), slot);
    }
}

/// The hint's panel id, one no desktop uses.
const HINT_PANEL: u32 = u32::MAX;

/// The empty workspace's slot (`empty`): its inside in the slot's fill
/// (the Kitty tier's painter draws its border ring), and the launcher's
/// keys in its middle row, as the guest writes them there.
fn placeholder(frame: &mut Frame, view: &View, colors: &Colors, theme: &zydra_desktop_paint::palette::Colors, slot: Rect) {
    let area_rows = i32::from(view.screen.rows.saturating_sub(1));
    let [r, g, b] = placeholder_fill(theme);
    let fill = Cell::blank(colors.foreground, crate::frame::Rgb { r, g, b });
    for row in (slot.top + 1).max(0)..(slot.top + i32::from(slot.height) - 1).min(area_rows) {
        for col in slot.left + 1..slot.left + i32::from(slot.width) - 1 {
            if let Some(cell) = frame.cell_mut(col, row) {
                *cell = fill.clone();
            }
        }
    }
    let cells = empty::hint(theme);
    let (width, inner) = (cells.width(), slot.width.saturating_sub(2));
    let row = slot.top + i32::from(slot.height / 2);
    if width > inner || row < 0 || row >= area_rows {
        return;
    }
    let left = slot.left + 1 + i32::from((inner - width) / 2);
    let base = FooterColors::new(theme).base;
    let panel = Panel { id: HINT_PANEL, kind: PanelKind::OTHER, rect: Rect { left, top: row, width, height: 1 }, rows: vec![cell_rows::row(&cells)], ..Panel::default() };
    let detail = cell_rows::detail(HINT_PANEL, std::slice::from_ref(&cells), [base[0], base[1], base[2], u8::MAX], base, None, Vec::new());
    panels::draw_panel(frame, colors, &panel, Some(&detail), None, view.painted);
}

fn draw_window(frame: &mut Frame, view: &View, colors: &Colors, window: &Window, focused: bool) {
    let rect = window.place.rect;
    let hidden = window.flags & (window_flags::TITLE_ONLY | window_flags::CONTENT_HIDDEN) != 0;
    let picture = window.place.chrome.filter(|_| !hidden && picture_commit(view, window).is_some());
    if let Some(chrome) = window.place.chrome {
        let tile = chrome.tile;
        frame.fill(tile, &Cell::blank(colors.foreground, colors.background));
        frame.hits.push(tile, Hit::Window { source: view.ui.source(), window: window.handle });
        let line = if focused { colors.accent(chrome.accent) } else { colors.muted() };
        if !view.painted && picture.is_none() {
            let edges = chrome.corners >> 4;
            if edges != 0 {
                // Boxy: square, a line only on the edges it draws, so two
                // neighbours show one line between them.
                boxy_outline(frame, tile, line, edges);
            } else {
                let round = |bit: u8| chrome.corners & bit != 0;
                outline(frame, tile, line, [round(corner_bits::TOP_LEFT), round(corner_bits::TOP_RIGHT), round(corner_bits::BOTTOM_RIGHT), round(corner_bits::BOTTOM_LEFT)]);
            }
            if chrome.separator && tile.width >= 2 {
                let right = tile.left + i32::from(tile.width) - 1;
                for (col, glyph) in [(tile.left, "├"), (right, "┤")] {
                    if let Some(cell) = frame.cell_mut(col, tile.top) {
                        cell.text = CellText::new(glyph);
                    }
                }
            }
        }
        if let Some(chrome) = picture {
            content(frame, view, colors, window, chrome.tile, focused, Some(chrome.corners));
        }
        // Painted, the chrome's image carries the tag in the guest's small
        // type; cells drawn here would show the title again, enlarged.
        if !view.painted {
            tag(frame, colors, window, tile, focused, colors.accent(chrome.accent));
        }
    }
    if picture.is_some() || window.flags & window_flags::TITLE_ONLY != 0 {
        return;
    }
    if window.flags & window_flags::CONTENT_HIDDEN != 0 {
        frame.fill(rect, &Cell::blank(colors.foreground, colors.background));
        frame.hits.push(rect, Hit::Window { source: view.ui.source(), window: window.handle });
        return;
    }
    content(frame, view, colors, window, rect, focused, None);
}

/// The title tag on the tile's top edge, two cells in.
fn tag(frame: &mut Frame, colors: &Colors, window: &Window, tile: Rect, focused: bool, accent: crate::frame::Rgb) {
    let room = tile.width.saturating_sub(4);
    if room < 3 {
        return;
    }
    let label = format!(" {} ", fit(&window.title, room - 2));
    let (fg, bg) = if focused { (colors.on(accent), accent) } else { (colors.foreground, colors.background) };
    let attrs = if focused { zydra_proto::attrs::BOLD } else { 0 };
    text(frame, &label, tile.left + 2, tile.top, width(&label).min(room), fg, bg, attrs);
}
