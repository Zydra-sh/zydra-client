// SPDX-License-Identifier: AGPL-3.0-only
//! Rich agent output (DESIGN-rich, 2026-12-21): the additions to Markdown
//! an agent writes so the chat shows more than text, and their widgets.
//!
//! - `![caption](src)` alone on its line: a picture, or a video for
//!   `.mp4 .webm .mov .mkv .m4v` ([`media_line`]); the screen says what
//!   agentd made of `src` ([`Shown`]) and the widget leaves room for the
//!   pixels, which the desktop draws over the cells ([`PictureAt`]).
//! - `:name:` of [`ICONS`] outside code: one Nerd Font cell, coloured by
//!   meaning ([`with_icons`], [`recolor`]).
//! - Fenced ` ```chart ` (`label: number` lines, [`chart`]) and ` ```diff `
//!   (a unified diff, drawn by [`crate::parts::diff_view`]).
//!
//! Pipe tables are [`crate::markdown`]'s.

use std::cell::Cell;

use zydra_proto::scene::Role;

use crate::diff::{Change, Hunk, Line};
use crate::layout::*;
use crate::surface::St;
use crate::theme::Theme;
use crate::{Rect, Rgb, Surface};

/// What every agent is told about the dialect (the zydra MCP server's
/// instructions): one paragraph a small local model can follow too.
pub const INSTRUCTIONS: &str = "The chat you answer in is the Zydra desktop's, and it renders Markdown. To show a picture or a short video, put ![caption](path) on its own line, with a path to a file you made or can read (relative to your working directory, absolute, or ~/). .png, .jpg, .webp and .gif show as pictures; .mp4 and .webm play inline, muted. An http(s) URL works too, but the user has to tap it first. Tables in normal Markdown pipe syntax render as real tables. Icons work in text and tables: :check: :x: :warning: :info: :error: :question: :git-branch: :git-commit: :pull-request: :file: :folder: :terminal: :clock: :rocket: :bug: :package: :lock: :star: (an unknown name stays as text). A fenced ```chart block of `label: number` lines draws a bar chart, and a fenced ```diff block shows a coloured diff.";

/// `![caption](src)` on its own line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaRef {
    pub caption: String,
    /// As written: agentd and the chat key the resolved media by it.
    pub src: String,
    pub video: bool,
}

impl MediaRef {
    /// An `http` or `https` URL, fetched only after a click.
    pub fn remote(&self) -> bool {
        let lower = self.src.to_ascii_lowercase();
        lower.starts_with("https://") || lower.starts_with("http://")
    }
}

/// Whether `src` names a video, a picture, or neither, by its extension
/// (a URL's path's); `media:` names an agent's image block.
fn video_of(src: &str) -> Option<bool> {
    if src.starts_with("media:") {
        return Some(false);
    }
    let lower = src.to_ascii_lowercase();
    let path = if lower.starts_with("https://") || lower.starts_with("http://") { lower.split(['?', '#']).next().unwrap_or_default().to_owned() } else { lower };
    match path.rsplit_once('.')?.1 {
        "png" | "jpg" | "jpeg" | "webp" | "gif" => Some(false),
        "mp4" | "webm" | "mov" | "mkv" | "m4v" => Some(true),
        _ => None,
    }
}

/// `![caption](src)` or `![caption](src "title")` filling `line`.
pub fn media_line(line: &str) -> Option<MediaRef> {
    let inner = line.trim().strip_prefix("![")?.strip_suffix(')')?;
    let (caption, target) = inner.split_once("](")?;
    if caption.contains(']') {
        return None;
    }
    let target = target.trim();
    let src = match target.split_once(char::is_whitespace) {
        Some((src, title)) if title.trim().starts_with('"') => src,
        Some(_) => return None,
        None => target,
    };
    let src = src.strip_prefix('<').and_then(|src| src.strip_suffix('>')).unwrap_or(src);
    if src.is_empty() || src.contains(['(', ')']) {
        return None;
    }
    Some(MediaRef { caption: caption.trim().to_owned(), src: src.to_owned(), video: video_of(src)? })
}

/// What an icon's colour says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meaning {
    Plain,
    Accent,
    Ok,
    Warning,
    Danger,
}

/// The icon set: `:name:` to a glyph of Symbols Nerd Font Mono (Nerd Fonts
/// 3), which the guest and the web app ship in `backend/ui/fallback/` and
/// Kitty bundles, and its meaning. Codicons (`nf-cod-*`, VS Code's icons)
/// where they have the icon, else the branch from Devicons and the bolt
/// from Font Awesome. Not Octicons: DejaVu Sans, on most Linux systems,
/// has glyphs of its own at U+F400 to U+F43F, and Kitty takes a system
/// font's glyph before its bundled Nerd Font's.
pub const ICONS: &[(&str, char, Meaning)] = &[
    ("check", '\u{EAB2}', Meaning::Ok),
    ("x", '\u{EA76}', Meaning::Danger),
    ("warning", '\u{EA6C}', Meaning::Warning),
    ("info", '\u{EA74}', Meaning::Accent),
    ("question", '\u{EB32}', Meaning::Plain),
    ("error", '\u{EA87}', Meaning::Danger),
    ("star", '\u{EB59}', Meaning::Warning),
    ("bug", '\u{EAAF}', Meaning::Plain),
    ("git-branch", '\u{E725}', Meaning::Plain),
    ("git-commit", '\u{EAFC}', Meaning::Plain),
    ("git-merge", '\u{EAFE}', Meaning::Plain),
    ("pull-request", '\u{EA64}', Meaning::Plain),
    ("issue", '\u{EB0C}', Meaning::Plain),
    ("file", '\u{EA7B}', Meaning::Plain),
    ("folder", '\u{EA83}', Meaning::Plain),
    ("terminal", '\u{EA85}', Meaning::Plain),
    ("code", '\u{EAC4}', Meaning::Plain),
    ("package", '\u{EB29}', Meaning::Plain),
    ("rocket", '\u{EB44}', Meaning::Plain),
    ("clock", '\u{EB7C}', Meaning::Plain),
    ("calendar", '\u{EAB0}', Meaning::Plain),
    ("lock", '\u{EA75}', Meaning::Plain),
    ("unlock", '\u{EB74}', Meaning::Plain),
    ("key", '\u{EB11}', Meaning::Plain),
    ("shield", '\u{EB53}', Meaning::Plain),
    ("cloud", '\u{EBAA}', Meaning::Plain),
    ("server", '\u{EB50}', Meaning::Plain),
    ("database", '\u{EACE}', Meaning::Plain),
    ("globe", '\u{EB01}', Meaning::Plain),
    ("link", '\u{EB15}', Meaning::Plain),
    ("search", '\u{EA6D}', Meaning::Plain),
    ("gear", '\u{EAF8}', Meaning::Plain),
    ("tools", '\u{EB6D}', Meaning::Plain),
    ("zap", '\u{F0E7}', Meaning::Warning),
    ("flame", '\u{EAF2}', Meaning::Danger),
    ("heart", '\u{EB05}', Meaning::Danger),
    ("eye", '\u{EA70}', Meaning::Plain),
    ("pin", '\u{EB2B}', Meaning::Plain),
    ("tag", '\u{EA66}', Meaning::Plain),
    ("bell", '\u{EAA2}', Meaning::Plain),
    ("mail", '\u{EB1C}', Meaning::Plain),
    ("person", '\u{EA67}', Meaning::Plain),
    ("home", '\u{EB06}', Meaning::Plain),
    ("download", '\u{EAC2}', Meaning::Plain),
    ("upload", '\u{EAC3}', Meaning::Plain),
    ("sync", '\u{EA77}', Meaning::Plain),
    ("play", '\u{EB2C}', Meaning::Ok),
    ("stop", '\u{EAD7}', Meaning::Danger),
    ("dot", '\u{EA71}', Meaning::Accent),
    ("thumbsup", '\u{EB6C}', Meaning::Ok),
    ("thumbsdown", '\u{EB6B}', Meaning::Danger),
    ("light-bulb", '\u{EA61}', Meaning::Warning),
    ("image", '\u{EAEA}', Meaning::Plain),
    ("beaker", '\u{EA79}', Meaning::Plain),
];

/// The meaning of `char` when it is one of [`ICONS`].
pub fn icon_meaning(char: char) -> Option<Meaning> {
    ICONS.iter().find(|(_, glyph, _)| *glyph == char).map(|(_, _, meaning)| *meaning)
}

/// `text` with each `:name:` of [`ICONS`] outside inline code replaced by
/// its glyph; unknown names stay as written.
pub fn with_icons(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut code = false;
    let mut rest = text;
    while let Some(char) = rest.chars().next() {
        if char == '`' {
            code = !code;
        } else if char == ':'
            && !code
            && let Some(end) = rest[1..].find(':')
            && let Some((_, glyph, _)) = ICONS.iter().find(|(name, _, _)| *name == &rest[1..1 + end])
        {
            out.push(*glyph);
            rest = &rest[end + 2..];
            continue;
        }
        out.push(char);
        rest = &rest[char.len_utf8()..];
    }
    out
}

/// `spans` with each icon of [`ICONS`] in its meaning's colour.
pub fn recolor(t: &Theme, spans: Vec<Span>) -> Vec<Span> {
    if !spans.iter().any(|(text, _)| text.chars().any(|char| icon_meaning(char).is_some())) {
        return spans;
    }
    let mut out: Vec<Span> = Vec::new();
    for (text, st) in spans {
        for char in text.chars() {
            let st = match icon_meaning(char) {
                Some(Meaning::Accent) => St { fg: Some(t.accent), ..st },
                Some(Meaning::Ok) => St { fg: Some(t.ok), ..st },
                Some(Meaning::Warning) => St { fg: Some(t.warning), ..st },
                Some(Meaning::Danger) => St { fg: Some(t.danger), ..st },
                Some(Meaning::Plain) | None => st,
            };
            match out.last_mut() {
                Some((last, last_st)) if *last_st == st => last.push(char),
                _ => out.push((char.to_string(), st)),
            }
        }
    }
    out
}

/// One bar of a ```chart block.
#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    pub label: String,
    pub value: f64,
    /// The number as written, then its unit.
    pub shown: String,
}

/// A ```chart block's bars; `None` when a line isn't `label: number`.
pub fn chart(lines: &[String]) -> Option<Vec<Bar>> {
    let mut bars = Vec::new();
    for line in lines.iter().filter(|line| !line.trim().is_empty()) {
        let (label, value) = line.rsplit_once(':')?;
        let value = value.trim();
        let end = value.find(|char: char| !(char.is_ascii_digit() || matches!(char, '.' | '-' | '+' | ','))).unwrap_or(value.len());
        let number: f64 = value[..end].replace(',', "").parse().ok()?;
        if !number.is_finite() || number < 0.0 || label.trim().is_empty() {
            return None;
        }
        bars.push(Bar { label: with_icons(label.trim()), value: number, shown: value.to_owned() });
    }
    (!bars.is_empty()).then_some(bars)
}

/// Eighth blocks, none to seven eighths.
const EIGHTHS: [&str; 8] = ["", "\u{258F}", "\u{258E}", "\u{258D}", "\u{258C}", "\u{258B}", "\u{258A}", "\u{2589}"];

/// A chart's bars, laid out at the width they get: the label, the bar in
/// eighths scaled to the largest value, the value as written.
pub fn bars<'a>(t: &Theme, bars: &[Bar]) -> El<'a> {
    struct Bars {
        bars: Vec<Bar>,
        text: Rgb,
        /// Each bar's colour, in turn: neighbours never share one.
        shades: Vec<Rgb>,
        muted: Rgb,
    }
    impl W for Bars {
        fn height(&self, _: u16) -> u32 {
            // A blank row between bars, so they never run together.
            count(self.bars.len()).saturating_mul(2).saturating_sub(1)
        }
        fn paint(&self, s: &mut Surface, r: Rect) {
            let width = r.w;
            let label = self.bars.iter().map(|bar| tw(&bar.label)).max().unwrap_or(0).min(width / 3);
            let value = self.bars.iter().map(|bar| tw(&bar.shown)).max().unwrap_or(0).min(width / 4);
            let track = width.saturating_sub(label + value + 2);
            let largest = self.bars.iter().map(|bar| bar.value).fold(0.0, f64::max);
            for (index, bar) in self.bars.iter().enumerate() {
                let y = r.y + 2 * index as i32;
                s.put(r.x, y, &bar.label, St::fg(self.text), label);
                let eighths = if largest > 0.0 { (bar.value / largest * f64::from(track) * 8.0).round() as usize } else { 0 }.min(usize::from(track) * 8);
                let drawn = format!("{}{}", "\u{2588}".repeat(eighths / 8), EIGHTHS[eighths % 8]);
                s.put(r.x + i32::from(label) + 1, y, &drawn, St::fg(self.shades[index % self.shades.len()]), track);
                let shown_width = tw(&bar.shown).min(value);
                s.put(r.right() - i32::from(shown_width), y, &bar.shown, St::fg(self.muted), value);
            }
        }
    }
    Box::new(Bars { bars: bars.to_vec(), text: t.text, shades: vec![t.accent, t.ok, t.warning, t.keyword, t.string, t.number, t.func], muted: t.muted })
}

/// A unified diff's text as its file's path and hunks, line numbers from
/// the `@@` heads; lines before the first head are the file names.
pub fn unified(lines: &[String]) -> (String, Vec<Hunk>) {
    let mut path = String::new();
    let mut hunks: Vec<Hunk> = Vec::new();
    let (mut old, mut new) = (1usize, 1usize);
    for text in lines {
        if let Some(rest) = text.strip_prefix("@@") {
            // "@@ -12,3 +12,4 @@ …"
            let number = |mark: char| rest.split_whitespace().find_map(|part| part.strip_prefix(mark)).and_then(|part| part.split(',').next()?.parse().ok());
            old = number('-').unwrap_or(1);
            new = number('+').unwrap_or(1);
            hunks.push(Vec::new());
            continue;
        }
        if hunks.is_empty() {
            if let Some(name) = text.strip_prefix("+++ ") {
                path = name.trim().trim_start_matches("b/").to_owned();
            } else if path.is_empty()
                && let Some(name) = text.strip_prefix("--- ")
            {
                path = name.trim().trim_start_matches("a/").to_owned();
            }
            if text.starts_with("+++") || text.starts_with("---") || text.starts_with("diff ") || text.starts_with("index ") {
                continue;
            }
            hunks.push(Vec::new());
        }
        let hunk = hunks.last_mut().expect("a hunk");
        let (change, body) = match text.chars().next() {
            Some('+') => (Change::Add, &text[1..]),
            Some('-') => (Change::Del, &text[1..]),
            Some(' ') => (Change::Same, &text[1..]),
            _ => (Change::Same, text.as_str()),
        };
        let line = Line { change, old: (change != Change::Add).then_some(old), new: (change != Change::Del).then_some(new), text: body.to_owned(), lit: Vec::new() };
        old = old.saturating_add(usize::from(change != Change::Add));
        new = new.saturating_add(usize::from(change != Change::Del));
        hunk.push(line);
    }
    (path, hunks)
}

/// A cell's pixels when the desktop doesn't say: the owner's Kitty.
pub const CELL: (u16, u16) = (13, 29);
/// The tallest a picture in the chat is, in rows.
pub const MAX_ROWS: u16 = 20;
/// A picture is never drawn wider than this many of its own pixels per
/// pixel of the screen (a small icon stays small).
const MAX_UPSCALE: u64 = 2;

/// The size in cells of a `width` by `height` picture in a column `room`
/// cells wide and at most `max_rows` tall: as wide as the room (never
/// past [`MAX_UPSCALE`]), its height by its aspect.
pub fn cells_of(width: u32, height: u32, room: u16, max_rows: u16, cell: (u16, u16)) -> (u16, u16) {
    let (cell_width, cell_height) = (u64::from(cell.0.max(1)), u64::from(cell.1.max(1)));
    let (width, height) = (u64::from(width.max(1)), u64::from(height.max(1)));
    let mut shown_width = (u64::from(room) * cell_width).min(width * MAX_UPSCALE);
    let mut shown_height = shown_width * height / width;
    if shown_height > u64::from(max_rows.max(1)) * cell_height {
        shown_height = u64::from(max_rows.max(1)) * cell_height;
        shown_width = shown_height * width / height;
    }
    let cols = shown_width.div_ceil(cell_width).clamp(1, u64::from(room.max(1)));
    let rows = shown_height.div_ceil(cell_height).clamp(1, u64::from(max_rows.max(1)));
    (cols as u16, rows as u16)
}

/// What the screen knows of a picture `src`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    /// agentd hasn't said yet, or decodes it.
    Pending,
    Ready { width: u32, height: u32, moving: bool, playing: bool },
    /// A URL: fetched after a click on its Load button, from `host`.
    Remote { host: String },
    /// Its decoded copy was dropped for newer ones: a click decodes it again.
    Dropped,
    /// Refused or failed: why.
    Failed { note: String },
}

/// A picture as painted: the part that shows, in the surface's cells, its
/// whole height in rows and how many of them are above (scrolled off), and
/// the key (its click action) the screen knows it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PictureAt {
    pub rect: Rect,
    pub rows: u16,
    pub skip: u16,
    pub key: u32,
}

/// What drawing pictures needs from the screen: what each `src` came to,
/// and the click action of the `n`th picture of the text.
pub struct Pictures<'a> {
    pub shown: &'a dyn Fn(&str) -> Shown,
    pub action: &'a dyn Fn(usize) -> u32,
    /// Pictures drawn so far in this text.
    pub count: Cell<usize>,
}

/// The picture of `media` (alone on its line): with no screen to ask, a
/// line saying what it is.
pub fn media<'a>(t: &Theme, media: &MediaRef, pictures: Option<&Pictures<'_>>) -> El<'a> {
    let mark = if media.video { "\u{25B6}" } else { "\u{25A3}" };
    let caption = if media.caption.is_empty() { media.src.clone() } else { media.caption.clone() };
    let muted = St::fg(t.muted);
    let face = St { fg: Some(t.segment_text), bg: Some(t.segment), bold: true, italic: false, underline: false };
    let Some(pictures) = pictures else {
        return line(vec![sp(format!("{mark} {caption}"), muted)]);
    };
    let action = (pictures.action)(pictures.count.get());
    pictures.count.set(pictures.count.get() + 1);
    match (pictures.shown)(&media.src) {
        Shown::Ready { width, height, moving, playing } => {
            // Material Design's pause and play circles (Symbols Nerd Font
            // Mono too): Codicons has only a debugger's two bars for pause.
            let hint = match (moving, playing) {
                (false, _) => "click to open",
                (true, true) => "\u{F03E5} click to pause",
                (true, false) => "\u{F040C} click to play",
            };
            let picture: El<'a> = Box::new(Picture { width, height, key: action, substitute: format!("{mark} {caption}"), muted: t.muted });
            col(vec![auto(picture), auto(line(vec![sp(caption, muted.italic()), sp("  ", muted), sp(hint, muted)]))])
        }
        Shown::Remote { host } => {
            // The whole host shows, on more rows if it takes them: cut at the
            // edge, `good.example.evil.example` reads as another one's.
            let what = if media.video { "video" } else { "image" };
            let words = vec![sp(format!(" \u{EAC2} Load {what} from {host} "), face)];
            let button = click(action, Role::DEFAULT, Box::new(Fit { one: line(words.clone()), many: frame(Box::new(Text::new(vec![words], Wrap::Words, 3))).bg(t.segment).el() }));
            col(vec![auto(button), auto(line(vec![sp(caption, muted.italic())]))])
        }
        Shown::Dropped => {
            let what = if media.video { "video" } else { "image" };
            let button = click(action, Role::DEFAULT, line(vec![sp(format!(" \u{EA77} Show {what} again "), face)]));
            col(vec![auto(button), auto(line(vec![sp(caption, muted.italic())]))])
        }
        Shown::Failed { note } => col(vec![auto(line(vec![sp(format!("{mark} {caption}: {note}"), muted)])), auto(line(vec![sp(media.src.clone(), muted)]))]),
        Shown::Pending => line(vec![sp(format!("{mark} {caption} \u{2026}"), muted)]),
    }
}

/// Room for a picture's pixels: as wide as it gets, as tall as its
/// aspect; its text substitute on its first row for terminals without
/// pixels, a click target over it, and the part that shows recorded on the
/// surface for the desktop to draw.
struct Picture {
    width: u32,
    height: u32,
    key: u32,
    substitute: String,
    muted: Rgb,
}

impl W for Picture {
    fn height(&self, w: u16) -> u32 {
        cells_of(self.width, self.height, w, MAX_ROWS, CELL).1.into()
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let (cols, rows) = cells_of(self.width, self.height, r.w, MAX_ROWS, CELL);
        let whole = Rect::new(r.x, r.y, cols, rows.into());
        s.put(r.x, r.y, &self.substitute, St::fg(self.muted), cols);
        s.target(whole, self.key, Role::PLAIN);
        let shown = s.clip().intersect(&whole);
        if !shown.is_empty() {
            s.pictures.push(PictureAt { rect: shown, rows, skip: (shown.y - whole.y) as u16, key: self.key });
        }
    }
}

#[cfg(test)]
mod tests;
