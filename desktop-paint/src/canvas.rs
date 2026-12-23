// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    chrome::{ROUNDED_RADIUS, SourceRect, rounded_coverage},
    frame::PixelFrame,
    layout::{CornerMask, Edges},
};
use crate::fallback_faces::{FACES, RANGES};
use anyhow::{Result, anyhow, ensure};
use fontdue::{Font, FontSettings, Metrics};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use unicode_width::UnicodeWidthChar as _;

pub const BODY_FONT_PX: u32 = 13;
const TITLE_FONT_PX: u32 = 10;
const FALLBACK_CELL_WIDTH: u32 = 8;
const FALLBACK_CELL_HEIGHT: u32 = 16;
const TITLE_PADDING_X: u32 = 3;
const TITLE_PADDING_Y: u32 = 1;
/// The tag starts just past the tile's rounded corner, so the arc stays whole.
pub const TITLE_LEFT: u32 = ROUNDED_RADIUS + 4;
/// Longer titles end in an ellipsis.
const TITLE_MAX_COLUMNS: usize = 40;
/// What separates the parts of a window title such as `Page · Site`.
const TITLE_SEPARATOR: &str = " · ";
const PARALLEL_BLUR_MIN_PIXELS: usize = 128 * 1024;
const MAX_BLUR_THREADS: usize = 8;
const BLUR_TRANSPOSE_TILE: usize = 32;
/// Box blur passes behind a panel; three approximate a Gaussian.
pub const GLASS_BLUR_PASSES: u32 = 3;
/// The share of its saturation the blurred backdrop keeps.
const GLASS_SATURATION_PERCENT: i32 = 50;
/// The share of its distance from the theme canvas the blurred backdrop keeps.
const GLASS_CONTRAST_PERCENT: i32 = 60;
/// The vendored JetBrains Mono. With the `embedded-font` feature (the
/// desktop) it is built in; without it (the web player, which fetches the
/// file once) [`set_font`] supplies it before anything draws text.
static FONT: OnceLock<Font> = OnceLock::new();

/// Text is drawn character by character, never by a glyph a GSUB rule puts
/// in its place, so those glyphs (JetBrains Mono's ligatures) are not
/// loaded.
fn parse_font(bytes: &[u8]) -> Result<Font> {
    let settings = FontSettings { load_substitutions: false, ..FontSettings::default() };
    Font::from_bytes(bytes, settings).map_err(|error| anyhow!("the font does not parse: {error}"))
}

fn font() -> &'static Font {
    #[cfg(feature = "embedded-font")]
    {
        FONT.get_or_init(|| {
            parse_font(include_bytes!("../../ui/JetBrainsMono-Regular.ttf")).expect("vendored JetBrains Mono font must parse")
        })
    }
    #[cfg(not(feature = "embedded-font"))]
    {
        FONT.get().expect("set_font comes before any text is drawn")
    }
}

/// Supplies the font a build without `embedded-font` draws text in: the
/// bytes of `backend/ui/JetBrainsMono-Regular.ttf`. The first font set
/// stays; a build with the font built in keeps that one.
pub fn set_font(bytes: &[u8]) -> Result<()> {
    if FONT.get().is_none() && !cfg!(feature = "embedded-font") {
        let _ = FONT.set(parse_font(bytes)?);
    }
    Ok(())
}

/// Whether text can be drawn: the font is built in or was set.
pub fn font_ready() -> bool {
    cfg!(feature = "embedded-font") || FONT.get().is_some()
}

/// Whether `character` is drawn by the vendored font or a fallback face
/// (not as the missing-glyph box).
pub fn font_has_glyph(character: char) -> bool {
    glyph_font(character).is_some()
}

/// The faces a character JetBrains Mono lacks falls back to, in the order
/// of [`FACES`]: cuts of Noto Sans Mono, Noto Sans Symbols 2, Noto Sans
/// Symbols, Noto Sans Math, Noto Emoji and Symbols Nerd Font Mono in
/// `backend/ui/fallback/` (built by `backend/ui/build-fallback-font.py`),
/// each drawing only what the font and the faces before it lack. With
/// `embedded-font` they are built in and each is loaded the first time it
/// draws (the Nerd Font face alone has about 10,000 glyphs); the web player
/// hands in the ones a drawing asked for ([`fallback_wanted`],
/// [`set_fallback_face`]).
static FALLBACK: [OnceLock<Option<Font>>; FACES.len()] = [const { OnceLock::new() }; FACES.len()];
/// The faces text wanted before they were set, a bit each.
static FALLBACK_WANTED: AtomicU32 = AtomicU32::new(0);

fn fallback_face(face: usize) -> Option<&'static Font> {
    #[cfg(feature = "embedded-font")]
    {
        FALLBACK[face]
            .get_or_init(|| Some(parse_font(crate::fallback_faces::EMBEDDED[face]).expect("vendored fallback faces must parse")))
            .as_ref()
    }
    #[cfg(not(feature = "embedded-font"))]
    {
        FALLBACK[face].get().and_then(Option::as_ref)
    }
}

/// Supplies fallback face `face` (an index of [`fallback_wanted`]) to a
/// build without `embedded-font`: the bytes of its file. The first set
/// stays. Text drawn before showed a box for its characters; a cached
/// drawing (a `GlyphCache`, a composer) must start over to show them.
pub fn set_fallback_face(face: usize, bytes: &[u8]) -> Result<()> {
    ensure!(face < FACES.len(), "there is no fallback face {face}");
    if FALLBACK[face].get().is_none() && !cfg!(feature = "embedded-font") {
        let _ = FALLBACK[face].set(Some(parse_font(bytes)?));
    }
    Ok(())
}

/// The fallback faces text asked for that are not set, as (index, file in
/// `backend/ui/fallback/`): the web player fetches them.
pub fn fallback_wanted() -> Vec<(usize, &'static str)> {
    let wanted = FALLBACK_WANTED.load(Ordering::Relaxed);
    (0..FACES.len()).filter(|&face| wanted & (1 << face) != 0 && FALLBACK[face].get().is_none()).map(|face| (face, FACES[face])).collect()
}

/// Asks for the fallback face `character` needs, as drawing it would
/// ([`fallback_wanted`]), without drawing it: the web player asks for the
/// characters of a recording's fetched bytes before it shows them. Does
/// nothing before the font is set, since only the font knows what it lacks.
pub fn want_glyph(character: char) {
    if font_ready() && !character.is_control() {
        glyph_font(character);
    }
}

/// The font that draws `character` and whether it is a fallback face, or
/// `None` when no face has it (or the one that has it is not set yet).
fn glyph_font(character: char) -> Option<(&'static Font, bool)> {
    let primary = font();
    if primary.lookup_glyph_index(character) != 0 {
        return Some((primary, false));
    }
    let code = u32::from(character);
    let at = RANGES.partition_point(|&(_, last, _)| last < code);
    let &(_, _, face) = RANGES.get(at).filter(|&&(first, _, _)| first <= code)?;
    let face = usize::from(face);
    match fallback_face(face) {
        Some(font) => (font.lookup_glyph_index(character) != 0).then_some((font, true)),
        None => {
            FALLBACK_WANTED.fetch_or(1 << face, Ordering::Relaxed);
            None
        }
    }
}

/// The cells `character` takes in a line of text: two for a wide one
/// (emoji, CJK); none for a control character or a zero-width one the
/// font lacks (a variation selector, a joiner), which draw nothing; else
/// one.
fn columns(character: char) -> u32 {
    if character.is_control() {
        return 0;
    }
    match character.width() {
        Some(2) => 2,
        Some(0) if font().lookup_glyph_index(character) == 0 => 0,
        _ => 1,
    }
}

/// The font's ascent at `size`, whole pixels.
fn ascent(size: u32) -> i32 {
    font()
        .horizontal_line_metrics(size as f32)
        .map_or(size as i32, |metrics| metrics.ascent.ceil() as i32)
}

/// `character`'s coverage at `size` and where it goes, from the pen and
/// the baseline. A character no face has draws the font's missing-glyph
/// box. A fallback face's glyph is shrunk to fit its cells (its columns
/// of advance by the line's height) and centred across them; it keeps its
/// own height above the baseline as far as the line allows.
fn raster(character: char, size: u32) -> (Metrics, Vec<u8>) {
    let px = size as f32;
    let font = match glyph_font(character) {
        Some((font, false)) => return font.rasterize(character, px),
        None => return font().rasterize(character, px),
        Some((font, true)) => font,
    };
    let width = Canvas::text_advance(size).saturating_mul(columns(character).max(1)) as usize;
    let height = Canvas::text_height(size) as usize;
    let natural = font.metrics(character, px);
    let mut px = px;
    if natural.width > width || natural.height > height {
        px *= (width as f32 / natural.width as f32).min(height as f32 / natural.height as f32);
    }
    let (mut metrics, mut coverage) = font.rasterize(character, px);
    // Rounding may leave the scaled glyph a pixel over.
    while (metrics.width > width || metrics.height > height) && px > 1.0 {
        px -= 0.25;
        (metrics, coverage) = font.rasterize(character, px);
    }
    let ascent = ascent(size);
    // Centre the inked columns: a curve's control points can widen the
    // bitmap past its ink.
    let inked = |column: &usize| (0..metrics.height).any(|row| coverage[row * metrics.width + column] != 0);
    let first = (0..metrics.width).find(inked).unwrap_or(0);
    let last = (0..metrics.width).rev().find(inked).unwrap_or(metrics.width.saturating_sub(1));
    metrics.xmin = (width - (last + 1 - first).min(width)) as i32 / 2 - first as i32;
    metrics.ymin = metrics.ymin.min(ascent - metrics.height as i32).max(ascent - height as i32);
    (metrics, coverage)
}

/// Rasterized glyphs by character and pixel size, for drawing many cells:
/// [`Canvas::text_cached`] draws what [`Canvas::text_sized`] draws without
/// rasterizing a glyph twice. It starts over past `GLYPH_CACHE_LIMIT`.
#[derive(Default)]
pub struct GlyphCache {
    glyphs: HashMap<(char, u32), (Metrics, Vec<u8>)>,
}

const GLYPH_CACHE_LIMIT: usize = 4096;

impl std::fmt::Debug for GlyphCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("GlyphCache").field("glyphs", &self.glyphs.len()).finish()
    }
}
/// The font size a terminal sets a `width` x `height` cell's text in, and
/// the text's top inside the cell: the largest size whose line and advance
/// fit the cell.
pub fn cell_font(width: u32, height: u32) -> (u32, u32) {
    let size = (4..=height)
        .rev()
        .find(|&size| Canvas::text_height(size) <= height && Canvas::text_advance(size) <= width)
        .unwrap_or(4);
    (size, height.saturating_sub(Canvas::text_height(size)) / 2)
}

pub(crate) static SRGB_TO_LINEAR: LazyLock<[u16; 256]> = LazyLock::new(|| {
    std::array::from_fn(|value| {
        let value = value as u32;
        ((value * value * 257 + 127) / 255) as u16
    })
});
pub(crate) static LINEAR_TO_SRGB: LazyLock<[u8; 4097]> = LazyLock::new(|| {
    std::array::from_fn(|index| {
        let linear = (index as u32 * 16).min(u32::from(u16::MAX));
        integer_sqrt((linear * 255 + 128) / 257).min(255) as u8
    })
});
static BLUR_THREADS: LazyLock<usize> = LazyLock::new(|| {
    std::thread::available_parallelism()
        .map_or(1, |parallelism| parallelism.get())
        .min(MAX_BLUR_THREADS)
});

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IconFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

impl IconFrame {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self> {
        ensure!(
            rgba.len() == rgba_len(width, height)?,
            "icon RGBA length does not match its dimensions"
        );
        Ok(Self {
            width,
            height,
            rgba: rgba.into(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PanelSpec {
    pub rect: PixelRect,
    pub corners: CornerMask,
    pub radius: u32,
    pub blur_radius: u32,
    pub damping: [u8; 4],
    pub border: [u8; 4],
    /// The theme canvas the blurred backdrop is pulled towards before the tint.
    pub ground: [u8; 3],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Canvas {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Canvas {
    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn new(width: u32, height: u32) -> Result<Self> {
        ensure!(
            width != 0 && height != 0,
            "canvas dimensions must be nonzero"
        );
        let len = rgba_len(width, height)?;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(len)
            .map_err(|_| anyhow!("canvas RGBA dimensions exceed addressable memory"))?;
        rgba.resize(len, 0);
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    pub fn from_rgba(width: u32, height: u32, mut rgba: Vec<u8>) -> Result<Self> {
        ensure!(
            width != 0 && height != 0,
            "canvas dimensions must be nonzero"
        );
        ensure!(
            rgba.len() == rgba_len(width, height)?,
            "canvas RGBA length does not match its dimensions"
        );
        for pixel in rgba.chunks_exact_mut(4) {
            let alpha = pixel[3];
            // Premultiplying by full alpha is the identity.
            if alpha == u8::MAX {
                continue;
            }
            for channel in &mut pixel[..3] {
                *channel = scale(*channel, alpha);
            }
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// This canvas as straight RGBA, as [`Self::into_frame`] gives it.
    pub fn to_straight(&self) -> Vec<u8> {
        let mut rgba = vec![0; self.rgba.len()];
        self.write_straight(&mut rgba, self.width, 0, 0);
        rgba
    }

    pub fn fill(&mut self, rect: PixelRect, color: [u8; 4]) {
        let Some((left, top, right, bottom)) = clipped_bounds(rect, self.width, self.height) else {
            return;
        };
        let color = premultiply(color);
        for y in top..bottom {
            let (start, end) = (pixel_offset(self.width, left, y), pixel_offset(self.width, right, y));
            for pixel in self.rgba[start..end].chunks_exact_mut(4) {
                pixel.copy_from_slice(&color);
            }
        }
    }

    pub fn blend(&mut self, x: i32, y: i32, color: [u8; 4]) {
        let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else {
            return;
        };
        if x >= self.width || y >= self.height || color[3] == 0 {
            return;
        }
        let source = premultiply(color);
        let offset = pixel_offset(self.width, x, y);
        blend_premultiplied(&mut self.rgba[offset..offset + 4], source);
    }

    /// Opaque pixels from straight RGB(A) `pixels` (their alpha is not
    /// read), the first at `x`, `y` and the rest to its right: what
    /// [`Self::blend`] of each colour at full alpha leaves.
    pub(crate) fn put_opaque_row(&mut self, x: u32, y: u32, pixels: &[u8]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let count = (pixels.len() / 4).min((self.width - x) as usize);
        let start = pixel_offset(self.width, x, y);
        for (destination, pixel) in self.rgba[start..start + count * 4].chunks_exact_mut(4).zip(pixels.chunks_exact(4)) {
            destination.copy_from_slice(&[pixel[0], pixel[1], pixel[2], u8::MAX]);
        }
    }

    /// [`Self::blend`] of each straight RGBA pixel of `pixels`, the first
    /// at `x`, `y` and the rest to its right.
    pub fn blend_row(&mut self, x: u32, y: u32, pixels: &[u8]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let count = (pixels.len() / 4).min((self.width - x) as usize);
        let start = pixel_offset(self.width, x, y);
        for (destination, pixel) in self.rgba[start..start + count * 4].chunks_exact_mut(4).zip(pixels.chunks_exact(4)) {
            match pixel[3] {
                0 => {}
                // Premultiplying and blending an opaque pixel gives it unchanged.
                u8::MAX => destination.copy_from_slice(pixel),
                _ => blend_premultiplied(destination, premultiply([pixel[0], pixel[1], pixel[2], pixel[3]])),
            }
        }
    }

    /// Maps the colour channels of opaque pixels through a table each, the
    /// first pixel at `x`, `y` and the rest to its right; `None` leaves a
    /// pixel as it is.
    pub fn remap_row<'t>(&mut self, x: u32, y: u32, tables: impl IntoIterator<Item = Option<&'t [u8; 256]>>) {
        if x >= self.width || y >= self.height {
            return;
        }
        let (start, end) = (pixel_offset(self.width, x, y), pixel_offset(self.width, self.width, y));
        for (pixel, table) in self.rgba[start..end].chunks_exact_mut(4).zip(tables) {
            let Some(table) = table.filter(|_| pixel[3] == u8::MAX) else { continue };
            for channel in &mut pixel[..3] {
                *channel = table[usize::from(*channel)];
            }
        }
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 4]) {
        let Some((mut x0, mut y0, x1, y1)) =
            clip_line_to_canvas(self.width, self.height, x0, y0, x1, y1)
        else {
            return;
        };
        let dx = (i64::from(x1) - i64::from(x0)).unsigned_abs() as i64;
        let step_x = if x0 < x1 { 1 } else { -1 };
        let dy = -((i64::from(y1) - i64::from(y0)).unsigned_abs() as i64);
        let step_y = if y0 < y1 { 1 } else { -1 };
        let mut error = dx + dy;

        loop {
            self.blend(x0, y0, color);
            if x0 == x1 && y0 == y1 {
                break;
            }
            let doubled = error.saturating_mul(2);
            if doubled >= dy {
                error += dy;
                x0 = x0.saturating_add(step_x);
            }
            if doubled <= dx {
                error += dx;
                y0 = y0.saturating_add(step_y);
            }
        }
    }

    pub fn circle(&mut self, center_x: i32, center_y: i32, radius: i32, color: [u8; 4]) {
        if radius < 0 {
            return;
        }
        let mut x = radius;
        let mut y = 0;
        let mut error = 1 - radius;
        while x >= y {
            for (offset_x, offset_y) in [
                (x, y),
                (y, x),
                (-y, x),
                (-x, y),
                (-x, -y),
                (-y, -x),
                (y, -x),
                (x, -y),
            ] {
                self.blend(
                    center_x.saturating_add(offset_x),
                    center_y.saturating_add(offset_y),
                    color,
                );
            }
            y += 1;
            if error < 0 {
                error += 2 * y + 1;
            } else {
                x -= 1;
                error += 2 * (y - x) + 1;
            }
        }
    }

    pub fn text(&mut self, x: i32, y: i32, text: &str, color: [u8; 4]) {
        self.text_sized(x, y, text, BODY_FONT_PX, color);
    }

    pub fn text_sized(&mut self, x: i32, y: i32, text: &str, size: u32, color: [u8; 4]) {
        self.draw_text(x, y, text, size, color, None);
    }

    /// [`Self::text_sized`] with glyphs rasterized once into `cache`.
    pub fn text_cached(&mut self, x: i32, y: i32, text: &str, size: u32, color: [u8; 4], cache: &mut GlyphCache) {
        self.draw_text(x, y, text, size, color, Some(cache));
    }

    fn draw_text(&mut self, x: i32, y: i32, text: &str, size: u32, color: [u8; 4], mut cache: Option<&mut GlyphCache>) {
        if size == 0 || color[3] == 0 {
            return;
        }
        let advance = Self::text_advance(size) as i32;
        let baseline = y.saturating_add(ascent(size));
        let mut cursor_x = x;
        for character in text.chars() {
            let columns = columns(character);
            if columns == 0 {
                continue;
            }
            let rasterized;
            let (metrics, coverage) = match cache.as_deref_mut() {
                Some(cache) => {
                    if cache.glyphs.len() >= GLYPH_CACHE_LIMIT && !cache.glyphs.contains_key(&(character, size)) {
                        cache.glyphs.clear();
                    }
                    let (metrics, coverage) = cache.glyphs.entry((character, size)).or_insert_with(|| raster(character, size));
                    (*metrics, &coverage[..])
                }
                None => {
                    rasterized = raster(character, size);
                    (rasterized.0, &rasterized.1[..])
                }
            };
            let glyph_x = cursor_x.saturating_add(metrics.xmin);
            let glyph_y = baseline
                .saturating_sub(metrics.ymin)
                .saturating_sub(metrics.height as i32);
            for row in 0..metrics.height {
                for column in 0..metrics.width {
                    let alpha = coverage[row * metrics.width + column];
                    if alpha != 0 {
                        self.blend(
                            glyph_x.saturating_add(column as i32),
                            glyph_y.saturating_add(row as i32),
                            scaled_alpha(color, alpha),
                        );
                    }
                }
            }
            cursor_x = cursor_x.saturating_add(advance.saturating_mul(columns as i32));
        }
    }

    pub fn text_advance(size: u32) -> u32 {
        if size == 0 {
            return 0;
        }
        font().metrics('M', size as f32).advance_width.ceil().max(1.0) as u32
    }

    pub fn text_height(size: u32) -> u32 {
        if size == 0 {
            return 0;
        }
        font().horizontal_line_metrics(size as f32)
            .map_or(size, |metrics| metrics.new_line_size.ceil().max(1.0) as u32)
    }

    pub fn text_width(text: &str, size: u32) -> u32 {
        let columns: u32 = text.chars().map(columns).sum();
        columns.saturating_mul(Self::text_advance(size))
    }

    pub fn elide_text(text: &str, max_width: u32, size: u32) -> String {
        let max_columns = max_width.checked_div(Self::text_advance(size)).unwrap_or(0);
        let visible = text.chars().filter(|character| !character.is_control());
        if visible.clone().map(columns).sum::<u32>() <= max_columns {
            return visible.collect();
        }
        if max_columns == 0 {
            return String::new();
        }
        let mut used = 0;
        visible
            .take_while(|&character| {
                used += columns(character);
                used < max_columns
            })
            .chain(std::iter::once('…'))
            .collect()
    }

    pub fn icon(&mut self, icon: &IconFrame, rect: PixelRect) {
        if icon.width == 0 || icon.height == 0 || rect.width == 0 || rect.height == 0 {
            return;
        }
        let Some(source_at_full_height) = u64::from(icon.width).checked_mul(u64::from(rect.height))
        else {
            return;
        };
        let Some(destination_at_full_width) =
            u64::from(rect.width).checked_mul(u64::from(icon.height))
        else {
            return;
        };
        let (fit_width, fit_height) = if source_at_full_height <= destination_at_full_width {
            let Ok(width) = u32::try_from((source_at_full_height / u64::from(icon.height)).max(1))
            else {
                return;
            };
            (width, rect.height)
        } else {
            let Ok(height) =
                u32::try_from((destination_at_full_width / u64::from(icon.width)).max(1))
            else {
                return;
            };
            (rect.width, height)
        };
        let Some(horizontal_padding) = rect.width.checked_sub(fit_width) else {
            return;
        };
        let Some(vertical_padding) = rect.height.checked_sub(fit_height) else {
            return;
        };
        let Some(x) = rect.x.checked_add(horizontal_padding / 2) else {
            return;
        };
        let Some(y) = rect.y.checked_add(vertical_padding / 2) else {
            return;
        };
        let fitted = PixelRect::new(x, y, fit_width, fit_height);
        let Some((left, top, right, bottom)) = clipped_bounds(fitted, self.width, self.height)
        else {
            return;
        };
        if (fit_width, fit_height) == (icon.width, icon.height) {
            // Drawn at its own size: each row of the icon blends in as it is.
            for y in top..bottom {
                let start = pixel_offset(icon.width, left - fitted.x, y - fitted.y);
                let end = pixel_offset(icon.width, right - fitted.x, y - fitted.y);
                self.blend_row(left, y, &icon.rgba[start..end]);
            }
            return;
        }
        for y in top..bottom {
            let source_y =
                u64::from(y - fitted.y) * u64::from(icon.height) / u64::from(fitted.height);
            for x in left..right {
                let source_x =
                    u64::from(x - fitted.x) * u64::from(icon.width) / u64::from(fitted.width);
                let source = pixel_offset(icon.width, source_x as u32, source_y as u32);
                self.blend(
                    x as i32,
                    y as i32,
                    icon.rgba[source..source + 4].try_into().unwrap(),
                );
            }
        }
    }

    pub fn rounded_panel(
        &mut self,
        rect: PixelRect,
        radius: u32,
        corners: CornerMask,
        fill: [u8; 4],
        border: [u8; 4],
    ) {
        if fill[3] != 0 {
            self.blend_rect(rect, fill);
        }
        let Some((left, top, right, bottom)) = clipped_bounds(rect, self.width, self.height) else {
            return;
        };
        if corners.is_boxy() {
            // A Boxy panel (the side chat): square, its 1 px line on its
            // drawn edges only; a corner pixel shared by two lines is blended
            // once.
            let edges = corners.edges;
            let (rect_right, rect_bottom) = (rect.x.saturating_add(rect.width), rect.y.saturating_add(rect.height));
            let left_line = (edges.has(Edges::LEFT) && (left..right).contains(&rect.x)).then_some(rect.x);
            let right_line = rect_right.checked_sub(1).filter(|&x| edges.has(Edges::RIGHT) && (left..right).contains(&x) && Some(x) != left_line);
            for y in top..bottom {
                if (edges.has(Edges::TOP) && y == rect.y) || (edges.has(Edges::BOTTOM) && y + 1 == rect_bottom) {
                    for x in left..right {
                        self.blend(x as i32, y as i32, border);
                    }
                } else {
                    for x in left_line.into_iter().chain(right_line) {
                        self.blend(x as i32, y as i32, border);
                    }
                }
            }
            return;
        }
        let outer = SourceRect {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        };
        let inner = SourceRect {
            x: rect.x.saturating_add(1),
            y: rect.y.saturating_add(1),
            width: rect.width.saturating_sub(2),
            height: rect.height.saturating_sub(2),
        };
        let rim = |canvas: &mut Self, x: u32, y: u32| {
            let outer_coverage = rounded_coverage(outer, radius, corners, x, y);
            let inner_coverage = rounded_coverage(inner, radius.saturating_sub(1), corners, x, y);
            let border_coverage = 255_u8.saturating_sub(inner_coverage);
            if border_coverage != 0 {
                canvas.blend(x as i32, y as i32, scaled_alpha(border, border_coverage));
            }
            if outer_coverage != 255 {
                let offset = pixel_offset(canvas.width, x, y);
                for channel in &mut canvas.rgba[offset..offset + 4] {
                    *channel = scale(*channel, outer_coverage);
                }
            }
        };
        // Inside the one-pixel rim and away from the corner squares both
        // coverages are full, so those pixels keep their colour; only the rim
        // and the corners are tested. The squares reach one pixel past the
        // radius (clamped as `rounded_coverage` clamps it), which also holds
        // the inner rectangle's smaller corners.
        let reach = radius.min(rect.width / 2).min(rect.height / 2).saturating_add(1);
        let (rect_right, rect_bottom) = (rect.x.saturating_add(rect.width), rect.y.saturating_add(rect.height));
        let (corner_left, corner_right) = (rect.x.saturating_add(reach).min(right), rect_right.saturating_sub(reach).max(left));
        let (band_top, band_bottom) = (rect.y.saturating_add(reach), rect_bottom.saturating_sub(reach));
        for y in top..bottom {
            if y == rect.y || y + 1 == rect_bottom {
                for x in left..right {
                    rim(self, x, y);
                }
            } else if y < band_top || y >= band_bottom {
                for x in (left..corner_left).chain(corner_right.max(corner_left)..right) {
                    rim(self, x, y);
                }
            } else {
                let last = rect_right.saturating_sub(1);
                for x in std::iter::once(rect.x).chain((last != rect.x).then_some(last)) {
                    if (left..right).contains(&x) {
                        rim(self, x, y);
                    }
                }
            }
        }
    }

    pub fn box_blur(mut self, radius: u32) -> Result<Self> {
        if radius == 0 {
            return Ok(self);
        }

        let width = self.width as usize;
        let height = self.height as usize;
        let radius = radius as usize;
        let divisor = (radius as u64).saturating_mul(2).saturating_add(1);
        let mut temporary = Vec::new();
        temporary
            .try_reserve_exact(self.rgba.len())
            .map_err(|_| anyhow!("blur workspace dimensions exceed addressable memory"))?;
        temporary.resize(self.rgba.len(), 0);

        for y in 0..height {
            let mut sums = [0_u64; 4];
            for x in 0..width {
                let count = initial_sample_count(x, width, radius);
                if count == 0 {
                    continue;
                }
                let offset = (y * width + x) * 4;
                for (channel, sum) in sums.iter_mut().enumerate() {
                    *sum += u64::from(self.rgba[offset + channel]) * count;
                }
            }
            for x in 0..width {
                let offset = (y * width + x) * 4;
                for channel in 0..4 {
                    temporary[offset + channel] = ((sums[channel] + divisor / 2) / divisor) as u8;
                }
                if x + 1 == width {
                    break;
                }
                let outgoing = x.saturating_sub(radius);
                let incoming = x.saturating_add(radius).saturating_add(1).min(width - 1);
                let outgoing = (y * width + outgoing) * 4;
                let incoming = (y * width + incoming) * 4;
                for (channel, sum) in sums.iter_mut().enumerate() {
                    *sum -= u64::from(self.rgba[outgoing + channel]);
                    *sum += u64::from(self.rgba[incoming + channel]);
                }
            }
        }

        for x in 0..width {
            let mut sums = [0_u64; 4];
            for y in 0..height {
                let count = initial_sample_count(y, height, radius);
                if count == 0 {
                    continue;
                }
                let offset = (y * width + x) * 4;
                for channel in 0..4 {
                    sums[channel] += u64::from(temporary[offset + channel]) * count;
                }
            }
            for y in 0..height {
                let offset = (y * width + x) * 4;
                for (channel, sum) in sums.iter().enumerate() {
                    self.rgba[offset + channel] = ((*sum + divisor / 2) / divisor) as u8;
                }
                if y + 1 == height {
                    break;
                }
                let outgoing = y.saturating_sub(radius);
                let incoming = y.saturating_add(radius).saturating_add(1).min(height - 1);
                let outgoing = (outgoing * width + x) * 4;
                let incoming = (incoming * width + x) * 4;
                for channel in 0..4 {
                    sums[channel] -= u64::from(temporary[outgoing + channel]);
                    sums[channel] += u64::from(temporary[incoming + channel]);
                }
            }
        }

        Ok(self)
    }

    fn linear_blur(self, radius: u32, passes: usize) -> Result<Self> {
        self.linear_blur_with(radius, passes, linear_box_blur)
    }

    fn linear_blur_with(
        mut self,
        radius: u32,
        passes: usize,
        mut blur: impl FnMut(&mut [u32], &mut [u32], usize, usize, usize),
    ) -> Result<Self> {
        if radius == 0 || passes == 0 {
            return Ok(self);
        }
        let mut linear = Vec::new();
        linear
            .try_reserve_exact(self.rgba.len())
            .map_err(|_| anyhow!("linear blur workspace dimensions exceed addressable memory"))?;
        linear.resize(self.rgba.len(), 0_u32);
        for (index, pixel) in self.rgba.chunks_exact(4).enumerate() {
            let offset = index * 4;
            let alpha = pixel[3];
            linear[offset + 3] = u32::from(alpha) * 257;
            if alpha == 0 {
                continue;
            }
            for channel in 0..3 {
                let value = unpremultiply(pixel[channel], alpha);
                linear[offset + channel] =
                    (u32::from(SRGB_TO_LINEAR[usize::from(value)]) * u32::from(alpha) + 127) / 255;
            }
        }
        let mut temporary = Vec::new();
        temporary
            .try_reserve_exact(linear.len())
            .map_err(|_| anyhow!("linear blur workspace dimensions exceed addressable memory"))?;
        temporary.resize(linear.len(), 0_u32);
        for _ in 0..passes {
            blur(
                &mut linear,
                &mut temporary,
                self.width as usize,
                self.height as usize,
                radius as usize,
            );
        }
        for (index, pixel) in self.rgba.chunks_exact_mut(4).enumerate() {
            let offset = index * 4;
            let alpha_linear = linear[offset + 3].min(u32::from(u16::MAX));
            let alpha = ((alpha_linear + 128) / 257).min(255) as u8;
            pixel[3] = alpha;
            if alpha_linear == 0 {
                pixel[..3].fill(0);
                continue;
            }
            for channel in 0..3 {
                let value = ((u64::from(linear[offset + channel]) * u64::from(u16::MAX)
                    + u64::from(alpha_linear) / 2)
                    / u64::from(alpha_linear))
                .min(u64::from(u16::MAX)) as u32;
                let lookup = value.saturating_add(15).div_euclid(16).min(4096) as usize;
                pixel[channel] = scale(LINEAR_TO_SRGB[lookup], alpha);
            }
        }
        Ok(self)
    }

    /// Quiets the blurred backdrop before the tint so panel text reads over
    /// any page. It halves the saturation, then keeps 60% of each channel's
    /// distance from `ground`, the theme canvas. On a dark theme that darkens
    /// bright pages: white settles at 153 over a black canvas, and the tint
    /// keeps that within 25 levels of the panel base. On a light theme the
    /// same pull lifts dark pages towards the light canvas, so a light panel
    /// never goes dark over a dark page.
    fn settle_glass(&mut self, ground: [u8; 3]) {
        for pixel in self.rgba.chunks_exact_mut(4) {
            let alpha = pixel[3];
            if alpha == 0 {
                continue;
            }
            let straight = |value: u8| {
                i32::from(if alpha == u8::MAX {
                    value
                } else {
                    unpremultiply(value, alpha)
                })
            };
            let rgb = [straight(pixel[0]), straight(pixel[1]), straight(pixel[2])];
            let luminance = (54 * rgb[0] + 183 * rgb[1] + 19 * rgb[2]) / 256;
            for ((channel, value), ground) in pixel[..3].iter_mut().zip(rgb).zip(ground) {
                let muted = luminance + (value - luminance) * GLASS_SATURATION_PERCENT / 100;
                let ground = i32::from(ground);
                let settled = (ground + (muted - ground) * GLASS_CONTRAST_PERCENT / 100)
                    .clamp(0, 255) as u8;
                *channel = if alpha == u8::MAX {
                    settled
                } else {
                    scale(settled, alpha)
                };
            }
        }
    }

    pub fn into_frame(mut self) -> PixelFrame {
        for pixel in self.rgba.chunks_exact_mut(4) {
            let alpha = pixel[3];
            // Unpremultiplying by full alpha is the identity.
            if alpha == u8::MAX {
                continue;
            }
            for channel in &mut pixel[..3] {
                *channel = unpremultiply(*channel, alpha);
            }
        }
        PixelFrame::new(self.width, self.height, self.rgba.into())
            .expect("validated canvas keeps nonzero dimensions and exactly four bytes per pixel")
    }

    /// This canvas as straight RGBA, as [`Self::into_frame`] gives it, into
    /// `target` (rows of `target_width` px) with its top-left pixel at `x`, `y`.
    pub fn write_straight(&self, target: &mut [u8], target_width: u32, x: u32, y: u32) {
        let stride = self.width as usize * 4;
        for (row, source) in self.rgba.chunks_exact(stride).enumerate() {
            let at = ((y as usize + row) * target_width as usize + x as usize) * 4;
            let destination = &mut target[at..at + stride];
            destination.copy_from_slice(source);
            for pixel in destination.chunks_exact_mut(4) {
                let alpha = pixel[3];
                if alpha != u8::MAX {
                    for channel in &mut pixel[..3] {
                        *channel = unpremultiply(*channel, alpha);
                    }
                }
            }
        }
    }

    pub fn blend_rect(&mut self, rect: PixelRect, color: [u8; 4]) {
        let Some((left, top, right, bottom)) = clipped_bounds(rect, self.width, self.height) else {
            return;
        };
        for y in top..bottom {
            for x in left..right {
                self.blend(x as i32, y as i32, color);
            }
        }
    }
}

/// How far a glass blur of `radius` reaches: every pass spreads a pixel
/// `radius` further.
pub fn glass_blur_reach(radius: u32) -> u32 {
    radius.saturating_mul(GLASS_BLUR_PASSES)
}

/// The backdrop under `rect` blurred like glass: `radius`,
/// [`GLASS_BLUR_PASSES`] passes, in linear light. The blur reads the
/// backdrop around the rect too, up to its reach, so a bright row just
/// outside or along an edge shades the edge rows as it would interior rows.
/// Only at the backdrop's own edges does the blur repeat edge pixels.
fn blurred_region(backdrop: &PixelFrame, rect: PixelRect, radius: u32) -> Result<Canvas> {
    let reach = glass_blur_reach(radius);
    let rect_right = rect.x.saturating_add(rect.width);
    let rect_bottom = rect.y.saturating_add(rect.height);
    let left = rect.x.saturating_sub(reach);
    let top = rect.y.saturating_sub(reach);
    let right = rect_right
        .saturating_add(reach)
        .min(backdrop.width())
        .max(rect_right);
    let bottom = rect_bottom
        .saturating_add(reach)
        .min(backdrop.height())
        .max(rect_bottom);
    let mut region = Canvas::new(right - left, bottom - top)?;
    let copied_right = right.min(backdrop.width());
    if left < copied_right {
        let columns = (copied_right - left) as usize * 4;
        for y in top..bottom.min(backdrop.height()) {
            let source = pixel_offset(backdrop.width(), left, y);
            let destination = pixel_offset(region.width, 0, y - top);
            for (pixel, color) in region.rgba[destination..destination + columns]
                .chunks_exact_mut(4)
                .zip(backdrop.rgba()[source..source + columns].chunks_exact(4))
            {
                pixel.copy_from_slice(&premultiply(color.try_into().unwrap()));
            }
        }
    }

    let region = region.linear_blur(radius, GLASS_BLUR_PASSES as usize)?;
    if (left, top, right, bottom) == (rect.x, rect.y, rect_right, rect_bottom) {
        return Ok(region);
    }
    let mut canvas = Canvas::new(rect.width, rect.height)?;
    let columns = rect.width as usize * 4;
    for y in 0..rect.height {
        let source = pixel_offset(region.width, rect.x - left, rect.y - top + y);
        let destination = pixel_offset(canvas.width, 0, y);
        canvas.rgba[destination..destination + columns].copy_from_slice(&region.rgba[source..source + columns]);
    }
    Ok(canvas)
}

/// The panel's glass base: the backdrop under `spec.rect` blurred
/// ([`blurred_region`]), settled and tinted.
pub fn prepare_blurred_panel(backdrop: &PixelFrame, spec: &PanelSpec) -> Result<Canvas> {
    let mut canvas = blurred_region(backdrop, spec.rect, spec.blur_radius)?;
    canvas.settle_glass(spec.ground);
    let panel = PixelRect::new(0, 0, canvas.width, canvas.height);
    canvas.blend_rect(panel, spec.damping);
    Ok(canvas)
}

/// [`blurred_region`] for a wide blur, done at a lower resolution: the
/// region averaged down by about an eighth of `radius`, blurred there and
/// read back bilinearly. A blur that wide leaves no detail the coarse grid
/// loses, and it costs a fraction of the full one (a frosted bar at 4K went
/// from 77 ms to a few).
fn coarse_blurred_region(backdrop: &PixelFrame, rect: PixelRect, radius: u32) -> Result<Canvas> {
    let factor = (radius / 8).max(1);
    if factor == 1 {
        return blurred_region(backdrop, rect, radius);
    }
    let reach = glass_blur_reach(radius);
    let left = rect.x.saturating_sub(reach);
    let top = rect.y.saturating_sub(reach);
    let right = rect.x.saturating_add(rect.width).saturating_add(reach).min(backdrop.width()).max(left + 1);
    let bottom = rect.y.saturating_add(rect.height).saturating_add(reach).min(backdrop.height()).max(top + 1);
    let (small_width, small_height) = ((right - left).div_ceil(factor), (bottom - top).div_ceil(factor));
    let mut small = Canvas::new(small_width, small_height)?;
    let source = backdrop.rgba();
    for sy in 0..small_height {
        for sx in 0..small_width {
            let mut sum = [0_u32; 4];
            let mut count = 0;
            for y in (top + sy * factor)..(top + (sy + 1) * factor).min(bottom) {
                let start = pixel_offset(backdrop.width(), left + sx * factor, y);
                let end = pixel_offset(backdrop.width(), (left + (sx + 1) * factor).min(right), y);
                for pixel in source[start..end].chunks_exact(4) {
                    let pixel = premultiply(pixel.try_into().unwrap());
                    for channel in 0..4 {
                        sum[channel] += u32::from(pixel[channel]);
                    }
                    count += 1;
                }
            }
            let at = pixel_offset(small_width, sx, sy);
            for channel in 0..4 {
                small.rgba[at + channel] = ((sum[channel] + count / 2) / count.max(1)) as u8;
            }
        }
    }
    let small = small.linear_blur((radius / factor).max(1), GLASS_BLUR_PASSES as usize)?;
    let mut canvas = Canvas::new(rect.width, rect.height)?;
    let sample = |position: f32, limit: u32| {
        let position = position.clamp(0.0, (limit - 1) as f32);
        let low = position.floor() as u32;
        (low, (low + 1).min(limit - 1), position - low as f32)
    };
    for y in 0..rect.height {
        let (y0, y1, fy) = sample(((rect.y - top + y) as f32 + 0.5) / factor as f32 - 0.5, small_height);
        for x in 0..rect.width {
            let (x0, x1, fx) = sample(((rect.x - left + x) as f32 + 0.5) / factor as f32 - 0.5, small_width);
            let at = pixel_offset(canvas.width, x, y);
            for channel in 0..4 {
                let value = |sx: u32, sy: u32| f32::from(small.rgba[pixel_offset(small_width, sx, sy) + channel]);
                let upper = value(x0, y0) + (value(x1, y0) - value(x0, y0)) * fx;
                let lower = value(x0, y1) + (value(x1, y1) - value(x0, y1)) * fx;
                canvas.rgba[at + channel] = (upper + (lower - upper) * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Ok(canvas)
}

/// The backdrop under `rect` blurred ([`coarse_blurred_region`]) with its
/// saturation scaled by `saturation_percent` as CSS `saturate()` does (180
/// is `saturate(1.8)`), and not settled: frosted glass that keeps the
/// picture's colour where [`prepare_blurred_panel`] halves it.
pub fn frosted_region(backdrop: &PixelFrame, rect: PixelRect, radius: u32, saturation_percent: i32) -> Result<Canvas> {
    let mut canvas = coarse_blurred_region(backdrop, rect, radius)?;
    let s = saturation_percent as f32 / 100.0;
    let matrix = [
        [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s],
        [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s],
        [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s],
    ];
    for pixel in canvas.rgba.chunks_exact_mut(4) {
        let alpha = pixel[3];
        if alpha == 0 {
            continue;
        }
        let rgb = [0, 1, 2].map(|channel| f32::from(unpremultiply(pixel[channel], alpha)));
        for (channel, row) in matrix.iter().enumerate() {
            let value = (row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2]).round().clamp(0.0, 255.0) as u8;
            pixel[channel] = scale(value, alpha);
        }
    }
    Ok(canvas)
}

fn finish_panel(mut canvas: Canvas, spec: &PanelSpec, content: impl FnOnce(&mut Canvas)) -> Canvas {
    content(&mut canvas);
    // The top sheen; a Boxy panel without its top line (the side chat, flush
    // with the screen's top) has none.
    let sheen = !spec.corners.is_boxy() || spec.corners.edges.has(Edges::TOP);
    if sheen && canvas.width > spec.radius.saturating_mul(2).saturating_add(2) {
        canvas.line(
            spec.radius.saturating_add(1) as i32,
            1,
            canvas.width.saturating_sub(spec.radius).saturating_sub(2) as i32,
            1,
            [spec.border[0], spec.border[1], spec.border[2], 28],
        );
    }
    let panel = PixelRect::new(0, 0, canvas.width, canvas.height);
    canvas.rounded_panel(panel, spec.radius, spec.corners, [0; 4], spec.border);
    canvas
}

/// Finishes a prepared glass panel and composites it over the backdrop
/// pixels under `spec.rect`.
///
/// Pixel for pixel this equals converting the finished panel to a frame and
/// drawing it at `spec.rect` over a canvas made from `backdrop`, cropped to
/// the panel, in one pass and without the intermediate frames. The backdrop
/// keeps the rounded corners opaque.
pub fn finalize_blurred_panel(
    canvas: Canvas,
    spec: &PanelSpec,
    backdrop: &PixelFrame,
    content: impl FnOnce(&mut Canvas),
) -> Result<PixelFrame> {
    let rect = spec.rect;
    ensure!(
        (canvas.width, canvas.height) == (rect.width, rect.height)
            && rect
                .x
                .checked_add(rect.width)
                .is_some_and(|right| right <= backdrop.width())
            && rect
                .y
                .checked_add(rect.height)
                .is_some_and(|bottom| bottom <= backdrop.height()),
        "prepared panel does not lie inside its backdrop"
    );
    let mut canvas = finish_panel(canvas, spec, content);
    let columns = rect.width as usize * 4;
    let under_rows = (0..rect.height).flat_map(|y| {
        let start = pixel_offset(backdrop.width(), rect.x, rect.y + y);
        backdrop.rgba()[start..start + columns].chunks_exact(4)
    });
    for (pixel, under) in canvas.rgba.chunks_exact_mut(4).zip(under_rows) {
        let alpha = pixel[3];
        // An opaque panel pixel replaces the backdrop exactly: premultiplying
        // and unpremultiplying by full alpha are identities.
        if alpha == u8::MAX {
            continue;
        }
        let mut composed = premultiply(under.try_into().unwrap());
        if alpha != 0 {
            let color = [
                unpremultiply(pixel[0], alpha),
                unpremultiply(pixel[1], alpha),
                unpremultiply(pixel[2], alpha),
                alpha,
            ];
            blend_premultiplied(&mut composed, premultiply(color));
        }
        for channel in 0..3 {
            pixel[channel] = unpremultiply(composed[channel], composed[3]);
        }
        pixel[3] = composed[3];
    }
    Ok(PixelFrame::new(canvas.width, canvas.height, canvas.rgba.into())
        .expect("validated canvas keeps nonzero dimensions and exactly four bytes per pixel"))
}

pub fn blurred_panel(
    backdrop: &PixelFrame,
    spec: &PanelSpec,
    content: impl FnOnce(&mut Canvas),
) -> Result<PixelFrame> {
    Ok(finish_panel(prepare_blurred_panel(backdrop, spec)?, spec, content).into_frame())
}

pub fn draw_icon(canvas: &mut Canvas, icon: &IconFrame, rect: PixelRect) {
    canvas.icon(icon, rect);
}

/// `title` with repeated ` · ` parts dropped, keeping each part's first
/// occurrence, without the characters no face draws (a tag never shows
/// the missing-glyph box: the native client sets no fallback faces, and
/// Claude Code starts its title with "✳ "), and cut to
/// `TITLE_MAX_COLUMNS` characters ending in `…`.
pub fn tag_title(title: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in title.split(TITLE_SEPARATOR) {
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    let joined = parts.join(TITLE_SEPARATOR);
    let drawn: String = joined.chars().filter(|character| !character.is_control() && (!font_ready() || columns(*character) == 0 || glyph_font(*character).is_some())).collect();
    let mut glyphs = drawn.trim_start().chars();
    let visible: String = glyphs.by_ref().take(TITLE_MAX_COLUMNS).collect();
    if glyphs.next().is_none() {
        return visible;
    }
    let kept: String = visible.chars().take(TITLE_MAX_COLUMNS - 1).collect();
    format!("{}…", kept.trim_end())
}

/// A mark drawn in a title tag before the title.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum TagIcon {
    #[default]
    None,
    /// A phone controls the window.
    Phone,
}

/// A title tag laid out on a canvas: its box, the elided title, the font
/// size it is drawn at and the room its icon takes before the title.
struct TitleTag {
    rect: PixelRect,
    title: String,
    size: u32,
    icon: Option<PixelRect>,
}

/// The phone glyph's box at text size `size`, its top-left at `x`, `y`.
fn phone_icon_rect(x: u32, y: u32, size: u32) -> PixelRect {
    let height = Canvas::text_height(size).max(7);
    PixelRect::new(x, y, phone_width(height), height)
}

/// A phone's width at `height` px: a modern phone's front, about 5:9.
pub fn phone_width(height: u32) -> u32 {
    ((height * 5 + 4) / 9).max(5)
}

/// The `border_y` to give `draw_title_tag_icon` so a tag hangs inside a
/// Boxy tile instead of straddling its top line: its top a stroke below
/// `line`, the line itself, so the line stays whole and a tile at the
/// screen's top shows its whole tag.
pub fn hanging_tag_line(line: u32, cell_width: u32, cell_height: u32) -> u32 {
    let cell_width = if cell_width == 0 { FALLBACK_CELL_WIDTH } else { cell_width };
    let cell_height = if cell_height == 0 { FALLBACK_CELL_HEIGHT } else { cell_height };
    let mut size = TITLE_FONT_PX.min(cell_height.saturating_sub(TITLE_PADDING_Y * 2));
    while size > 1 && Canvas::text_advance(size) >= cell_width {
        size -= 1;
    }
    // As `title_tag` sizes it.
    let height = Canvas::text_height(size).saturating_add(TITLE_PADDING_Y * 2);
    let height = height.saturating_add(height % 2).min(cell_height & !1);
    line.saturating_add(1).saturating_add(height / 2)
}

/// Lays out the tag `draw_title_tag_icon` draws for `title` on a canvas
/// `canvas_width` px wide, or `None` when no tag fits.
fn title_tag(title: &str, icon: TagIcon, canvas_width: u32, border_y: u32, cell_width: u32, cell_height: u32) -> Option<TitleTag> {
    let cell_width = if cell_width == 0 {
        FALLBACK_CELL_WIDTH
    } else {
        cell_width
    };
    let cell_height = if cell_height == 0 {
        FALLBACK_CELL_HEIGHT
    } else {
        cell_height
    };
    if cell_width <= 1 || canvas_width <= TITLE_PADDING_X * 2 {
        return None;
    }
    let mut size = TITLE_FONT_PX.min(cell_height.saturating_sub(TITLE_PADDING_Y * 2));
    while size > 1 && Canvas::text_advance(size) >= cell_width {
        size -= 1;
    }
    if size == 0 || Canvas::text_advance(size) >= cell_width {
        return None;
    }
    let inset = TITLE_LEFT.max(cell_width);
    // The icon and half a glyph's gap after it come before the title.
    let icon_room = match icon {
        TagIcon::None => 0,
        TagIcon::Phone => phone_icon_rect(0, 0, size).width + Canvas::text_advance(size) / 2,
    };
    let title = Canvas::elide_text(
        &tag_title(title),
        canvas_width
            .saturating_sub(inset)
            .saturating_sub(TITLE_PADDING_X * 2)
            .saturating_sub(icon_room),
        size,
    );
    if title.is_empty() {
        return None;
    }
    let text_width = Canvas::text_width(&title, size).saturating_add(icon_room);
    let width = text_width
        .saturating_add(TITLE_PADDING_X * 2)
        .min(canvas_width.saturating_sub(inset));
    let height = Canvas::text_height(size).saturating_add(TITLE_PADDING_Y * 2);
    let height = height.saturating_add(height % 2).min(cell_height & !1);
    if height == 0 {
        return None;
    }
    let left = inset.min(canvas_width.saturating_sub(width));
    let top = border_y.saturating_sub(height / 2);
    let icon = (icon_room != 0).then(|| {
        let glyph = phone_icon_rect(0, 0, size);
        let glyph_top = top + height.saturating_sub(glyph.height) / 2;
        phone_icon_rect(left + TITLE_PADDING_X, glyph_top, size)
    });
    Some(TitleTag {
        rect: PixelRect::new(left, top, width, height),
        title,
        size,
        icon,
    })
}

/// The opaque box `draw_title_tag` fills on a canvas `canvas_width` px wide,
/// or `None` when it draws no tag. Descenders may ink a few rows below it.
pub fn title_tag_rect(
    title: &str,
    canvas_width: u32,
    border_y: u32,
    cell_width: u32,
    cell_height: u32,
) -> Option<PixelRect> {
    title_tag_icon_rect(title, TagIcon::None, canvas_width, border_y, cell_width, cell_height)
}

/// [`title_tag_rect`] for a tag with `icon` before its title.
pub fn title_tag_icon_rect(
    title: &str,
    icon: TagIcon,
    canvas_width: u32,
    border_y: u32,
    cell_width: u32,
    cell_height: u32,
) -> Option<PixelRect> {
    title_tag(title, icon, canvas_width, border_y, cell_width, cell_height).map(|tag| tag.rect)
}

pub fn draw_title_tag(
    canvas: &mut Canvas,
    title: &str,
    accent: [u8; 3],
    text_color: [u8; 3],
    border_y: u32,
    cell_width: u32,
    cell_height: u32,
) -> u32 {
    draw_title_tag_icon(canvas, title, TagIcon::None, accent, text_color, border_y, cell_width, cell_height)
}

/// [`draw_title_tag`] with `icon` drawn before the title, in the text colour.
/// The text keeps the colour asked for when it reads on the accent (4.5:1),
/// else it is mixed toward black or white until it does
/// ([`crate::palette::text_on`]): Konsole's canvas grey on its dark blue
/// turns light.
#[allow(clippy::too_many_arguments)]
pub fn draw_title_tag_icon(
    canvas: &mut Canvas,
    title: &str,
    icon: TagIcon,
    accent: [u8; 3],
    text_color: [u8; 3],
    border_y: u32,
    cell_width: u32,
    cell_height: u32,
) -> u32 {
    let Some(TitleTag { rect, title, size, icon }) = title_tag(title, icon, canvas.width, border_y, cell_width, cell_height)
    else {
        return 0;
    };
    let PixelRect {
        x: left,
        y: top,
        width,
        height,
    } = rect;
    canvas.fill(
        PixelRect::new(left, top, width, height),
        [accent[0], accent[1], accent[2], 255],
    );
    let [r, g, b] = crate::palette::text_on(accent, text_color);
    let ink = [r, g, b, 255];
    let text_left = match icon {
        Some(glyph) => {
            draw_phone(canvas, glyph, ink);
            glyph.x + glyph.width + Canvas::text_advance(size) / 2
        }
        None => left.saturating_add(TITLE_PADDING_X),
    };
    canvas.text_sized(text_left as i32, top.saturating_add(TITLE_PADDING_Y) as i32, &title, size, ink);
    // Glyph descenders can extend below the opaque tag at small cell heights.
    let baseline = (top.saturating_add(TITLE_PADDING_Y) as i32).saturating_add(ascent(size));
    title
        .chars()
        .map(|character| {
            let metrics = match glyph_font(character) {
                Some((_, true)) => raster(character, size).0,
                _ => font().metrics(character, size as f32),
            };
            baseline.saturating_sub(metrics.ymin).max(0) as u32
        })
        .fold(top.saturating_add(height), u32::max)
        .min(canvas.height)
}

/// One chip of a tag row ([`draw_tag_chips`]): its text on its own fill,
/// the text in `ink` where that reads on the fill (else mixed toward black
/// or white, [`crate::palette::text_on`]).
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct TagChip {
    pub text: String,
    pub fill: [u8; 3],
    pub ink: [u8; 3],
}

/// Where [`draw_tag_chips`] puts `chips` on a canvas `canvas_width` px
/// wide: each one's box, in order, the title tag's size and place (the
/// first where the tag starts, the next half a glyph after it). A chip
/// that would not fit is cut to an ellipsis; the ones after it, and any
/// that cannot show a glyph, are left out.
pub fn tag_chips_layout(chips: &[TagChip], canvas_width: u32, border_y: u32, cell_width: u32, cell_height: u32) -> Vec<(PixelRect, String)> {
    let mut placed = Vec::new();
    let Some(first) = chips.first() else { return placed };
    let Some(tag) = title_tag(&first.text, TagIcon::None, canvas_width, border_y, cell_width, cell_height) else { return placed };
    let (size, top, height) = (tag.size, tag.rect.y, tag.rect.height);
    let gap = Canvas::text_advance(size) / 2;
    let end = canvas_width.saturating_sub(TITLE_LEFT.max(if cell_width == 0 { FALLBACK_CELL_WIDTH } else { cell_width }));
    let mut left = tag.rect.x;
    for chip in chips {
        let room = end.saturating_sub(left).saturating_sub(TITLE_PADDING_X * 2);
        let text = Canvas::elide_text(&tag_title(&chip.text), room, size);
        if text.is_empty() {
            break;
        }
        let width = Canvas::text_width(&text, size).saturating_add(TITLE_PADDING_X * 2);
        let cut = text != tag_title(&chip.text);
        placed.push((PixelRect::new(left, top, width, height), text));
        left = left.saturating_add(width).saturating_add(gap);
        if cut {
            break;
        }
    }
    placed
}

/// A tile's tag as a row of chips (a window's source, then its tabs)
/// straddling the line `border_y` as [`draw_title_tag`] does, in its
/// type. Returns each chip's box ([`tag_chips_layout`]).
pub fn draw_tag_chips(canvas: &mut Canvas, chips: &[TagChip], border_y: u32, cell_width: u32, cell_height: u32) -> Vec<PixelRect> {
    let Some(tag) = chips.first().and_then(|first| title_tag(&first.text, TagIcon::None, canvas.width, border_y, cell_width, cell_height)) else { return Vec::new() };
    let layout = tag_chips_layout(chips, canvas.width, border_y, cell_width, cell_height);
    for (chip, (rect, text)) in chips.iter().zip(&layout) {
        canvas.fill(*rect, [chip.fill[0], chip.fill[1], chip.fill[2], 255]);
        let [r, g, b] = crate::palette::text_on(chip.fill, chip.ink);
        canvas.text_sized(rect.x.saturating_add(TITLE_PADDING_X) as i32, rect.y.saturating_add(TITLE_PADDING_Y) as i32, text, tag.size, [r, g, b, 255]);
    }
    layout.into_iter().map(|(rect, _)| rect).collect()
}

/// A phone seen from the front in `rect`, in `color` over what is there: a
/// rounded body whose screen is cut out, thin side bezels, thicker top and
/// bottom ones, and from about 26 px tall a speaker slot and a home dot cut
/// into them. Straight edges sit on whole pixels; only the corners and the
/// dot are antialiased, so it stays crisp at a cell's pixel size.
pub fn draw_phone(canvas: &mut Canvas, rect: PixelRect, color: [u8; 4]) {
    let PixelRect { x, y, width, height } = rect;
    if width < 5 || height < 7 {
        canvas.fill(rect, color);
        return;
    }
    let (w, h) = (width as f32, height as f32);
    let radius = (w * 0.24).max(1.2);
    let side = (w / 8.0).round().max(1.0);
    let top = (h * 0.13).round().max(2.0);
    let bottom = (h * 0.2).round().max(2.0);
    let screen = [side, top, w - side, h - bottom];
    let screen_radius = (radius - side).max(0.0) * 0.7;
    let speaker = (top >= 3.0).then(|| {
        let length = (w * 0.3).round().max(2.0);
        let left = ((w - length) / 2.0).round();
        let row = ((top - 1.0) / 2.0).floor();
        [left, row, left + length, row + 1.0]
    });
    let home = (bottom >= 4.0).then(|| (w / 2.0, h - bottom / 2.0, (bottom - 2.0) / 2.0));
    let inked = |px: f32, py: f32| {
        rounded_rect_contains([0.0, 0.0, w, h], radius, px, py)
            && !rounded_rect_contains(screen, screen_radius, px, py)
            && !speaker.is_some_and(|slot| rounded_rect_contains(slot, 0.5, px, py))
            && !home.is_some_and(|(cx, cy, r)| (px - cx).powi(2) + (py - cy).powi(2) <= r * r)
    };
    const SAMPLES: u32 = 4;
    for row in 0..height {
        for column in 0..width {
            let mut hits = 0;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = column as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let py = row as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    hits += u32::from(inked(px, py));
                }
            }
            if hits != 0 {
                let alpha = (u32::from(color[3]) * hits + SAMPLES * SAMPLES / 2) / (SAMPLES * SAMPLES);
                canvas.blend((x + column) as i32, (y + row) as i32, [color[0], color[1], color[2], alpha as u8]);
            }
        }
    }
}

/// Whether `px`, `py` lies in the rectangle `[left, top, right, bottom]`
/// with corners rounded to `radius`.
fn rounded_rect_contains([left, top, right, bottom]: [f32; 4], radius: f32, px: f32, py: f32) -> bool {
    if px < left || px > right || py < top || py > bottom {
        return false;
    }
    let radius = radius.min((right - left) / 2.0).min((bottom - top) / 2.0);
    let dx = (left + radius - px).max(px - (right - radius)).max(0.0);
    let dy = (top + radius - py).max(py - (bottom - radius)).max(0.0);
    dx * dx + dy * dy <= radius * radius
}

fn rgba_len(width: u32, height: u32) -> Result<usize> {
    let width =
        usize::try_from(width).map_err(|_| anyhow!("RGBA width exceeds addressable memory"))?;
    let height =
        usize::try_from(height).map_err(|_| anyhow!("RGBA height exceeds addressable memory"))?;
    width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| anyhow!("RGBA dimensions exceed addressable memory"))
}

fn clipped_bounds(rect: PixelRect, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    let right = rect.x.saturating_add(rect.width).min(width);
    let bottom = rect.y.saturating_add(rect.height).min(height);
    let left = rect.x.min(width);
    let top = rect.y.min(height);
    (left < right && top < bottom).then_some((left, top, right, bottom))
}

fn clip_line_to_canvas(
    width: u32,
    height: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) -> Option<(i32, i32, i32, i32)> {
    if width == 0 || height == 0 {
        return None;
    }
    const LEFT: u8 = 1;
    const RIGHT: u8 = 2;
    const TOP: u8 = 4;
    const BOTTOM: u8 = 8;

    let max_x = i64::from(width.saturating_sub(1).min(i32::MAX as u32));
    let max_y = i64::from(height.saturating_sub(1).min(i32::MAX as u32));
    let (mut x0, mut y0, mut x1, mut y1) =
        (i64::from(x0), i64::from(y0), i64::from(x1), i64::from(y1));
    let outcode = |x: i64, y: i64| {
        let horizontal = if x < 0 {
            LEFT
        } else if x > max_x {
            RIGHT
        } else {
            0
        };
        let vertical = if y < 0 {
            TOP
        } else if y > max_y {
            BOTTOM
        } else {
            0
        };
        horizontal | vertical
    };

    for _ in 0..8 {
        let code0 = outcode(x0, y0);
        let code1 = outcode(x1, y1);
        if code0 | code1 == 0 {
            return Some((
                i32::try_from(x0).ok()?,
                i32::try_from(y0).ok()?,
                i32::try_from(x1).ok()?,
                i32::try_from(y1).ok()?,
            ));
        }
        if code0 & code1 != 0 {
            return None;
        }

        let code = if code0 != 0 { code0 } else { code1 };
        let (x, y) = if code & TOP != 0 {
            (interpolate(x0, x1 - x0, -y0, y1 - y0)?, 0)
        } else if code & BOTTOM != 0 {
            (interpolate(x0, x1 - x0, max_y - y0, y1 - y0)?, max_y)
        } else if code & RIGHT != 0 {
            (max_x, interpolate(y0, y1 - y0, max_x - x0, x1 - x0)?)
        } else {
            (0, interpolate(y0, y1 - y0, -x0, x1 - x0)?)
        };

        if code == code0 {
            x0 = x;
            y0 = y;
        } else {
            x1 = x;
            y1 = y;
        }
    }
    None
}

fn interpolate(origin: i64, delta: i64, numerator: i64, denominator: i64) -> Option<i64> {
    if denominator == 0 {
        return None;
    }
    let value =
        i128::from(origin) + i128::from(delta) * i128::from(numerator) / i128::from(denominator);
    i64::try_from(value).ok()
}

/// A rounded rectangle's dashed outline inside a `width` x `height` box.
/// The dash period divides the perimeter evenly, so dashes run around the
/// corners without a seam, and shifting by one period repeats the drawing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DashedOutline {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
    radius: f64,
    stroke: f64,
    horizontal: f64,
    vertical: f64,
    arc: f64,
    period: f64,
    dash: f64,
    color: [u8; 4],
}

impl DashedOutline {
    /// Dash and gap lengths per pixel of stroke width.
    const DASH: f64 = 8.0;
    const GAP: f64 = 6.0;

    pub fn new(width: u32, height: u32, radius: u32, stroke: u32, color: [u8; 4]) -> Self {
        let stroke = f64::from(stroke.max(1));
        let inset = stroke / 2.0;
        let (left, top) = (inset, inset);
        let right = (f64::from(width) - inset).max(left);
        let bottom = (f64::from(height) - inset).max(top);
        let radius = f64::from(radius)
            .min((right - left) / 2.0)
            .min((bottom - top) / 2.0);
        let horizontal = right - left - 2.0 * radius;
        let vertical = bottom - top - 2.0 * radius;
        let arc = std::f64::consts::FRAC_PI_2 * radius;
        let perimeter = 2.0 * (horizontal + vertical) + 4.0 * arc;
        let nominal = (Self::DASH + Self::GAP) * stroke;
        let period = perimeter.max(nominal) / (perimeter / nominal).round().max(1.0);
        Self {
            left,
            top,
            right,
            bottom,
            radius,
            stroke,
            horizontal,
            vertical,
            arc,
            period,
            dash: period * Self::DASH / (Self::DASH + Self::GAP),
            color,
        }
    }

    /// The shift after which the drawing repeats.
    pub fn period(&self) -> f64 {
        self.period
    }

    /// Paints the outline with its dashes moved `offset` pixels clockwise.
    /// The canvas shows the box from `(origin_x, origin_y)`, so separate
    /// canvases can each carry one part of the same outline.
    pub fn paint(&self, canvas: &mut Canvas, origin_x: u32, origin_y: u32, offset: f64) {
        let reach = self.stroke / 2.0 + 1.0;
        for y in 0..canvas.height() {
            let py = f64::from(origin_y + y) + 0.5;
            // Rows clear of the top and bottom edges and corners only touch
            // the side edges.
            let middle = py > self.top + self.radius.max(reach)
                && py < self.bottom - self.radius.max(reach);
            for x in 0..canvas.width() {
                let px = f64::from(origin_x + x) + 0.5;
                if middle && px > self.left + reach && px < self.right - reach {
                    continue;
                }
                let (distance, along) = self.locate(px, py);
                let cover = (self.stroke / 2.0 + 0.5 - distance.abs()).clamp(0.0, 1.0);
                if cover == 0.0 {
                    continue;
                }
                let phase = (along - offset).rem_euclid(self.period);
                let dashed = if phase <= self.dash {
                    (0.5 + phase.min(self.dash - phase)).min(1.0)
                } else {
                    (0.5 - (phase - self.dash).min(self.period - phase)).max(0.0)
                };
                let alpha = (f64::from(self.color[3]) * cover * dashed).round() as u8;
                if alpha != 0 {
                    canvas.blend(
                        x as i32,
                        y as i32,
                        [self.color[0], self.color[1], self.color[2], alpha],
                    );
                }
            }
        }
    }

    /// Signed distance from the outline's centre line, and the clockwise
    /// length along it from the start of the top edge.
    fn locate(&self, x: f64, y: f64) -> (f64, f64) {
        let (h, v, a, r) = (self.horizontal, self.vertical, self.arc, self.radius);
        let (left, right) = (self.left + r, self.right - r);
        let (top, bottom) = (self.top + r, self.bottom - r);
        // Corner centre, the angle where its arc starts, and the length before it.
        let corner = match (x < left, x > right, y < top, y > bottom) {
            (false, true, true, _) => Some((right, top, -std::f64::consts::FRAC_PI_2, h)),
            (false, true, _, true) => Some((right, bottom, 0.0, h + a + v)),
            (true, _, _, true) => Some((left, bottom, std::f64::consts::FRAC_PI_2, 2.0 * h + 2.0 * a + v)),
            (true, _, true, _) => Some((left, top, -std::f64::consts::PI, 2.0 * h + 3.0 * a + 2.0 * v)),
            _ => None,
        };
        if let Some((cx, cy, start, before)) = corner {
            let mut angle = (y - cy).atan2(x - cx) - start;
            if angle < -std::f64::consts::PI {
                angle += 2.0 * std::f64::consts::PI;
            } else if angle > std::f64::consts::PI {
                angle -= 2.0 * std::f64::consts::PI;
            }
            let angle = angle.clamp(0.0, std::f64::consts::FRAC_PI_2);
            return ((x - cx).hypot(y - cy) - r, before + r * angle);
        }
        let mut nearest = (f64::INFINITY, 0.0);
        let mut consider = |distance: f64, along: f64| {
            if distance.abs() < nearest.0.abs() {
                nearest = (distance, along);
            }
        };
        if (left..=right).contains(&x) {
            consider(y - self.top, x - left);
            consider(y - self.bottom, h + 2.0 * a + v + (right - x));
        }
        if (top..=bottom).contains(&y) {
            consider(x - self.right, h + a + (y - top));
            consider(x - self.left, 2.0 * h + 3.0 * a + v + (bottom - y));
        }
        nearest
    }
}

fn pixel_offset(width: u32, x: u32, y: u32) -> usize {
    (y as usize * width as usize + x as usize) * 4
}

pub fn flatten_icon_pixel(color: [u8; 4]) -> [u8; 4] {
    let mut pixel = premultiply(color);
    for channel in &mut pixel[..3] {
        *channel = unpremultiply(*channel, color[3]);
    }
    pixel
}

fn premultiply(color: [u8; 4]) -> [u8; 4] {
    [
        scale(color[0], color[3]),
        scale(color[1], color[3]),
        scale(color[2], color[3]),
        color[3],
    ]
}

fn blend_premultiplied(destination: &mut [u8], source: [u8; 4]) {
    let inverse = 255_u8.saturating_sub(source[3]);
    for channel in 0..3 {
        destination[channel] = source[channel].saturating_add(scale(destination[channel], inverse));
    }
    destination[3] = source[3].saturating_add(scale(destination[3], inverse));
}

fn scale(value: u8, alpha: u8) -> u8 {
    ((u16::from(value) * u16::from(alpha) + 127) / 255) as u8
}

fn unpremultiply(value: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        return 0;
    }
    ((u32::from(value) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8
}

fn scaled_alpha(mut color: [u8; 4], coverage: u8) -> [u8; 4] {
    color[3] = scale(color[3], coverage);
    color
}

fn initial_sample_count(index: usize, len: usize, radius: usize) -> u64 {
    if len == 1 {
        return (radius as u64).saturating_mul(2).saturating_add(1);
    }
    if index == 0 {
        return radius as u64 + 1;
    }
    if index > radius {
        return 0;
    }
    if index + 1 == len {
        return (radius - index) as u64 + 1;
    }
    1
}

fn integer_sqrt(value: u32) -> u32 {
    if value < 2 {
        return value;
    }
    let mut root = value;
    let mut next = root.div_ceil(2);
    while next < root {
        root = next;
        next = (root + value / root) / 2;
    }
    root
}

fn linear_box_blur(
    pixels: &mut [u32],
    temporary: &mut [u32],
    width: usize,
    height: usize,
    radius: usize,
) {
    let worker_threads = if width.saturating_mul(height) < PARALLEL_BLUR_MIN_PIXELS {
        1
    } else {
        *BLUR_THREADS
    };
    linear_box_blur_with_threads(pixels, temporary, width, height, radius, worker_threads);
}

fn linear_box_blur_with_threads(
    pixels: &mut [u32],
    temporary: &mut [u32],
    width: usize,
    height: usize,
    radius: usize,
    worker_threads: usize,
) {
    if width == 0 || height == 0 {
        return;
    }
    let divisor = (radius as u64).saturating_mul(2).saturating_add(1);
    linear_blur_rows(
        pixels,
        temporary,
        width,
        height,
        radius,
        divisor,
        worker_threads,
    );
    transpose_rgba(temporary, pixels, width, height);
    linear_blur_rows(
        pixels,
        temporary,
        height,
        width,
        radius,
        divisor,
        worker_threads,
    );
    transpose_rgba(temporary, pixels, height, width);
}

fn linear_blur_rows(
    input: &[u32],
    output: &mut [u32],
    width: usize,
    height: usize,
    radius: usize,
    divisor: u64,
    worker_threads: usize,
) {
    let row_len = width * 4;
    let worker_threads = worker_threads.max(1).min(height);
    if worker_threads == 1 {
        linear_blur_row_chunks(input, output, width, radius, divisor);
        return;
    }

    let rows_per_thread = height.div_ceil(worker_threads);
    let chunk_len = rows_per_thread * row_len;
    std::thread::scope(|scope| {
        for (input, output) in input.chunks(chunk_len).zip(output.chunks_mut(chunk_len)) {
            let _ = scope.spawn(move || {
                linear_blur_row_chunks(input, output, width, radius, divisor);
            });
        }
    });
}

fn linear_blur_row_chunks(
    input: &[u32],
    output: &mut [u32],
    width: usize,
    radius: usize,
    divisor: u64,
) {
    let row_len = width * 4;
    for (input, output) in input
        .chunks_exact(row_len)
        .zip(output.chunks_exact_mut(row_len))
    {
        linear_blur_row(input, output, width, radius, divisor);
    }
}

fn linear_blur_row(input: &[u32], output: &mut [u32], width: usize, radius: usize, divisor: u64) {
    let mut sums = [0_u64; 4];
    for x in 0..width {
        let count = initial_sample_count(x, width, radius);
        if count == 0 {
            continue;
        }
        let offset = x * 4;
        for (channel, sum) in sums.iter_mut().enumerate() {
            *sum += u64::from(input[offset + channel]) * count;
        }
    }
    for x in 0..width {
        let offset = x * 4;
        for channel in 0..4 {
            output[offset + channel] = ((sums[channel] + divisor / 2) / divisor) as u32;
        }
        if x + 1 == width {
            break;
        }
        let outgoing = x.saturating_sub(radius) * 4;
        let incoming = x.saturating_add(radius).saturating_add(1).min(width - 1) * 4;
        for (channel, sum) in sums.iter_mut().enumerate() {
            *sum -= u64::from(input[outgoing + channel]);
            *sum += u64::from(input[incoming + channel]);
        }
    }
}

fn transpose_rgba(input: &[u32], output: &mut [u32], width: usize, height: usize) {
    for y_base in (0..height).step_by(BLUR_TRANSPOSE_TILE) {
        let y_end = y_base.saturating_add(BLUR_TRANSPOSE_TILE).min(height);
        for x_base in (0..width).step_by(BLUR_TRANSPOSE_TILE) {
            let x_end = x_base.saturating_add(BLUR_TRANSPOSE_TILE).min(width);
            for y in y_base..y_end {
                for x in x_base..x_end {
                    let input_offset = (y * width + x) * 4;
                    let output_offset = (x * height + y) * 4;
                    output[output_offset..output_offset + 4]
                        .copy_from_slice(&input[input_offset..input_offset + 4]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread, time::Duration};

    const ALL_CORNERS: CornerMask = CornerMask {
        top_left: true,
        top_right: true,
        bottom_right: true,
        bottom_left: true,
        edges: crate::layout::Edges::ROUNDED,
    };

    fn pixel(frame: &PixelFrame, x: u32, y: u32) -> [u8; 4] {
        let offset = usize::try_from((y * frame.width() + x) * 4).unwrap();
        frame.rgba()[offset..offset + 4].try_into().unwrap()
    }

    fn solid_frame(width: u32, height: u32, color: [u8; 4]) -> PixelFrame {
        PixelFrame::new(
            width,
            height,
            std::iter::repeat_n(color, usize::try_from(width * height).unwrap())
                .flatten()
                .collect::<Vec<_>>()
                .into(),
        )
        .expect("solid fixture has nonzero dimensions and four bytes per pixel")
    }

    fn deterministic_rgba_canvas(width: u32, height: u32) -> Canvas {
        let mut canvas = Canvas::new(width, height).unwrap();
        for (index, pixel) in canvas.rgba.chunks_exact_mut(4).enumerate() {
            let alpha = match index % 4 {
                0 => 255,
                1 => 127,
                2 => 0,
                _ => 37,
            };
            let straight = [
                index.wrapping_mul(29).wrapping_add(3) as u8,
                index.wrapping_mul(71).wrapping_add(17) as u8,
                index.wrapping_mul(113).wrapping_add(41) as u8,
            ];
            for channel in 0..3 {
                pixel[channel] = scale(straight[channel], alpha);
            }
            pixel[3] = alpha;
        }
        canvas
    }

    fn sequential_linear_box_blur(
        pixels: &mut [u32],
        temporary: &mut [u32],
        width: usize,
        height: usize,
        radius: usize,
    ) {
        let divisor = (radius as u64).saturating_mul(2).saturating_add(1);
        for y in 0..height {
            let mut sums = [0_u64; 4];
            for x in 0..width {
                let count = initial_sample_count(x, width, radius);
                if count == 0 {
                    continue;
                }
                let offset = (y * width + x) * 4;
                for (channel, sum) in sums.iter_mut().enumerate() {
                    *sum += u64::from(pixels[offset + channel]) * count;
                }
            }
            for x in 0..width {
                let offset = (y * width + x) * 4;
                for channel in 0..4 {
                    temporary[offset + channel] = ((sums[channel] + divisor / 2) / divisor) as u32;
                }
                if x + 1 == width {
                    break;
                }
                let outgoing = x.saturating_sub(radius);
                let incoming = x.saturating_add(radius).saturating_add(1).min(width - 1);
                let outgoing = (y * width + outgoing) * 4;
                let incoming = (y * width + incoming) * 4;
                for (channel, sum) in sums.iter_mut().enumerate() {
                    *sum -= u64::from(pixels[outgoing + channel]);
                    *sum += u64::from(pixels[incoming + channel]);
                }
            }
        }
        for x in 0..width {
            let mut sums = [0_u64; 4];
            for y in 0..height {
                let count = initial_sample_count(y, height, radius);
                if count == 0 {
                    continue;
                }
                let offset = (y * width + x) * 4;
                for channel in 0..4 {
                    sums[channel] += u64::from(temporary[offset + channel]) * count;
                }
            }
            for y in 0..height {
                let offset = (y * width + x) * 4;
                for (channel, sum) in sums.iter().enumerate() {
                    pixels[offset + channel] = ((*sum + divisor / 2) / divisor) as u32;
                }
                if y + 1 == height {
                    break;
                }
                let outgoing = y.saturating_sub(radius);
                let incoming = y.saturating_add(radius).saturating_add(1).min(height - 1);
                let outgoing = (outgoing * width + x) * 4;
                let incoming = (incoming * width + x) * 4;
                for channel in 0..4 {
                    sums[channel] -= u64::from(temporary[outgoing + channel]);
                    sums[channel] += u64::from(temporary[incoming + channel]);
                }
            }
        }
    }

    #[test]
    fn linear_box_blur_scoped_rows_match_sequential_oracle() {
        let mut empty = [];
        linear_box_blur_with_threads(&mut empty, &mut [], 0, 0, 0, MAX_BLUR_THREADS);
        let cases = [
            (1, 1, 0, 2),
            (1, 8, 1, 3),
            (7, 1, 3, 2),
            (4, 6, 2, 2),
            (5, 7, 9, 3),
        ];
        for (width, height, radius, passes) in cases {
            let canvas = deterministic_rgba_canvas(width as u32, height as u32);
            let mut actual = canvas
                .rgba
                .iter()
                .map(|&channel| u32::from(channel) * 257)
                .collect::<Vec<_>>();
            let mut expected = actual.clone();
            let mut actual_temporary = vec![0; actual.len()];
            let mut expected_temporary = vec![0; expected.len()];

            for _ in 0..passes {
                linear_box_blur_with_threads(
                    &mut actual,
                    &mut actual_temporary,
                    width,
                    height,
                    radius,
                    MAX_BLUR_THREADS,
                );
                sequential_linear_box_blur(
                    &mut expected,
                    &mut expected_temporary,
                    width,
                    height,
                    radius,
                );
            }

            assert_eq!(
                actual, expected,
                "{width}x{height}, radius {radius}, passes {passes}"
            );
        }
    }

    #[test]
    fn linear_blur_matches_sequential_oracle_for_varied_rgba() {
        let cases = [
            (1, 1, 0, 3),
            (1, 8, 1, 2),
            (8, 1, 11, 3),
            (5, 6, 2, 1),
            (7, 6, 3, 0),
            (513, 512, 17, 2),
        ];
        for (width, height, radius, passes) in cases {
            let canvas = deterministic_rgba_canvas(width, height);
            let expected = canvas
                .clone()
                .linear_blur_with(radius, passes, sequential_linear_box_blur)
                .unwrap();
            let actual = canvas.linear_blur(radius, passes).unwrap();

            assert_eq!(
                actual.rgba, expected.rgba,
                "{width}x{height}, radius {radius}, passes {passes}"
            );
        }
    }

    #[test]
    fn canvas_rejects_invalid_dimensions_and_rgba() {
        assert!(Canvas::new(u32::MAX, u32::MAX).is_err());
        for (width, height) in [(0, 0), (0, 5), (5, 0)] {
            assert!(Canvas::new(width, height).is_err());
            assert!(Canvas::from_rgba(width, height, Vec::new()).is_err());
        }
        assert!(Canvas::from_rgba(2, 2, vec![0; 15]).is_err());
    }

    #[test]
    fn pixel_frame_unpremultiplies_once_and_handles_zero_alpha() {
        let mut canvas = Canvas::new(2, 1).unwrap();
        canvas.fill(PixelRect::new(0, 0, 1, 1), [255, 0, 0, 128]);
        canvas.fill(PixelRect::new(1, 0, 1, 1), [255, 255, 255, 0]);

        let frame = canvas.into_frame();

        assert_eq!(pixel(&frame, 0, 0), [255, 0, 0, 128]);
        assert_eq!(pixel(&frame, 1, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn radius_one_box_blur_spreads_impulse_and_preserves_energy() {
        let mut canvas = Canvas::new(5, 5).unwrap();
        canvas.fill(PixelRect::new(2, 2, 1, 1), [255, 0, 0, 255]);

        let blurred = canvas.box_blur(1).unwrap();
        let red = blurred
            .rgba
            .chunks_exact(4)
            .map(|pixel| pixel[0])
            .filter(|&channel| channel != 0)
            .collect::<Vec<_>>();

        assert_eq!(red.len(), 9);
        assert!(red.iter().max().unwrap() - red.iter().min().unwrap() <= 1);
        let energy = red.iter().map(|&channel| u32::from(channel)).sum::<u32>();
        assert!(energy.abs_diff(255) <= 9, "blurred energy was {energy}");
    }

    #[test]
    fn fill_changes_only_the_requested_clipped_rectangle() {
        let mut canvas = Canvas::new(5, 4).unwrap();
        canvas.fill(PixelRect::new(0, 0, 5, 4), [7, 11, 13, 255]);
        canvas.fill(PixelRect::new(1, 1, 2, 2), [101, 103, 107, 255]);
        let frame = canvas.into_frame();

        for y in 0..frame.height() {
            for x in 0..frame.width() {
                let expected = if (1..3).contains(&x) && (1..3).contains(&y) {
                    [101, 103, 107, 255]
                } else {
                    [7, 11, 13, 255]
                };
                assert_eq!(pixel(&frame, x, y), expected, "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn extreme_offscreen_line_is_clipped_before_rasterization() {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let mut canvas = Canvas::new(1, 1).unwrap();
            canvas.line(i32::MIN, 0, i32::MAX, 0, [255, 0, 0, 255]);
            let _ = sender.send(canvas.into_frame());
        });

        let frame = receiver
            .recv_timeout(Duration::from_millis(250))
            .expect("offscreen segment must be clipped before Bresenham stepping");
        assert_eq!(pixel(&frame, 0, 0), [255, 0, 0, 255]);
    }

    #[test]
    fn icon_aspect_fits_a_square_source_inside_a_tall_destination() {
        let icon = IconFrame::new(2, 2, vec![255; 2 * 2 * 4]).unwrap();
        let mut canvas = Canvas::new(4, 8).unwrap();

        canvas.icon(&icon, PixelRect::new(0, 0, 4, 8));
        let frame = canvas.into_frame();

        for y in 0..8 {
            for x in 0..4 {
                let expected_alpha = if (2..6).contains(&y) { 255 } else { 0 };
                assert_eq!(
                    pixel(&frame, x, y)[3],
                    expected_alpha,
                    "alpha at ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn patterned_icon_preserves_transparency_when_scaled_up_and_down() {
        let mut rgba = vec![0; 32 * 32 * 4];
        let half_red = (8 * 32 + 8) * 4;
        rgba[half_red..half_red + 4].copy_from_slice(&[255, 0, 0, 128]);
        let opaque_blue = (16 * 32 + 16) * 4;
        rgba[opaque_blue..opaque_blue + 4].copy_from_slice(&[0, 0, 255, 255]);
        let icon = IconFrame::new(32, 32, rgba).unwrap();

        let mut upscaled = Canvas::new(64, 64).unwrap();
        upscaled.fill(PixelRect::new(0, 0, 64, 64), [0, 255, 0, 255]);
        draw_icon(&mut upscaled, &icon, PixelRect::new(0, 0, 64, 64));
        let upscaled = upscaled.into_frame();
        assert_eq!(pixel(&upscaled, 0, 0), [0, 255, 0, 255]);
        let blended = pixel(&upscaled, 16, 16);
        assert!((127..=128).contains(&blended[0]));
        assert!((127..=128).contains(&blended[1]));
        assert_eq!(&blended[2..], &[0, 255]);
        assert_eq!(pixel(&upscaled, 32, 32), [0, 0, 255, 255]);

        let mut downscaled = Canvas::new(16, 16).unwrap();
        downscaled.fill(PixelRect::new(0, 0, 16, 16), [0, 255, 0, 255]);
        draw_icon(&mut downscaled, &icon, PixelRect::new(0, 0, 16, 16));
        let downscaled = downscaled.into_frame();
        assert_eq!(pixel(&downscaled, 0, 0), [0, 255, 0, 255]);
        assert_eq!(pixel(&downscaled, 8, 8), [0, 0, 255, 255]);
    }

    #[test]
    fn an_icon_at_its_own_size_blends_each_pixel_once_also_when_clipped() {
        let rgba: Vec<u8> = (0..9 * 7 * 4).map(|index| (index * 37 % 256) as u8).collect();
        let icon = IconFrame::new(9, 7, rgba.clone()).unwrap();
        // Inside the canvas, and over its right and bottom edges.
        for (x, y) in [(2, 3), (8, 5)] {
            let mut drawn = Canvas::new(12, 10).unwrap();
            drawn.fill(PixelRect::new(0, 0, 12, 10), [40, 90, 140, 200]);
            let mut expected = drawn.clone();
            drawn.icon(&icon, PixelRect::new(x, y, 9, 7));
            for (index, pixel) in rgba.chunks_exact(4).enumerate() {
                let (column, row) = (index as u32 % 9, index as u32 / 9);
                expected.blend((x + column) as i32, (y + row) as i32, pixel.try_into().unwrap());
            }
            assert_eq!(drawn, expected, "at {x}, {y}");
        }
    }

    #[test]
    fn blurred_panel_spreads_impulses_and_clips_rounded_corners() {
        struct Case {
            name: &'static str,
            size: (u32, u32),
            impulse: (u32, u32),
            spec: PanelSpec,
            draw: fn(&mut Canvas),
            check: fn(&str, &PixelFrame, &PixelFrame, &PanelSpec),
        }
        let cases = [
            Case {
                name: "damped panel with text",
                size: (32, 24),
                impulse: (8, 12),
                spec: PanelSpec {
                    rect: PixelRect::new(4, 3, 24, 18),
                    corners: ALL_CORNERS,
                    radius: 4,
                    blur_radius: 2,
                    damping: [0, 0, 0, 128],
                    border: [240, 241, 242, 255],
                    ground: [0; 3],
                },
                draw: |canvas| {
                    canvas.text(8, 5, "A", [255, 0, 255, 255]);
                },
                check: |name, _, panel, spec| {
                    assert_eq!(
                        pixel(panel, panel.width() / 2, 0),
                        spec.border,
                        "{name}: opaque border row"
                    );
                    assert_ne!(
                        pixel(panel, panel.width() / 2, 1),
                        spec.border,
                        "{name}: interior below the border"
                    );
                    let damped_impulse = pixel(panel, 4, panel.height() / 2);
                    assert!(
                        damped_impulse[0] > 0,
                        "{name}: damped impulse was {damped_impulse:?}"
                    );
                    assert!(
                        pixel(panel, 5, panel.height() / 2)[0] > 0,
                        "{name}: impulse did not reach its neighbour"
                    );
                    assert!(
                        pixel(panel, 4, 4)[0] > 0,
                        "{name}: multi-pass blur did not reach the wider radius"
                    );
                    assert!(
                        panel.rgba().chunks_exact(4).any(|pixel| {
                            u16::from(pixel[0]) > u16::from(pixel[1]) + 32
                                && u16::from(pixel[2]) > u16::from(pixel[1]) + 32
                                && (pixel[0] < 255 || pixel[2] < 255 || pixel[3] < 255)
                        }),
                        "{name}: antialiased magenta text missing"
                    );
                },
            },
            Case {
                name: "tinted glass falloff",
                size: (33, 25),
                impulse: (16, 12),
                spec: PanelSpec {
                    rect: PixelRect::new(0, 0, 33, 25),
                    corners: ALL_CORNERS,
                    radius: 6,
                    blur_radius: 2,
                    damping: [4, 8, 18, 120],
                    border: [180, 196, 220, 112],
                    ground: [0; 3],
                },
                draw: |_| {},
                check: |name, plain, glass, _| {
                    let y = glass.height() / 2;
                    let center = glass.width() / 2;
                    let spread = [1, 3, 5].map(|distance| {
                        pixel(glass, center + distance, y)[0]
                            .saturating_sub(pixel(plain, center + distance, y)[0])
                    });
                    assert!(
                        spread[0] >= spread[1] && spread[1] >= spread[2] && spread[2] > 0,
                        "{name}: impulse was not a smooth multi-radius falloff: {spread:?}"
                    );
                    assert!(
                        pixel(plain, center, y)[2] > pixel(plain, center, y)[0],
                        "{name}: damping did not tint the glass"
                    );
                },
            },
        ];
        for case in cases {
            let name = case.name;
            let (width, height) = case.size;
            let backdrop = solid_frame(width, height, [0, 0, 0, 255]);
            let mut impulse = backdrop.clone();
            let offset = pixel_offset(width, case.impulse.0, case.impulse.1);
            impulse.pixels_mut()[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);

            let plain = blurred_panel(&backdrop, &case.spec, case.draw).unwrap();
            let glass = blurred_panel(&impulse, &case.spec, case.draw).unwrap();

            let (w, h) = (glass.width(), glass.height());
            assert_eq!(
                (w, h),
                (case.spec.rect.width, case.spec.rect.height),
                "{name}: panel size"
            );
            for (x, y) in [(0, 0), (w - 1, 0), (w - 1, h - 1), (0, h - 1)] {
                assert_eq!(pixel(&glass, x, y)[3], 0, "{name}: corner ({x}, {y})");
            }
            assert_ne!(
                pixel(&glass, w / 2, 0),
                pixel(&glass, w / 2, 1),
                "{name}: border row must differ from the interior"
            );
            (case.check)(name, &plain, &glass, &case.spec);
        }
    }

    #[test]
    fn glass_blur_reads_the_scene_past_the_panel_edge() {
        // A white band two rows tall across a black scene. Its glass must not
        // depend on where the panel's edge falls: a band along the top edge,
        // or just above it, shades the panel's top rows as it shades rows
        // inside a taller panel. Repeating the edge row instead would smear
        // the band 3x the radius into the panel.
        let mut backdrop = solid_frame(48, 96, [0, 0, 0, 255]);
        for offset in (pixel_offset(48, 0, 30)..pixel_offset(48, 0, 32)).step_by(4) {
            backdrop.pixels_mut()[offset..offset + 4].copy_from_slice(&[255; 4]);
        }
        let glass = |top: u32, height: u32| {
            let spec = PanelSpec {
                rect: PixelRect::new(0, top, 48, height),
                corners: ALL_CORNERS,
                radius: 4,
                blur_radius: 4,
                damping: [32, 32, 32, 224],
                border: [255, 255, 255, 80],
                ground: [0; 3],
            };
            prepare_blurred_panel(&backdrop, &spec).unwrap()
        };
        let row = |canvas: &Canvas, y: u32| {
            let start = pixel_offset(canvas.width, 0, y);
            canvas.rgba[start..start + canvas.width as usize * 4].to_vec()
        };
        let reference = glass(10, 60);
        let reach = glass_blur_reach(4);
        for top in [30, 32] {
            let panel = glass(top, 40);
            for y in 0..2 * reach {
                assert_eq!(
                    row(&panel, y),
                    row(&reference, top - 10 + y),
                    "panel at {top}: row {y}"
                );
            }
        }
        let edge = glass(30, 40);
        assert!(
            row(&edge, 0)[0] > row(&edge, 2 * reach)[0],
            "the band shades the glass under it"
        );
    }

    #[test]
    fn finalized_panel_over_backdrop_matches_two_step_composite() {
        let mut backdrop = solid_frame(37, 29, [12, 34, 56, 255]);
        for (index, channel) in backdrop.pixels_mut().iter_mut().enumerate() {
            *channel = index.wrapping_mul(37) as u8;
        }
        let spec = PanelSpec {
            rect: PixelRect::new(4, 5, 29, 21),
            corners: CornerMask {
                bottom_left: false,
                ..ALL_CORNERS
            },
            radius: 6,
            blur_radius: 3,
            damping: [9, 17, 31, 143],
            border: [211, 223, 239, 91],
            ground: [5, 6, 7],
        };
        let draw = |canvas: &mut Canvas| {
            canvas.fill(PixelRect::new(0, 0, 9, 7), [80, 40, 200, 127]);
            canvas.fill(PixelRect::new(20, 14, 9, 7), [250, 10, 20, 255]);
            canvas.text(6, 6, "menu", [247, 231, 255, 219]);
        };

        let finished =
            finish_panel(prepare_blurred_panel(&backdrop, &spec).unwrap(), &spec, draw).into_frame();
        let mut scene =
            Canvas::from_rgba(backdrop.width(), backdrop.height(), backdrop.rgba().to_vec())
                .unwrap();
        draw_icon(
            &mut scene,
            &IconFrame::new(finished.width(), finished.height(), finished.rgba().to_vec()).unwrap(),
            spec.rect,
        );
        let scene = scene.into_frame();
        let expected = (spec.rect.y..spec.rect.y + spec.rect.height)
            .flat_map(|y| {
                let start = pixel_offset(scene.width(), spec.rect.x, y);
                scene.rgba()[start..start + spec.rect.width as usize * 4].to_vec()
            })
            .collect::<Vec<_>>();

        let fused = finalize_blurred_panel(
            prepare_blurred_panel(&backdrop, &spec).unwrap(),
            &spec,
            &backdrop,
            draw,
        )
        .unwrap();
        assert_eq!(
            (fused.width(), fused.height()),
            (spec.rect.width, spec.rect.height)
        );
        assert_eq!(fused.rgba(), expected.as_slice());

        let smaller = solid_frame(32, 29, [0, 0, 0, 255]);
        assert!(
            finalize_blurred_panel(
                prepare_blurred_panel(&backdrop, &spec).unwrap(),
                &spec,
                &smaller,
                |_| {}
            )
            .is_err()
        );
    }

    #[test]
    fn full_alpha_conversions_are_identities() {
        // Canvas conversions and panel compositing skip opaque pixels on this basis.
        for value in 0..=u8::MAX {
            assert_eq!(scale(value, u8::MAX), value);
            assert_eq!(unpremultiply(value, u8::MAX), value);
        }
    }

    #[test]
    fn panel_specular_uses_border_rgb() {
        let backdrop = solid_frame(24, 18, [0; 4]);
        let spec = PanelSpec {
            rect: PixelRect::new(0, 0, backdrop.width(), backdrop.height()),
            corners: ALL_CORNERS,
            radius: 4,
            blur_radius: 0,
            damping: [0; 4],
            border: [31, 47, 63, 255],
            ground: [0; 3],
        };

        let panel = blurred_panel(&backdrop, &spec, |_| {}).unwrap();

        let specular = pixel(&panel, spec.radius.saturating_add(1), 1);
        assert_eq!(specular[3], 28);
        for (&actual, &expected) in specular[..3].iter().zip(&spec.border[..3]) {
            assert!(actual.abs_diff(expected) <= 4);
            assert!(actual.abs_diff(255) > 128);
        }
    }

    #[test]
    fn blurred_panel_propagates_unallocatable_canvas() {
        let backdrop = solid_frame(1, 1, [0, 0, 0, 255]);
        let spec = PanelSpec {
            rect: PixelRect::new(0, 0, u32::MAX, u32::MAX),
            corners: ALL_CORNERS,
            radius: 0,
            blur_radius: 0,
            damping: [0; 4],
            border: [0; 4],
            ground: [0; 3],
        };

        assert!(blurred_panel(&backdrop, &spec, |_| {}).is_err());
    }

    #[test]
    fn rounded_panel_applies_outer_coverage_exactly_once() {
        let backdrop = solid_frame(16, 16, [30, 40, 50, 255]);
        let spec = PanelSpec {
            rect: PixelRect::new(2, 2, 12, 12),
            corners: ALL_CORNERS,
            radius: 5,
            blur_radius: 0,
            damping: [0; 4],
            border: [240, 241, 242, 255],
            ground: [0; 3],
        };
        let panel = blurred_panel(&backdrop, &spec, |_| {}).unwrap();
        let rect = SourceRect {
            x: 0,
            y: 0,
            width: panel.width(),
            height: panel.height(),
        };
        let mut antialiased = 0;

        for y in 0..panel.height() {
            for x in 0..panel.width() {
                let coverage = rounded_coverage(rect, spec.radius, ALL_CORNERS, x, y);
                if coverage > 0 && coverage < 255 {
                    antialiased += 1;
                    assert_eq!(
                        pixel(&panel, x, y)[3],
                        coverage,
                        "corner coverage at ({x}, {y})"
                    );
                }
            }
        }
        assert!(antialiased > 0);
    }

    /// `rounded_panel` tests coverage only on the rim and at the corners;
    /// every pixel must come out as the per-pixel test of the whole panel
    /// gives it, for every size, radius and corner set, clipped or not.
    #[test]
    fn rounded_panel_matches_coverage_tested_at_every_pixel() {
        fn every_pixel(canvas: &mut Canvas, rect: PixelRect, radius: u32, corners: CornerMask, border: [u8; 4]) {
            let Some((left, top, right, bottom)) = clipped_bounds(rect, canvas.width, canvas.height) else {
                return;
            };
            let outer = SourceRect { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
            let inner = SourceRect {
                x: rect.x + 1,
                y: rect.y + 1,
                width: rect.width.saturating_sub(2),
                height: rect.height.saturating_sub(2),
            };
            for y in top..bottom {
                for x in left..right {
                    let outer_coverage = rounded_coverage(outer, radius, corners, x, y);
                    let border_coverage = 255 - rounded_coverage(inner, radius.saturating_sub(1), corners, x, y);
                    if border_coverage != 0 {
                        canvas.blend(x as i32, y as i32, scaled_alpha(border, border_coverage));
                    }
                    if outer_coverage != 255 {
                        let offset = pixel_offset(canvas.width, x, y);
                        for channel in &mut canvas.rgba[offset..offset + 4] {
                            *channel = scale(*channel, outer_coverage);
                        }
                    }
                }
            }
        }
        let corner_sets = [
            ALL_CORNERS,
            CornerMask { top_left: false, top_right: false, bottom_right: false, bottom_left: false, edges: Default::default() },
            CornerMask { top_left: true, top_right: true, bottom_right: false, bottom_left: false, edges: Default::default() },
            CornerMask { top_left: false, top_right: true, bottom_right: false, bottom_left: true, edges: Default::default() },
        ];
        let (canvas_width, canvas_height) = (14, 13);
        let ground: Vec<u8> = (0..canvas_width * canvas_height * 4).map(|index| (index * 37 % 251) as u8).collect();
        for width in 1..=12 {
            for height in 1..=12 {
                for (x, y) in [(0, 0), (1, 2), (5, 4)] {
                    for radius in 0..=7 {
                        for corners in corner_sets {
                            let rect = PixelRect::new(x, y, width, height);
                            let mut expected = Canvas::from_rgba(canvas_width, canvas_height, ground.clone()).unwrap();
                            let mut actual = expected.clone();
                            every_pixel(&mut expected, rect, radius, corners, [200, 90, 40, 170]);
                            actual.rounded_panel(rect, radius, corners, [0; 4], [200, 90, 40, 170]);
                            assert!(
                                actual.rgba == expected.rgba,
                                "{rect:?} radius {radius} corners {corners:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_boxy_panel_draws_its_line_on_its_edges_only() {
        let ground = [10, 20, 30, 255];
        let border = [200, 200, 200, 255];
        let mut canvas = Canvas::from_rgba(8, 6, ground.repeat(8 * 6)).unwrap();
        canvas.rounded_panel(PixelRect::new(0, 0, 8, 6), 0, CornerMask::boxy(Edges(Edges::RIGHT)), [0; 4], border);
        let pixel = |x: u32, y: u32| -> [u8; 4] { canvas.rgba[pixel_offset(8, x, y)..pixel_offset(8, x, y) + 4].try_into().unwrap() };
        for y in 0..6 {
            assert_eq!(pixel(7, y), border, "the right edge at row {y}");
            for x in 0..7 {
                assert_eq!(pixel(x, y), ground, "({x}, {y}) off the right edge keeps its ground");
            }
        }
    }

    #[test]
    fn graphical_title_starts_past_the_corner_and_straddles_border() {
        let accent = [40, 50, 60];
        let canvas_color = [7, 11, 13];
        let border_y = 18;
        let cell_width = 10;
        let mut canvas = Canvas::new(96, 48).unwrap();
        draw_title_tag(
            &mut canvas,
            "Zydra",
            accent,
            canvas_color,
            border_y,
            cell_width,
            20,
        );
        let frame = canvas.into_frame();
        let mut left = frame.width();
        let mut right = 0;
        let mut top = frame.height();
        let mut bottom = 0;

        for (index, color) in frame.rgba().chunks_exact(4).enumerate() {
            if color != [accent[0], accent[1], accent[2], 255] {
                continue;
            }
            let index = u32::try_from(index).unwrap();
            let x = index % frame.width();
            let y = index / frame.width();
            left = left.min(x);
            right = right.max(x);
            top = top.min(y);
            bottom = bottom.max(y);
        }

        assert!(left <= right && top <= bottom);
        assert_eq!(left, TITLE_LEFT);
        assert!(left > ROUNDED_RADIUS, "the corner arc stays whole");
        let bottom_exclusive = bottom.saturating_add(1);
        assert_ne!(border_y.saturating_sub(top), 0);
        assert_eq!(
            border_y.saturating_sub(top),
            bottom_exclusive.saturating_sub(border_y),
        );
        // The title is inked inside the tag, in the colour that reads on it.
        let ink = crate::palette::text_on(accent, canvas_color);
        assert!((top..bottom_exclusive).any(|y| {
            (left..=right).any(|x| {
                let color = pixel(&frame, x, y);
                color[3] == 255
                    && (0..3).all(|channel| {
                        ink[channel].min(accent[channel]) <= color[channel] && color[channel] <= ink[channel].max(accent[channel])
                    })
                    && (0..3).any(|channel| color[channel] != accent[channel])
            })
        }));
    }
    #[test]
    fn graphical_title_ignores_controls_for_measurement_and_rasterization() {
        let render = |title: &str| {
            let mut canvas = Canvas::new(80, 24).unwrap();
            draw_title_tag(&mut canvas, title, [40, 50, 60], [250, 251, 252], 0, 10, 20);
            canvas.into_frame()
        };

        assert_eq!(render("A\nB"), render("AB"));
    }

    #[test]
    fn tag_titles_drop_repeated_parts_and_stop_at_forty_columns() {
        assert_eq!(
            tag_title("GitHub · Change is constant. GitHub keeps you ahead. · GitHub · GitHub"),
            "GitHub · Change is constant. GitHub kee…"
        );
        assert_eq!(tag_title("Docs · Rust · Docs"), "Docs · Rust");
        // Only whole parts repeat; a part that merely contains another stays.
        assert_eq!(tag_title("main · main.rs · main"), "main · main.rs");
        let forty = "x".repeat(40);
        assert_eq!(tag_title(&forty), forty);
        assert_eq!(tag_title(&format!("{forty}y")), format!("{}…", "x".repeat(39)));
        assert_eq!(tag_title("Terminal"), "Terminal");
    }

    #[test]
    fn a_tag_leaves_out_what_no_face_draws() {
        // Claude Code titles its terminal "✳ topic"; the native client sets
        // no fallback faces, so its tag drew the missing-glyph box first.
        // U+0378 is unassigned: no face here has it either.
        let missing = '\u{0378}';
        assert_eq!(tag_title(&format!("{missing} Claude Code")), "Claude Code");
        assert_eq!(tag_title(&format!("Claude {missing}Code")), "Claude Code");
        assert_eq!(tag_title(&missing.to_string()), "");
    }

    #[test]
    fn text_is_unicode_antialiased_control_filtered_and_deterministically_elided() {
        let render_text = |text: &str| {
            let mut canvas = Canvas::new(96, 24).unwrap();
            canvas.text(2, 4, text, [230, 235, 245, 255]);
            canvas.into_frame()
        };
        assert_ne!(
            render_text("é"),
            render_text("?"),
            "supported Unicode must not rasterize as the fallback glyph"
        );
        assert!(
            render_text("é")
                .rgba()
                .chunks_exact(4)
                .any(|pixel| (1..=254).contains(&pixel[3])),
            "embedded font must produce antialiased coverage"
        );
        assert_eq!(render_text("A\u{7}B"), render_text("AB"));

        let render_title = |title: &str| {
            let mut canvas = Canvas::new(48, 24).unwrap();
            draw_title_tag(&mut canvas, title, [40, 50, 60], [250, 251, 252], 0, 10, 20);
            canvas.into_frame()
        };
        let elided = render_title("ABCDEF…");
        assert_eq!(render_title("ABCDEFGHIJKLMN"), elided);
        assert_eq!(render_title("ABC\u{1b}DEF…"), elided);
    }

    /// What terminals print that JetBrains Mono may lack: Claude Code's and
    /// Codex's marks, box drawing, block elements, braille, powerline,
    /// Nerd Font icons and common emoji.
    fn terminal_characters() -> Vec<(&'static str, Vec<char>)> {
        vec![
            ("Claude Code", "⎿⏺✻✳●◯❯⏵✶✢✽·↯✓✗※⧉⏸⎯▐▛▜▝▘".chars().collect()),
            ("Codex", "•└›▌◦⚠✔⌘⏎↳⋮■□▪─│╭╮╰╯".chars().collect()),
            ("box drawing", ('\u{2500}'..='\u{257F}').collect()),
            ("block elements", ('\u{2580}'..='\u{259F}').collect()),
            ("braille", ('\u{2800}'..='\u{28FF}').collect()),
            // Nerd Fonts leaves E0A4-E0AF, E0C9, E0CB and E0D3 unassigned.
            ("powerline", ('\u{E0A0}'..='\u{E0D4}').filter(|c| !matches!(c, '\u{E0A4}'..='\u{E0AF}' | '\u{E0C9}' | '\u{E0CB}' | '\u{E0D3}')).collect()),
            ("Nerd Font icons", "\u{E5FA}\u{E7A8}\u{F418}\u{F07C}\u{F313}\u{EA60}\u{E62B}\u{F17C}\u{F0219}\u{F033D}\u{F0A1D}".chars().collect()),
            ("emoji", "😀🚀✅❌🔥👍🎉⚡📁🐍🦀❤🤖💡⭐".chars().collect()),
        ]
    }

    /// The inked box of a frame: (left, top, right, bottom), inclusive.
    fn ink(frame: &PixelFrame) -> Option<(u32, u32, u32, u32)> {
        let width = frame.width();
        frame.rgba().chunks_exact(4).enumerate().filter(|(_, pixel)| pixel[3] != 0).fold(None, |ink, (at, _)| {
            let (x, y) = (at as u32 % width, at as u32 / width);
            Some(ink.map_or((x, y, x, y), |(left, top, right, bottom): (u32, u32, u32, u32)| (left.min(x), top.min(y), right.max(x), bottom.max(y))))
        })
    }

    #[test]
    fn characters_the_font_lacks_are_drawn_from_a_fallback_face_centred_in_their_cells() {
        let nowhere = '\u{10FFFD}';
        assert!(!font_has_glyph(nowhere), "no face draws {nowhere:?}");
        for (cell_width, cell_height) in [(10, 20), (20, 40)] {
            let (size, top) = cell_font(cell_width, cell_height);
            let (advance, line) = (Canvas::text_advance(size), Canvas::text_height(size));
            // One character a cell in, as a terminal grid draws it.
            let draw = |character: char| {
                let mut canvas = Canvas::new(cell_width * 4, cell_height).unwrap();
                canvas.text_sized(cell_width as i32, top as i32, &character.to_string(), size, [255; 4]);
                canvas.into_frame()
            };
            let missing = draw(nowhere);
            for (range, characters) in terminal_characters() {
                for character in characters {
                    let name = format!("{range} {character} U+{:04X} in {cell_width}x{cell_height} cells", u32::from(character));
                    let frame = draw(character);
                    assert!(font_has_glyph(character), "{name}: a face has it");
                    assert_ne!(frame, missing, "{name}: not the missing-glyph box");
                    // The blank braille pattern is the one without ink.
                    let Some((left, ink_top, right, bottom)) = ink(&frame) else {
                        assert_eq!(character, '\u{2800}', "{name}: inked");
                        continue;
                    };
                    if font().lookup_glyph_index(character) != 0 {
                        continue;
                    }
                    // A fallback glyph stays inside its cells and is centred across them.
                    let (cell_left, cell_right) = (cell_width, cell_width + advance * columns(character));
                    assert!(left >= cell_left && right < cell_right && ink_top >= top && bottom < top + line, "{name}: ink {left}..={right} x {ink_top}..={bottom} inside {cell_left}..{cell_right} x {top}..{}", top + line);
                    assert!((left - cell_left).abs_diff(cell_right - 1 - right) <= 1, "{name}: centred, ink {left}..={right} in {cell_left}..{cell_right}");
                }
            }
        }
    }

    #[test]
    fn a_title_tag_draws_a_character_the_font_lacks_from_a_fallback_face() {
        let render_title = |title: &str| {
            let mut canvas = Canvas::new(200, 24).unwrap();
            draw_title_tag(&mut canvas, title, [40, 50, 60], [250, 251, 252], 0, 10, 20);
            canvas.into_frame()
        };
        assert_ne!(render_title("\u{2733} Claude Code"), render_title("\u{10FFFD} Claude Code"));
    }

    #[test]
    fn a_wide_character_takes_two_cells_and_a_zero_width_one_the_font_lacks_none() {
        let advance = Canvas::text_advance(BODY_FONT_PX);
        assert_eq!(Canvas::text_width("a😀b", BODY_FONT_PX), 4 * advance);
        assert_eq!(Canvas::text_width("❤\u{FE0F}", BODY_FONT_PX), advance, "the variation selector takes no cell");
        assert_eq!(Canvas::elide_text("😀😀😀", 4 * advance, BODY_FONT_PX), "😀…");
        let render = |text: &str| {
            let mut canvas = Canvas::new(96, 24).unwrap();
            canvas.text(2, 4, text, [255; 4]);
            canvas.into_frame()
        };
        assert_eq!(render("❤\u{FE0F}b"), render("❤b"), "the variation selector draws nothing");
    }

    /// The generated table sends each character a fallback face has to
    /// that face, the first in fallback order that has it.
    #[test]
    fn the_fallback_table_matches_the_faces() {
        let faces: Vec<&Font> = (0..FACES.len()).map(|face| fallback_face(face).unwrap()).collect();
        for (index, face) in faces.iter().enumerate() {
            for &character in face.chars().keys() {
                if font().lookup_glyph_index(character) != 0 {
                    continue;
                }
                let (found, fallback) = glyph_font(character).unwrap_or_else(|| panic!("{character:?} of {} has a face", FACES[index]));
                assert!(fallback && std::ptr::eq(found, faces[index]), "{character:?} is drawn by {}", FACES[index]);
            }
        }
    }

    /// A tag with a phone grows by the phone and a gap: the phone is drawn
    /// in the text colour at the tag's left, and the title moves right.
    #[test]
    fn a_phone_tag_draws_the_phone_before_the_title() {
        let (accent, ink) = ([40, 50, 60], [250, 251, 252]);
        let plain = title_tag_rect("Terminal", 300, 20, 10, 20).unwrap();
        let phone = title_tag_icon_rect("Terminal", TagIcon::Phone, 300, 20, 10, 20).unwrap();
        assert_eq!((phone.x, phone.y, phone.height), (plain.x, plain.y, plain.height));
        assert!(phone.width > plain.width + 4, "{plain:?} then {phone:?}");
        let render = |icon| {
            let mut canvas = Canvas::new(300, 40).unwrap();
            draw_title_tag_icon(&mut canvas, "Terminal", icon, accent, ink, 20, 10, 20);
            canvas.into_frame()
        };
        let (without, with) = (render(TagIcon::None), render(TagIcon::Phone));
        let inked = |frame: &PixelFrame, x: u32| (phone.y..phone.y + phone.height).filter(|y| {
            let at = ((y * frame.width() + x) * 4) as usize;
            frame.rgba()[at] > 200
        }).count();
        // The phone's left edge: a run of ink down the tag's left padding,
        // where the plain tag has only its fill.
        let edge = phone.x + TITLE_PADDING_X;
        assert!(inked(&with, edge) >= 5, "the phone's side");
        assert_eq!(inked(&without, edge), 0, "no ink there without it");
        // The title is the same text, moved right by the phone's room.
        let shift = phone.width - plain.width;
        let column = |frame: &PixelFrame, x: u32| (phone.y..phone.y + phone.height).map(|y| {
            let at = ((y * frame.width() + x) * 4) as usize;
            frame.rgba()[at..at + 4].to_vec()
        }).collect::<Vec<_>>();
        for x in plain.x + TITLE_PADDING_X..plain.x + plain.width - TITLE_PADDING_X {
            assert_eq!(column(&without, x), column(&with, x + shift), "title column {x}");
        }
    }

    /// The status bar's phone at the user's cells (10x22 px) and twice that:
    /// a body centred in the cell with a pixel clear at each side, whose
    /// screen is cut out (the cell's background shows), with top and bottom
    /// bezels thicker than the sides, solid straight edges; at 20x44 also a
    /// speaker slot and a home dot. The old drawing was a one-pixel outline,
    /// the same all round: a box, not a phone (the user, 2026-10-19: "the
    /// mobile icon needs to be improved").
    #[test]
    fn the_phone_reads_as_a_phone_at_the_users_cells_and_twice_them() {
        use crate::cells::{CellStyle, GraphicCell};
        let style = CellStyle::plain([200, 200, 200], [20, 20, 20]);
        for (cell, speaker) in [((10, 22), false), ((20, 44), true)] {
            let frame = GraphicCell::phone([255, 160, 60, 255], style).raster(cell).unwrap();
            let alpha = |x: u32, y: u32| frame.rgba()[((y * frame.width() + x) * 4 + 3) as usize];
            let columns: Vec<u32> = (0..cell.0).filter(|&x| (0..cell.1).any(|y| alpha(x, y) > 0)).collect();
            let rows: Vec<u32> = (0..cell.1).filter(|&y| (0..cell.0).any(|x| alpha(x, y) > 0)).collect();
            let (left, right) = (columns[0], *columns.last().unwrap());
            let (top, bottom) = (rows[0], *rows.last().unwrap());
            assert!(left >= 1 && right + 1 < cell.0, "{cell:?}: a pixel clear at each side, {left}..{right}");
            assert_eq!(left + right + 1, cell.0, "{cell:?}: centred across");
            assert!((top + bottom + 1).abs_diff(cell.1) <= 1, "{cell:?}: centred down, {top}..{bottom}");
            let (height, width) = (bottom - top + 1, right - left + 1);
            assert!(height * 3 >= cell.1 * 2 - 3 && height * 9 > width * 15, "{cell:?}: {width}x{height}, tall as a phone");
            let (mid_x, mid_y) = ((left + right) / 2, (top + bottom) / 2);
            assert_eq!(alpha(mid_x, mid_y), 0, "{cell:?}: the screen is cut out");
            // Bezel thickness: inked pixels from each edge towards the middle.
            let run = |points: &mut dyn Iterator<Item = (u32, u32)>| points.take_while(|&(x, y)| alpha(x, y) == 255).count();
            let side = run(&mut (left..=right).map(|x| (x, mid_y)));
            let upper = run(&mut (top..=bottom).map(|y| (left + width / 4, y)));
            let lower = run(&mut (top..=bottom).rev().map(|y| (left + width / 4, y)));
            assert!(side >= 1 && upper >= 2 && lower >= 2 && upper > side && lower > side, "{cell:?}: bezels side {side}, top {upper}, bottom {lower}");
            // Straight edges are whole pixels: the middle of each edge is solid.
            assert_eq!([alpha(left, mid_y), alpha(right, mid_y), alpha(mid_x, top), alpha(mid_x, bottom)], [255; 4], "{cell:?}: solid edges");
            let holes = |ys: std::ops::RangeInclusive<u32>| ys.flat_map(|y| (left + 2..right - 1).map(move |x| (x, y))).filter(|&(x, y)| alpha(x, y) < 255).count();
            let (upper, lower) = (upper as u32, lower as u32);
            assert_eq!(holes(top + 1..=top + upper - 1) > 0, speaker, "{cell:?}: speaker slot");
            assert_eq!(holes(bottom + 1 - lower..=bottom - 1) > 0, speaker, "{cell:?}: home dot");
        }
    }
}
