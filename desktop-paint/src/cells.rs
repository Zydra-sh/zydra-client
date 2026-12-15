// SPDX-License-Identifier: AGPL-3.0-only
//! Rows of hybrid text and graphics cells, and the pictures of their
//! graphics.
//!
//! A row is a sequence of cells. A text cell is one grapheme with colours. A
//! graphics cell covers one or more columns and shows a picture drawn here
//! ([`GraphicCell::raster`]) or, where no picture can show, its plain-text
//! substitute. The desktop sends the pictures to the terminal; the web
//! player draws them into its own frame.
use crate::{
    canvas::{Canvas, IconFrame, PixelRect},
    chrome::{SourceRect, rounded_coverage},
    frame::{AppSize, PixelFrame},
    layout::CornerMask,
};
use anyhow::Result;
use std::hash::{Hash, Hasher};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

mod strip;
mod tree;
pub use strip::{
    STRIP_LEVELS, StripColors, TimelineStrip, dotted, draw_sheet_line, draw_thin_strip, draw_thin_strip_scaled, level_height, line_colors, shade, sheet_knob_margin, strip_level,
    tick_width,
};
pub use tree::{Limb, TimelineTree, draw_tree_row, limb_thickness};

const FALLBACK_CELL_WIDTH: u32 = 8;
const FALLBACK_CELL_HEIGHT: u32 = 16;

/// The widest graphic: the columns Kitty's placeholder diacritics can
/// address (`gen/rowcolumn-diacritics.txt` has 297).
pub const MAX_GRAPHIC_COLUMNS: u16 = 297;

/// Indeterminate progress sweeps through this many positions.
pub const PROGRESS_PHASES: u8 = 16;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CellStyle {
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub bold: bool,
    /// A translucent fill a graphics backdrop under the row paints under this
    /// cell. `bg` is its opaque equivalent where no backdrop is drawn.
    pub fill: Option<[u8; 4]>,
    /// Text attributes: a host modal's Markdown sets them (a link is
    /// underlined, `*text*` italic), and a panel's clickable address or a
    /// mail's links are underlined. Only text cells write them.
    pub italic: bool,
    pub underline: bool,
}

impl CellStyle {
    pub const fn plain(fg: [u8; 3], bg: [u8; 3]) -> Self {
        Self {
            fg,
            bg,
            bold: false,
            fill: None,
            italic: false,
            underline: false,
        }
    }

    /// `fill` over `base`, with `bg` set to the opaque result.
    pub fn filled(fg: [u8; 3], base: [u8; 3], fill: [u8; 4]) -> Self {
        Self {
            fg,
            bg: over(fill, base),
            bold: false,
            fill: Some(fill),
            italic: false,
            underline: false,
        }
    }
}

/// `color` composited over an opaque `base`.
pub fn over(color: [u8; 4], base: [u8; 3]) -> [u8; 3] {
    let alpha = u16::from(color[3]);
    std::array::from_fn(|channel| {
        ((u16::from(color[channel]) * alpha + u16::from(base[channel]) * (255 - alpha) + 127) / 255)
            as u8
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum Graphic {
    /// A key chip: its own rounded face and border around a glyph or label.
    Keycap {
        label: Box<str>,
        text: [u8; 4],
        face: [u8; 4],
        border: [u8; 4],
    },
    /// A powerline-style arrow: `fill` across the cell, pointing right.
    Arrow { fill: [u8; 4] },
    Icon { icon: IconFrame, round: bool },
    /// `percent` of the track filled; `None` sweeps a block at `phase`.
    Progress {
        percent: Option<u8>,
        phase: u8,
        fill: [u8; 4],
        track: [u8; 4],
    },
    /// Signal strength: four rising rounded bars, the first `bars` of them
    /// in `fill` and the rest in `track`.
    Signal {
        bars: u8,
        fill: [u8; 4],
        track: [u8; 4],
    },
    /// The desktop timeline's line in the status bar.
    Timeline(TimelineStrip),
    /// Row `row` (0 at the bottom) of the timeline's branches.
    TimelineTree { tree: std::sync::Arc<TimelineTree>, row: u16 },
    /// The branch mark beside "Branch from here".
    BranchMark { color: [u8; 3] },
    /// A phone seen from the front: a phone controls the focused window.
    Phone { color: [u8; 4] },
}

impl Hash for Graphic {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Keycap {
                label,
                text,
                face,
                border,
            } => (label, text, face, border).hash(state),
            Self::Arrow { fill } => fill.hash(state),
            Self::Icon { icon, round } => {
                (icon.width, icon.height, &icon.rgba[..], round).hash(state)
            }
            Self::Progress {
                percent,
                phase,
                fill,
                track,
            } => (percent, phase, fill, track).hash(state),
            Self::Signal { bars, fill, track } => (bars, fill, track).hash(state),
            Self::Timeline(strip) => strip.hash(state),
            Self::TimelineTree { tree, row } => (&**tree, row).hash(state),
            Self::BranchMark { color } => color.hash(state),
            Self::Phone { color } => color.hash(state),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphicCell {
    pub graphic: Graphic,
    pub columns: u16,
    /// Exactly `columns` wide.
    pub substitute: Box<str>,
    /// The substitute's colours, and the background written under the image.
    pub style: CellStyle,
    /// One substitute foreground per column in place of `style.fg`.
    pub substitute_fg: Option<Box<[[u8; 3]]>>,
}

impl GraphicCell {
    pub fn new(graphic: Graphic, columns: u16, substitute: &str, style: CellStyle) -> Self {
        let columns = columns.clamp(1, MAX_GRAPHIC_COLUMNS);
        Self {
            graphic,
            columns,
            substitute: fit(substitute, columns).into(),
            style,
            substitute_fg: None,
        }
    }

    /// A chip one column wider than its label on each side.
    pub fn keycap(label: &str, colors: KeycapColors, style: CellStyle) -> Self {
        let width = label.width().max(1) as u16;
        Self::new(
            Graphic::Keycap {
                label: label.into(),
                text: colors.text,
                face: colors.face,
                border: colors.border,
            },
            width.saturating_add(2),
            &format!("[{label}]"),
            style,
        )
    }

    /// One column; the substitute is a left half block in the fill colour.
    pub fn arrow(fill: [u8; 4], style: CellStyle) -> Self {
        Self::new(
            Graphic::Arrow { fill },
            1,
            "\u{258C}",
            CellStyle {
                fg: over(fill, style.bg),
                ..style
            },
        )
    }

    pub fn icon(icon: IconFrame, columns: u16, round: bool, substitute: &str, style: CellStyle) -> Self {
        Self::new(Graphic::Icon { icon, round }, columns, substitute, style)
    }

    pub fn progress(
        percent: Option<u8>,
        phase: u8,
        columns: u16,
        fill: [u8; 4],
        track: [u8; 4],
        style: CellStyle,
    ) -> Self {
        let percent = percent.map(|percent| percent.min(100));
        let phase = phase % PROGRESS_PHASES;
        let columns = columns.clamp(1, MAX_GRAPHIC_COLUMNS);
        let count = usize::from(columns);
        let (start, end) = progress_span(percent, phase, count);
        let substitute: String = (0..count)
            .map(|index| if (start..end).contains(&index) { '\u{2588}' } else { '\u{2591}' })
            .collect();
        Self::new(
            Graphic::Progress {
                percent,
                phase,
                fill,
                track,
            },
            columns,
            &substitute,
            CellStyle {
                fg: over(fill, style.bg),
                ..style
            },
        )
    }

    /// Two columns of four rising bars. The substitute is a low and a high
    /// block, each in `fill` once its share of the bars is lit: the first
    /// at one bar, the second at three.
    pub fn signal(bars: u8, fill: [u8; 4], track: [u8; 4], style: CellStyle) -> Self {
        let bars = bars.min(SIGNAL_BARS);
        let lit = |from: u8| over(if bars >= from { fill } else { track }, style.bg);
        let mut cell = Self::new(
            Graphic::Signal { bars, fill, track },
            2,
            "\u{2582}\u{2584}",
            CellStyle { fg: lit(1), ..style },
        );
        cell.substitute_fg = Some(Box::new([lit(1), lit(3)]));
        cell
    }

    /// One column: a phone in `color`. The substitute is a tall rectangle.
    pub fn phone(color: [u8; 4], style: CellStyle) -> Self {
        Self::new(Graphic::Phone { color }, 1, "\u{25AF}", CellStyle { fg: over(color, style.bg), ..style })
    }

    /// The picture's cache key at `cell` pixels per cell.
    pub fn key(&self, cell: (u32, u32)) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (&self.graphic, self.columns, cell, self.style.bg).hash(&mut hasher);
        hasher.finish()
    }

    /// The image covering `columns` cells of `cell` pixels each.
    ///
    /// Shapes are drawn in opaque colours precomposited over `style.bg`, the
    /// cell's known background, and alpha only carries antialias coverage at
    /// their edges. Kitty composites translucent image pixels in linear light,
    /// so a translucent colour would come out much heavier than in sRGB.
    ///
    /// A build without the `live-desktop` feature (the web player's) draws
    /// a keycap and the segment arrow, which are all a recording's bar
    /// holds, and fails for any other graphic.
    pub fn raster(&self, cell: (u32, u32)) -> Result<PixelFrame> {
        let (cell_width, height) = cell;
        let width = cell_width.saturating_mul(u32::from(self.columns));
        let mut canvas = Canvas::new(width.max(1), height.max(1))?;
        let bg = self.style.bg;
        match &self.graphic {
            Graphic::Keycap {
                label,
                text,
                face,
                border,
            } => {
                let face = opaque(*face, bg);
                let colors = KeycapColors {
                    text: opaque(*text, [face[0], face[1], face[2]]),
                    face,
                    border: opaque(*border, bg),
                };
                draw_keycap(&mut canvas, cell_width, label, colors);
            }
            Graphic::Arrow { fill } => draw_arrow(&mut canvas, opaque(*fill, bg)),
            // Every graphic from here on is the live desktop's.
            _ if !crate::LIVE_DESKTOP => anyhow::bail!("this build draws no graphics of the live desktop"),
            // Fitted into the whole rect, centred: a square icon comes out as before (the shorter side), and a band
            // of a taller icon (twice as wide as tall, the welcome card's) fills its row's height.
            Graphic::Icon { icon, round } => return icon_picture(icon, width.max(1), height.max(1), *round),
            Graphic::Progress {
                percent,
                phase,
                fill,
                track,
            } => draw_progress(
                &mut canvas,
                *percent,
                *phase,
                opaque(*fill, bg),
                opaque(*track, bg),
            ),
            Graphic::Signal { bars, fill, track } => {
                draw_signal(&mut canvas, *bars, opaque(*fill, bg), opaque(*track, bg))
            }
            Graphic::Timeline(timeline) => strip::draw_strip(&mut canvas, cell_width, timeline),
            Graphic::TimelineTree { tree, row } => tree::draw_tree_row(&mut canvas, cell, tree, *row),
            Graphic::BranchMark { color } => tree::draw_branch_mark(&mut canvas, *color),
            Graphic::Phone { color } => {
                // Two thirds of the row, a pixel clear of each side.
                let mut glyph_height = (height * 2 / 3).max(7).min(height);
                while glyph_height > 7 && crate::canvas::phone_width(glyph_height) + 2 > width {
                    glyph_height -= 1;
                }
                let glyph_width = crate::canvas::phone_width(glyph_height).min(width);
                let rect = PixelRect::new((width - glyph_width) / 2, (height - glyph_height) / 2, glyph_width, glyph_height);
                crate::canvas::draw_phone(&mut canvas, rect, opaque(*color, bg));
            }
        }
        Ok(canvas.into_frame())
    }
}

/// An icon's picture as a graphics cell shows it: `icon` fitted into
/// `width` by `height` pixels, centred, cut to the largest centred circle
/// when `round`. A client that draws the desktop's panels itself (the
/// native client's Kitty tier, built without `live-desktop`) draws the
/// scene's icons and avatars with it.
pub fn icon_picture(icon: &IconFrame, width: u32, height: u32, round: bool) -> Result<PixelFrame> {
    let mut canvas = Canvas::new(width, height)?;
    canvas.icon(icon, PixelRect::new(0, 0, width, height));
    let mut frame = canvas.into_frame();
    if round {
        round_mask(&mut frame);
    }
    Ok(frame)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeycapColors {
    pub text: [u8; 4],
    pub face: [u8; 4],
    pub border: [u8; 4],
}

/// The filled or swept cells of a `count`-cell progress track.
fn progress_span(percent: Option<u8>, phase: u8, count: usize) -> (usize, usize) {
    match percent {
        Some(percent) => (0, (count * usize::from(percent) + 50) / 100),
        None => {
            let block = count.div_ceil(4).max(1);
            let travel = count.saturating_sub(block);
            let start = travel * usize::from(phase) / usize::from(PROGRESS_PHASES - 1);
            (start, start + block)
        }
    }
}

/// `text` truncated by grapheme and padded with spaces to `columns`.
fn fit(text: &str, columns: u16) -> String {
    let mut fitted = String::new();
    let mut width = 0;
    for grapheme in text.graphemes(true) {
        let cells = grapheme.width();
        if grapheme.chars().any(char::is_control) || width + cells > usize::from(columns) {
            break;
        }
        fitted.push_str(grapheme);
        width += cells;
    }
    fitted.extend(std::iter::repeat_n(' ', usize::from(columns) - width));
    fitted
}

/// `color` composited over `base`, at full alpha.
fn opaque(color: [u8; 4], base: [u8; 3]) -> [u8; 4] {
    let [r, g, b] = over(color, base);
    [r, g, b, u8::MAX]
}

/// Labels drawn as a vector return arrow: the bundled font lacks U+21B5 and
/// draws U+23CE poorly.
fn is_return_symbol(label: &str) -> bool {
    matches!(label, "\u{23CE}" | "\u{21B5}")
}

/// How far keycap chips sit below the middle of the row, in twentieths of the
/// row height: 1 px in a 20 px row. Terminal text centres its x-height about
/// that far below the cell's middle, so a centred chip reads as high next to
/// the words around it.
const KEYCAP_DROP_TWENTIETHS: u32 = 1;

/// The chip inside a keycap image: 3 px clear above and below in a 20 px row,
/// scaled with the row height, then moved down by `KEYCAP_DROP_TWENTIETHS`.
pub fn keycap_chip(width: u32, height: u32, cell_width: u32) -> PixelRect {
    let inset_x = (cell_width * 3 / 8).max(1).min(width / 4);
    let inset_y = ((height * 3 + 10) / 20).max(1).min(height / 4);
    let drop = ((height * KEYCAP_DROP_TWENTIETHS + 10) / 20).min(inset_y);
    PixelRect::new(
        inset_x,
        inset_y + drop,
        width.saturating_sub(inset_x * 2).max(1),
        height.saturating_sub(inset_y * 2).max(1),
    )
}

/// The first and last rows `text` inks when drawn at `y = 0`.
fn ink_rows(text: &str, size: u32) -> Option<(u32, u32)> {
    let width = Canvas::text_width(text, size).saturating_add(4);
    let height = Canvas::text_height(size).saturating_add(size);
    let mut canvas = Canvas::new(width, height).ok()?;
    canvas.text_sized(2, 0, text, size, [255; 4]);
    let frame = canvas.into_frame();
    let row_bytes = width as usize * 4;
    let inked = |row: &[u8]| row.chunks_exact(4).any(|pixel| pixel[3] != 0);
    let mut rows = frame.rgba().chunks_exact(row_bytes).enumerate().filter(|(_, row)| inked(row));
    let first = rows.next()?.0 as u32;
    let last = rows.last().map_or(first, |(index, _)| index as u32);
    Some((first, last))
}

/// A legend's font size and where to draw it so the box from cap height to
/// descender is centred in `chip`.
pub struct Legend {
    pub size: u32,
    pub x: i32,
    pub y: i32,
}

/// The legend for `label` in `chip` of a `height` px row, starting at 58% of
/// the row and shrunk until it fits the chip with a clear row to spare inside
/// the border: 11 px in a 20 px row. At 12 px the capitals and descenders
/// would fill all 12 rows inside a 14 px chip and touch the border.
pub fn legend(label: &str, chip: PixelRect, height: u32) -> Legend {
    let interior = chip.height.saturating_sub(2);
    let mut size = ((height as f32) * 0.58).round().max(6.0) as u32;
    let (top, bottom) = loop {
        let ink = ink_rows("Hp", size).unwrap_or((0, size.saturating_sub(1)));
        let fits = Canvas::text_width(label, size) + 2 <= chip.width && ink.1 - ink.0 + 1 < interior;
        if fits || size <= 6 {
            break ink;
        }
        size -= 1;
    };
    let ink_height = (bottom - top + 1) as i32;
    let label_width = Canvas::text_width(label, size);
    Legend {
        size,
        x: (chip.x + chip.width.saturating_sub(label_width) / 2) as i32,
        y: chip.y as i32 + (chip.height as i32 - ink_height) / 2 - top as i32,
    }
}

/// `colors` are opaque: the chip covers what is under it.
fn draw_keycap(canvas: &mut Canvas, cell_width: u32, label: &str, colors: KeycapColors) {
    let (width, height) = (canvas.width(), canvas.height());
    let chip = keycap_chip(width, height, cell_width);
    let radius = ((height * 3 + 10) / 20).clamp(2, (chip.height / 2).max(2));
    canvas.rounded_panel(chip, radius, CornerMask::ALL, colors.face, colors.border);
    let legend = legend(label, chip, height);
    if is_return_symbol(label) {
        draw_return(canvas, chip, legend.size, colors.text);
    } else {
        canvas.text_sized(legend.x, legend.y, label, legend.size, colors.text);
    }
}

/// A return arrow as tall as the legend's capitals, centred in `chip`: down
/// from the upper right, left along the bottom, ending in a left-pointing
/// head. Anti-aliased by 4x4 supersampling.
fn draw_return(canvas: &mut Canvas, chip: PixelRect, size: u32, color: [u8; 4]) {
    let cap = ink_rows("H", size).map_or(size * 3 / 4, |(top, bottom)| bottom - top + 1) as f32;
    let stroke = (canvas.height() as f32 * 0.0725).max(1.0);
    let head = (cap * 0.36).max(stroke + 1.0);
    let box_width = (cap * 1.25).round();
    // The head's lower point is the bottom of the drawing. Whole-pixel right,
    // top and stroke bottom edges keep one side of each stroke crisp.
    let left = (chip.x as f32 + (chip.width as f32 - box_width) / 2.0).round();
    let right = left + box_width;
    let top = (chip.y as f32 + (chip.height as f32 - cap) / 2.0).floor();
    let bottom = top + cap;
    let line = (bottom - head + stroke / 2.0).round() - stroke / 2.0;
    let head_base = left + head;
    let inside = |px: f32, py: f32| {
        let vertical = px >= right - stroke && px <= right && py >= top && py <= line + stroke / 2.0;
        let horizontal =
            px >= head_base - 0.5 && px <= right && (py - line).abs() <= stroke / 2.0;
        let arrowhead = px >= left && px <= head_base && (py - line).abs() <= (px - left);
        vertical || horizontal || arrowhead
    };
    supersample(canvas, color, inside);
}

/// Blends `color` into each pixel by the share of its 4x4 samples `inside`.
fn supersample(canvas: &mut Canvas, color: [u8; 4], inside: impl Fn(f32, f32) -> bool) {
    for y in 0..canvas.height() {
        for x in 0..canvas.width() {
            let mut covered = 0_u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) / 4.0;
                    let py = y as f32 + (sy as f32 + 0.5) / 4.0;
                    covered += u32::from(inside(px, py));
                }
            }
            if covered != 0 {
                let alpha = (u32::from(color[3]) * covered / 16) as u8;
                canvas.blend(x as i32, y as i32, [color[0], color[1], color[2], alpha]);
            }
        }
    }
}

/// The full cell height on the left, narrowing to a point at the right edge.
fn draw_arrow(canvas: &mut Canvas, fill: [u8; 4]) {
    let (tip, half) = (canvas.width() as f32, canvas.height() as f32 / 2.0);
    supersample(canvas, fill, |px, py| px <= tip * (1.0 - (py - half).abs() / half));
}

fn draw_progress(canvas: &mut Canvas, percent: Option<u8>, phase: u8, fill: [u8; 4], track: [u8; 4]) {
    let (width, height) = (canvas.width(), canvas.height());
    let bar_height = (height * 3 / 8).max(2).min(height);
    let inset = (height / 6).min(width / 8);
    let bar = PixelRect::new(
        inset,
        (height - bar_height) / 2,
        width.saturating_sub(inset * 2).max(1),
        bar_height,
    );
    let radius = bar_height / 2;
    canvas.rounded_panel(bar, radius, CornerMask::ALL, track, [0; 4]);
    let (start, end) = match percent {
        Some(percent) => (0, bar.width * u32::from(percent) / 100),
        None => {
            let block = bar.width.div_ceil(4).max(1);
            let start = bar.width.saturating_sub(block) * u32::from(phase)
                / u32::from(PROGRESS_PHASES - 1);
            (start, start + block)
        }
    };
    if end > start {
        // Blended by coverage rather than drawn as a second panel, whose
        // rounded mask would also cut into the track under its ends.
        let segment = SourceRect {
            x: bar.x + start,
            y: bar.y,
            width: end - start,
            height: bar.height,
        };
        for y in segment.y..segment.y + segment.height {
            for x in segment.x..segment.x + segment.width {
                let coverage = rounded_coverage(segment, radius, CornerMask::ALL, x, y);
                let alpha = (u16::from(fill[3]) * u16::from(coverage) / 255) as u8;
                if alpha != 0 {
                    canvas.blend(x as i32, y as i32, [fill[0], fill[1], fill[2], alpha]);
                }
            }
        }
    }
}

/// How many bars a full signal has.
pub const SIGNAL_BARS: u8 = 4;

/// Four bars standing on a common baseline, each taller than the last.
fn draw_signal(canvas: &mut Canvas, bars: u8, fill: [u8; 4], track: [u8; 4]) {
    let (width, height) = (canvas.width(), canvas.height());
    let inset = (width / 9).max(1).min(width / 4);
    let slot = (width.saturating_sub(inset * 2) / u32::from(SIGNAL_BARS)).max(1);
    let bar_width = (slot * 2 / 3).max(1);
    let bottom = height - height / 5;
    let tallest = bottom.saturating_sub(height / 5).max(u32::from(SIGNAL_BARS));
    let radius = (bar_width / 3).max(1);
    for index in 0..SIGNAL_BARS {
        let bar_height = (tallest * u32::from(index + 1) / u32::from(SIGNAL_BARS)).max(2).min(bottom);
        let bar = SourceRect {
            x: inset + slot * u32::from(index) + (slot - bar_width) / 2,
            y: bottom - bar_height,
            width: bar_width,
            height: bar_height,
        };
        let color = if index < bars { fill } else { track };
        for y in bar.y..bar.y + bar.height {
            for x in bar.x..(bar.x + bar.width).min(width) {
                let coverage = rounded_coverage(bar, radius, CornerMask::ALL, x, y);
                let alpha = (u16::from(color[3]) * u16::from(coverage) / 255) as u8;
                if alpha != 0 {
                    canvas.blend(x as i32, y as i32, [color[0], color[1], color[2], alpha]);
                }
            }
        }
    }
}

/// Clears everything outside the largest centred circle.
fn round_mask(frame: &mut PixelFrame) {
    let (width, height) = (frame.width(), frame.height());
    let radius = width.min(height) as f32 / 2.0;
    let (cx, cy) = (width as f32 / 2.0, height as f32 / 2.0);
    for (index, pixel) in frame.pixels_mut().chunks_exact_mut(4).enumerate() {
        let x = (index as u32 % width) as f32 + 0.5 - cx;
        let y = (index as u32 / width) as f32 + 0.5 - cy;
        let coverage = (radius + 0.5 - (x * x + y * y).sqrt()).clamp(0.0, 1.0);
        pixel[3] = (f32::from(pixel[3]) * coverage).round() as u8;
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Text {
        grapheme: Box<str>,
        columns: u16,
        style: CellStyle,
    },
    Graphic(GraphicCell),
}

impl Cell {
    pub fn columns(&self) -> u16 {
        match self {
            Self::Text { columns, .. } => *columns,
            Self::Graphic(graphic) => graphic.columns,
        }
    }

    pub fn style(&self) -> CellStyle {
        match self {
            Self::Text { style, .. } => *style,
            Self::Graphic(graphic) => graphic.style,
        }
    }
}

/// A sequence of cells starting at column zero.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CellRow {
    cells: Vec<Cell>,
    width: u16,
}

impl CellRow {
    pub fn width(&self) -> u16 {
        self.width
    }

    pub fn cells(&self) -> &[Cell] {
        &self.cells
    }

    /// Cells with their starting columns.
    pub fn positioned(&self) -> impl Iterator<Item = (u16, &Cell)> {
        self.cells.iter().scan(0_u16, |column, cell| {
            let start = *column;
            *column = column.saturating_add(cell.columns());
            Some((start, cell))
        })
    }

    pub fn push(&mut self, cell: Cell) {
        self.width = self.width.saturating_add(cell.columns());
        self.cells.push(cell);
    }

    /// Appends whole graphemes while they fit in `limit` more columns. Control
    /// characters and zero-width clusters are dropped. Returns the columns used.
    pub fn text(&mut self, text: &str, style: CellStyle, limit: u16) -> u16 {
        let mut used = 0_u16;
        for grapheme in text.graphemes(true) {
            let columns = grapheme.width().min(2) as u16;
            if columns == 0 || grapheme.chars().any(char::is_control) {
                continue;
            }
            if used + columns > limit {
                break;
            }
            self.push(Cell::Text {
                grapheme: grapheme.into(),
                columns,
                style,
            });
            used += columns;
        }
        used
    }

    /// `text`, ending in an ellipsis when it does not fit in `limit` columns.
    pub fn text_elided(&mut self, text: &str, style: CellStyle, limit: u16) -> u16 {
        if text.width() <= usize::from(limit) {
            return self.text(text, style, limit);
        }
        if limit == 0 {
            return 0;
        }
        let used = self.text(text, style, limit - 1);
        used + self.text("\u{2026}", style, 1)
    }

    pub fn spaces(&mut self, count: u16, style: CellStyle) {
        for _ in 0..count {
            self.push(Cell::Text {
                grapheme: " ".into(),
                columns: 1,
                style,
            });
        }
    }

    pub fn graphic(&mut self, cell: GraphicCell) {
        self.push(Cell::Graphic(cell));
    }

    pub fn append(&mut self, other: CellRow) {
        for cell in other.cells {
            self.push(cell);
        }
    }

    /// The row as plain text, every graphic shown by its substitute.
    pub fn substitute_text(&self) -> String {
        self.cells
            .iter()
            .map(|cell| match cell {
                Cell::Text { grapheme, .. } => &**grapheme,
                Cell::Graphic(graphic) => &*graphic.substitute,
            })
            .collect()
    }

    /// Runs of cells sharing one backdrop fill, as column ranges.
    pub fn fills(&self) -> Vec<(std::ops::Range<u16>, [u8; 4])> {
        let mut runs: Vec<(std::ops::Range<u16>, [u8; 4])> = Vec::new();
        for (column, cell) in self.positioned() {
            let Some(fill) = cell.style().fill else {
                continue;
            };
            let end = column.saturating_add(cell.columns());
            match runs.last_mut() {
                Some((range, previous)) if range.end == column && *previous == fill => {
                    range.end = end
                }
                _ => runs.push((column..end, fill)),
            }
        }
        runs
    }

    /// Changes the style of every text cell that starts in `columns`, such as
    /// a host modal's link (underlined, in the accent colour).
    pub fn restyle(&mut self, columns: std::ops::Range<u16>, change: impl Fn(&mut CellStyle)) {
        let mut column = 0_u16;
        for cell in &mut self.cells {
            let start = column;
            column = column.saturating_add(cell.columns());
            if let Cell::Text { style, .. } = cell
                && columns.contains(&start)
            {
                change(style);
            }
        }
    }

    /// Lights `columns` up for a hover, `level` of the way (0 to 1): text and
    /// glyphs move towards `bright`, keycaps' legends and rims brighten and
    /// bars lighten. Backgrounds and fills stay as they are, so the item
    /// itself lights, never the space behind it.
    pub fn glow(&mut self, columns: std::ops::Range<u16>, level: f64, bright: [u8; 3]) {
        let level = level.clamp(0.0, 1.0);
        if level == 0.0 {
            return;
        }
        let towards = |color: [u8; 3], amount: f64| -> [u8; 3] {
            std::array::from_fn(|channel| {
                let from = f64::from(color[channel]);
                (from + (f64::from(bright[channel]) - from) * amount).round() as u8
            })
        };
        // Images take a coarser step than text: each step of a keycap is
        // one more upload, kept for later hovers.
        let image_level = (level * f64::from(IMAGE_GLOW_STEPS)).ceil() / f64::from(IMAGE_GLOW_STEPS);
        let lit = |color: [u8; 4], amount: f64, alpha: u8| -> [u8; 4] {
            let [r, g, b] = towards([color[0], color[1], color[2]], amount * image_level);
            let from = f64::from(color[3]);
            let alpha = from + (f64::from(alpha.max(color[3])) - from) * image_level;
            [r, g, b, alpha.round() as u8]
        };
        let mut column = 0_u16;
        for cell in &mut self.cells {
            let start = column;
            column = column.saturating_add(cell.columns());
            if start < columns.start || start >= columns.end {
                continue;
            }
            match cell {
                Cell::Text { style, .. } => style.fg = towards(style.fg, level),
                Cell::Graphic(graphic) => {
                    graphic.style.fg = towards(graphic.style.fg, level);
                    if let Some(colours) = &mut graphic.substitute_fg {
                        for colour in colours.iter_mut() {
                            *colour = towards(*colour, level);
                        }
                    }
                    match &mut graphic.graphic {
                        Graphic::Keycap { text, border, .. } => {
                            *text = lit(*text, 1.0, 255);
                            *border = lit(*border, 0.6, LIT_RIM_ALPHA);
                        }
                        Graphic::Progress { fill, track, .. } | Graphic::Signal { fill, track, .. } => {
                            *fill = lit(*fill, 0.4, 255);
                            *track = lit(*track, 0.4, 0);
                        }
                        Graphic::Arrow { .. }
                        | Graphic::Icon { .. }
                        | Graphic::Timeline(_)
                        | Graphic::TimelineTree { .. }
                        | Graphic::BranchMark { .. }
                        | Graphic::Phone { .. } => {}
                    }
                }
            }
        }
    }
}

/// A lit keycap's rim: more than twice the resting one's.
const LIT_RIM_ALPHA: u8 = 150;
/// Steps a glowing image takes from rest to fully lit.
const IMAGE_GLOW_STEPS: u8 = 4;

/// What a hovered item's text and glyphs light up towards: the theme's
/// foreground taken further from `base`, near white on a dark bar.
pub fn hover_bright(foreground: [u8; 3], base: [u8; 3]) -> [u8; 3] {
    let dark = 54 * u32::from(base[0]) + 183 * u32::from(base[1]) + 19 * u32::from(base[2]) < 128 * 256;
    let end = if dark { 255 } else { 0 };
    over([end, end, end, 150], foreground)
}

/// The clickable spans of a cell row, each with what a click there does.
/// Hit testing and the hover light-up read the same spans, so whatever a
/// row registers as clickable lights up under the pointer, the way a
/// hovered window brightens.
#[derive(Clone, Debug, PartialEq)]
pub struct Clickables<T> {
    spans: Vec<(std::ops::Range<u16>, T)>,
}

impl<T> Default for Clickables<T> {
    fn default() -> Self {
        Self { spans: Vec::new() }
    }
}

impl<T: Copy> Clickables<T> {
    /// Registers `span` (skipped when empty or absent).
    pub fn add(&mut self, span: Option<std::ops::Range<u16>>, target: T) {
        if let Some(span) = span.filter(|span| !span.is_empty()) {
            self.spans.push((span, target));
        }
    }

    /// The target under `column`, and its span.
    pub fn at(&self, column: u16) -> Option<(std::ops::Range<u16>, T)> {
        self.spans
            .iter()
            .find(|(span, _)| span.contains(&column))
            .map(|(span, target)| (span.clone(), *target))
    }

    /// The span of `target`.
    pub fn span(&self, target: T) -> Option<std::ops::Range<u16>>
    where
        T: PartialEq,
    {
        self.spans.iter().find(|(_, at)| *at == target).map(|(span, _)| span.clone())
    }
}

/// Whole cell pixels: the image size a one-row graphics cell covers.
pub fn cell_pixels(size: AppSize) -> (u32, u32) {
    let axis = |pixels: u16, cells: u16, fallback: u32| {
        if pixels == 0 || cells == 0 {
            fallback
        } else {
            (u32::from(pixels) / u32::from(cells)).max(1)
        }
    };
    (
        axis(size.pixel_width, size.cols, FALLBACK_CELL_WIDTH),
        axis(size.pixel_height, size.rows, FALLBACK_CELL_HEIGHT),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A keycap and the segment arrow are in a recording's bar, so every
    /// build draws them; the rest only where the live desktop is built in.
    #[test]
    fn the_live_desktops_graphics_are_drawn_only_where_they_are_built_in() {
        let style = CellStyle::plain([255; 3], [0; 3]);
        let (fill, track) = ([255; 4], [80, 80, 80, 255]);
        assert!(GraphicCell::arrow(fill, style).raster((8, 16)).is_ok());
        let live = [
            ("progress", GraphicCell::progress(Some(40), 0, 10, fill, track, style)),
            ("signal bars", GraphicCell::signal(2, fill, track, style)),
            ("the phone", GraphicCell::phone(fill, style)),
            ("the branch mark", GraphicCell::new(Graphic::BranchMark { color: [255; 3] }, 2, "", style)),
        ];
        for (graphic, cell) in live {
            assert_eq!(cell.raster((8, 16)).is_ok(), crate::LIVE_DESKTOP, "{graphic}");
        }
    }
}

