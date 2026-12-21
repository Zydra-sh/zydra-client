// SPDX-License-Identifier: AGPL-3.0-only
//! The desktop timeline's line (timeline bar v2): a border, not a seek
//! bar. Square, no rounded ends, dots or knobs. Colours show stretches of
//! time: recorded time on the line's path, the stretch already watched (to
//! the playhead, or all of it while live), the gaps between recordings as
//! dots of their own colour (dashes on a line too thin for dots),
//! snapshots as short ticks of their own colour, and while watching the
//! playhead as a tick.
//!
//! Positions are in eighths of a column, so a raster places them to the
//! pixel and the text substitute rounds them to whole columns.

use super::{Canvas, CellStyle, Graphic, GraphicCell, MAX_GRAPHIC_COLUMNS, over};

/// Opaque colours, already composited over what the line is drawn on.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct StripColors {
    /// Recorded time on the line's path.
    pub line: [u8; 3],
    /// Branches off the path.
    pub branch: [u8; 3],
    /// The watched stretch, up to the playhead; all of the line while live.
    pub played: [u8; 3],
    pub snapshot: [u8; 3],
    pub playhead: [u8; 3],
    /// The hatch of a gap: the VM off, parked or not recording.
    pub gap: [u8; 3],
}

impl StripColors {
    /// A branch under the pointer: brighter than the other branches. The
    /// tiling palette's recorded line is well apart from its branches and
    /// is the lit colour; the Cosmoja palette's line (text at 38 %) sits
    /// just under its branches (45 %), so there a branch lights toward the
    /// snapshot colour (the text) to about 85 %.
    pub fn lit(&self) -> [u8; 3] {
        let luma = |[r, g, b]: [u8; 3]| (54 * u32::from(r) + 183 * u32::from(g) + 19 * u32::from(b)) / 256;
        if luma(self.line).abs_diff(luma(self.branch)) >= 24 {
            return self.line;
        }
        let mix = |from: u8, to: u8| (i32::from(from) + (i32::from(to) - i32::from(from)) * 73 / 100) as u8;
        [0, 1, 2].map(|channel| mix(self.branch[channel], self.snapshot[channel]))
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct TimelineStrip {
    /// Every position is in eighths of a column from the strip's left edge,
    /// `0..=columns * 8`.
    ///
    /// Recorded stretches, sorted and disjoint. The space between two pieces
    /// is a collapsed gap.
    pub pieces: Vec<(u16, u16)>,
    /// The line left of this position is the watched stretch: the playhead,
    /// where the branch it is on leaves the line, or the end while live.
    pub played: u16,
    /// Restorable snapshots, sorted.
    pub dots: Vec<u16>,
    /// The playhead while it is on the line.
    pub head: Option<u16>,
    pub colors: StripColors,
}

impl GraphicCell {
    /// The strip across `columns` cells. The substitute is one glyph per
    /// column, each in its own colour.
    pub fn timeline(strip: TimelineStrip, columns: u16, style: CellStyle) -> Self {
        let columns = columns.clamp(1, MAX_GRAPHIC_COLUMNS);
        let (substitute, colors): (String, Vec<[u8; 3]>) = strip.substitute(columns).into_iter().unzip();
        let mut cell = Self::new(Graphic::Timeline(strip), columns, &substitute, style);
        cell.substitute_fg = Some(colors.into_boxed_slice());
        cell
    }
}

impl TimelineStrip {
    /// One glyph and its colour per column: the playhead, a snapshot,
    /// nothing before the first piece or after the last, a hatch in a gap,
    /// then the line, watched when the watched stretch reaches the column's
    /// middle.
    pub fn substitute(&self, columns: u16) -> Vec<(char, [u8; 3])> {
        let columns = columns.max(1);
        let colors = &self.colors;
        let column_of = |at: u16| usize::from((at / 8).min(columns - 1));
        let head = self.head.map(column_of);
        let first = self.pieces.first().map_or(0, |&(start, _)| u32::from(start));
        let last = self.pieces.last().map_or(0, |&(_, end)| u32::from(end));
        (0..usize::from(columns))
            .map(|column| {
                let start = column as u32 * 8;
                let played = u32::from(self.played) >= start + 4;
                if head == Some(column) {
                    ('\u{2588}', colors.playhead)
                } else if self.dots.iter().any(|dot| column_of(*dot) == column) {
                    ('\u{2503}', colors.snapshot)
                } else if start + 8 <= first || start >= last {
                    (' ', colors.line)
                } else if !self.covers(start, start + 8) {
                    ('\u{2571}', colors.gap)
                } else if played {
                    ('\u{2501}', colors.played)
                } else {
                    ('\u{2501}', colors.line)
                }
            })
            .collect()
    }

    /// Whether a non-empty piece overlaps `start..end` eighths.
    fn covers(&self, start: u32, end: u32) -> bool {
        let first = self.pieces.partition_point(|&(_, piece_end)| u32::from(piece_end) <= start);
        self.pieces[first..]
            .iter()
            .take_while(|&&(piece_start, _)| u32::from(piece_start) < end)
            .any(|&(piece_start, piece_end)| piece_end > piece_start)
    }
}

/// The width in pixels of a snapshot's tick and the playhead's at
/// `cell_width` px per column: a fifth of a column, at least 2 px.
pub fn tick_width(cell_width: f32) -> f32 {
    (cell_width / 5.0).round().max(2.0)
}

/// Whether `(px, py)` lies on one of a gap's dots: discs `radius` px round
/// on the row `middle`, four radii apart, each centred on a pixel's centre
/// so it reads crisp. The gaps of the branches and of a thick line draw
/// this way (no hatch).
pub fn dotted(px: f32, py: f32, middle: f32, radius: f32) -> bool {
    let period = (radius * 4.0).round().max(4.0);
    let centre = (px / period).floor() * period + (period / 2.0).floor() + 0.5;
    let (dx, dy) = (px - centre, py - middle);
    dx * dx + dy * dy <= radius * radius
}

/// Whether pixel column `px` of a gap starting at pixel `left` is on one of
/// its dashes: a column long each, three fifths of it lit. A line thinner
/// than the hatch's period shows a gap this way, so it reads as a broken
/// line rather than a faint speckle.
fn dashed(px: f32, left: f32, cell_width: f32) -> bool {
    let period = cell_width.round().max(4.0);
    (px - left).rem_euclid(period) < (period * 0.6).ceil()
}

/// Draws `strip` in a status bar cell row, `cell_width` px per column: the
/// line through the row's middle, about 3/16 of the row thick.
pub fn draw_strip(canvas: &mut Canvas, cell_width: u32, strip: &TimelineStrip) {
    let height = canvas.height();
    let thickness = ((height * 3 + 8) / 16).max(2).min(height) as f32;
    let top = ((height as f32 - thickness) / 2.0).floor();
    draw_line(canvas, cell_width as f32, top, top + thickness, strip);
}

/// Draws `strip` as the line on the status bar's top edge: the whole
/// canvas, as tall as the line is thick, its bottom on the edge.
pub fn draw_thin_strip(canvas: &mut Canvas, cell_width: u32, strip: &TimelineStrip) {
    let height = canvas.height() as f32;
    draw_line(canvas, cell_width as f32, 0.0, height, strip);
}

/// [`draw_thin_strip`] at a fractional `cell_width`: the line across a
/// canvas whose width is not a whole number of the strip's columns, as on
/// Cosmoja's dock.
pub fn draw_thin_strip_scaled(canvas: &mut Canvas, cell_width: f32, strip: &TimelineStrip) {
    let height = canvas.height() as f32;
    draw_line(canvas, cell_width, 0.0, height, strip);
}

/// The web's row, which the sheet line's dot and knob sizes scale from.
const WEB_ROW: f32 = 22.0;

/// The knob's radius and its ring's width on Cosmoja's sheet line for rows
/// `cell_height` px tall: the branches' (10 px and 1.5 px at a 22 px row).
fn knob_size(cell_height: u32) -> (f32, f32) {
    let scale = cell_height as f32 / WEB_ROW;
    ((10.0 * scale / 2.0).max(3.0), (1.5 * scale).max(1.0))
}

/// How far the knob on Cosmoja's sheet line reaches past a line `line` px
/// thick, above it and below it, for rows `cell_height` px tall.
pub fn sheet_knob_margin(cell_height: u32, line: u32) -> u32 {
    let (outer, _) = knob_size(cell_height);
    (outer - line as f32 / 2.0).ceil().max(0.0) as u32
}

/// Cosmoja's sheet line, as one unbroken track like a video's scrubber:
/// across the canvas between `margin` px from its top and its bottom, the
/// recorded time in the line's colour (watched up to the playhead in the
/// watched one), each gap a stretch of the same track in the fainter gap
/// colour, the snapshots as small ticks across it and the playhead as a
/// 10 px knob (the playhead's colour ringed in the watched one); `cell` px
/// per cell.
pub fn draw_sheet_line(canvas: &mut Canvas, cell: (u32, u32), margin: u32, strip: &TimelineStrip) {
    let (top, bottom) = (margin as f32, canvas.height().saturating_sub(margin) as f32);
    let width = canvas.width() as f32;
    let x = |at: u16| (f32::from(at) * cell.0 as f32 / 8.0).min(width);
    draw_track(canvas, x, top, bottom, strip);
    let middle = (top + bottom) / 2.0;
    let scale = cell.1 as f32 / WEB_ROW;
    let (tick, reach) = ((1.5 * scale).max(1.0), (bottom - top) / 2.0 + (2.0 * scale).max(1.0));
    for &at in &strip.dots {
        let centre = x(at);
        shade(canvas, (centre - tick / 2.0, middle - reach, centre + tick / 2.0, middle + reach), |_, _| Some(strip.colors.snapshot));
    }
    if let Some(head) = strip.head {
        let (outer, ring) = knob_size(cell.1);
        disc(canvas, x(head), middle, outer, strip.colors.played);
        disc(canvas, x(head), middle, outer - ring, strip.colors.playhead);
    }
}

/// The track between pixel rows `top` and `bottom` from the first piece's
/// start to the last one's end, unbroken: recorded time in the line's
/// colour, watched time up to `strip.played` in the watched one, and the
/// gaps between pieces in the gap colour; `x` places a strip position.
fn draw_track(canvas: &mut Canvas, x: impl Fn(u16) -> f32, top: f32, bottom: f32, strip: &TimelineStrip) {
    let colors = &strip.colors;
    let played = x(strip.played);
    let (Some(first), Some(last)) = (strip.pieces.first(), strip.pieces.last()) else {
        return;
    };
    let spans: Vec<(f32, f32)> = strip.pieces.iter().map(|&(start, end)| (x(start), x(end))).collect();
    let (left, right) = (x(first.0), x(last.1));
    shade(canvas, (left, top, right, bottom), |px, _| {
        if !(left..right).contains(&px) {
            None
        } else if !spans.iter().any(|&(from, to)| (from..to).contains(&px)) {
            Some(colors.gap)
        } else if px < played {
            Some(colors.played)
        } else {
            Some(colors.line)
        }
    });
}

/// The line between pixel rows `top` and `bottom`, square: its pieces, the
/// watched stretch, the gaps' dots (dashes on a thin line), the snapshots'
/// ticks and the playhead's.
fn draw_line(canvas: &mut Canvas, cell_width: f32, top: f32, bottom: f32, strip: &TimelineStrip) {
    let colors = &strip.colors;
    let width = canvas.width() as f32;
    let x = |at: u16| (f32::from(at) * cell_width / 8.0).min(width);
    let played = x(strip.played);
    for &(start, end) in &strip.pieces {
        let (left, right) = (x(start), x(end));
        if right > left {
            shade(canvas, (left, top, right, bottom), |px, _| {
                (left..right).contains(&px).then_some(if px < played { colors.played } else { colors.line })
            });
        }
    }
    // A line thinner than this shows a gap as dashes: dots that small would
    // read as a faint speckle.
    let thin = bottom - top < (cell_width * 0.6).round().max(4.0);
    let (middle, radius) = ((top + bottom) / 2.0, ((bottom - top) * 0.3).max(1.0));
    for pair in strip.pieces.windows(2) {
        // Whole pixels, so a dash's edges are crisp.
        let (left, right) = (x(pair[0].1).round(), x(pair[1].0).round());
        if right > left {
            shade(canvas, (left, top, right, bottom), |px, py| {
                let on = if thin { dashed(px, left, cell_width) } else { dotted(px, py, middle, radius) };
                ((left..right).contains(&px) && on).then_some(colors.gap)
            });
        }
    }
    let tick = tick_width(cell_width);
    for (at, color) in strip.dots.iter().map(|&at| (at, colors.snapshot)).chain(strip.head.map(|at| (at, colors.playhead))) {
        let left = (x(at) - tick / 2.0).clamp(0.0, (width - tick).max(0.0));
        shade(canvas, (left, top, left + tick, bottom), |px, py| (px >= left && px < left + tick && py >= top && py < bottom).then_some(color));
    }
}

/// A filled disc kept whole inside the canvas's width.
pub fn disc(canvas: &mut Canvas, x: f32, y: f32, radius: f32, color: [u8; 3]) {
    let x = x.clamp(radius, (canvas.width() as f32 - radius).max(radius));
    shade(canvas, (x - radius, y - radius, x + radius, y + radius), |px, py| {
        let (dx, dy) = (px - x, py - y);
        (dx * dx + dy * dy <= radius * radius).then_some(color)
    });
}

/// Blends each pixel of `bounds` (left, top, right, bottom) with the mean
/// colour of its 4x4 samples that `paint` colours, at alpha by their share.
pub fn shade(canvas: &mut Canvas, bounds: (f32, f32, f32, f32), paint: impl Fn(f32, f32) -> Option<[u8; 3]>) {
    let (left, top, right, bottom) = bounds;
    let clip = |value: f32, limit: u32| (value.max(0.0) as u32).min(limit);
    let (x0, x1) = (clip(left.floor(), canvas.width()), clip(right.ceil(), canvas.width()));
    let (y0, y1) = (clip(top.floor(), canvas.height()), clip(bottom.ceil(), canvas.height()));
    for y in y0..y1 {
        for x in x0..x1 {
            let mut sum = [0_u32; 3];
            let mut covered = 0_u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) / 4.0;
                    let py = y as f32 + (sy as f32 + 0.5) / 4.0;
                    if let Some(color) = paint(px, py) {
                        for (total, channel) in sum.iter_mut().zip(color) {
                            *total += u32::from(channel);
                        }
                        covered += 1;
                    }
                }
            }
            if covered != 0 {
                let [r, g, b] = sum.map(|total| ((total + covered / 2) / covered) as u8);
                canvas.blend(x as i32, y as i32, [r, g, b, (255 * covered / 16) as u8]);
            }
        }
    }
}

/// The strip's heights, from its resting line to its tallest.
pub const STRIP_LEVELS: usize = 6;

/// The strip's level at `growth` (0 at rest, 1 at its tallest).
pub fn strip_level(growth: f64) -> usize {
    let growth = if growth.is_finite() { growth.clamp(0.0, 1.0) } else { 0.0 };
    (growth * (STRIP_LEVELS - 1) as f64).round() as usize
}

/// The line's thickness in pixels at `level` in rows `cell_height` px tall:
/// a tenth of the row at rest (2 px on a 20 px row, at least 1 px), two
/// fifths of the row at its thickest, evenly between.
pub fn level_height(level: usize, cell_height: u32) -> u32 {
    let rest = (cell_height / 10).max(1);
    let tallest = (cell_height * 2 / 5).max(rest);
    let level = level.min(STRIP_LEVELS - 1) as u32;
    rest + ((tallest - rest) * level + (STRIP_LEVELS as u32 - 1) / 2) / (STRIP_LEVELS as u32 - 1)
}

/// The timeline's palette (timeline bar v2), chosen to sit calm on the
/// sheet's ink-teal frost and on any
/// desktop: recorded time a soft cool white, branches the same white
/// dimmer, the watched stretch a calm sky blue, snapshots honey amber, gaps
/// a muted rose (a slate hatch vanished on black at rest), the playhead
/// white. Light themes get the same hues darkened. Fixed, so a terminal
/// palette never turns them grey or purple.
pub fn line_colors(base: [u8; 3]) -> StripColors {
    let dark = 54 * u32::from(base[0]) + 183 * u32::from(base[1]) + 19 * u32::from(base[2]) < 128 * 256;
    if dark {
        StripColors {
            line: [214, 221, 228],
            branch: over([214, 221, 228, 150], base),
            played: [94, 176, 239],
            snapshot: [242, 186, 92],
            playhead: [255, 255, 255],
            gap: [224, 122, 138],
        }
    } else {
        StripColors {
            line: [52, 60, 72],
            branch: over([52, 60, 72, 150], base),
            played: [22, 110, 200],
            snapshot: [176, 112, 0],
            playhead: [0, 0, 0],
            gap: [176, 64, 84],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cosmoja's sheet line: the playhead is the branches' knob centred on
    /// the line, reaching past it above and below; snapshots are dots, not
    /// ticks through the line's whole thickness.
    #[test]
    fn the_sheet_line_has_the_branches_knob_and_dots() {
        let colors = StripColors { line: [100; 3], branch: [110; 3], played: [40, 120, 255], snapshot: [230; 3], playhead: [255; 3], gap: [60; 3] };
        let strip = TimelineStrip { pieces: vec![(0, 400)], played: 200, dots: vec![80], head: Some(200), colors };
        let (cell, thick) = ((9, 22), 2);
        let margin = sheet_knob_margin(cell.1, thick);
        assert_eq!(margin, 4, "a 10 px knob over a 2 px line");
        let mut canvas = Canvas::new(50 * 9, thick + 2 * margin).unwrap();
        draw_sheet_line(&mut canvas, cell, margin, &strip);
        let frame = canvas.into_frame();
        let at = |x: u32, y: u32| frame.rgba()[((y * frame.width() + x) * 4) as usize..][..4].to_vec();
        let head = 200 * 9 / 8;
        let middle = margin + thick / 2;
        assert_eq!(at(head, middle)[..3], [255; 3], "the knob's middle is the playhead's colour");
        assert_eq!(at(head, 0)[..3], [40, 120, 255], "its ring reaches above the line");
        assert_eq!(at(head, frame.height() - 1)[..3], [40, 120, 255], "and below it");
        assert_eq!(at(head + 30, 0)[3], 0, "nothing else above the line");
        let dot = 80 * 9 / 8;
        assert_eq!(at(dot, middle)[..3], [230; 3], "a snapshot's dot");
    }
}
