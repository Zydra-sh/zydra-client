// SPDX-License-Identifier: AGPL-3.0-only
//! The resize guide: the gap between two Tiling columns (or the boundary
//! between two stacked windows) lit as one shape while the pointer is on it
//! or drags it, edge to edge along both facing borders and around their
//! rounded corners. The guest's gestures and the native client's Tiling
//! painter both draw it from here.
use crate::{
    canvas::Canvas,
    chrome::{ROUNDED_RADIUS, SourceRect, rounded_coverage},
    frame::AppSize,
    inline::rect_pixel_geometry,
    layout::{CornerMask, Rect, desktop_area, signed, visible},
};

/// Puts pixel coordinates far from zero, so windows partly off screen keep
/// positive rectangles.
const GUIDE_SHIFT: i64 = 1 << 20;
/// A stack boundary has no gap: its shape is a bar this many pixels thick
/// astride the line, with the corners around it.
const BOUNDARY_BAR: u32 = 4;
/// How far the lit border reaches into a window.
const GUIDE_STROKE: u32 = 2;

/// The lit gap or boundary and the screen cells its picture covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GapGuide {
    /// Where the picture goes, in screen cells: the gap and far enough into
    /// each window for its rounded corners, cut to the desktop area.
    pub rect: Rect,
    /// A boundary between stacked windows (the guide runs across).
    pub vertical: bool,
    /// A drag holds it: a stronger fill than hover's.
    pub active: bool,
    /// The windows before the gap (left or above) and after it, with their
    /// corners, in screen cells.
    pub before: Vec<(Rect, CornerMask)>,
    pub after: Vec<(Rect, CornerMask)>,
    /// The terminal, for the pixel edges cells are drawn at.
    pub size: AppSize,
}

impl GapGuide {
    /// The guide between `before` and `after` on a terminal of `size`, or
    /// None when none of it shows above the status bar.
    pub fn new(before: Vec<(Rect, CornerMask)>, after: Vec<(Rect, CornerMask)>, vertical: bool, active: bool, size: AppSize) -> Option<Self> {
        // Far enough into each window for its rounded corners.
        let reach = |pixels: u16, cells: u16| {
            let cell = (u32::from(pixels) / u32::from(cells.max(1))).max(1);
            signed(u16::try_from((ROUNDED_RADIUS + 2).div_ceil(cell)).unwrap_or(1).max(1))
        };
        let all = || before.iter().chain(&after).map(|(rect, _)| *rect);
        let rect = if vertical {
            let reach = reach(size.pixel_height, size.rows);
            let edge = before.iter().map(|(rect, _)| rect.bottom()).max()?;
            let next = after.iter().map(|(rect, _)| rect.top).min()?;
            let left = all().map(|rect| rect.left).min()?;
            let right = all().map(|rect| rect.right()).max()?;
            Rect::new(left, edge - reach, u16::try_from(right - left).ok()?, u16::try_from(next - edge + reach * 2).ok()?)
        } else {
            let reach = reach(size.pixel_width, size.cols);
            let edge = before.iter().map(|(rect, _)| rect.right()).max()?;
            let next = after.iter().map(|(rect, _)| rect.left).min()?;
            let top = all().map(|rect| rect.top).min()?;
            let bottom = all().map(|rect| rect.bottom()).max()?;
            Rect::new(edge - reach, top, u16::try_from(next - edge + reach * 2).ok()?, u16::try_from(bottom - top).ok()?)
        };
        let shown = visible(rect, desktop_area(size))?;
        let rect = Rect::new(signed(shown.left), signed(shown.top), shown.width, shown.height);
        Some(Self { rect, vertical, active, before, after, size })
    }

    /// One shape over `canvas`, which covers [`Self::rect`]: the space
    /// between the windows' facing borders, edge to edge, and the corners
    /// outside their rounded ends, in `accent`; the borders it meets are
    /// lit. The windows sit at the pixel edges cells are drawn at, which
    /// are fractional cells when the terminal's pixels do not divide evenly
    /// into its cells.
    pub fn paint(&self, canvas: &mut Canvas, accent: [u8; 3]) {
        self.paint_rows(canvas, accent, true);
    }

    /// [`Self::paint`]; `reuse` works out the rows alike between the
    /// windows' rounded ends once.
    fn paint_rows(&self, canvas: &mut Canvas, accent: [u8; 3], reuse: bool) {
        let (width, height) = (canvas.width(), canvas.height());
        let (origin_x, origin_y, _, _) = rect_pixel_geometry(self.rect, self.size);
        let fill = if self.active { 150.0 } else { 96.0 };
        let edge = 235.0;
        let pixels = |rect: Rect, inset: u32| -> SourceRect {
            let (x, y, rect_width, rect_height) = rect_pixel_geometry(rect, self.size);
            let x = x - origin_x + GUIDE_SHIFT + i64::from(inset);
            let y = y - origin_y + GUIDE_SHIFT + i64::from(inset);
            SourceRect { x: x.max(0) as u32, y: y.max(0) as u32, width: rect_width.saturating_sub(inset * 2), height: rect_height.saturating_sub(inset * 2) }
        };
        let shapes: Vec<(SourceRect, SourceRect, CornerMask)> =
            self.before.iter().chain(&self.after).map(|(rect, corners)| (pixels(*rect, 0), pixels(*rect, GUIDE_STROKE), *corners)).collect();
        let shift = GUIDE_SHIFT as u32;
        // The facing borders and the span along them, in shifted pixels.
        let along = |shape: &SourceRect| if self.vertical { (shape.x, shape.x + shape.width) } else { (shape.y, shape.y + shape.height) };
        let across_end = |shape: &SourceRect| if self.vertical { shape.y + shape.height } else { shape.x + shape.width };
        let across_start = |shape: &SourceRect| if self.vertical { shape.y } else { shape.x };
        let count = self.before.len();
        let (Some(first), Some(second)) = (
            shapes[..count].iter().map(|(outer, _, _)| across_end(outer)).max(),
            shapes[count..].iter().map(|(outer, _, _)| across_start(outer)).min(),
        ) else {
            return;
        };
        let (Some(from), Some(to)) = (shapes.iter().map(|(outer, _, _)| along(outer).0).min(), shapes.iter().map(|(outer, _, _)| along(outer).1).max()) else {
            return;
        };
        let (bar_start, bar_end) = if second < first + BOUNDARY_BAR {
            let middle = (first + second) / 2;
            (middle - BOUNDARY_BAR / 2, middle + BOUNDARY_BAR / 2)
        } else {
            (first, second)
        };
        let reach = ROUNDED_RADIUS + GUIDE_STROKE;
        let (band_start, band_end) = (first.saturating_sub(reach), second + reach);
        let alpha_at = |px: u32, py: u32| -> u8 {
            let (across, at) = if self.vertical { (py, px) } else { (px, py) };
            if across < band_start || across >= band_end || at < from || at >= to {
                return 0;
            }
            let mut inside = 0_u8;
            let mut ring = 0_u8;
            for (outer, inner, corners) in &shapes {
                let covered = rounded_coverage(*outer, ROUNDED_RADIUS, *corners, px, py);
                let core = rounded_coverage(*inner, ROUNDED_RADIUS.saturating_sub(GUIDE_STROKE), *corners, px, py);
                inside = inside.max(covered);
                ring = ring.max(covered.saturating_sub(core));
            }
            let in_bar = (bar_start..bar_end).contains(&across);
            let open = if in_bar { 1.0 } else { 1.0 - f64::from(inside) / 255.0 };
            let alpha = (fill * open).max(edge * f64::from(ring) / 255.0);
            if alpha >= 1.0 { alpha.round() as u8 } else { 0 }
        };
        // Between the windows' rounded ends a gap's rows are all alike
        // (coverage there depends on x alone): such a row is worked out
        // once. A column gap's guide is a tall picture redrawn at every
        // step of a drag.
        let straight = |py: u32| {
            reuse
                && !self.vertical
                && (from..to).contains(&py)
                && shapes.iter().all(|(outer, _, _)| py >= outer.y + reach + 1 && py + 1 + reach < outer.y + outer.height)
        };
        let mut alike: Option<Vec<u8>> = None;
        let mut own = Vec::with_capacity(width as usize);
        for y in 0..height {
            let py = y + shift;
            let row: &[u8] = if straight(py) {
                alike.get_or_insert_with(|| (0..width).map(|x| alpha_at(x + shift, py)).collect())
            } else {
                own.clear();
                own.extend((0..width).map(|x| alpha_at(x + shift, py)));
                &own
            };
            for (x, &alpha) in row.iter().enumerate() {
                if alpha != 0 {
                    canvas.blend(x as i32, y as i32, [accent[0], accent[1], accent[2], alpha]);
                }
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Working out the alike rows once draws the guide pixel for pixel as
    /// working out every row does, hovered and dragged, for columns of one
    /// window and of a stack, at whole and fractional cell sizes.
    #[test]
    fn rows_worked_out_once_draw_the_same_guide() {
        let stack = vec![(Rect::new(33, 1, 40, 12), CornerMask { top_left: true, top_right: true, bottom_right: false, bottom_left: false, edges: Default::default() }), (Rect::new(33, 13, 40, 14), CornerMask { top_left: false, top_right: false, bottom_right: true, bottom_left: true, edges: Default::default() })];
        for size in [AppSize { cols: 80, rows: 30, pixel_width: 800, pixel_height: 660 }, AppSize { cols: 80, rows: 24, pixel_width: 668, pixel_height: 411 }] {
            for (after, active) in [(vec![(Rect::new(33, 1, 40, 26), CornerMask::ALL)], false), (stack.clone(), true)] {
                let guide = GapGuide::new(vec![(Rect::new(1, 1, 30, 26), CornerMask::ALL)], after, false, active, size).unwrap();
                let (_, _, width, height) = rect_pixel_geometry(guide.rect, size);
                let draw = |reuse: bool| {
                    let mut canvas = Canvas::new(width, height).unwrap();
                    guide.paint_rows(&mut canvas, [13, 115, 204], reuse);
                    canvas.into_frame()
                };
                let (once, every) = (draw(true), draw(false));
                assert!(once.rgba() == every.rgba(), "{size:?} active {active}");
                assert!(once.rgba().chunks_exact(4).any(|pixel| pixel[3] > 60), "lit");
            }
        }
    }
}
