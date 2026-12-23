// SPDX-License-Identifier: AGPL-3.0-only
//! The timeline's branches as they grow out of the line on the status bar's
//! top edge (timeline bar v2, restyled for 1.4): each branch leaves its
//! parent exactly at its fork as a smooth curve, then runs on just above as
//! a 3 px stroke with a round cap at its end, its recorded time, the gaps
//! in it as fainter stretches of the same stroke, its snapshots as 5 px dots, the stretch watched up to the
//! playhead and, when the playhead is on that branch, a 2 px line in the
//! watched colour across the drawing with a white knob ringed in that
//! colour on its lane.
//!
//! The drawing spans several cell rows; each row is its own graphic
//! ([`GraphicCell::timeline_tree`]) that draws its slice. Positions are in
//! eighths of a column across and sixteenths of a row up from the drawing's
//! bottom edge, which is the status bar's top edge, so every row agrees to
//! the pixel and the text substitute rounds them to cells.

use super::strip::{StripColors, disc, level_height, shade};
use super::{Canvas, CellStyle, Graphic, GraphicCell, MAX_GRAPHIC_COLUMNS};
use std::sync::Arc;

/// Samples along a limb's bend.
const BEND_SEGMENTS: usize = 24;
/// The web's row, which the stroke, dot and knob sizes scale from.
const WEB_ROW: f32 = 22.0;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct TimelineTree {
    pub columns: u16,
    /// Cell rows the drawing spans; row 0 is the bottom one.
    pub rows: u16,
    /// The line's thickness level ([`crate::compositor::level_height`]):
    /// the branches' seek bars are drawn in proportion to it.
    pub level: u8,
    pub limbs: Vec<Limb>,
    /// Precomposited over the background the rows sit on.
    pub colors: StripColors,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Limb {
    /// Where it leaves its parent, in eighths of a column.
    pub x: u16,
    /// Its parent's height and its own, in sixteenths of a row above the
    /// bottom edge (the line is at 0).
    pub from: u16,
    pub to: u16,
    /// Where its curve reaches its own height, and where it ends.
    pub bend: u16,
    pub end: u16,
    /// Its recorded stretches from `x` to `end`, sorted; the space between
    /// two is a gap.
    pub pieces: Vec<(u16, u16)>,
    /// Restorable snapshots on it, in eighths of a column.
    pub dots: Vec<u16>,
    /// Watched up to here: the playhead, where the playhead's branch leaves
    /// this one, or `x` when nothing on it is watched.
    pub played: u16,
    /// The playhead, when it is on this branch.
    pub head: Option<u16>,
    /// The pointer is on it: it shows in the line's colour.
    pub lit: bool,
}

/// A branch's stroke in pixels on rows `cell_height` px tall: 3 px at the
/// web's 22 px row, at least 2.
pub fn limb_thickness(cell_height: u32) -> f32 {
    (3.0 * cell_height as f32 / WEB_ROW).round().max(2.0)
}

impl GraphicCell {
    /// Row `row` (0 at the bottom) of `tree` across its columns.
    pub fn timeline_tree(tree: Arc<TimelineTree>, row: u16, style: CellStyle) -> Self {
        let columns = tree.columns.clamp(1, MAX_GRAPHIC_COLUMNS);
        let (substitute, colors): (String, Vec<[u8; 3]>) = tree.substitute(row).into_iter().unzip();
        let mut cell = Self::new(Graphic::TimelineTree { tree, row }, columns, &substitute, style);
        cell.substitute_fg = Some(colors.into_boxed_slice());
        cell
    }

    /// The branch mark for "Branch from here", two columns: a line with a
    /// limb bending up off it to a dot, the timeline's own drawing in small.
    /// Text tiers show the limb's box drawing.
    pub fn branch_mark(color: [u8; 3], style: CellStyle) -> Self {
        Self::new(Graphic::BranchMark { color }, 2, "\u{256D}\u{2500}", CellStyle { fg: color, ..style })
    }
}

impl TimelineTree {
    /// Row `row` as box-drawing glyphs, one per column: a limb rises in its
    /// fork's column (`╭` where it turns, `│` below, `┴` where it leaves a
    /// limb) and runs on as `─`, watched `━`, its snapshots `┃`, the
    /// playhead `█`.
    pub fn substitute(&self, row: u16) -> Vec<(char, [u8; 3])> {
        let columns = usize::from(self.columns.max(1));
        let mut cells = vec![(' ', self.colors.branch); columns];
        let column = |at: u16| usize::from(at / 8).min(columns - 1);
        let row_of = |height: u16| i32::from(height / 16);
        let row = i32::from(row);
        for limb in &self.limbs {
            let color = if limb.lit { self.colors.line } else { self.colors.branch };
            let (start, lane) = (column(limb.x), row_of(limb.to));
            let parent = if limb.from == 0 { -1 } else { row_of(limb.from) };
            if row == lane {
                for (index, cell) in cells.iter_mut().enumerate().take(column(limb.end).max(start) + 1).skip(start + 1) {
                    let watched = index * 8 + 4 <= usize::from(limb.played);
                    *cell = if watched { ('\u{2501}', self.colors.played) } else { ('\u{2500}', color) };
                }
                cells[start] = ('\u{256D}', color);
                for &dot in &limb.dots {
                    cells[column(dot)] = ('\u{2503}', self.colors.snapshot);
                }
                if let Some(head) = limb.head {
                    cells[column(head)] = ('\u{2588}', self.colors.playhead);
                }
            } else if parent < row && row < lane {
                cells[start] = ('\u{2502}', color);
            } else if row == parent {
                cells[start] = ('\u{2534}', color);
            }
        }
        cells
    }
}

/// Draws row `row` of `tree`, `cell` px per cell.
pub fn draw_tree_row(canvas: &mut Canvas, cell: (u32, u32), tree: &TimelineTree, row: u16) {
    let (cell_width, cell_height) = (cell.0 as f32, cell.1 as f32);
    let scale = cell_height / WEB_ROW;
    let line = level_height(usize::from(tree.level), cell.1).min(cell.1) as f32;
    let width = limb_thickness(cell.1);
    let half = width / 2.0;
    let dot = (5.0 * scale / 2.0).max(1.5);
    // Tree coordinates to this row's pixels.
    let x = |at: u16| f32::from(at) * cell_width / 8.0;
    let bottom = (f32::from(row) + 1.0) * cell_height;
    let y = |height: u16| bottom - f32::from(height) * cell_height / 16.0;
    let lit = tree.colors.lit();
    let mut heads = Vec::new();
    for limb in &tree.limbs {
        let color = if limb.lit { lit } else { tree.colors.branch };
        // Nothing on a branch is watched until the watched stretch reaches
        // past its start.
        let played = if limb.played > limb.x { x(limb.played) } else { f32::NEG_INFINITY };
        let paint = |px: f32| if px < played { tree.colors.played } else { color };
        // A branch off the line leaves it from the line's middle; one off
        // another branch from that one's.
        let from = if limb.from == 0 { y(0) - line / 2.0 } else { y(limb.from) };
        let (x0, y0, x1, y1) = (x(limb.x), from, x(limb.bend), y(limb.to));
        let points = bend(x0, y0, x1, y1, width, width);
        let reach = half + 1.0;
        let (low, high) = (y0.max(y1) + reach, y0.min(y1) - reach);
        shade(canvas, (x0 - reach, high, x1 + reach, low), |px, py| {
            points.windows(2).any(|pair| within(pair[0], pair[1], px, py)).then(|| paint(px))
        });
        // The run at its own height, one unbroken stroke: its gaps in the
        // fainter gap colour, a round cap at its end.
        let end = x(limb.end).max(x1);
        let covered = |px: f32| limb.pieces.iter().any(|&(start, stop)| (x(start)..x(stop)).contains(&px));
        let first = limb.pieces.first().map_or(x1, |&(start, _)| x(start));
        let last = limb.pieces.last().map_or(end, |&(_, stop)| x(stop).min(end));
        shade(canvas, (x1, y1 - half, end + half, y1 + half), |px, py| {
            if px < x1 {
                None
            } else if px >= end {
                // The cap, on a branch whose recording reaches its end.
                let (dx, dy) = (px - end, py - y1);
                (last >= end && dx * dx + dy * dy <= half * half).then(|| paint(end))
            } else if covered(px) || px < first {
                Some(paint(px))
            } else {
                Some(tree.colors.gap)
            }
        });
        // Where on the limb a position lies: on its curve or its run.
        let height_at = |at: f32| {
            if at >= x1 {
                return y1;
            }
            points.windows(2).find(|pair| (pair[0].0..=pair[1].0).contains(&at)).map_or(y1, |pair| {
                let t = if pair[1].0 > pair[0].0 { (at - pair[0].0) / (pair[1].0 - pair[0].0) } else { 0.0 };
                pair[0].1 + (pair[1].1 - pair[0].1) * t
            })
        };
        for &at in &limb.dots {
            disc(canvas, x(at), height_at(x(at)), dot, tree.colors.snapshot);
        }
        if let Some(head) = limb.head {
            heads.push((x(head), height_at(x(head))));
        }
    }
    // The playhead over every branch: a 2 px line in the watched colour
    // across the whole drawing, and on its lane a white knob (10 px)
    // ringed in that colour.
    let top = bottom - f32::from(tree.rows.max(1)) * cell_height;
    let (outer, ring) = ((10.0 * scale / 2.0).max(3.0), (1.5 * scale).max(1.0));
    for (centre, lane) in heads {
        let stroke = (scale * 2.0).round().max(1.0) / 2.0;
        shade(canvas, (centre - stroke, top, centre + stroke, bottom), |px, _| (px >= centre - stroke && px < centre + stroke).then_some(tree.colors.played));
        disc(canvas, centre, lane, outer, tree.colors.played);
        disc(canvas, centre, lane, outer - ring, tree.colors.playhead);
    }
}

/// A cubic bend from `(x0, y0)` to `(x1, y1)` with level ends, its
/// thickness easing from `base` to `width`: points as (x, y, thickness).
fn bend(x0: f32, y0: f32, x1: f32, y1: f32, base: f32, width: f32) -> Vec<(f32, f32, f32)> {
    let middle = (x0 + x1) / 2.0;
    (0..=BEND_SEGMENTS)
        .map(|step| {
            let t = step as f32 / BEND_SEGMENTS as f32;
            let u = 1.0 - t;
            let px = u * u * u * x0 + 3.0 * u * u * t * middle + 3.0 * u * t * t * middle + t * t * t * x1;
            let py = u * u * u * y0 + 3.0 * u * u * t * y0 + 3.0 * u * t * t * y1 + t * t * t * y1;
            let eased = t * t * (3.0 - 2.0 * t);
            (px, py, base + (width - base) * eased)
        })
        .collect()
}

/// The branch mark ([`GraphicCell::branch_mark`]) across the whole canvas.
pub fn draw_branch_mark(canvas: &mut Canvas, color: [u8; 3]) {
    let (width, height) = (canvas.width() as f32, canvas.height() as f32);
    let stroke = (height / 10.0).max(1.5);
    let half = stroke / 2.0;
    let (low, high) = (height * 0.7, height * 0.34);
    let (left, right) = (width * 0.1, width * 0.9);
    // The line, with round ends.
    shade(canvas, (left - half, low - half, right + half, low + half), |px, py| {
        let nearest = px.clamp(left, right);
        let (dx, dy) = (px - nearest, py - low);
        (dx * dx + dy * dy <= half * half).then_some(color)
    });
    // The limb: it bends up off the line and runs on to a dot.
    let (x0, x1, end) = (width * 0.2, width * 0.55, width * 0.74);
    let points = bend(x0, low, x1, high, stroke, stroke * 0.8);
    shade(canvas, (x0 - stroke, high - stroke, x1 + stroke, low + stroke), |px, py| {
        points.windows(2).any(|pair| within(pair[0], pair[1], px, py)).then_some(color)
    });
    let run = stroke * 0.4;
    shade(canvas, (x1, high - run, end, high + run), |px, py| (px <= end && (py - high).abs() <= run).then_some(color));
    disc(canvas, end, high, stroke * 1.15, color);
}

/// Whether `(px, py)` lies within the stroke from `a` to `b`, whose
/// thickness runs from `a`'s to `b`'s.
fn within(a: (f32, f32, f32), b: (f32, f32, f32), px: f32, py: f32) -> bool {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 { (((px - a.0) * dx + (py - a.1) * dy) / length).clamp(0.0, 1.0) } else { 0.0 };
    let (nx, ny) = (a.0 + dx * t - px, a.1 + dy * t - py);
    let half = (a.2 + (b.2 - a.2) * t) / 2.0;
    nx * nx + ny * ny <= half * half
}
