// SPDX-License-Identifier: AGPL-3.0-only
//! The timeline under Tiling, as the guest's compositor draws it for the
//! owner's terminal on Kitty (`compositor/timeline_overlay.rs`,
//! `ui/timeline_desktop.rs`, `ui/timeline_panel.rs`):
//!
//! - The line (`Rich.strip`) is the status bar's top border, square, edge
//!   to edge, its bottom on the edge between the desktop and the status
//!   bar. It rests one or two pixels thin and grows in [`STRIP_LEVELS`]
//!   steps as the pointer comes within [`REACH_ROWS`] rows of it; it is at
//!   its tallest while the sheet is up, which rises behind it. Each level
//!   is its own picture, so the pointer moving only places another one. A
//!   panel on the row above the edge cuts a hole into it; a menu or a
//!   dialog hides it.
//! - The sheet's branches (`Graphic::Tree`) are drawn on its glass,
//!   joining the line from behind; the glass is the sheet's own: square,
//!   no border, its deep ink-teal frost (`sheet_tint`).
//! - The tooltip of the moment under the pointer is pure black with light
//!   text beside the pointer. A viewer gets it as the text of the sheet's
//!   blank first row ([`sheet_tip`]); that row is blanked and the tip drawn
//!   where the guest places it for the owner.

use std::collections::HashSet;
use std::ops::Range;

use zydra_desktop_paint::canvas::{Canvas, PixelRect};
use zydra_desktop_paint::cells::{STRIP_LEVELS, TimelineStrip, draw_thin_strip, level_height, strip_level};
use zydra_desktop_paint::frame::PixelFrame;
use zydra_desktop_paint::layout::CornerMask;
use zydra_proto::Rect;
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{Panel, PanelKind, SceneSnapshot};

use super::{Painter, cell_px, layer, place, timeline_strip, z};
use crate::frame::{Frame, ImageKey, ImageStore};

impl Painter {
    /// Tiling's line on the status bar's top edge (`Rich.strip`), at the
    /// level the pointer and the sheet give it. Its pictures stay stored
    /// while it is hidden.
    pub(super) fn timeline_line(&mut self, frame: &mut Frame, scene: &SceneSnapshot, mirror: &Mirror, pointer: Option<(u16, u16)>, images: &mut ImageStore, used: &mut HashSet<ImageKey>) -> Result<(), String> {
        let cell = cell_px(frame.screen);
        let wanted = (|| {
            let strip = mirror.rich()?.strip.clone().filter(|strip| strip.columns != 0)?;
            if !line_shows(scene) {
                return None;
            }
            let bar = scene.panels.iter().find(|panel| panel.kind == PanelKind::STATUS_BAR)?;
            let edge = u16::try_from(bar.rect.top).ok().filter(|edge| *edge > 0)?;
            let row = i32::from(edge) - 1;
            let columns = strip.columns.min(frame.screen.cols.saturating_sub(strip.left));
            if columns == 0 {
                return None;
            }
            let left = i32::from(strip.left);
            let sheet_up = scene.panels.iter().any(|panel| panel.kind == PanelKind::TIMELINE_SHEET);
            let holes = scene
                .panels
                .iter()
                .filter(|panel| !matches!(panel.kind, PanelKind::STATUS_BAR | PanelKind::TIMELINE_SHEET))
                .filter(|panel| panel.rect.top <= row && row < panel.rect.top + i32::from(panel.rect.height))
                .map(|panel| {
                    let start = (panel.rect.left - left).max(0) as u32 * cell.0;
                    let end = (panel.rect.left + i32::from(panel.rect.width) - left).max(0) as u32 * cell.0;
                    start..end
                })
                .filter(|hole| !hole.is_empty())
                .collect();
            let key = LineKey { strip: timeline_strip(&strip), columns, cell, level: line_level(pointer, edge, sheet_up), holes };
            Some((Rect { left, top: row, width: columns, height: 1 }, key))
        })();
        let Some((rect, key)) = wanted else {
            for kept in &self.line {
                used.insert(kept.key);
            }
            return Ok(());
        };
        let held = std::mem::take(&mut self.line);
        self.line = self.keep_looks(held, key.clone(), STRIP_LEVELS, images, used, || line_picture(&key))?;
        place(frame, used, self.line[0].key, rect, z::TIMELINE_LINE, layer::TIMELINE_LINE, 0);
        Ok(())
    }

    /// The sheet's tip `tip` as the tooltip beside the pointer.
    pub(super) fn timeline_tip(&mut self, frame: &mut Frame, tip: Option<String>, pointer: Option<(u16, u16)>, images: &mut ImageStore, used: &mut HashSet<ImageKey>) -> Result<(), String> {
        let cell = cell_px(frame.screen);
        let screen = (frame.screen.cols, frame.screen.rows);
        let Some((rect, key)) = tip.zip(pointer).and_then(|(text, pointer)| tooltip(&text, pointer, screen, cell)) else {
            self.tip = None;
            return Ok(());
        };
        let kept = self.tip.take();
        let kept = self.keep(kept, key.clone(), images, || tooltip_picture(&key))?;
        place(frame, used, kept.key, rect, z::TOOLTIP, layer::TOOLTIP, 0);
        self.tip = Some(kept);
        Ok(())
    }
}

/// The line grows as the pointer comes within this many rows above it
/// (the guest's `timeline_panel::REACH_ROWS`).
const REACH_ROWS: f64 = 4.0;

/// The line's level ([`strip_level`]) for the pointer on cell `pointer`
/// with the status bar's top edge at the top of row `edge`: the tallest
/// while the sheet is up, else growing as the pointer's middle comes
/// within [`REACH_ROWS`] rows above the edge; on the bar or below it, the
/// tallest.
pub(super) fn line_level(pointer: Option<(u16, u16)>, edge: u16, sheet_up: bool) -> usize {
    if sheet_up {
        return STRIP_LEVELS - 1;
    }
    let Some((_, row)) = pointer else { return 0 };
    let above = f64::from(edge) - (f64::from(row) + 0.5);
    strip_level((1.0 - above.max(0.0) / REACH_ROWS).clamp(0.0, 1.0))
}

/// Whether the line shows at all with these panels up: not under a menu,
/// the launcher or a dialog (the guest hides it under any overlay); the
/// status bar, the sheet, toasts and notices leave it.
pub(super) fn line_shows(scene: &SceneSnapshot) -> bool {
    scene.panels.iter().all(|panel| matches!(panel.kind, PanelKind::STATUS_BAR | PanelKind::TIMELINE_SHEET | PanelKind::TOAST | PanelKind::NOTICE))
}

/// What one picture of the line is drawn from.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LineKey {
    pub strip: TimelineStrip,
    /// The line's columns and the cell's pixels.
    pub columns: u16,
    pub cell: (u32, u32),
    pub level: usize,
    /// Pixel columns a panel on the row above the edge cuts out.
    pub holes: Vec<Range<u32>>,
}

/// The line as a picture one row tall, clear but for the line along its
/// bottom, so it lies on the row above the status bar with its bottom on
/// the edge.
pub(super) fn line_picture(key: &LineKey) -> anyhow::Result<PixelFrame> {
    let width = u32::from(key.columns) * key.cell.0;
    let height = level_height(key.level, key.cell.1).clamp(1, key.cell.1.max(1));
    let mut line = Canvas::new(width, height)?;
    draw_thin_strip(&mut line, key.cell.0, &key.strip);
    for hole in &key.holes {
        let (start, end) = (hole.start.min(width), hole.end.min(width));
        if end > start {
            line.fill(PixelRect::new(start, 0, end - start, height), [0; 4]);
        }
    }
    let mut canvas = Canvas::new(width, key.cell.1.max(1))?;
    super::blit(&mut canvas, &line, 0, (key.cell.1.max(1) - height) as i32);
    Ok(canvas.into_frame())
}

/// The tip a viewer gets on the timeline sheet's blank first row: its
/// text, when the row has words and no control on it.
pub(super) fn sheet_tip(panel: &Panel) -> Option<String> {
    if panel.kind != PanelKind::TIMELINE_SHEET || panel.targets.iter().any(|target| target.rect.top == 0) {
        return None;
    }
    let text: String = panel.rows.first()?.runs.iter().map(|run| run.text.as_str()).collect();
    let tip = text.trim();
    (!tip.is_empty()).then(|| tip.to_owned())
}

/// The tooltip's text size and padding in pixels for rows `cell_height`
/// px tall (the guest's `tooltip_metrics`).
fn tooltip_metrics(cell_height: u32) -> (u32, u32, u32) {
    let font = (cell_height * 3 / 5).max(8);
    (font, (cell_height * 2 / 5).max(4), (cell_height / 5).max(2))
}

/// The tooltip's size in pixels.
fn tooltip_size(text: &str, cell_height: u32) -> (u32, u32) {
    let (font, pad_x, pad_y) = tooltip_metrics(cell_height);
    ((Canvas::text_width(text, font) + pad_x * 2).max(1), (Canvas::text_height(font) + pad_y * 2).max(1))
}

/// Where a tooltip `size` px large goes for the pointer at pixel `pointer`
/// on a screen `screen` px large: above and to the right of the pointer,
/// to its left where the right edge is near, below it where the top is
/// (the guest's `tooltip_place`).
fn tooltip_at(size: (u32, u32), pointer: (u32, u32), screen: (u32, u32), cell: (u32, u32)) -> (u32, u32) {
    let gap = (cell.0 * 3 / 2, cell.1 / 3);
    let right = pointer.0 + gap.0;
    let x = if right + size.0 <= screen.0 { right } else { pointer.0.saturating_sub(gap.0 + size.0) };
    let y = match pointer.1.checked_sub(gap.1 + size.1) {
        Some(above) => above,
        None => (pointer.1 + cell.1).min(screen.1.saturating_sub(size.1)),
    };
    (x.min(screen.0.saturating_sub(size.0)), y)
}

/// The tooltip as placed: the cells its picture covers and what the
/// picture is drawn from.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct TipKey {
    pub text: String,
    pub cell: (u32, u32),
    /// The tooltip's top-left pixel inside the covered cells.
    pub offset: (u32, u32),
    pub cells: (u16, u16),
}

/// The tooltip for `text` with the pointer on cell `pointer` of `screen`:
/// the cells its picture covers and its key. The client knows the
/// pointer's cell; it points at the cell's middle.
pub(super) fn tooltip(text: &str, pointer: (u16, u16), screen: (u16, u16), cell: (u32, u32)) -> Option<(Rect, TipKey)> {
    if cell.0 == 0 || cell.1 == 0 {
        return None;
    }
    let screen_px = (u32::from(screen.0) * cell.0, u32::from(screen.1) * cell.1);
    let (width, height) = tooltip_size(text, cell.1);
    let size = (width.min(screen_px.0), height.min(screen_px.1));
    let at = (u32::from(pointer.0) * cell.0 + cell.0 / 2, u32::from(pointer.1) * cell.1 + cell.1 / 2);
    let (x, y) = tooltip_at(size, at, screen_px, cell);
    let (left, top) = (x / cell.0, y / cell.1);
    let (right, bottom) = ((x + size.0).div_ceil(cell.0).min(u32::from(screen.0)), (y + size.1).div_ceil(cell.1).min(u32::from(screen.1)));
    let cells = ((right.saturating_sub(left)) as u16, (bottom.saturating_sub(top)) as u16);
    (cells.0 > 0 && cells.1 > 0).then(|| {
        let rect = Rect { left: left as i32, top: top as i32, width: cells.0, height: cells.1 };
        (rect, TipKey { text: text.to_owned(), cell, offset: (x - left * cell.0, y - top * cell.1), cells })
    })
}

/// The tooltip's picture: the text on pure black with slightly rounded
/// corners, at its offset in a clear picture of its cells.
pub(super) fn tooltip_picture(key: &TipKey) -> anyhow::Result<PixelFrame> {
    let (font, pad_x, pad_y) = tooltip_metrics(key.cell.1);
    let (width, height) = tooltip_size(&key.text, key.cell.1);
    let mut canvas = Canvas::new(u32::from(key.cells.0) * key.cell.0, u32::from(key.cells.1) * key.cell.1)?;
    let radius = (key.cell.1 / 6).max(2);
    let (x, y) = key.offset;
    canvas.rounded_panel(PixelRect::new(x, y, width, height), radius, CornerMask::ALL, [0, 0, 0, 255], [0, 0, 0, 0]);
    canvas.text_sized((x + pad_x) as i32, (y + pad_y) as i32, &key.text, font, [236, 238, 240, 255]);
    Ok(canvas.into_frame())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zydra_proto::common::{Row, Run};
    use zydra_proto::scene::HitTarget;

    #[test]
    fn the_line_rests_thin_and_grows_as_the_pointer_nears_it() {
        // The status bar on row 48: its top edge is the top of row 48.
        assert_eq!(line_level(None, 48, false), 0);
        assert_eq!(line_level(Some((10, 10)), 48, false), 0);
        assert_eq!(line_level(Some((10, 44)), 48, false), 1, "3.5 rows above: an eighth of the way");
        assert_eq!(line_level(Some((10, 47)), 48, false), 4, "half a row above");
        assert_eq!(line_level(Some((10, 48)), 48, false), STRIP_LEVELS - 1, "on the bar");
        assert_eq!(line_level(None, 48, true), STRIP_LEVELS - 1, "the sheet holds it up");
    }

    #[test]
    fn the_line_picture_is_one_row_with_the_line_on_its_bottom_and_holes_cut() {
        let strip = TimelineStrip { pieces: vec![(0, 80)], played: 80, dots: vec![], head: None, colors: zydra_desktop_paint::cells::StripColors { line: [200; 3], branch: [200; 3], played: [80, 160, 255], snapshot: [255, 190, 60], playhead: [255; 3], gap: [120; 3] } };
        let key = LineKey { strip, columns: 10, cell: (10, 20), level: STRIP_LEVELS - 1, holes: vec![20..40] };
        let frame = line_picture(&key).unwrap();
        assert_eq!((frame.width(), frame.height()), (100, 20));
        let alpha = |x: u32, y: u32| frame.rgba()[((y * 100 + x) * 4 + 3) as usize];
        let thick = level_height(STRIP_LEVELS - 1, 20);
        assert_eq!(alpha(5, 0), 0, "clear above the line");
        assert_ne!(alpha(5, 19), 0, "the line on the bottom edge");
        assert_ne!(alpha(5, 20 - thick), 0, "as thick as its level");
        assert_eq!(alpha(5, 19 - thick), 0);
        assert_eq!(alpha(30, 19), 0, "a panel's hole");
    }

    fn sheet(rows: &[&str], targets: Vec<HitTarget>) -> Panel {
        let rows = rows.iter().map(|text| Row { runs: vec![Run { text: (*text).to_owned(), ..Run::default() }], wrapped: false }).collect();
        Panel { id: 9, kind: PanelKind::TIMELINE_SHEET, rows, targets, glass: true, ..Panel::default() }
    }

    #[test]
    fn the_tip_is_the_sheet_s_first_row_without_controls() {
        let tip = "03:37:06  \u{b7}  branch from 10:58, after 03:36";
        assert_eq!(sheet_tip(&sheet(&[&format!("      {tip}   "), "  Mark start"], vec![])), Some(tip.to_owned()));
        assert_eq!(sheet_tip(&sheet(&["      ", "  Mark start"], vec![])), None, "no tip");
        let control = HitTarget { rect: Rect { left: 2, top: 0, width: 4, height: 1 }, action: 1 };
        assert_eq!(sheet_tip(&sheet(&["  Live"], vec![control])), None, "a row with a control is no tip");
        let menu = Panel { kind: PanelKind::MENU, ..sheet(&["words"], vec![]) };
        assert_eq!(sheet_tip(&menu), None);
    }

    #[test]
    fn the_tooltip_sits_above_right_of_the_pointer_and_stays_on_screen() {
        // The painter sets the font before it draws (`Painter::paint`).
        let _ = zydra_desktop_paint::canvas::set_font(super::super::FONT);
        let cell = (10, 20);
        let (rect, key) = tooltip("03:37:06", (50, 40), (192, 49), cell).unwrap();
        let (x, y) = (rect.left as u32 * 10 + key.offset.0, rect.top as u32 * 20 + key.offset.1);
        assert!(x > 505 && y + tooltip_size("03:37:06", 20).1 < 810, "above right of the pointer: {x},{y}");
        // At the right edge it goes to the pointer's left.
        let (rect, key) = tooltip("03:37:06", (191, 40), (192, 49), cell).unwrap();
        let x = rect.left as u32 * 10 + key.offset.0;
        assert!(x + tooltip_size("03:37:06", 20).0 <= 1915, "left of the pointer: {x}");
        assert!(rect.left + i32::from(rect.width) <= 192);
        let picture = tooltip_picture(&key).unwrap();
        assert_eq!((picture.width(), picture.height()), (u32::from(key.cells.0) * 10, u32::from(key.cells.1) * 20));
    }
}
