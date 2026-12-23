// SPDX-License-Identifier: AGPL-3.0-only
//! GUI text: runs of styled text shaped and wrapped by parley (harfrust
//! shaping, Unicode line breaking) on the faces the client bundles, Source
//! Sans 3 for prose and labels and JetBrains Mono for code, each falling
//! back on the other for characters it lacks, then on the fonts found on
//! this computer ([`Text::adopt`]). Glyphs are rasterised once
//! per (face, glyph, size) by fontdue. A shaped text is plain data: its
//! lines, its glyphs at their pen positions, underlines, and the caret's
//! and selection's boxes when asked for; it is cached by what was asked.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use fontdue::{Font, FontSettings};
use parley::fontique::{Blob, Collection, CollectionOptions, SourceCache};
use parley::{Affinity, Cursor, FontContext, FontFamily, FontStyle, FontWeight, LayoutContext, LineHeight, OverflowWrap, PositionedLayoutItem, Selection, StyleProperty};

use super::super::fb::{Fb, PxRect};
use super::super::font::Glyph as Raster;

pub const SANS: &[u8] = include_bytes!("../fonts/SourceSans3-Regular.ttf");
pub const SANS_SEMIBOLD: &[u8] = include_bytes!("../fonts/SourceSans3-Semibold.ttf");
pub const SANS_ITALIC: &[u8] = include_bytes!("../fonts/SourceSans3-It.ttf");
pub const MONO_BOLD: &[u8] = include_bytes!("../fonts/JetBrainsMono-Bold.ttf");

const SANS_NAME: &str = "Source Sans 3";
const MONO_NAME: &str = "JetBrains Mono";

/// The faces, in the order their index names them.
fn faces() -> [&'static [u8]; 5] {
    [SANS, SANS_SEMIBOLD, SANS_ITALIC, crate::paint::FONT, MONO_BOLD]
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Family {
    Sans,
    Mono,
}

/// One run's look. `size` in device px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub family: Family,
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub color: u32,
}

impl Style {
    pub fn sans(size: f32, color: u32) -> Self {
        Self { family: Family::Sans, size, bold: false, italic: false, underline: false, color }
    }

    pub fn mono(size: f32, color: u32) -> Self {
        Self { family: Family::Mono, ..Self::sans(size, color) }
    }

    pub fn bold(self) -> Self {
        Self { bold: true, ..self }
    }

    pub fn italic(self) -> Self {
        Self { italic: true, ..self }
    }

    fn key(&self, hasher: &mut DefaultHasher) {
        (self.family, self.size.to_bits(), self.bold, self.italic, self.underline, self.color).hash(hasher);
    }
}

/// A glyph at its pen position (left, baseline) in the text's own px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Glyph {
    pub face: u8,
    pub id: u16,
    pub x: f32,
    pub y: f32,
    pub size: f32,
    pub color: u32,
}

/// A shaped and wrapped text, from its top-left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shaped {
    /// The widest line's advance.
    pub width: f32,
    pub height: f32,
    /// Each line's top, height and advance.
    pub lines: Vec<(f32, f32, f32)>,
    pub glyphs: Vec<Glyph>,
    /// Underlines: x, y, width, thickness, colour.
    pub rules: Vec<(f32, f32, f32, f32, u32)>,
    /// The caret: x, top, height.
    pub caret: Option<(f32, f32, f32)>,
    /// The selection's boxes: x0, y0, x1, y1.
    pub selection: Vec<(f32, f32, f32, f32)>,
    /// What was shaped, and each cluster's place in it, line by line from
    /// left to right: marking text with the pointer.
    pub text: String,
    pub stops: Vec<Stop>,
}

/// A cluster: its line, its left and right edge, its bytes in the text.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stop {
    pub line: u32,
    pub x0: f32,
    pub x1: f32,
    pub from: u32,
    pub to: u32,
}

impl Shaped {
    /// The place in the text nearest to `x`, `y`: before or after the
    /// cluster there, whichever edge is closer.
    pub fn byte_at(&self, x: f32, y: f32) -> usize {
        let line = self.lines.iter().rposition(|&(top, _, _)| top <= y).unwrap_or(0) as u32;
        if y < 0.0 {
            return 0;
        }
        let mut last = 0;
        for stop in self.stops.iter().filter(|stop| stop.line == line) {
            if x < (stop.x0 + stop.x1) / 2.0 {
                return stop.from as usize;
            }
            last = stop.to as usize;
        }
        // Past the line's end: before its line feed.
        last - usize::from(self.text[..last].ends_with('\n'))
    }

    /// The boxes over the bytes `from` to `to`: x0, y0, x1, y1.
    pub fn boxes(&self, from: usize, to: usize) -> Vec<(f32, f32, f32, f32)> {
        let mut boxes: Vec<(u32, (f32, f32, f32, f32))> = Vec::new();
        for stop in self.stops.iter().filter(|stop| (stop.from as usize) < to && stop.to as usize > from) {
            let Some(&(top, height, _)) = self.lines.get(stop.line as usize) else { continue };
            match boxes.last_mut() {
                Some((line, at)) if *line == stop.line && (at.2 - stop.x0).abs() < 0.5 => at.2 = stop.x1,
                _ => boxes.push((stop.line, (stop.x0, top, stop.x1, top + height))),
            }
        }
        boxes.into_iter().map(|(_, at)| at).collect()
    }
}

/// What to shape: the runs, where to wrap (`None`: never), the line height
/// as a multiple of the size, and the caret's and selection's byte offsets.
pub struct Request<'a> {
    pub runs: &'a [(&'a str, Style)],
    pub wrap: Option<f32>,
    pub line_height: f32,
    pub caret: Option<usize>,
    pub selection: Option<(usize, usize)>,
}

impl<'a> Request<'a> {
    pub fn new(runs: &'a [(&'a str, Style)]) -> Self {
        Self { runs, wrap: None, line_height: 1.3, caret: None, selection: None }
    }

    pub fn wrap(self, width: f32) -> Self {
        Self { wrap: Some(width.max(1.0)), ..self }
    }

    pub fn line_height(self, line_height: f32) -> Self {
        Self { line_height, ..self }
    }

    fn key(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        for (text, style) in self.runs {
            text.hash(&mut hasher);
            style.key(&mut hasher);
        }
        (self.wrap.map(f32::to_bits), self.line_height.to_bits(), self.caret, self.selection).hash(&mut hasher);
        hasher.finish()
    }
}

pub struct Text {
    fcx: FontContext,
    lcx: LayoutContext<u32>,
    /// The bundled faces' bytes' addresses, to tell which face a run uses.
    addresses: [usize; 5],
    raster: Vec<Font>,
    glyphs: HashMap<(u8, u16, u32), Raster>,
    shaped: HashMap<u64, Arc<Shaped>>,
    /// Faces found on this computer for what the bundled ones lack, and
    /// their family names; their index in a glyph follows the bundled
    /// ones'.
    found: Vec<Arc<super::super::font::Face>>,
    families: String,
    /// Characters shaped that no face here has.
    pub missing: std::collections::BTreeSet<char>,
}

impl Default for Text {
    fn default() -> Self {
        Self::new()
    }
}

impl Text {
    pub fn new() -> Self {
        let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
        let mut addresses = [0; 5];
        let mut raster = Vec::new();
        for (index, bytes) in faces().into_iter().enumerate() {
            collection.register_fonts(Blob::new(Arc::new(bytes)), None);
            addresses[index] = bytes.as_ptr() as usize;
            // With the substitutions' glyphs: a ligature (Source Sans' f_t) has
            // no character of its own.
            raster.push(Font::from_bytes(bytes, FontSettings { load_substitutions: true, ..FontSettings::default() }).expect("a bundled face parses"));
        }
        Self { fcx: FontContext { collection, source_cache: SourceCache::default() }, lcx: LayoutContext::new(), addresses, raster, glyphs: HashMap::new(), shaped: HashMap::new(), found: Vec::new(), families: String::new(), missing: Default::default() }
    }

    /// Takes the faces found since the last call; whether there were any,
    /// so everything shaped before is shaped again.
    pub fn adopt(&mut self, found: &[Arc<super::super::font::Face>]) -> bool {
        let known = self.found.len();
        for face in &found[known.min(found.len())..] {
            let families = self.fcx.collection.register_fonts(Blob::new(face.bytes.clone()), None);
            for (family, _) in families {
                if let Some(name) = self.fcx.collection.family_name(family) {
                    self.families.push_str(&format!(", \"{}\"", name.replace(['"', '\\'], "")));
                }
            }
            self.found.push(face.clone());
        }
        let any = self.found.len() > known;
        if any {
            self.shaped.clear();
            self.missing.clear();
        }
        any
    }

    /// Shapes and wraps `request`, cached.
    pub fn shape(&mut self, request: &Request) -> Arc<Shaped> {
        let key = request.key();
        if let Some(shaped) = self.shaped.get(&key) {
            return shaped.clone();
        }
        if self.shaped.len() > 4096 {
            self.shaped.clear();
        }
        let shaped = Arc::new(self.layout(request));
        self.shaped.insert(key, shaped.clone());
        shaped
    }

    /// One line of `text` in `style`, unwrapped.
    pub fn line(&mut self, text: &str, style: Style) -> Arc<Shaped> {
        self.shape(&Request::new(&[(text, style)]))
    }

    /// How wide `text` is in `style`, in device px.
    pub fn width(&mut self, text: &str, style: Style) -> f32 {
        self.line(text, style).width
    }

    fn layout(&mut self, request: &Request) -> Shaped {
        let mut text = String::new();
        let mut ranges = Vec::new();
        for (run, style) in request.runs {
            let start = text.len();
            text.push_str(run);
            ranges.push((start..text.len(), *style));
        }
        let first = request.runs.first().map_or(Style::sans(13.0, 0), |(_, style)| *style);
        let family = |family: Family| match family {
            Family::Sans => FontFamily::Source(format!("\"{SANS_NAME}\", \"{MONO_NAME}\"{}", self.families).into()),
            Family::Mono => FontFamily::Source(format!("\"{MONO_NAME}\", \"{SANS_NAME}\"{}", self.families).into()),
        };
        let mut builder = self.lcx.ranged_builder(&mut self.fcx, &text, 1.0, true);
        builder.push_default(StyleProperty::FontSize(first.size));
        builder.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(request.line_height)));
        builder.push_default(family(first.family));
        builder.push_default(StyleProperty::Brush(first.color));
        // A word longer than the line breaks inside it rather than leave the box.
        builder.push_default(StyleProperty::OverflowWrap(OverflowWrap::Anywhere));
        for (range, style) in &ranges {
            builder.push(family(style.family), range.clone());
            builder.push(StyleProperty::FontSize(style.size), range.clone());
            builder.push(StyleProperty::Brush(style.color), range.clone());
            if style.family == Family::Mono {
                // Code as the terminal panes show it: no programming ligatures.
                builder.push(StyleProperty::FontFeatures("\"calt\" 0, \"liga\" 0".into()), range.clone());
            }
            if style.bold {
                builder.push(StyleProperty::FontWeight(if style.family == Family::Mono { FontWeight::BOLD } else { FontWeight::SEMI_BOLD }), range.clone());
            }
            if style.italic {
                builder.push(StyleProperty::FontStyle(FontStyle::Italic), range.clone());
            }
            if style.underline {
                builder.push(StyleProperty::Underline(true), range.clone());
            }
        }
        let mut layout = builder.build(&text);
        layout.break_all_lines(request.wrap);
        let mut shaped = Shaped { height: layout.height(), ..Shaped::default() };
        for (index, line) in layout.lines().enumerate() {
            let metrics = line.metrics();
            let mut x = metrics.offset;
            for cluster in line.runs().flat_map(|run| run.visual_clusters().collect::<Vec<_>>()) {
                let bytes = cluster.text_range();
                shaped.stops.push(Stop { line: index as u32, x0: x, x1: x + cluster.advance(), from: bytes.start as u32, to: bytes.end as u32 });
                x += cluster.advance();
                if cluster.glyphs().any(|glyph| glyph.id == 0) {
                    self.missing.extend(text[bytes].chars().filter(|character| !character.is_control() && !character.is_whitespace()));
                }
            }
            shaped.lines.push((metrics.block_min_coord, metrics.block_max_coord - metrics.block_min_coord, metrics.advance - metrics.hanging_advance));
            shaped.width = shaped.width.max(metrics.advance - metrics.hanging_advance);
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(run) = item else { continue };
                let font = run.run().font();
                let address = font.data.data().as_ptr() as usize;
                let bundled = self.addresses.iter().position(|at| *at == address);
                let face = bundled.or_else(|| self.found.iter().position(|face| face.bytes.as_ptr() as usize == address).map(|index| self.addresses.len() + index)).unwrap_or(0) as u8;
                let size = run.run().font_size();
                let color = run.style().brush;
                for glyph in run.positioned_glyphs() {
                    shaped.glyphs.push(Glyph { face, id: glyph.id as u16, x: glyph.x, y: glyph.y, size, color });
                }
                if run.style().underline.is_some() {
                    let thickness = (size / 14.0).max(1.0);
                    shaped.rules.push((run.offset(), run.baseline() + size * 0.12, run.advance(), thickness, color));
                }
            }
        }
        if let Some(caret) = request.caret {
            let bounds = Cursor::from_byte_index(&layout, caret.min(text.len()), Affinity::Downstream).geometry(&layout, 1.0);
            shaped.caret = Some((bounds.x0 as f32, bounds.y0 as f32, (bounds.y1 - bounds.y0) as f32));
        }
        if let Some((from, to)) = request.selection.filter(|(from, to)| from != to) {
            let anchor = Cursor::from_byte_index(&layout, from.min(text.len()), Affinity::Downstream);
            let focus = Cursor::from_byte_index(&layout, to.min(text.len()), Affinity::Downstream);
            shaped.selection = Selection::new(anchor, focus).geometry(&layout).into_iter().map(|(bounds, _)| (bounds.x0 as f32, bounds.y0 as f32, bounds.x1 as f32, bounds.y1 as f32)).collect();
        }
        shaped.text = text;
        shaped
    }

    /// `shaped` with its top-left at `x`, `y`, inside `clip`.
    pub fn draw(&mut self, fb: &mut Fb, shaped: &Shaped, x: i32, y: i32, clip: PxRect) {
        for &(sx0, sy0, sx1, sy1) in &shaped.selection {
            let rect = PxRect::from_edges(x + sx0.floor() as i32, y + sy0.floor() as i32, x + sx1.ceil() as i32, y + sy1.ceil() as i32);
            fb.blend_fill(rect, super::SELECTION, 110, clip);
        }
        for glyph in &shaped.glyphs {
            let key = (glyph.face, glyph.id, glyph.size.to_bits());
            if !self.glyphs.contains_key(&key) {
                let index = usize::from(glyph.face);
                let raster = match index.checked_sub(self.raster.len()).and_then(|index| self.found.get(index)) {
                    Some(face) => face.draw_glyph(glyph.id, glyph.size).unwrap_or(Raster { xmin: 0, ymin: 0, w: 0, h: 0, coverage: Vec::new() }),
                    // Blank, not the face's box, for what no face has.
                    None if glyph.id == 0 => Raster { xmin: 0, ymin: 0, w: 0, h: 0, coverage: Vec::new() },
                    None => {
                        let (metrics, coverage) = self.raster[index].rasterize_indexed(glyph.id, glyph.size);
                        Raster { xmin: metrics.xmin, ymin: metrics.ymin, w: metrics.width as u32, h: metrics.height as u32, coverage }
                    }
                };
                self.glyphs.insert(key, raster);
            }
            let raster = &self.glyphs[&key];
            if raster.w == 0 {
                continue;
            }
            let gx = x + glyph.x.round() as i32 + raster.xmin;
            let gy = y + glyph.y.round() as i32 - raster.ymin - raster.h as i32;
            fb.mask(gx, gy, raster.w, raster.h, &raster.coverage, glyph.color, clip);
        }
        for &(rx, ry, rw, thickness, color) in &shaped.rules {
            fb.fill(PxRect::new(x + rx.round() as i32, y + ry.round() as i32, rw.round().max(0.0) as u32, thickness.round().max(1.0) as u32), color, clip);
        }
        if let Some((cx, top, height)) = shaped.caret {
            fb.fill(PxRect::new(x + cx.round() as i32, y + top.round() as i32, 1.max((glyph_px(shaped) / 14.0).round() as u32), height.round().max(1.0) as u32), super::CARET, clip);
        }
    }
}

/// The text's size, for the caret's thickness.
fn glyph_px(shaped: &Shaped) -> f32 {
    shaped.lines.first().map_or(14.0, |line| line.1 / 1.3)
}
