// SPDX-License-Identifier: AGPL-3.0-only
//! Text on the cell grid: one monospace face (JetBrains Mono, vendored, or
//! the family `ZYDRA_WINDOW_FONT` names through `fc-match`), its bold face
//! when fontconfig has one, glyphs rasterised once per (character, bold)
//! with fontdue, and the cell size from the face's own metrics, so every
//! pane is laid out in whole cells of the font it is drawn in. Box-drawing
//! lines and blocks are drawn as rects, so they join across cells whatever
//! the line height. A character the main face lacks takes a face the
//! [`Finder`]'s thread looks up; its cells stay blank until it arrives.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use fontdue::{Font, FontSettings};
use unicode_width::UnicodeWidthChar;

use super::fb::{Fb, PxRect};

/// The text size at scale 1, in px.
pub const DEFAULT_PX: f32 = 13.0;

pub struct Glyph {
    pub xmin: i32,
    pub ymin: i32,
    pub w: u32,
    pub h: u32,
    pub coverage: Vec<u8>,
}

pub struct Fonts {
    regular: Font,
    bold: Option<Font>,
    px: f32,
    /// Cell width and height in device px.
    pub cell: (u32, u32),
    /// Baseline below a cell's top.
    baseline: i32,
    cache: HashMap<(char, bool), Glyph>,
    /// Faces found for characters the main face lacks (emoji, CJK, icons),
    /// each such character's face, and those asked about and not answered.
    fallbacks: Vec<Arc<Face>>,
    fallback_of: HashMap<char, Option<usize>>,
    waiting: HashSet<char>,
    /// None: no other face is looked for (some tests).
    finder: Option<Finder>,
    /// Where the faces came from, for the log.
    pub source: String,
}

impl Fonts {
    /// The faces at `px` device pixels; `wake` runs, on another thread,
    /// when a face was found for a character drawn blank ([`Self::arrived`]).
    pub fn load(px: f32, wake: impl Fn() + Send + 'static) -> Self {
        let (regular, bold, source) = faces();
        Self { finder: Finder::start(installed, wake), ..Self::with(regular, bold, px, source) }
    }

    /// The same faces at another size: the window moved to another scale.
    pub fn resize(&mut self, px: f32) {
        (self.cell, self.baseline) = measure(&self.regular, px);
        self.px = px;
        self.cache.clear();
    }

    /// Takes the faces found since the last call; whether there were any,
    /// so text drawn before can now draw whole.
    pub fn arrived(&mut self) -> bool {
        let Some(finder) = &self.finder else { return false };
        let mut any = false;
        for found in finder.found.try_iter() {
            self.fallbacks.extend(found.new);
            self.waiting.remove(&found.character);
            self.fallback_of.insert(found.character, found.face);
            any |= found.face.is_some();
        }
        any
    }

    /// The vendored face alone (tests: no fontconfig).
    pub fn vendored(px: f32) -> Self {
        Self::with(parse(crate::paint::FONT, 0).expect("the vendored font parses"), None, px, "vendored JetBrains Mono".into())
    }

    fn with(regular: Font, bold: Option<Font>, px: f32, source: String) -> Self {
        let (cell, baseline) = measure(&regular, px);
        Self { regular, bold, px, cell, baseline, cache: HashMap::new(), source, fallbacks: Vec::new(), fallback_of: HashMap::new(), waiting: HashSet::new(), finder: None }
    }

    /// Cells `text` takes.
    pub fn columns(text: &str) -> u32 {
        text.chars().map(|character| character.width().unwrap_or(0) as u32).sum()
    }

    /// `text` on the grid from cell top-left `x`, `y`, at most `cols`
    /// cells; returns the cells used.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, fb: &mut Fb, x: i32, y: i32, text: &str, cols: u32, color: u32, bold: bool, clip: PxRect) -> u32 {
        let (cell_w, cell_h) = self.cell;
        let mut used = 0;
        for character in text.chars() {
            let width = character.width().unwrap_or(0) as u32;
            if width == 0 {
                continue;
            }
            if used + width > cols {
                break;
            }
            let left = x + (used * cell_w) as i32;
            let cell = PxRect::new(left, y, cell_w * width, cell_h);
            if !box_drawing(fb, character, cell, color, clip) && character != ' ' {
                self.glyph(fb, character, bold, left, y, cell.w, color, clip);
            }
            used += width;
        }
        used
    }

    #[allow(clippy::too_many_arguments)]
    fn glyph(&mut self, fb: &mut Fb, character: char, bold: bool, left: i32, top: i32, width: u32, color: u32, clip: PxRect) {
        let bold = bold && self.bold.is_some();
        if !self.cache.contains_key(&(character, bold)) {
            let Some(glyph) = self.rasterize(character, bold, width) else { return };
            self.cache.insert((character, bold), glyph);
        }
        let glyph = &self.cache[&(character, bold)];
        if glyph.w == 0 {
            return;
        }
        // A glyph wider than its cells is centred on them.
        let xmin = if glyph.w > width { (width as i32 - glyph.w as i32) / 2 } else { glyph.xmin };
        let gx = left + xmin;
        let gy = top + self.baseline - glyph.ymin - glyph.h as i32;
        let cells = PxRect::new(left, top, width, self.cell.1).intersect(clip);
        fb.mask(gx, gy, glyph.w, glyph.h, &glyph.coverage, color, cells);
    }

    /// `character` from the main face, else a fallback face shrunk to its
    /// cells; nothing (no box) when no face has it, None while one is
    /// looked for.
    fn rasterize(&mut self, character: char, bold: bool, width: u32) -> Option<Glyph> {
        let empty = Glyph { xmin: 0, ymin: 0, w: 0, h: 0, coverage: Vec::new() };
        let main_has = |font: &Font| font.lookup_glyph_index(character) != 0;
        let fallback = if main_has(if bold { self.bold.as_ref().unwrap_or(&self.regular) } else { &self.regular }) { None } else { Some(self.fallback_face(character)?) };
        let main = if bold { self.bold.as_ref().unwrap_or(&self.regular) } else { &self.regular };
        let font = match fallback {
            None => main,
            Some(Some(index)) => {
                let face = &self.fallbacks[index];
                let Some(natural) = face.draw(character, self.px) else { return Some(empty) };
                let fits = self.fits(width, natural.w, natural.h);
                return Some(if fits < 1.0 { face.draw(character, self.px * fits).unwrap_or(empty) } else { natural });
            }
            Some(None) => return Some(empty),
        };
        let natural = font.metrics(character, self.px);
        let (metrics, coverage) = font.rasterize(character, self.px * self.fits(width, natural.width as u32, natural.height as u32));
        Some(Glyph { xmin: metrics.xmin, ymin: metrics.ymin, w: metrics.width as u32, h: metrics.height as u32, coverage })
    }

    /// How much a `w` x `h` glyph shrinks to fit `width` and the cell's
    /// height, 1 when it does.
    fn fits(&self, width: u32, w: u32, h: u32) -> f32 {
        (width as f32 / w.max(1) as f32).min(self.cell.1 as f32 / h.max(1) as f32).min(1.0)
    }

    /// Looks for a face for a character the GUI's text lacks, as for the
    /// terminals'.
    pub fn want(&mut self, character: char) {
        self.fallback_face(character);
    }

    /// The faces found so far.
    pub fn found(&self) -> &[Arc<Face>] {
        &self.fallbacks
    }

    /// The face for `character`: Some(None) when no face has it, None while
    /// the finder looks.
    fn fallback_face(&mut self, character: char) -> Option<Option<usize>> {
        if let Some(known) = self.fallback_of.get(&character) {
            return Some(*known);
        }
        if let Some(index) = self.fallbacks.iter().position(|face| face.has(character)) {
            self.fallback_of.insert(character, Some(index));
            return Some(Some(index));
        }
        let Some(finder) = &self.finder else { return Some(None) };
        if self.waiting.insert(character) && finder.wanted.send(character).is_err() {
            return Some(None);
        }
        None
    }
}

/// The cell and the baseline of `font` at `px`.
fn measure(font: &Font, px: f32) -> ((u32, u32), i32) {
    let advance = font.metrics('M', px).advance_width;
    let line = font.horizontal_line_metrics(px);
    let (ascent, height) = line.map_or((px, px * 1.2), |line| (line.ascent, line.ascent - line.descent + line.line_gap));
    let cell = (advance.ceil().max(1.0) as u32, height.ceil().max(1.0) as u32);
    let baseline = ((cell.1 as f32 - (height - line.map_or(0.0, |line| line.line_gap))) / 2.0 + ascent).round() as i32;
    (cell, baseline)
}

/// A font file and the face in it.
type Source = (String, u32);

/// A font found for characters the window's own lack. Its glyphs are
/// outlined one by one as they are drawn: a CJK face has 65,000, which
/// fontdue would all lay out when it loads one.
pub struct Face {
    pub bytes: Arc<Vec<u8>>,
    pub index: u32,
}

impl Face {
    fn read((file, index): &Source) -> Option<Self> {
        let face = Self { bytes: Arc::new(std::fs::read(file).ok()?), index: *index };
        face.parsed().is_some().then_some(face)
    }

    /// At its regular weight: a variable font's own default may be its
    /// thinnest.
    fn parsed(&self) -> Option<ttf_parser::Face<'_>> {
        let mut face = ttf_parser::Face::parse(&self.bytes, self.index).ok()?;
        face.set_variation(ttf_parser::Tag::from_bytes(b"wght"), 400.0);
        Some(face)
    }

    fn has(&self, character: char) -> bool {
        self.parsed().is_some_and(|face| face.glyph_index(character).is_some_and(|glyph| glyph.0 != 0))
    }

    fn draw(&self, character: char, px: f32) -> Option<Glyph> {
        let glyph = self.parsed()?.glyph_index(character)?;
        self.draw_glyph(glyph.0, px)
    }

    /// Glyph `id` at `px`; None without an outline (a colour bitmap).
    pub fn draw_glyph(&self, id: u16, px: f32) -> Option<Glyph> {
        use resvg::tiny_skia::{FillRule, Mask, PathBuilder, Transform};
        struct Pen(PathBuilder);
        impl ttf_parser::OutlineBuilder for Pen {
            fn move_to(&mut self, x: f32, y: f32) {
                self.0.move_to(x, y);
            }
            fn line_to(&mut self, x: f32, y: f32) {
                self.0.line_to(x, y);
            }
            fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
                self.0.quad_to(x1, y1, x, y);
            }
            fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
                self.0.cubic_to(x1, y1, x2, y2, x, y);
            }
            fn close(&mut self) {
                self.0.close();
            }
        }
        let face = self.parsed()?;
        let mut pen = Pen(PathBuilder::new());
        let bounds = face.outline_glyph(ttf_parser::GlyphId(id), &mut pen)?;
        let scale = px / f32::from(face.units_per_em());
        let edge = |units: i16| f32::from(units) * scale;
        let (left, bottom) = (edge(bounds.x_min).floor(), edge(bounds.y_min).floor());
        let (w, h) = ((edge(bounds.x_max).ceil() - left) as u32, (edge(bounds.y_max).ceil() - bottom) as u32);
        // A hostile font names no huge picture.
        let mut mask = Mask::new(w, h).filter(|_| w <= 1024 && h <= 1024)?;
        mask.fill_path(&pen.0.finish()?, FillRule::Winding, true, Transform::from_row(scale, 0.0, 0.0, -scale, -left, bottom + h as f32));
        Some(Glyph { xmin: left as i32, ymin: bottom as i32, w, h, coverage: mask.take() })
    }
}

/// A font on this computer and the ranges of characters it has.
struct Installed {
    source: Source,
    covers: Vec<(u32, u32)>,
}

/// The thread that finds faces: asking fontconfig starts a process, and
/// parsing a large face takes a while. The faces found answer for every
/// later character they have, so a page of Chinese asks once.
struct Finder {
    wanted: Sender<char>,
    found: Receiver<Found>,
}

/// The answer for one character: its face's place in the list, and that
/// face when it joins the list with it.
struct Found {
    character: char,
    face: Option<usize>,
    new: Option<Arc<Face>>,
}

impl Finder {
    /// `list` gives the fonts to look in, best first; it runs once, when a
    /// character first needs one.
    fn start(list: impl FnOnce() -> Vec<Installed> + Send + 'static, wake: impl Fn() + Send + 'static) -> Option<Self> {
        let (wanted, asked) = channel::<char>();
        let (answer, found) = channel();
        let run = move || {
            let mut faces: Vec<Arc<Face>> = Vec::new();
            // The window's own UI face first, then what is installed.
            let mut bundled = Some(Face { bytes: Arc::new(super::gui::text::SANS.to_vec()), index: 0 });
            let mut list = Some(list);
            let mut fonts: Vec<Installed> = Vec::new();
            for character in asked {
                let mut new = None;
                let mut face = faces.iter().position(|face| face.has(character));
                if face.is_none() {
                    new = bundled.take_if(|face| face.has(character));
                    if new.is_none() {
                        if let Some(list) = list.take() {
                            fonts = list();
                        }
                        // One that cannot be read is out, one without an
                        // outline there (a colour emoji) is passed over.
                        fonts.retain(|font| {
                            if new.is_some() || !font.covers.iter().any(|&(from, to)| (from..=to).contains(&(character as u32))) {
                                return true;
                            }
                            let Some(face) = Face::read(&font.source) else { return false };
                            if face.draw(character, 16.0).is_some() {
                                new = Some(face);
                                return false;
                            }
                            true
                        });
                    }
                    if new.is_some() {
                        face = Some(faces.len());
                    }
                }
                let new = new.map(Arc::new);
                faces.extend(new.clone());
                if answer.send(Found { character, face, new }).is_err() {
                    return;
                }
                wake();
            }
        };
        std::thread::Builder::new().name("zydra-fonts".into()).spawn(run).ok()?;
        Some(Self { wanted, found })
    }
}

/// Every font fontconfig has, best for a terminal first, with the
/// characters each covers: one `fc-match` answers for all of them.
fn installed() -> Vec<Installed> {
    let Ok(output) = std::process::Command::new("fc-match").args(["-s", "-f", "%{file}\t%{index}\t%{charset}\n", "monospace"]).output() else { return Vec::new() };
    String::from_utf8_lossy(&output.stdout).lines().filter_map(listed).collect()
}

/// One line of [`installed`]: the file, its index, its characters as
/// `20-7e a0-ff 131`.
fn listed(line: &str) -> Option<Installed> {
    let mut fields = line.split('\t');
    // The index's high half names a variable font's instance.
    let source = (fields.next()?.to_owned(), fields.next()?.parse::<u32>().ok()? & 0xffff);
    let covers = fields
        .next()?
        .split(' ')
        .filter_map(|range| {
            let (from, to) = range.split_once('-').unwrap_or((range, range));
            Some((u32::from_str_radix(from, 16).ok()?, u32::from_str_radix(to, 16).ok()?))
        })
        .collect();
    Some(Installed { source, covers })
}

/// Lines, corners and blocks drawn as rects filling the cell: they meet
/// their neighbours exactly.
fn box_drawing(fb: &mut Fb, character: char, cell: PxRect, color: u32, clip: PxRect) -> bool {
    let thin = (cell.h / 16).max(1);
    let heavy = thin * 2;
    let (cx, cy) = (cell.x + (cell.w as i32 - thin as i32) / 2, cell.y + (cell.h as i32 - thin as i32) / 2);
    // Arms: left, right, up, down, each 0 (none), 1 (thin) or 2 (heavy).
    let arms: [u8; 4] = match character {
        '─' => [1, 1, 0, 0],
        '━' => [2, 2, 0, 0],
        '│' => [0, 0, 1, 1],
        '┃' => [0, 0, 2, 2],
        '┌' | '╭' => [0, 1, 0, 1],
        '┐' | '╮' => [1, 0, 0, 1],
        '└' | '╰' => [0, 1, 1, 0],
        '┘' | '╯' => [1, 0, 1, 0],
        '├' => [0, 1, 1, 1],
        '┤' => [1, 0, 1, 1],
        '┬' => [1, 1, 0, 1],
        '┴' => [1, 1, 1, 0],
        '┼' => [1, 1, 1, 1],
        '╴' => [1, 0, 0, 0],
        '╶' => [0, 1, 0, 0],
        '╵' => [0, 0, 1, 0],
        '╷' => [0, 0, 0, 1],
        // Powerline caps (a pill's round ends, the segment arrows): square
        // here, the boxy look; the arrows as the full cell.
        _ if matches!(character, '\u{e0b4}' | '\u{e0b6}') => {
            fb.fill(cell, color, clip);
            return true;
        }
        _ => {
            let block = match character {
                '█' => Some(PxRect::new(cell.x, cell.y, cell.w, cell.h)),
                '▀' => Some(PxRect::new(cell.x, cell.y, cell.w, cell.h / 2)),
                '▄' => Some(PxRect::from_edges(cell.x, cell.y + (cell.h / 2) as i32, cell.right(), cell.bottom())),
                '▌' => Some(PxRect::new(cell.x, cell.y, cell.w / 2, cell.h)),
                '▐' => Some(PxRect::from_edges(cell.x + (cell.w / 2) as i32, cell.y, cell.right(), cell.bottom())),
                '▁'..='▇' => {
                    let eighths = character as u32 - '▁' as u32 + 1;
                    let h = cell.h * eighths / 8;
                    Some(PxRect::new(cell.x, cell.bottom() - h as i32, cell.w, h))
                }
                _ => None,
            };
            return match block {
                Some(rect) => {
                    fb.fill(rect, color, clip);
                    true
                }
                None => false,
            };
        }
    };
    let width = |weight: u8| if weight == 2 { heavy } else { thin };
    let [left, right, up, down] = arms;
    if left > 0 {
        let t = width(left);
        fb.fill(PxRect::from_edges(cell.x, cy, cx + t as i32, cy + t as i32), color, clip);
    }
    if right > 0 {
        let t = width(right);
        fb.fill(PxRect::from_edges(cx, cy, cell.right(), cy + t as i32), color, clip);
    }
    if up > 0 {
        let t = width(up);
        fb.fill(PxRect::from_edges(cx, cell.y, cx + t as i32, cy + t as i32), color, clip);
    }
    if down > 0 {
        let t = width(down);
        fb.fill(PxRect::from_edges(cx, cy, cx + t as i32, cell.bottom()), color, clip);
    }
    true
}

fn parse(bytes: &[u8], collection_index: u32) -> Option<Font> {
    Font::from_bytes(bytes, FontSettings { load_substitutions: false, collection_index, ..FontSettings::default() }).ok()
}

/// The regular and bold faces: the family `ZYDRA_WINDOW_FONT` names (or
/// JetBrains Mono) through `fc-match` when fontconfig has it, else the
/// vendored regular and bold faces.
fn faces() -> (Font, Option<Font>, String) {
    let family = std::env::var("ZYDRA_WINDOW_FONT").ok().filter(|family| !family.trim().is_empty()).unwrap_or_else(|| "JetBrains Mono".into());
    let wanted = family.split_whitespace().collect::<String>().to_lowercase();
    let matched = |style: &str| -> Option<(Font, String)> {
        let output = std::process::Command::new("fc-match").args(["-f", "%{family}\n%{file}", &format!("{family}:{style}")]).output().ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        let (found, file) = text.split_once('\n')?;
        // fc-match always answers; only the family asked for counts.
        if !found.split(',').any(|name| name.split_whitespace().collect::<String>().to_lowercase() == wanted) {
            return None;
        }
        Some((parse(&std::fs::read(file).ok()?, 0)?, file.to_owned()))
    };
    match matched("regular") {
        Some((regular, file)) => {
            let bold = matched("bold").filter(|(_, bold)| *bold != file);
            let source = format!("{file}{}", bold.as_ref().map_or(String::new(), |(_, bold)| format!(" + {bold}")));
            // No bold JetBrains Mono installed: the bundled one.
            let bold = bold.map(|(font, _)| font).or_else(|| (wanted == "jetbrainsmono").then(|| parse(super::gui::text::MONO_BOLD, 0)).flatten());
            (regular, bold, source)
        }
        None => (parse(crate::paint::FONT, 0).expect("the vendored font parses"), parse(super::gui::text::MONO_BOLD, 0), "vendored JetBrains Mono (regular and bold)".into()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    const MATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ui/fallback/NotoSansMath.ttf");

    /// A page of characters neither bundled face has, with a slow search:
    /// painting never waits for it, one search serves them all, the text
    /// draws whole once its face arrived, and a new scale searches nothing
    /// again.
    #[test]
    fn a_page_in_another_script_asks_for_its_face_once_and_never_blocks_the_paint() {
        static SEARCHES: AtomicUsize = AtomicUsize::new(0);
        let (woken, wakes) = channel();
        let search = || {
            SEARCHES.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(400));
            vec![listed("/no/such/font.ttf\t0\t20-7e 1d400-1d7ff").unwrap(), listed(&format!("{MATH}\t262144\t20-7e 2200 1d400-1d7ff")).unwrap()]
        };
        let mut fonts = Fonts::vendored(13.0);
        fonts.finder = Finder::start(search, move || {
            let _ = woken.send(());
        });
        let math = Face::read(&(MATH.to_owned(), 0)).unwrap();
        let page: String = ('\u{1D400}'..='\u{1D4CF}').filter(|character| math.has(*character)).take(60).collect();
        assert_eq!(page.chars().count(), 60);
        let inked = |fonts: &mut Fonts| {
            let mut fb = Fb::new(1200, 40);
            let bounds = fb.bounds();
            fb.fill(bounds, 0, bounds);
            fonts.draw(&mut fb, 0, 0, &page, 120, 0xffff_ffff, false, bounds);
            (0..1200).filter(|x| (0..40).any(|y| fb.get(*x, y) != 0)).count()
        };
        let started = Instant::now();
        assert_eq!(inked(&mut fonts), 0, "blank until the face arrives");
        assert!(started.elapsed() < Duration::from_millis(300), "the paint waited: {:?}", started.elapsed());
        while fonts.fallback_of.len() < 60 {
            wakes.recv_timeout(Duration::from_secs(20)).expect("an answer");
            fonts.arrived();
        }
        assert!(inked(&mut fonts) > 300, "drawn once it is there");
        fonts.resize(26.0);
        assert!(inked(&mut fonts) > 600, "and at another scale at once");
        assert_eq!(SEARCHES.load(Ordering::Relaxed), 1);
        // The chat's text takes the same face.
        let mut text = super::super::gui::text::Text::new();
        let style = super::super::gui::text::Style::sans(20.0, 0xffff_ffff);
        text.line(&page, style);
        assert_eq!(text.missing.len(), 60);
        assert!(text.adopt(fonts.found()));
        let shaped = text.line(&page, style);
        assert!(text.missing.is_empty() && shaped.glyphs.iter().all(|glyph| glyph.id != 0 && glyph.face == 5));
        let mut fb = Fb::new(1200, 40);
        let bounds = fb.bounds();
        fb.fill(bounds, 0, bounds);
        text.draw(&mut fb, &shaped, 0, 0, bounds);
        assert!((0..1200).filter(|x| (0..40).any(|y| fb.get(*x, y) != 0)).count() > 300);
    }
}
