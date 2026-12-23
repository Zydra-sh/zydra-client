// SPDX-License-Identifier: AGPL-3.0-only
//! Outcome 8's presenters (`src/present/{sixel,iterm,halfblock}.rs`) on
//! scripted frames: a pixel window opens over a shell's cells, takes
//! damage, moves and closes, with an image above the text beside it. The
//! output goes to a small terminal model: `vt100` for the text, and a test
//! decoder for the Sixel and iTerm2 images that draws them on a pixel
//! canvas where the cursor stands. After every frame each cell must show
//! what the frame asks: the composed pixels (within the Sixel palette's
//! error, exactly for iTerm2's PNG) where an image covers it, its text
//! elsewhere, and never an image on the last row.
//!
//! `zydra` is a binary, so the frame model and the presenters come in by
//! path, as `examples/probe.rs` takes the terminal code.
#![allow(dead_code)]

#[path = "../src/frame.rs"]
mod frame;
#[allow(dead_code)]
#[path = "../src/paint.rs"]
mod paint;
#[allow(dead_code)]
#[path = "../src/wallpaper.rs"]
mod wallpaper;
#[allow(dead_code)]
#[path = "../src/qr.rs"]
mod qr;
#[path = "../src/present/mod.rs"]
mod present;
#[allow(dead_code)]
#[path = "../src/local/links.rs"]
pub mod links;
mod local {
    pub use super::links;
}
#[allow(dead_code)]
#[path = "../src/render/slide.rs"]
mod slide;
#[path = "../src/writer.rs"]
mod writer;
/// `--log` lines (`src/session.rs`, which the Kitty presenter writes its
/// fence and tile timings to): none in this test.
mod session {
    pub fn log(_line: impl std::fmt::Display) {}
}
#[path = "../src/render/gaps.rs"]
mod gaps;
#[path = "../src/render/empty.rs"]
mod empty;
#[allow(dead_code)]
#[path = "../src/render/overview.rs"]
mod overview;
#[allow(dead_code)]
#[path = "../src/render/theme.rs"]
mod theme;
mod render {
    pub(crate) use super::empty;
    pub(crate) use super::gaps;
    pub(crate) use super::gaps::gap_under;
    pub(crate) use super::overview;
    pub(crate) use super::slide;
    pub(crate) use super::theme::Colors;
}

use std::sync::Arc;

use frame::{Cell, CellText, CursorPlace, DEFAULT_BG, Frame, ImageKey, ImageSource, ImageStore, Placement, Rgb, SourceId, z};
use present::Presenter;
use present::halfblock::HalfBlockPresenter;
use present::sixel::{CanvasPresenter, Format};
use unicode_width::UnicodeWidthStr;
use zydra_proto::pane::CursorShape;
use zydra_proto::{Rect, Screen};

const SCREEN: Screen = Screen { cols: 24, rows: 10, cell_width: 8, cell_height: 16 };
const FG: Rgb = Rgb { r: 220, g: 220, b: 210 };
const BG: Rgb = Rgb { r: 16, g: 20, b: 40 };

/// An image as the test keeps it beside the store: RGBA rows.
#[derive(Clone)]
struct Picture {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

impl Picture {
    fn new(width: usize, height: usize, pixel: impl Fn(usize, usize) -> [u8; 4]) -> Self {
        let rgba = (0..width * height).flat_map(|index| pixel(index % width, index / width)).collect();
        Self { width, height, rgba }
    }
}

/// A frame with its pictures, the store the presenter reads.
struct Scene {
    frame: Frame,
    pictures: Vec<(Placement, Picture)>,
}

impl Scene {
    /// A shell's screen: a prompt line, a few words over the rows, and a
    /// coloured strip.
    fn shell(screen: Screen) -> Self {
        let mut frame = Frame::new(screen, &Cell::blank(FG, BG));
        for (row, text) in [(0, "$ ls -la"), (3, "words under a window"), (6, "more text here"), (usize::from(screen.rows) - 1, "status line")] {
            put(&mut frame, 0, row, text, FG, BG);
        }
        let strip = Rgb { r: 120, g: 40, b: 40 };
        frame.fill(Rect { left: 0, top: 8, width: screen.cols, height: 1 }, &Cell::blank(FG, strip));
        frame.cursor = Some(CursorPlace { col: 9, row: 0, shape: CursorShape::Bar, blink: true });
        Self { frame, pictures: Vec::new() }
    }

    fn place(&mut self, key: u64, cells: Rect, z: i8, picture: Picture) {
        self.place_masked(key, cells, z, picture, None);
    }

    /// A picture with the guest's mask (`Placement::rounded`).
    fn place_masked(&mut self, key: u64, cells: Rect, z: i8, picture: Picture, rounded: Option<u8>) {
        let placement = Placement { key: ImageKey(key), cells, z, source: ImageSource::Tile { source: SourceId(0), window: 1, commit: key }, rounded };
        self.frame.images.push(placement);
        self.pictures.push((placement, picture));
    }

    fn store(&self) -> ImageStore {
        let mut store = ImageStore::default();
        for (placement, picture) in &self.pictures {
            store.insert_rgba(placement.key, picture.width as u32, picture.height as u32, Arc::from(&picture.rgba[..])).unwrap();
        }
        store
    }

    /// The composed screen in RGB pixels (each cell's background, then the
    /// pictures back to front by z, scaled to their cells; those under the
    /// cells only in cells with `DEFAULT_BG`), and per cell which sides
    /// left a pixel there: 1 below the text, 2 above.
    fn compose(&self) -> (Vec<u8>, Vec<u8>) {
        let screen = self.frame.screen;
        let (cw, ch) = (usize::from(screen.cell_width), usize::from(screen.cell_height));
        let (cols, rows) = (usize::from(screen.cols), usize::from(screen.rows));
        let width = cols * cw;
        let mut canvas = vec![0u8; width * rows * ch * 3];
        let mut sides = vec![0u8; cols * rows];
        // A masked picture is drawn at its own size here, masked as the
        // guest masks it (`desktop-paint`'s `apply_inner_rounded_mask`).
        let pictures: Vec<(Placement, Picture)> = self
            .pictures
            .iter()
            .map(|(placement, picture)| match placement.rounded {
                Some(corners) => {
                    let span = (usize::from(placement.cells.width) * cw, usize::from(placement.cells.height) * ch);
                    assert_eq!((picture.width, picture.height), span, "a masked picture at its placement's size");
                    (*placement, Picture { rgba: frame::masked(&picture.rgba, span.0 as u32, span.1 as u32, corners), ..picture.clone() })
                }
                None => (*placement, picture.clone()),
            })
            .collect();
        let mut pictures: Vec<&(Placement, Picture)> = pictures.iter().collect();
        pictures.sort_by_key(|(placement, _)| placement.z);
        for y in 0..rows * ch {
            for x in 0..width {
                let (col, row) = (x / cw, y / ch);
                let cell = &self.frame.cells[row * cols + col];
                let bg = cell.bg;
                let mut pixel = [bg.r, bg.g, bg.b];
                for (placement, picture) in &pictures {
                    if placement.z <= z::UNDER_CELLS && cell.attrs & DEFAULT_BG == 0 {
                        continue;
                    }
                    let rect = placement.cells;
                    let (left, top) = (rect.left as i64 * cw as i64, rect.top as i64 * ch as i64);
                    let (span_x, span_y) = (usize::from(rect.width) * cw, usize::from(rect.height) * ch);
                    let (dx, dy) = (x as i64 - left, y as i64 - top);
                    if dx < 0 || dy < 0 || dx as usize >= span_x || dy as usize >= span_y {
                        continue;
                    }
                    let (u, v) = (dx as usize * picture.width / span_x, dy as usize * picture.height / span_y);
                    let source = &picture.rgba[(v * picture.width + u) * 4..][..4];
                    let alpha = u32::from(source[3]);
                    if alpha == 0 {
                        continue;
                    }
                    sides[row * cols + col] |= if placement.z >= 0 { 2 } else { 1 };
                    for (channel, value) in pixel.iter_mut().zip(source) {
                        *channel = ((u32::from(*value) * alpha + u32::from(*channel) * (255 - alpha) + 127) / 255) as u8;
                    }
                }
                canvas[(y * width + x) * 3..][..3].copy_from_slice(&pixel);
            }
        }
        (canvas, sides)
    }

    /// Which cells show pixels: covered from above, or from below with no
    /// glyph; a wide grapheme's halves together; the last row only when
    /// `last_row`.
    fn pixel_cells(&self, sides: &[u8], last_row: bool) -> Vec<bool> {
        let (cols, rows) = (usize::from(self.frame.screen.cols), usize::from(self.frame.screen.rows));
        let mut pixels = vec![false; cols * rows];
        for row in 0..if last_row { rows } else { rows - 1 } {
            let cells = &self.frame.cells[row * cols..][..cols];
            for col in 0..cols {
                let lead = if right_half(cells, col) { col - 1 } else { col };
                let glyph = !cells[lead].text.as_str().trim().is_empty();
                let side = sides[row * cols + col];
                pixels[row * cols + col] = side & 2 != 0 || (side & 1 != 0 && !glyph);
            }
            for col in 1..cols {
                if right_half(cells, col) {
                    let both = pixels[row * cols + col - 1] || pixels[row * cols + col];
                    pixels[row * cols + col - 1] = both;
                    pixels[row * cols + col] = both;
                }
            }
        }
        pixels
    }
}

fn right_half(row: &[Cell], col: usize) -> bool {
    col > 0 && row[col].text.is_empty() && UnicodeWidthStr::width(row[col - 1].text.as_str()) == 2
}

/// Writes `text` from `col`, one grapheme per cell, wide ones over two.
fn put(frame: &mut Frame, col: usize, row: usize, text: &str, fg: Rgb, bg: Rgb) {
    let mut col = col as i32;
    for char in text.chars() {
        let mut buffer = [0; 4];
        let grapheme = char.encode_utf8(&mut buffer);
        let width = UnicodeWidthStr::width(&*grapheme) as i32;
        *frame.cell_mut(col, row as i32).unwrap() = Cell { text: CellText::new(grapheme), fg, bg, attrs: 0, link: None };
        if width == 2 {
            *frame.cell_mut(col + 1, row as i32).unwrap() = Cell::blank(fg, bg);
        }
        col += width;
    }
}

/// A window's picture: flat blocks of UI colours, with `mark` drawn as a
/// small square at `at` (damage).
fn window_picture(cols: u16, rows: u16, mark: Option<(usize, usize)>) -> Picture {
    let (width, height) = (usize::from(cols) * 8, usize::from(rows) * 16);
    let colors = [[240, 240, 236, 255], [40, 110, 200, 255], [30, 160, 90, 255], [250, 200, 40, 255]];
    Picture::new(width, height, |x, y| {
        if let Some((mx, my)) = mark
            && (mx..mx + 10).contains(&x)
            && (my..my + 6).contains(&y)
        {
            return [200, 30, 120, 255];
        }
        if y < 16 { [60, 60, 70, 255] } else { colors[(x / 24 + y / 20) % colors.len()] }
    })
}

/// A badge drawn above the text: half of it transparent, half at alpha
/// 160, so the cells under it blend.
fn badge() -> Picture {
    Picture::new(16, 32, |x, _| if x < 8 { [0, 0, 0, 0] } else { [255, 140, 0, 160] })
}

/// What the terminal shows: `vt100` for the text and a pixel canvas with
/// the cells images cover.
struct Term {
    screen: Screen,
    text: vt100::Parser,
    canvas: Vec<u8>,
    /// Per cell: an image covers it and no text was written there since.
    imaged: Vec<bool>,
    cursor: (usize, usize),
    /// Cells images painted in the last `feed`.
    painted: usize,
    /// Every image's `width` and `height` arguments, in cells (iTerm2).
    cell_sizes: Vec<(usize, usize)>,
}

impl Term {
    fn new(screen: Screen) -> Self {
        let (cols, rows) = (usize::from(screen.cols), usize::from(screen.rows));
        let pixels = cols * rows * usize::from(screen.cell_width) * usize::from(screen.cell_height);
        Self {
            screen,
            text: vt100::Parser::new(screen.rows, screen.cols, 0),
            canvas: vec![0; pixels * 3],
            imaged: vec![false; cols * rows],
            cursor: (0, 0),
            painted: 0,
            cell_sizes: Vec::new(),
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.text.process(bytes);
        self.painted = 0;
        let cols = usize::from(self.screen.cols);
        let mut at = 0;
        while at < bytes.len() {
            match bytes[at] {
                0x1b => at = self.escape(bytes, at),
                byte if byte < 0x20 || byte == 0x7f => panic!("a control byte {byte:#x} in the output"),
                _ => {
                    let length = match bytes[at] {
                        0..=0x7f => 1,
                        0xc0..=0xdf => 2,
                        0xe0..=0xef => 3,
                        _ => 4,
                    };
                    let char = std::str::from_utf8(&bytes[at..at + length]).unwrap().chars().next().unwrap();
                    let width = UnicodeWidthStr::width(char.encode_utf8(&mut [0; 4]) as &str).max(1);
                    let (row, col) = self.cursor;
                    for cell in col..(col + width).min(cols) {
                        self.imaged[row * cols + cell] = false;
                    }
                    self.cursor.1 = (col + width).min(cols - 1);
                    at += char.len_utf8();
                }
            }
        }
    }

    /// Handles the escape sequence at `at`; returns the index after it.
    fn escape(&mut self, bytes: &[u8], at: usize) -> usize {
        match bytes.get(at + 1) {
            Some(b'[') => {
                let end = at + 2 + bytes[at + 2..].iter().position(|byte| (0x40..=0x7e).contains(byte)).unwrap();
                let params = std::str::from_utf8(&bytes[at + 2..end]).unwrap();
                match (bytes[end], params) {
                    (b'H', params) => {
                        let mut numbers = params.split(';').map(|number| number.parse::<usize>().unwrap_or(1).max(1));
                        self.cursor = (numbers.next().unwrap_or(1) - 1, numbers.next().unwrap_or(1) - 1);
                    }
                    (b'J', "2") => {
                        self.canvas.fill(0);
                        self.imaged.fill(false);
                    }
                    (b'm' | b'h' | b'l' | b'q', _) => {}
                    (other, params) => panic!("unexpected CSI {params}{}", other as char),
                }
                end + 1
            }
            Some(b'P') => {
                let end = at + bytes[at..].windows(2).position(|pair| pair == b"\x1b\\").unwrap() + 2;
                let (width, height, rgb) = decode_sixel(&bytes[at..end]);
                self.draw(width, height, &rgb);
                end
            }
            Some(b']') => {
                let end = at + bytes[at..].iter().position(|byte| *byte == 0x07).unwrap();
                let body = std::str::from_utf8(&bytes[at + 2..end]).unwrap();
                let (arguments, data) = body.strip_prefix("1337;File=").unwrap().split_once(':').unwrap();
                let argument = |name: &str| arguments.split(';').find_map(|pair| pair.strip_prefix(name)?.strip_prefix('=')).unwrap();
                let png = decode_base64(data);
                assert_eq!(argument("size").parse::<usize>().unwrap(), png.len());
                assert_eq!(argument("inline"), "1");
                assert_eq!(argument("preserveAspectRatio"), "0");
                let cells = (argument("width").parse().unwrap(), argument("height").parse().unwrap());
                let (width, height, rgb) = decode_png(&png);
                assert_eq!((width, height), (cells.0 * usize::from(self.screen.cell_width), cells.1 * usize::from(self.screen.cell_height)));
                self.cell_sizes.push(cells);
                self.draw(width, height, &rgb);
                end + 1
            }
            other => panic!("unexpected escape {other:?}"),
        }
    }

    /// An image of whole cells at the cursor; it must fit above the last
    /// row.
    fn draw(&mut self, width: usize, height: usize, rgb: &[u8]) {
        let (cw, ch) = (usize::from(self.screen.cell_width), usize::from(self.screen.cell_height));
        let (cols, rows) = (usize::from(self.screen.cols), usize::from(self.screen.rows));
        assert!(width % cw == 0 && height % ch == 0, "an image of {width}x{height} pixels is not whole cells");
        let (row, col) = self.cursor;
        let (right, bottom) = (col + width / cw, row + height / ch);
        assert!(right <= cols, "an image past the right edge");
        assert!(bottom < rows, "an image reached the last row (rows {row} to {bottom} of {rows})");
        let stride = cols * cw * 3;
        for y in 0..height {
            let start = (row * ch + y) * stride + col * cw * 3;
            self.canvas[start..start + width * 3].copy_from_slice(&rgb[y * width * 3..][..width * 3]);
        }
        for r in row..bottom {
            self.imaged[r * cols + col..r * cols + right].fill(true);
        }
        self.painted += (right - col) * (bottom - row);
    }

    /// Checks every cell against `scene`: pixels within `tolerance` of the
    /// composed canvas where it shows them (the mean channel error is
    /// returned), its text and background elsewhere.
    fn check(&self, scene: &Scene, tolerance: u8) -> f64 {
        let (canvas, sides) = scene.compose();
        let pixels = scene.pixel_cells(&sides, false);
        let screen = self.screen;
        let (cols, rows) = (usize::from(screen.cols), usize::from(screen.rows));
        let (cw, ch) = (usize::from(screen.cell_width), usize::from(screen.cell_height));
        let stride = cols * cw * 3;
        let (mut error, mut channels) = (0u64, 0u64);
        for row in 0..rows {
            for col in 0..cols {
                let index = row * cols + col;
                let cell = &scene.frame.cells[index];
                if pixels[index] {
                    assert!(self.imaged[index], "cell {col},{row} should show pixels");
                    for y in row * ch..(row + 1) * ch {
                        let start = y * stride + col * cw * 3;
                        for (want, got) in canvas[start..start + cw * 3].iter().zip(&self.canvas[start..start + cw * 3]) {
                            assert!(want.abs_diff(*got) <= tolerance, "cell {col},{row}: channel {want} shows as {got}");
                            error += u64::from(want.abs_diff(*got));
                            channels += 1;
                        }
                    }
                } else {
                    assert!(!self.imaged[index], "cell {col},{row} should show text, not an image");
                    let shown = self.text.screen().cell(row as u16, col as u16).unwrap();
                    // vt100 keeps the colours on a wide grapheme's left half.
                    if !right_half(&scene.frame.cells[row * cols..][..cols], col) {
                        assert_eq!(shown.contents().trim(), cell.text.as_str().trim(), "cell {col},{row}");
                        assert_eq!(shown.bgcolor(), vt100::Color::Rgb(cell.bg.r, cell.bg.g, cell.bg.b), "cell {col},{row}");
                    }
                }
            }
        }
        error as f64 / channels.max(1) as f64
    }
}

fn number(body: &[u8], position: &mut usize) -> usize {
    let start = *position;
    while body.get(*position).is_some_and(u8::is_ascii_digit) {
        *position += 1;
    }
    std::str::from_utf8(&body[start..*position]).unwrap().parse().unwrap()
}

/// Decodes one Sixel DCS into RGB (the guest's test decoder). Unpainted
/// pixels stay zero.
fn decode_sixel(sixel: &[u8]) -> (usize, usize, Vec<u8>) {
    let body = sixel.strip_prefix(b"\x1bP0;1;0q").and_then(|body| body.strip_suffix(b"\x1b\\")).expect("one complete sixel DCS");
    let mut position = 0;
    assert_eq!(body[position], b'"');
    position += 1;
    let mut raster = [0; 4];
    for (index, value) in raster.iter_mut().enumerate() {
        if index != 0 {
            assert_eq!(body[position], b';');
            position += 1;
        }
        *value = number(body, &mut position);
    }
    assert_eq!(&raster[..2], [1, 1], "1:1 pixels");
    let (width, height) = (raster[2], raster[3]);
    let mut pixels = vec![0u8; width * height * 3];
    let mut palette = std::collections::HashMap::new();
    let (mut x, mut band, mut color) = (0, 0, 0);
    while position < body.len() {
        let byte = body[position];
        position += 1;
        match byte {
            b'#' => {
                color = number(body, &mut position);
                if body.get(position) == Some(&b';') {
                    position += 1;
                    let mut fields = [0; 4];
                    for (index, field) in fields.iter_mut().enumerate() {
                        if index != 0 {
                            assert_eq!(body[position], b';');
                            position += 1;
                        }
                        *field = number(body, &mut position);
                    }
                    assert_eq!(fields[0], 2, "RGB colour definition");
                    assert!(color < 256, "register {color}");
                    palette.insert(color, [1, 2, 3].map(|channel| ((fields[channel] * 255 + 50) / 100) as u8));
                }
            }
            b'$' => x = 0,
            b'-' => {
                x = 0;
                band += 1;
            }
            b'!' | 63..=126 => {
                let (run, bits) = if byte == b'!' {
                    let run = number(body, &mut position);
                    position += 1;
                    (run, body[position - 1] - 63)
                } else {
                    (1, byte - 63)
                };
                for _ in 0..run {
                    for bit in 0..6 {
                        let y = band * 6 + bit;
                        if bits & (1 << bit) != 0 {
                            assert!(y < height && x < width, "a sixel outside the raster");
                            pixels[(y * width + x) * 3..][..3].copy_from_slice(&palette[&color]);
                        }
                    }
                    x += 1;
                }
            }
            other => panic!("unexpected sixel byte {other}"),
        }
    }
    (width, height, pixels)
}

fn decode_base64(text: &str) -> Vec<u8> {
    let value = |byte: u8| match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        other => panic!("not base64: {other}"),
    };
    assert_eq!(text.len() % 4, 0, "padded base64");
    let mut bytes = Vec::new();
    for chunk in text.as_bytes().chunks(4) {
        let pad = chunk.iter().filter(|byte| **byte == b'=').count();
        let word = chunk.iter().fold(0u32, |word, byte| (word << 6) | if *byte == b'=' { 0 } else { u32::from(value(*byte)) });
        bytes.extend_from_slice(&word.to_be_bytes()[1..4 - pad]);
    }
    bytes
}

fn decode_png(bytes: &[u8]) -> (usize, usize, Vec<u8>) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
    let mut rgb = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut rgb).unwrap();
    assert_eq!((info.color_type, info.bit_depth), (png::ColorType::Rgb, png::BitDepth::Eight));
    rgb.truncate(info.buffer_size());
    (info.width as usize, info.height as usize, rgb)
}

fn present(presenter: &mut impl Presenter, term: &mut Term, scene: &Scene) -> Vec<u8> {
    let mut out = Vec::new();
    presenter.present(&scene.frame, &mut scene.store(), &mut out);
    term.feed(&out);
    out
}

/// The window opens (reaching the last row) with a badge above the text
/// beside it, takes damage, moves and closes. Returns the mean channel
/// error of each frame.
fn window_story(format: Format, tolerance: u8) -> Vec<f64> {
    let mut presenter = CanvasPresenter::new(format, true, true);
    let mut term = Term::new(SCREEN);
    let mut errors = Vec::new();
    let window = Rect { left: 4, top: 2, width: 12, height: 8 };
    let badge_at = Rect { left: 20, top: 0, width: 2, height: 2 };

    let mut open = Scene::shell(SCREEN);
    // Text over the window: the cells with a glyph stay text.
    put(&mut open.frame, 6, 4, "tip", FG, BG);
    put(&mut open.frame, 19, 0, "ok", FG, BG);
    open.place(1, window, -2, window_picture(window.width, window.height, None));
    open.place(2, badge_at, 1, badge());
    let out = present(&mut presenter, &mut term, &open);
    assert!(out.starts_with(b"\x1b[?2026h") && out.ends_with(b"\x1b[?2026l"), "one synchronized update");
    errors.push(term.check(&open, tolerance));
    let first = term.painted;

    // Nothing changed: nothing written.
    assert!(present(&mut presenter, &mut term, &open).is_empty());

    // A new commit that differs in one spot repaints a few cells only.
    let mut damaged = Scene::shell(SCREEN);
    put(&mut damaged.frame, 6, 4, "tip", FG, BG);
    put(&mut damaged.frame, 19, 0, "ok", FG, BG);
    damaged.place(3, window, -2, window_picture(window.width, window.height, Some((40, 70))));
    damaged.place(2, badge_at, 1, badge());
    present(&mut presenter, &mut term, &damaged);
    errors.push(term.check(&damaged, tolerance));
    assert!(term.painted > 0 && term.painted * 4 <= first, "damage repainted {} of {first} cells", term.painted);

    // The window moves: the cells it left show their text again.
    let mut moved = Scene::shell(SCREEN);
    put(&mut moved.frame, 6, 4, "tip", FG, BG);
    put(&mut moved.frame, 19, 0, "ok", FG, BG);
    moved.place(3, Rect { left: 9, top: 1, ..window }, -2, window_picture(window.width, window.height, Some((40, 70))));
    moved.place(2, badge_at, 1, badge());
    present(&mut presenter, &mut term, &moved);
    errors.push(term.check(&moved, tolerance));

    // It closes; the badge goes too.
    let mut closed = Scene::shell(SCREEN);
    put(&mut closed.frame, 6, 4, "tip", FG, BG);
    put(&mut closed.frame, 19, 0, "ok", FG, BG);
    present(&mut presenter, &mut term, &closed);
    errors.push(term.check(&closed, tolerance));
    assert!(term.imaged.iter().all(|imaged| !imaged));

    // After `invalidate` everything is drawn again from a cleared screen.
    presenter.invalidate();
    let out = present(&mut presenter, &mut term, &open);
    assert!(out.windows(4).any(|window| window == b"\x1b[2J"));
    errors.push(term.check(&open, tolerance));
    errors
}

#[test]
fn sixel_shows_the_composed_canvas_within_the_palette_error() {
    // Flat colours keep their own registers: only the percent precision
    // of a register is lost.
    for error in window_story(Format::Sixel, 2) {
        assert!(error < 1.0, "mean channel error {error}");
    }
}

#[test]
fn iterm_images_round_trip_as_png() {
    let mut term = Term::new(SCREEN);
    for error in window_story(Format::Iterm, 0) {
        assert_eq!(error, 0.0);
    }
    // Sized in cells, so any pixel density shows them over whole cells.
    let mut presenter = CanvasPresenter::new(Format::Iterm, true, false);
    let mut scene = Scene::shell(SCREEN);
    scene.place(1, Rect { left: 0, top: 0, width: 24, height: 10 }, -2, window_picture(24, 10, None));
    present(&mut presenter, &mut term, &scene);
    term.check(&scene, 0);
    assert!(!term.cell_sizes.is_empty());
    let covered: usize = term.cell_sizes.iter().map(|(cols, rows)| cols * rows).sum();
    let glyphs = scene.frame.cells[..24 * 9].iter().filter(|cell| !cell.text.as_str().trim().is_empty()).count();
    assert_eq!(covered, 24 * 9 - glyphs, "every cell above the last row without a glyph, once");
}

#[test]
fn gradients_beyond_the_palette_stay_close() {
    let mut presenter = CanvasPresenter::new(Format::Sixel, true, false);
    let mut term = Term::new(SCREEN);
    let mut scene = Scene::shell(SCREEN);
    // More colours than a tile's 256 registers.
    let photo = Picture::new(160, 128, |x, y| [(x * 3 / 2) as u8, (y * 2) as u8, ((x + y) * 3 / 4) as u8, 255]);
    scene.place(1, Rect { left: 2, top: 1, width: 20, height: 8 }, -2, photo);
    present(&mut presenter, &mut term, &scene);
    let error = term.check(&scene, 40);
    assert!(error < 6.0, "mean channel error {error}");
}

#[test]
fn a_scaled_image_fills_its_cells() {
    // A picture of half the placement's pixels, drawn at twice the size.
    let mut presenter = CanvasPresenter::new(Format::Iterm, true, false);
    let mut term = Term::new(SCREEN);
    let mut scene = Scene::shell(SCREEN);
    scene.place(1, Rect { left: 3, top: 1, width: 10, height: 6 }, -2, window_picture(5, 3, None));
    present(&mut presenter, &mut term, &scene);
    term.check(&scene, 0);
}

#[test]
fn a_wide_grapheme_and_an_image_share_cells_whole() {
    for format in [Format::Sixel, Format::Iterm] {
        let mut presenter = CanvasPresenter::new(format, true, true);
        let mut term = Term::new(SCREEN);
        let mut scene = Scene::shell(SCREEN);
        // The badge covers only the right half of 字.
        put(&mut scene.frame, 3, 5, "a字b", FG, BG);
        scene.place(1, Rect { left: 5, top: 5, width: 1, height: 1 }, 1, Picture::new(8, 16, |_, _| [0, 200, 0, 255]));
        present(&mut presenter, &mut term, &scene);
        term.check(&scene, 2);
        // The image goes; the grapheme comes back whole.
        let mut plain = Scene::shell(SCREEN);
        put(&mut plain.frame, 3, 5, "a字b", FG, BG);
        present(&mut presenter, &mut term, &plain);
        term.check(&plain, 2);
        assert_eq!(term.text.screen().cell(5, 4).unwrap().contents(), "字");
    }
}

#[test]
fn the_last_row_is_never_an_image() {
    for format in [Format::Sixel, Format::Iterm] {
        let mut presenter = CanvasPresenter::new(format, true, false);
        let mut term = Term::new(SCREEN);
        let mut scene = Scene::shell(SCREEN);
        scene.place(1, Rect { left: -4, top: -2, width: 40, height: 20 }, 3, window_picture(40, 20, None));
        // `Term::draw` refuses an image that reaches the last row.
        present(&mut presenter, &mut term, &scene);
        term.check(&scene, 2);
        let last = usize::from(SCREEN.rows) - 1;
        assert_eq!(term.text.screen().contents().lines().nth(last).map(str::trim_end), Some("status line"));
    }
}

#[test]
fn half_blocks_average_each_half_of_a_cell() {
    let mut presenter = HalfBlockPresenter::new(true, true);
    let mut parser = vt100::Parser::new(SCREEN.rows, SCREEN.cols, 0);
    let mut scene = Scene::shell(SCREEN);
    // Top half blue, bottom half green, in every cell; down to the last row.
    let picture = Picture::new(8 * 6, 16 * 3, |_, y| if y % 16 < 8 { [0, 0, 255, 255] } else { [0, 255, 0, 255] });
    scene.place(1, Rect { left: 10, top: 7, width: 6, height: 3 }, -2, picture);
    let mut out = Vec::new();
    presenter.present(&scene.frame, &mut scene.store(), &mut out);
    parser.process(&out);
    let screen = parser.screen();
    for row in 7..10 {
        for col in 10..16 {
            let cell = screen.cell(row, col).unwrap();
            let glyph = !scene.frame.cells[usize::from(row) * 24 + usize::from(col)].text.as_str().trim().is_empty();
            if glyph {
                continue;
            }
            assert_eq!(cell.contents(), "\u{2580}", "cell {col},{row}");
            assert_eq!(cell.fgcolor(), vt100::Color::Rgb(0, 0, 255));
            assert_eq!(cell.bgcolor(), vt100::Color::Rgb(0, 255, 0));
        }
    }
    // The status line's text stays where it has a glyph.
    assert!(screen.contents().lines().nth(9).unwrap().starts_with("status line"));
    // The picture goes: the cells are text again.
    let plain = Scene::shell(SCREEN);
    let mut out = Vec::new();
    presenter.present(&plain.frame, &mut plain.store(), &mut out);
    parser.process(&out);
    assert!(!parser.screen().contents().contains('\u{2580}'));
    assert_eq!(parser.screen().cell(7, 12).unwrap().bgcolor(), vt100::Color::Rgb(BG.r, BG.g, BG.b));
}

/// A pixel window's picture lies under the cells and its cells show it
/// (`DEFAULT_BG`); a panel drawn over part of it sets its own background,
/// so the picture hides there, blank panel cells included, in the Sixel,
/// iTerm2 and half-block tiers alike.
#[test]
fn a_panel_over_a_pixel_window_hides_the_picture_beneath_it() {
    let window = Rect { left: 2, top: 1, width: 16, height: 7 };
    let panel = Rect { left: 8, top: 3, width: 8, height: 3 };
    let paper = Rgb { r: 236, g: 234, b: 228 };
    let mut scene = Scene::shell(SCREEN);
    scene.frame.fill(window, &Cell { attrs: DEFAULT_BG, ..Cell::blank(FG, BG) });
    scene.place(1, window, z::PICTURE, window_picture(window.width, window.height, None));
    scene.frame.fill(panel, &Cell::blank(FG, paper));
    put(&mut scene.frame, 9, 4, "Close", FG, paper);
    let inside = |col: usize, row: usize| (panel.left as usize..(panel.left + i32::from(panel.width)) as usize).contains(&col) && (panel.top as usize..(panel.top + i32::from(panel.height)) as usize).contains(&row);
    let in_window = |col: usize, row: usize| (2..18).contains(&col) && (1..8).contains(&row);
    for format in [Format::Sixel, Format::Iterm] {
        let mut presenter = CanvasPresenter::new(format, true, true);
        let mut term = Term::new(SCREEN);
        present(&mut presenter, &mut term, &scene);
        term.check(&scene, 2);
        for row in 1..8 {
            for col in 2..18 {
                assert_eq!(term.imaged[row * 24 + col], !inside(col, row), "{format:?} cell {col},{row}");
            }
        }
    }
    let mut presenter = HalfBlockPresenter::new(true, true);
    let mut parser = vt100::Parser::new(SCREEN.rows, SCREEN.cols, 0);
    let mut out = Vec::new();
    presenter.present(&scene.frame, &mut scene.store(), &mut out);
    parser.process(&out);
    for row in 0..usize::from(SCREEN.rows) {
        for col in 0..usize::from(SCREEN.cols) {
            let cell = parser.screen().cell(row as u16, col as u16).unwrap();
            let half = cell.contents() == "\u{2580}";
            assert_eq!(half, in_window(col, row) && !inside(col, row), "half blocks: cell {col},{row}");
            if inside(col, row) {
                assert_eq!(cell.bgcolor(), vt100::Color::Rgb(paper.r, paper.g, paper.b), "cell {col},{row}");
            }
        }
    }
}

#[test]
fn half_blocks_fall_back_to_xterm_colours() {
    let mut presenter = HalfBlockPresenter::new(false, false);
    let mut parser = vt100::Parser::new(SCREEN.rows, SCREEN.cols, 0);
    let mut scene = Scene::shell(SCREEN);
    scene.place(1, Rect { left: 10, top: 1, width: 2, height: 1 }, -2, Picture::new(16, 16, |_, y| if y < 8 { [255, 0, 0, 255] } else { [0, 0, 0, 255] }));
    let mut out = Vec::new();
    presenter.present(&scene.frame, &mut scene.store(), &mut out);
    parser.process(&out);
    let cell = parser.screen().cell(1, 10).unwrap();
    assert_eq!(cell.contents(), "\u{2580}");
    assert_eq!(cell.fgcolor(), vt100::Color::Idx(196));
    assert_eq!(cell.bgcolor(), vt100::Color::Idx(16));
}

/// A pixel window's picture shows inside its frame as the guest masks it:
/// its 1 px edge and its rounded corners let the cells' ground through,
/// in every tier that composes.
#[test]
fn a_rounded_picture_is_masked_where_it_is_drawn() {
    let window = Rect { left: 4, top: 2, width: 12, height: 7 };
    let picture = window_picture(window.width, window.height, None);
    // iTerm2's PNG is exact; Sixel's registers round the corners' blended
    // colours, as they round a gradient's.
    for (format, tolerance) in [(Format::Iterm, 0), (Format::Sixel, 12)] {
        let mut presenter = CanvasPresenter::new(format, true, false);
        let mut term = Term::new(SCREEN);
        let mut scene = Scene::shell(SCREEN);
        scene.frame.fill(window, &Cell { attrs: DEFAULT_BG, ..Cell::blank(FG, BG) });
        scene.place_masked(1, window, z::PICTURE, picture.clone(), Some(0b1111));
        present(&mut presenter, &mut term, &scene);
        let error = term.check(&scene, tolerance);
        assert!(error < 1.0, "{format:?}: mean channel error {error}");
        // The top-left corner pixel is the cells' ground; a pixel well in
        // is the picture's.
        let stride = usize::from(SCREEN.cols) * 8 * 3;
        let corner = (2 * 16) * stride + 4 * 8 * 3;
        assert!(term.canvas[corner..corner + 3].iter().zip([BG.r, BG.g, BG.b]).all(|(got, want)| got.abs_diff(want) <= tolerance), "{format:?}: the corner");
        let inside = (2 * 16 + 20) * stride + (4 * 8 + 20) * 3;
        let want = &picture.rgba[(20 * picture.width + 20) * 4..][..3];
        assert!(term.canvas[inside..inside + 3].iter().zip(want).all(|(got, want)| got.abs_diff(*want) <= tolerance), "{format:?}: inside");
    }
}
