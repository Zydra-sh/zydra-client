// SPDX-License-Identifier: AGPL-3.0-only
//! The Sixel and iTerm2 presenters, and the Sixel encoder ported from the
//! guest (`compositor/sixel.rs`).
//!
//! Neither protocol puts an image under text, so in these tiers a cell
//! shows either text or pixels. [`CanvasPresenter`] composes the cells the
//! frame's images cover into a local canvas (the cell's background, then
//! the images back to front, as the guest's emulated client composes them),
//! paints the cells whose pixels changed as image tiles and writes the rest
//! as text. A cell shows pixels when an image above the text covers it, or
//! an image below the text covers it and the cell has no glyph; images in
//! the band under the cells count only in cells with `DEFAULT_BG`, so a
//! panel or menu drawn over a pixel window hides it ([`crate::frame::z`]).
//! The last row never shows pixels: an image there could scroll the screen.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write as _;
use std::sync::Arc;

use unicode_width::UnicodeWidthStr;
use zydra_proto::pane::CursorShape;
use zydra_proto::{Rect, Screen, attrs};

use super::Presenter;
use super::iterm;
use super::text::nearest_xterm;
use crate::frame::{Cell, CursorPlace, Frame, ImageStore, Rgb, mask_coverage, z};
use crate::local::links::LinkPen;

/// The guest's cell size when the terminal reports none (`CSI 16 t`).
const FALLBACK_CELL: (usize, usize) = (8, 16);
/// Sixel tiles stay small, so one damaged spot repaints little (the
/// guest's tile size).
const SIXEL_TILE: (usize, usize) = (512, 96);

/// One cell in pixels, width and height.
pub(super) fn cell_pixels(screen: Screen) -> (usize, usize) {
    if screen.cell_width == 0 || screen.cell_height == 0 {
        FALLBACK_CELL
    } else {
        (usize::from(screen.cell_width), usize::from(screen.cell_height))
    }
}

/// A cell that is the right half of the wide grapheme to its left.
pub(super) fn right_half(row: &[Cell], col: usize) -> bool {
    col > 0 && row[col].text.is_empty() && UnicodeWidthStr::width(row[col - 1].text.as_str()) == 2
}

/// Whether the cell's text draws something (for a wide grapheme's right
/// half, the grapheme to its left).
fn glyph(row: &[Cell], col: usize) -> bool {
    let col = if right_half(row, col) { col - 1 } else { col };
    !row[col].text.as_str().trim().is_empty()
}

/// An image layer of the frame, its pixels at hand.
struct Layer {
    cells: Rect,
    z: i8,
    band: z::Band,
    width: usize,
    height: usize,
    rgba: Arc<[u8]>,
    /// The mask its picture shows under ([`crate::frame::Placement::rounded`]).
    rounded: Option<u8>,
    /// Hash of what makes its pixels: the key, the cells, the band, the
    /// mask.
    mark: u64,
}

/// A layer below the text has a pixel that is not transparent in the cell.
pub(super) const BELOW: u8 = 1;
/// A layer above the text has a pixel that is not transparent in the cell.
pub(super) const ABOVE: u8 = 2;

/// The frame's images by cell: the layers, and a mark per cell that
/// changes whenever the cell's composed pixels or its glyph may have (its
/// text, its background, the layers over it). Buffers are kept from frame
/// to frame.
#[derive(Default)]
pub(super) struct Covers {
    cell: (usize, usize),
    cols: usize,
    layers: Vec<Layer>,
    /// Per cell, row by row.
    marks: Vec<u64>,
    /// Per cell: whether a layer's rectangle covers it, transparent or
    /// not.
    layered: Vec<bool>,
}

impl Covers {
    /// Takes `frame`'s placements whose images the store holds.
    pub(super) fn update(&mut self, frame: &Frame, images: &mut ImageStore) {
        let screen = frame.screen;
        let (cols, rows) = (usize::from(screen.cols), usize::from(screen.rows));
        self.cell = cell_pixels(screen);
        self.cols = cols;
        self.layers.clear();
        for placement in &frame.images {
            let cells = placement.cells;
            let (Some((width, height)), true) = (images.size(placement.key), cells.width > 0 && cells.height > 0) else { continue };
            let Some(rgba) = images.rgba(placement.key) else { continue };
            let band = z::band(placement.z);
            let mut hasher = DefaultHasher::new();
            (placement.key, cells.left, cells.top, cells.width, cells.height, band, placement.rounded).hash(&mut hasher);
            self.layers.push(Layer { cells, z: placement.z, band, width: width as usize, height: height as usize, rgba, rounded: placement.rounded, mark: hasher.finish() });
        }
        // Back to front; equal z keeps the frame's order.
        self.layers.sort_by_key(|layer| layer.z);
        self.marks.clear();
        self.marks.extend(frame.cells.iter().map(|cell| {
            let mut hasher = DefaultHasher::new();
            (&cell.text, cell.bg, cell.shows_under()).hash(&mut hasher);
            hasher.finish()
        }));
        self.layered.clear();
        self.layered.resize(frame.cells.len(), false);
        for layer in &self.layers {
            let Some((left, top, right, bottom)) = clip(layer.cells, cols, rows) else { continue };
            for row in top..bottom {
                for index in row * cols + left..row * cols + right {
                    let mark = &mut self.marks[index];
                    *mark = (mark.rotate_left(7) ^ layer.mark).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    self.layered[index] = true;
                }
            }
        }
    }

    pub(super) fn mark(&self, index: usize) -> u64 {
        self.marks[index]
    }

    /// Writes the cell's composed pixels to `out` (RGB, one cell, row by
    /// row): `cell`'s background, then each layer over it back to front
    /// (those under the cells only where `cell` shows them), scaled to its
    /// cells by nearest neighbour and masked there as its placement says.
    /// Returns [`BELOW`] and [`ABOVE`] for the sides that left a pixel that
    /// is not transparent.
    pub(super) fn compose(&self, index: usize, cell: &Cell, out: &mut [u8]) -> u8 {
        let (cell_width, cell_height) = self.cell;
        let background = cell.bg;
        for pixel in out.chunks_exact_mut(3) {
            pixel.copy_from_slice(&[background.r, background.g, background.b]);
        }
        if !self.layered[index] {
            return 0;
        }
        let (col, row) = ((index % self.cols) as i64, (index / self.cols) as i64);
        let under = cell.shows_under();
        let mut seen = 0;
        for layer in &self.layers {
            let cells = layer.cells;
            let (left, top) = (i64::from(cells.left), i64::from(cells.top));
            if col < left || col >= left + i64::from(cells.width) || row < top || row >= top + i64::from(cells.height) {
                continue;
            }
            let side = match layer.band {
                z::Band::UnderCells if !under => continue,
                z::Band::UnderCells | z::Band::UnderText => BELOW,
                z::Band::OverText => ABOVE,
            };
            // The placement's size in pixels and this cell's offset in it.
            let span_x = usize::from(cells.width) * cell_width;
            let span_y = usize::from(cells.height) * cell_height;
            let x0 = (col - left) as usize * cell_width;
            let y0 = (row - top) as usize * cell_height;
            for y in 0..cell_height {
                let v = (y0 + y) * layer.height / span_y;
                let line = &layer.rgba[v * layer.width * 4..][..layer.width * 4];
                let target = &mut out[y * cell_width * 3..][..cell_width * 3];
                for (x, pixel) in target.chunks_exact_mut(3).enumerate() {
                    let u = (x0 + x) * layer.width / span_x;
                    let source = &line[u * 4..u * 4 + 4];
                    let coverage = layer.rounded.map_or(255, |corners| mask_coverage(corners, span_x as u32, span_y as u32, (x0 + x) as u32, (y0 + y) as u32));
                    let alpha = (u32::from(source[3]) * u32::from(coverage) + 127) / 255;
                    if alpha != 0 {
                        seen |= side;
                        blend(pixel, &[source[0], source[1], source[2], alpha as u8]);
                    }
                }
            }
        }
        seen
    }
}

/// `rect` within a `cols` by `rows` screen as `(left, top, right, bottom)`
/// cell bounds, `None` when nothing of it is on screen.
fn clip(rect: Rect, cols: usize, rows: usize) -> Option<(usize, usize, usize, usize)> {
    let bound = |start: i32, length: u16, limit: usize| {
        let end = (i64::from(start) + i64::from(length)).clamp(0, limit as i64) as usize;
        let start = i64::from(start).clamp(0, limit as i64) as usize;
        (start < end).then_some((start, end))
    };
    let (left, right) = bound(rect.left, rect.width, cols)?;
    let (top, bottom) = bound(rect.top, rect.height, rows)?;
    Some((left, top, right, bottom))
}

/// `source` (straight RGBA) over `pixel` (RGB), as the guest blends.
fn blend(pixel: &mut [u8], source: &[u8]) {
    let alpha = u32::from(source[3]);
    for (channel, value) in pixel.iter_mut().zip(source) {
        *channel = ((u32::from(*value) * alpha + u32::from(*channel) * (255 - alpha) + 127) / 255) as u8;
    }
}

/// Which cells of `frame` show pixels, given each cell's [`BELOW`] and
/// [`ABOVE`] sides in `covers`: an image above the text, or one below it
/// where the cell has no glyph. A wide grapheme's two cells go together.
/// `last_row`: whether the last row may show pixels.
pub(super) fn pixel_cells(frame: &Frame, covers: impl Fn(usize) -> u8, last_row: bool, out: &mut Vec<bool>) {
    let (cols, rows) = (usize::from(frame.screen.cols), usize::from(frame.screen.rows));
    out.clear();
    out.resize(cols * rows, false);
    let painted_rows = if last_row { rows } else { rows.saturating_sub(1) };
    for row in 0..painted_rows {
        let cells = &frame.cells[row * cols..][..cols];
        let line = &mut out[row * cols..][..cols];
        for col in 0..cols {
            let sides = covers(row * cols + col);
            line[col] = sides & ABOVE != 0 || (sides & BELOW != 0 && !glyph(cells, col));
        }
        for col in 1..cols {
            if right_half(cells, col) {
                let both = line[col - 1] || line[col];
                line[col - 1] = both;
                line[col] = both;
            }
        }
    }
}

/// What the terminal shows in a cell.
#[derive(Clone, Debug, Default, PartialEq)]
enum Shown {
    /// Nothing known: before the first frame, after a resize or
    /// `invalidate`.
    #[default]
    Unknown,
    Text(Cell),
    /// The canvas's pixels for the cell.
    Pixels,
}

#[derive(Clone, Default)]
struct CellState {
    /// [`Covers::mark`] as of the last compose.
    mark: u64,
    /// The sides that left a pixel at the last compose.
    sides: u8,
    shown: Shown,
}

/// The pixels changed since the terminal got them.
const DIRTY: u8 = 1;
/// The cell is written as text this frame.
const WRITE: u8 = 2;
/// The cell is painted as pixels this frame.
const PAINT: u8 = 4;

/// How the image tiers send pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    Sixel,
    /// iTerm2 inline PNG images.
    Iterm,
}

/// The Sixel and iTerm2 tiers: cells as text, the cells images cover as
/// image tiles composed on a local canvas.
pub struct CanvasPresenter {
    format: Format,
    truecolor: bool,
    sync: bool,
    covers: Covers,
    /// The screen `cells` and `canvas` describe; `None` before the first
    /// frame and after `invalidate`.
    screen: Option<Screen>,
    cells: Vec<CellState>,
    /// The screen in RGB pixels: the newest composed pixels of every cell
    /// an image covered.
    canvas: Vec<u8>,
    /// Per cell, this frame: [`DIRTY`], [`WRITE`], [`PAINT`].
    flags: Vec<u8>,
    pixels: Vec<bool>,
    /// One cell's or one tile's pixels.
    scratch: Vec<u8>,
    encoder: SixelEncoder,
    /// The cursor the terminal shows; `None` once unknown.
    cursor: Option<Option<CursorPlace>>,
}

/// The pen the terminal draws with after an SGR.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Pen {
    fg: Rgb,
    bg: Rgb,
    attrs: u16,
}

impl CanvasPresenter {
    pub fn new(format: Format, truecolor: bool, sync: bool) -> Self {
        Self {
            format,
            truecolor,
            sync,
            covers: Covers::default(),
            screen: None,
            cells: Vec::new(),
            canvas: Vec::new(),
            flags: Vec::new(),
            pixels: Vec::new(),
            scratch: Vec::new(),
            encoder: SixelEncoder::default(),
            cursor: None,
        }
    }

    fn sgr(&self, pen: Pen, out: &mut Vec<u8>) {
        out.extend_from_slice(b"\x1b[0");
        for (bit, code) in [(attrs::BOLD, 1), (attrs::DIM, 2), (attrs::ITALIC, 3), (attrs::UNDERLINE, 4), (attrs::STRIKE, 9)] {
            if pen.attrs & bit != 0 {
                let _ = write!(out, ";{code}");
            }
        }
        for (layer, color) in [(38, pen.fg), (48, pen.bg)] {
            let _ = if self.truecolor {
                write!(out, ";{layer};2;{};{};{}", color.r, color.g, color.b)
            } else {
                write!(out, ";{layer};5;{}", nearest_xterm(color))
            };
        }
        out.push(b'm');
    }

    /// Composes the cells whose marks changed onto the canvas, marking
    /// [`DIRTY`] those whose pixels differ from it.
    fn compose(&mut self, frame: &Frame) {
        let (cols, cell) = (usize::from(frame.screen.cols), cell_pixels(frame.screen));
        let stride = cols * cell.0 * 3;
        self.scratch.resize(cell.0 * cell.1 * 3, 0);
        for (index, state) in self.cells.iter_mut().enumerate() {
            let mark = self.covers.mark(index);
            if mark == state.mark && state.shown != Shown::Unknown {
                continue;
            }
            state.mark = mark;
            state.sides = self.covers.compose(index, &frame.cells[index], &mut self.scratch);
            let origin = (index / cols) * cell.1 * stride + (index % cols) * cell.0 * 3;
            for (y, line) in self.scratch.chunks_exact(cell.0 * 3).enumerate() {
                let target = &mut self.canvas[origin + y * stride..][..line.len()];
                if target != line {
                    target.copy_from_slice(line);
                    self.flags[index] |= DIRTY;
                }
            }
        }
    }

    /// Writes the [`WRITE`] cells as text, links through the [`LinkPen`].
    fn write_text(&mut self, frame: &Frame, out: &mut Vec<u8>) -> Option<Pen> {
        let cols = usize::from(frame.screen.cols);
        let mut pen = None;
        let mut link = LinkPen::default();
        for row in 0..usize::from(frame.screen.rows) {
            let cells = &frame.cells[row * cols..][..cols];
            let mut at = None;
            let mut col = 0;
            while col < cols {
                let index = row * cols + col;
                if self.flags[index] & WRITE == 0 {
                    col += 1;
                    continue;
                }
                let cell = &cells[col];
                if at != Some(col) {
                    let _ = write!(out, "\x1b[{};{}H", row + 1, col + 1);
                }
                let next = Pen { fg: cell.fg, bg: cell.bg, attrs: cell.attrs };
                if pen != Some(next) {
                    self.sgr(next, out);
                    pen = Some(next);
                }
                let wide = col + 1 < cols && right_half(cells, col + 1);
                link.set(cell.link.as_ref(), out);
                match cell.text.as_str() {
                    "" => out.push(b' '),
                    text => out.extend_from_slice(text.as_bytes()),
                }
                self.cells[index].shown = Shown::Text(cell.clone());
                let width = if wide {
                    self.cells[index + 1].shown = Shown::Text(cells[col + 1].clone());
                    2
                } else {
                    1
                };
                col += width;
                at = Some(col);
            }
        }
        link.finish(out);
        pen
    }

    /// Paints the [`PAINT`] cells as image tiles.
    fn paint(&mut self, frame: &Frame, out: &mut Vec<u8>) {
        let (cols, rows) = (usize::from(frame.screen.cols), usize::from(frame.screen.rows));
        let cell = cell_pixels(frame.screen);
        let tile = match self.format {
            Format::Sixel => SIXEL_TILE,
            Format::Iterm => iterm::TILE,
        };
        let tile_cols = (tile.0 / cell.0).max(1);
        let tile_rows = (tile.1 / cell.1).max(1);
        let stride = cols * cell.0 * 3;
        for rect in tile_rects(&self.flags, cols, rows, tile_cols, tile_rows) {
            let (width, height) = ((rect.right - rect.left) * cell.0, (rect.bottom - rect.top) * cell.1);
            self.scratch.clear();
            for y in rect.top * cell.1..rect.bottom * cell.1 {
                self.scratch.extend_from_slice(&self.canvas[y * stride + rect.left * cell.0 * 3..][..width * 3]);
            }
            let _ = write!(out, "\x1b[{};{}H", rect.top + 1, rect.left + 1);
            match self.format {
                Format::Sixel => self.encoder.encode(&self.scratch, width, height, out),
                Format::Iterm => iterm::image(out, &self.scratch, width, height, rect.right - rect.left, rect.bottom - rect.top),
            }
            for row in rect.top..rect.bottom {
                for state in &mut self.cells[row * cols + rect.left..row * cols + rect.right] {
                    state.shown = Shown::Pixels;
                }
            }
        }
    }
}

impl Presenter for CanvasPresenter {
    fn present(&mut self, frame: &Frame, images: &mut ImageStore, out: &mut Vec<u8>) {
        let screen = frame.screen;
        let (cols, rows) = (usize::from(screen.cols), usize::from(screen.rows));
        let count = cols * rows;
        let fresh = self.screen != Some(screen) || self.cells.len() != count || frame.cells.len() != count;
        if fresh {
            if frame.cells.len() != count {
                return;
            }
            let cell = cell_pixels(screen);
            self.cells.clear();
            self.cells.resize(count, CellState::default());
            self.canvas.clear();
            self.canvas.resize(count * cell.0 * cell.1 * 3, 0);
            self.screen = Some(screen);
            self.cursor = None;
        }
        self.covers.update(frame, images);
        self.flags.clear();
        self.flags.resize(count, 0);
        self.compose(frame);
        let mut pixels = std::mem::take(&mut self.pixels);
        pixel_cells(frame, |index| self.cells[index].sides, false, &mut pixels);
        for index in 0..count {
            let shown = &self.cells[index].shown;
            if pixels[index] {
                if *shown != Shown::Pixels || self.flags[index] & DIRTY != 0 {
                    self.flags[index] |= PAINT;
                }
            } else if !matches!(shown, Shown::Text(cell) if *cell == frame.cells[index]) {
                self.flags[index] |= WRITE;
            }
        }
        for row in 0..rows {
            let cells = &frame.cells[row * cols..][..cols];
            for col in 0..cols {
                let index = row * cols + col;
                // Text or an image over the left half of a wide grapheme
                // the terminal shows clears its right half too.
                if self.flags[index] & (WRITE | PAINT) != 0
                    && col + 1 < cols
                    && matches!(&self.cells[index].shown, Shown::Text(cell) if UnicodeWidthStr::width(cell.text.as_str()) == 2)
                {
                    self.flags[index + 1] |= if pixels[index + 1] { PAINT } else { WRITE };
                }
            }
            // A wide grapheme's right half is written with its left.
            for col in (1..cols).rev() {
                if self.flags[row * cols + col] & WRITE != 0 && right_half(cells, col) {
                    self.flags[row * cols + col - 1] |= WRITE;
                }
            }
        }
        self.pixels = pixels;
        let drawing = fresh || self.flags.iter().any(|flags| flags & (WRITE | PAINT) != 0);
        if !drawing && self.cursor == Some(frame.cursor) {
            return;
        }
        if self.sync {
            out.extend_from_slice(b"\x1b[?2026h");
        }
        if fresh {
            out.extend_from_slice(b"\x1b[0m\x1b[2J");
        }
        // Text first: it erases the pixels of the cells it writes, so an
        // image painted after it stays.
        let pen = self.write_text(frame, out);
        if pen.is_some() {
            out.extend_from_slice(b"\x1b[0m");
        }
        self.paint(frame, out);
        // Images move the cursor, so it is placed again after any drawing.
        match frame.cursor {
            Some(cursor) => {
                let shape = match (cursor.shape, cursor.blink) {
                    (CursorShape::Default, _) => 0,
                    (CursorShape::Block, true) => 1,
                    (CursorShape::Block, false) => 2,
                    (CursorShape::Underline, true) => 3,
                    (CursorShape::Underline, false) => 4,
                    (CursorShape::Bar, true) => 5,
                    (CursorShape::Bar, false) => 6,
                };
                let _ = write!(out, "\x1b[{};{}H\x1b[{shape} q\x1b[?25h", cursor.row + 1, cursor.col + 1);
            }
            None => out.extend_from_slice(b"\x1b[?25l"),
        }
        self.cursor = Some(frame.cursor);
        if self.sync {
            out.extend_from_slice(b"\x1b[?2026l");
        }
    }

    fn invalidate(&mut self) {
        self.screen = None;
        self.cursor = None;
    }
}

/// A rectangle of cells, `right` and `bottom` exclusive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CellRect {
    top: usize,
    bottom: usize,
    left: usize,
    right: usize,
}

/// Rectangles of [`PAINT`] cells: equal row runs merge downwards, at most
/// `tile_cols` by `tile_rows` cells, in top to bottom order (the guest's
/// `pending_rects`).
fn tile_rects(flags: &[u8], cols: usize, rows: usize, tile_cols: usize, tile_rows: usize) -> Vec<CellRect> {
    let mut done = Vec::new();
    let mut open: Vec<CellRect> = Vec::new();
    for row in 0..rows {
        let line = &flags[row * cols..][..cols];
        let mut next = Vec::new();
        let mut col = 0;
        while col < cols {
            if line[col] & PAINT == 0 {
                col += 1;
                continue;
            }
            let left = col;
            while col < cols && line[col] & PAINT != 0 && col - left < tile_cols {
                col += 1;
            }
            match open.iter().position(|rect| rect.left == left && rect.right == col && rect.bottom - rect.top < tile_rows) {
                Some(index) => {
                    let mut rect = open.swap_remove(index);
                    rect.bottom = row + 1;
                    next.push(rect);
                }
                None => next.push(CellRect { top: row, bottom: row + 1, left, right: col }),
            }
        }
        done.append(&mut open);
        open = next;
    }
    done.append(&mut open);
    done.sort_unstable_by_key(|rect| (rect.top, rect.left));
    done
}

/// Palette registers per image. 256 is the common terminal minimum.
const MAX_COLORS: usize = 256;
const BINS: usize = 1 << 15;

#[derive(Clone, Copy, Default)]
struct Bin {
    count: u32,
    sum: [u64; 3],
}

struct ColorBox {
    /// Range into `SixelEncoder::keys`.
    start: usize,
    end: usize,
    count: u64,
}

/// Sixel encoding of opaque RGB blocks. Each image gets its own palette
/// from a median cut over a 15-bit colour histogram: exact for flat UI
/// colours, decent for photos, and cheap enough to run per damaged tile.
/// The buffers are kept from image to image.
#[derive(Default)]
pub struct SixelEncoder {
    histogram: Vec<Bin>,
    lookup: Vec<u8>,
    keys: Vec<u16>,
    palette: Vec<[u8; 3]>,
    indices: Vec<u8>,
    columns: Vec<Vec<u8>>,
    band_slot: Vec<u16>,
    band_colors: Vec<u8>,
}

fn key(rgb: &[u8]) -> usize {
    (usize::from(rgb[0] >> 3) << 10) | (usize::from(rgb[1] >> 3) << 5) | usize::from(rgb[2] >> 3)
}

fn channel(key: u16, axis: usize) -> u16 {
    (key >> (10 - 5 * axis)) & 31
}

impl SixelEncoder {
    /// Appends one complete DCS sequence for `rgb`, `width * height * 3`
    /// bytes in row-major order. The terminal draws it at the cursor.
    pub fn encode(&mut self, rgb: &[u8], width: usize, height: usize, out: &mut Vec<u8>) {
        debug_assert_eq!(rgb.len(), width * height * 3);
        if width == 0 || height == 0 {
            return;
        }
        self.quantize(rgb);
        // P2=1 leaves zero bits transparent, so a final partial band never
        // paints below the image; raster attributes fix 1:1 pixels and size.
        let _ = write!(out, "\x1bP0;1;0q\"1;1;{width};{height}");
        for (index, color) in self.palette.iter().enumerate() {
            let percent = |value: u8| (u32::from(value) * 100 + 127) / 255;
            let _ = write!(out, "#{index};2;{};{};{}", percent(color[0]), percent(color[1]), percent(color[2]));
        }
        self.band_slot.clear();
        self.band_slot.resize(self.palette.len(), u16::MAX);
        for top in (0..height).step_by(6) {
            let bottom = (top + 6).min(height);
            for y in top..bottom {
                let bit = 1 << (y - top);
                for x in 0..width {
                    let color = self.indices[y * width + x];
                    let mut slot = self.band_slot[usize::from(color)];
                    if slot == u16::MAX {
                        slot = self.band_colors.len() as u16;
                        self.band_slot[usize::from(color)] = slot;
                        self.band_colors.push(color);
                        if self.columns.len() <= usize::from(slot) {
                            self.columns.push(Vec::new());
                        }
                        let column = &mut self.columns[usize::from(slot)];
                        column.clear();
                        column.resize(width, 0);
                    }
                    self.columns[usize::from(slot)][x] |= bit;
                }
            }
            for (position, &color) in self.band_colors.iter().enumerate() {
                if position != 0 {
                    out.push(b'$');
                }
                let _ = write!(out, "#{color}");
                let column = &self.columns[position];
                let used = column.iter().rposition(|bits| *bits != 0).map_or(0, |x| x + 1);
                let mut x = 0;
                while x < used {
                    let bits = column[x];
                    let run = column[x..used].iter().take_while(|next| **next == bits).count();
                    let character = 63 + bits;
                    if run >= 4 {
                        let _ = write!(out, "!{run}");
                        out.push(character);
                    } else {
                        out.extend(std::iter::repeat_n(character, run));
                    }
                    x += run;
                }
            }
            for &color in &self.band_colors {
                self.band_slot[usize::from(color)] = u16::MAX;
            }
            self.band_colors.clear();
            if bottom != height {
                out.push(b'-');
            }
        }
        out.extend_from_slice(b"\x1b\\");
    }

    fn quantize(&mut self, rgb: &[u8]) {
        self.histogram.clear();
        self.histogram.resize(BINS, Bin::default());
        for pixel in rgb.chunks_exact(3) {
            let bin = &mut self.histogram[key(pixel)];
            bin.count += 1;
            for (sum, value) in bin.sum.iter_mut().zip(pixel) {
                *sum += u64::from(*value);
            }
        }
        self.keys.clear();
        self.keys.extend((0..BINS as u16).filter(|key| self.histogram[usize::from(*key)].count != 0));
        let mut boxes = vec![ColorBox { start: 0, end: self.keys.len(), count: rgb.len() as u64 / 3 }];
        if self.keys.len() > MAX_COLORS {
            while boxes.len() < MAX_COLORS {
                // Split the most populated box that still spans more than one bin.
                let Some(index) = (0..boxes.len()).filter(|index| boxes[*index].end - boxes[*index].start > 1).max_by_key(|index| boxes[*index].count) else {
                    break;
                };
                let (start, end) = (boxes[index].start, boxes[index].end);
                let keys = &mut self.keys[start..end];
                let axis = (0..3)
                    .max_by_key(|axis| {
                        let values = keys.iter().map(|key| channel(*key, *axis));
                        values.clone().max().unwrap_or(0) - values.min().unwrap_or(0)
                    })
                    .unwrap_or(0);
                keys.sort_unstable_by_key(|key| channel(*key, axis));
                let half = boxes[index].count / 2;
                let mut seen = 0;
                let mut split = start + 1;
                for (offset, key) in keys.iter().enumerate() {
                    seen += u64::from(self.histogram[usize::from(*key)].count);
                    if seen >= half {
                        split = (start + offset + 1).clamp(start + 1, end - 1);
                        break;
                    }
                }
                let count = |range: &[u16]| range.iter().map(|key| u64::from(self.histogram[usize::from(*key)].count)).sum::<u64>();
                let first = count(&self.keys[start..split]);
                boxes[index] = ColorBox { start, end: split, count: first };
                boxes.push(ColorBox { start: split, end, count: count(&self.keys[split..end]) });
            }
        } else {
            boxes = (0..self.keys.len()).map(|index| ColorBox { start: index, end: index + 1, count: 0 }).collect();
        }
        self.lookup.clear();
        self.lookup.resize(BINS, 0);
        self.palette.clear();
        for (index, color_box) in boxes.iter().enumerate() {
            let mut sum = [0u64; 3];
            let mut count = 0u64;
            for key in &self.keys[color_box.start..color_box.end] {
                let bin = self.histogram[usize::from(*key)];
                count += u64::from(bin.count);
                for (total, value) in sum.iter_mut().zip(bin.sum) {
                    *total += value;
                }
                self.lookup[usize::from(*key)] = index as u8;
            }
            self.palette.push(sum.map(|total| ((total + count / 2) / count.max(1)) as u8));
        }
        self.indices.clear();
        self.indices.extend(rgb.chunks_exact(3).map(|pixel| self.lookup[key(pixel)]));
    }
}
