// SPDX-License-Identifier: AGPL-3.0-only
//! Widgets and their layout on the cell grid. A widget says how wide it
//! would like to be ([`W::width`]) and how tall it is at a width
//! ([`W::height`]); rows and columns hand out their room by `Auto`, `Px`
//! and `Fill`, and every child paints clipped to its own rect.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use unicode_segmentation::UnicodeSegmentation as _;
use zydra_proto::scene::Role;

use crate::surface::{Extent, Focus, Rect, Rgb, St, Surface};

/// A widget: measured height-for-width, then painted into a rect.
pub trait W {
    /// The columns it wants when nothing constrains it (a row's `Auto`).
    fn width(&self) -> u16 {
        0
    }
    /// The rows it takes at width `w`: more than a `u16`, for a long chat.
    fn height(&self, w: u16) -> u32;
    fn paint(&self, s: &mut Surface, r: Rect);
}

pub type El<'a> = Box<dyn W + 'a>;

/// How a child of a row or a column is sized along the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sz {
    /// What the child wants: in a column its height at the width, in a
    /// row its natural width.
    Auto,
    /// Exactly this many cells.
    Px(u16),
    /// A share of what is left, by weight.
    Fill(u16),
}

fn sum(sizes: impl IntoIterator<Item = u16>) -> u16 {
    sizes.into_iter().fold(0u16, u16::saturating_add)
}

fn gaps(gap: u16, n: usize) -> u16 {
    gap.saturating_mul(u16::try_from(n.saturating_sub(1)).unwrap_or(u16::MAX))
}

/// The rows of a stack: a long chat's go past a `u16`.
fn sum_rows(sizes: impl IntoIterator<Item = u32>) -> u32 {
    sizes.into_iter().fold(0u32, u32::saturating_add)
}

fn gap_rows(gap: u16, n: usize) -> u32 {
    u32::from(gap).saturating_mul(count(n.saturating_sub(1)))
}

/// A length as rows.
pub fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// `y` moved down by `rows`.
pub fn down(y: i32, rows: u32) -> i32 {
    y.saturating_add_unsigned(rows)
}

/// `left` shared by weight: the last fill takes the rounding.
fn shares(items: &[Sz], left: u32) -> Vec<u32> {
    let (weights, left): (u64, u64) = (items.iter().map(|sz| if let Sz::Fill(f) = sz { u64::from(*f) } else { 0 }).sum(), left.into());
    let (mut given, mut seen) = (0u64, 0u64);
    items
        .iter()
        .map(|sz| match sz {
            Sz::Fill(f) => {
                seen += u64::from(*f);
                let share = if seen == weights { left - given } else { left * u64::from(*f) / weights.max(1) };
                given += share;
                share as u32
            }
            _ => 0,
        })
        .collect()
}

/// Children top to bottom.
pub struct Col<'a> {
    pub items: Vec<(Sz, El<'a>)>,
    pub gap: u16,
}

impl Col<'_> {
    /// Each child's height at width `w`; with `h`, fills share what the
    /// others leave of it, else they take their own height.
    fn sizes(&self, w: u16, h: Option<u32>) -> Vec<u32> {
        let fixed: Vec<Option<u32>> = self
            .items
            .iter()
            .map(|(sz, el)| match sz {
                Sz::Auto => Some(el.height(w)),
                Sz::Px(n) => Some(u32::from(*n)),
                Sz::Fill(_) if h.is_none() => Some(el.height(w)),
                Sz::Fill(_) => None,
            })
            .collect();
        let taken = sum_rows(fixed.iter().flatten().copied()).saturating_add(gap_rows(self.gap, self.items.len()));
        let left = h.map_or(0, |h| h.saturating_sub(taken));
        let kinds: Vec<Sz> = self.items.iter().map(|(sz, _)| *sz).collect();
        let shared = shares(&kinds, left);
        fixed.iter().zip(shared).map(|(fixed, share)| fixed.unwrap_or(share)).collect()
    }
}

impl W for Col<'_> {
    fn width(&self) -> u16 {
        self.items.iter().map(|(sz, el)| if let Sz::Px(_) = sz { el.width() } else { el.width() }).max().unwrap_or(0)
    }

    fn height(&self, w: u16) -> u32 {
        sum_rows(self.sizes(w, None)).saturating_add(gap_rows(self.gap, self.items.len()))
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let mut y = r.y;
        for ((_, el), h) in self.items.iter().zip(self.sizes(r.w, Some(r.h))) {
            let at = Rect::new(r.x, y, r.w, h);
            // Below the clip: nothing more shows.
            if y >= s.clip().bottom() {
                break;
            }
            if at.overlaps(&s.clip()) {
                s.push_clip(at);
                el.paint(s, at);
                s.pop_clip();
            }
            y = down(y, h).saturating_add(i32::from(self.gap));
        }
    }
}

/// Children left to right, top-aligned. A row never hands out more than
/// its width: the last children shrink.
pub struct Row<'a> {
    pub items: Vec<(Sz, El<'a>)>,
    pub gap: u16,
}

impl Row<'_> {
    fn sizes(&self, w: u16) -> Vec<u16> {
        let fixed = sum(self.items.iter().map(|(sz, el)| match sz {
            Sz::Auto => el.width(),
            Sz::Px(n) => *n,
            Sz::Fill(_) => 0,
        }))
        .saturating_add(gaps(self.gap, self.items.len()));
        let kinds: Vec<Sz> = self.items.iter().map(|(sz, _)| *sz).collect();
        let shared = shares(&kinds, w.saturating_sub(fixed).into());
        let mut room = w;
        self.items
            .iter()
            .zip(shared)
            .map(|((sz, el), share)| {
                let want = match sz {
                    Sz::Auto => el.width(),
                    Sz::Px(n) => *n,
                    Sz::Fill(_) => share as u16,
                };
                let got = want.min(room);
                room = room.saturating_sub(got.saturating_add(self.gap));
                got
            })
            .collect()
    }
}

impl W for Row<'_> {
    fn width(&self) -> u16 {
        sum(self.items.iter().map(|(sz, el)| if let Sz::Px(n) = sz { *n } else { el.width() })).saturating_add(gaps(self.gap, self.items.len()))
    }

    fn height(&self, w: u16) -> u32 {
        self.items.iter().zip(self.sizes(w)).map(|((_, el), cw)| el.height(cw)).max().unwrap_or(0)
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let mut x = r.x;
        for ((_, el), w) in self.items.iter().zip(self.sizes(r.w)) {
            let at = Rect::new(x, r.y, w, r.h);
            if w > 0 {
                s.push_clip(at);
                el.paint(s, at);
                s.pop_clip();
            }
            x = x.saturating_add(i32::from(w)).saturating_add(i32::from(self.gap));
        }
    }
}

/// A box's outline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Border {
    None,
    /// A bar down the left side: `▎` thin, `│` a hairline, `┃` heavy.
    Edge(Rgb, &'static str),
    /// `╭─╮│╰─╯` in this colour.
    Round(Rgb),
}

/// Padding, a background and a border around one child.
pub struct Frame<'a> {
    pub child: El<'a>,
    /// Top, right, bottom, left.
    pub pad: [u16; 4],
    pub bg: Option<Rgb>,
    pub border: Border,
    /// A chip on a rounded border's top edge.
    pub title: Option<(String, St)>,
    /// A click target over the whole frame.
    pub action: Option<(u32, Role)>,
}

impl Frame<'_> {
    fn chrome(&self) -> [u16; 4] {
        let [t, r, b, l] = self.pad;
        match self.border {
            Border::None => [t, r, b, l],
            Border::Edge(..) => [t, r, b, l.saturating_add(1)],
            Border::Round(_) => [t.saturating_add(1), r.saturating_add(1), b.saturating_add(1), l.saturating_add(1)],
        }
    }
}

impl W for Frame<'_> {
    fn width(&self) -> u16 {
        let [_, r, _, l] = self.chrome();
        self.child.width().saturating_add(r).saturating_add(l)
    }

    fn height(&self, w: u16) -> u32 {
        let [t, r, b, l] = self.chrome();
        self.child.height(w.saturating_sub(r.saturating_add(l))).saturating_add(u32::from(t) + u32::from(b))
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        if let Some(bg) = self.bg {
            s.fill(r, bg);
        }
        match self.border {
            Border::None => {}
            Border::Edge(color, glyph) => {
                for y in r.y..r.bottom() {
                    s.put(r.x, y, glyph, St::fg(color), 1);
                }
            }
            Border::Round(color) if r.w >= 2 && r.h >= 2 => {
                let st = St::fg(color);
                let inner = r.w - 2;
                let rule = "\u{2500}".repeat(usize::from(inner));
                s.put(r.x, r.y, "\u{256D}", st, 1);
                s.put(r.x + 1, r.y, &rule, st, inner);
                s.put(r.right() - 1, r.y, "\u{256E}", st, 1);
                for y in r.y + 1..r.bottom() - 1 {
                    s.put(r.x, y, "\u{2502}", st, 1);
                    s.put(r.right() - 1, y, "\u{2502}", st, 1);
                }
                s.put(r.x, r.bottom() - 1, "\u{2570}", st, 1);
                s.put(r.x + 1, r.bottom() - 1, &rule, st, inner);
                s.put(r.right() - 1, r.bottom() - 1, "\u{256F}", st, 1);
                if let Some((text, tst)) = &self.title {
                    s.put(r.x + 2, r.y, text, *tst, inner.saturating_sub(2));
                }
            }
            Border::Round(_) => {}
        }
        if let Some((action, role)) = self.action {
            s.target(r, action, role);
        }
        let [t, rr, b, l] = self.chrome();
        let inner = r.inset(t, rr, b, l);
        s.push_clip(inner);
        self.child.paint(s, inner);
        s.pop_clip();
    }
}

/// Where a scroll region is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pin {
    /// This many rows scrolled down from the top.
    Top(u32),
    /// This many rows scrolled up from the bottom: a transcript, a log.
    Bottom(u32),
}

/// A viewport on a taller child. With a `thumb`, its last column shows
/// where it is when the child is taller. It reports how far it scrolls
/// under `key`, so the state clamps what the wheel and the keys ask.
pub struct Scroll<'a> {
    pub child: El<'a>,
    pub key: u64,
    pub pin: Pin,
    pub thumb: Option<Rgb>,
}

impl Scroll<'_> {
    fn inner(&self, w: u16) -> u16 {
        if self.thumb.is_some() { w.saturating_sub(1) } else { w }
    }
}

/// Paints `child` into `r`, scrolled as `pin` says, and reports under `key`
/// how far it scrolls. A `thumb` takes the last column.
pub fn viewport(s: &mut Surface, r: Rect, child: &dyn W, key: u64, pin: Pin, thumb: Option<Rgb>) {
    let inner = if thumb.is_some() { r.w.saturating_sub(1) } else { r.w };
    // Rows are `i32` once placed.
    let full = child.height(inner).min(i32::MAX as u32);
    let most = full.saturating_sub(r.h);
    let offset = match pin {
        Pin::Top(n) => n.min(most),
        Pin::Bottom(n) => most - n.min(most),
    };
    s.scrolls.push((key, Extent { most, shown: r.h, at: offset }));
    s.push_clip(r);
    child.paint(s, Rect::new(r.x, r.y.saturating_sub_unsigned(offset), inner, full.max(r.h)));
    if let Some(thumb) = thumb
        && full > r.h
        && r.h > 0
    {
        let h = u64::from(r.h);
        let size = (h * h / u64::from(full)).max(1);
        let top = (h - size) * u64::from(offset) / u64::from(most.max(1));
        for y in top..top + size {
            s.put(r.right() - 1, down(r.y, y as u32), "\u{2590}", St::fg(thumb), 1);
        }
    }
    s.pop_clip();
}

impl W for Scroll<'_> {
    fn width(&self) -> u16 {
        self.child.width().saturating_add(u16::from(self.thumb.is_some()))
    }

    fn height(&self, w: u16) -> u32 {
        self.child.height(self.inner(w))
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        viewport(s, r, &*self.child, self.key, self.pin, self.thumb);
    }
}

/// Heights by (key, revision, width), kept across frames so a long list
/// measures only what changed. Shared by clones of the state that owns
/// it.
#[derive(Clone, Default)]
pub struct Heights(Arc<Mutex<HashMap<(u64, u64, u16), u32>>>);

/// Entries kept before the cache starts over.
const HEIGHTS_KEPT: usize = 16 * 1024;

impl Heights {
    fn get(&self, key: (u64, u64, u16), measure: impl FnOnce() -> u32) -> u32 {
        if let Some(h) = self.0.lock().map(|map| map.get(&key).copied()).ok().flatten() {
            return h;
        }
        let h = measure();
        if let Ok(mut map) = self.0.lock() {
            if map.len() >= HEIGHTS_KEPT {
                map.clear();
            }
            map.insert(key, h);
        }
        h
    }

    /// How many heights it holds.
    pub fn len(&self) -> usize {
        self.0.lock().map_or(0, |map| map.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl std::fmt::Debug for Heights {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Heights({})", self.len())
    }
}

impl PartialEq for Heights {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Heights {}

/// One entry of a [`List`]: built only when measured without a cached
/// height or when it shows.
pub struct Lazy<'a> {
    /// A stable key and a revision that changes with what it shows.
    pub key: (u64, u64),
    pub build: Box<dyn Fn() -> El<'a> + 'a>,
}

/// Entries top to bottom, each built only when it shows; heights come
/// from the cache by key, revision and width. Inside a [`Scroll`] a
/// 2,000-entry transcript costs one cached sum per frame and the build of
/// the entries on screen.
pub struct List<'a> {
    pub items: Vec<Lazy<'a>>,
    pub gap: u16,
    pub heights: Heights,
}

impl List<'_> {
    fn heights(&self, w: u16) -> Vec<u32> {
        self.items.iter().map(|item| self.heights.get((item.key.0, item.key.1, w), || (item.build)().height(w))).collect()
    }
}

impl W for List<'_> {
    fn height(&self, w: u16) -> u32 {
        sum_rows(self.heights(w)).saturating_add(gap_rows(self.gap, self.items.len()))
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let mut y = r.y;
        for (item, h) in self.items.iter().zip(self.heights(r.w)) {
            let at = Rect::new(r.x, y, r.w, h);
            if y >= s.clip().bottom() {
                break;
            }
            if at.overlaps(&s.clip()) {
                s.push_clip(at);
                (item.build)().paint(s, at);
                s.pop_clip();
            }
            y = down(y, h).saturating_add(i32::from(self.gap));
        }
    }
}

/// One styled run of text.
pub type Span = (String, St);

/// What a line longer than the width does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrap {
    /// Breaks at spaces (inside a word longer than the width), the rows
    /// after the first indented by `hang`.
    Words,
    /// Cut, ending in `…`.
    Elide,
}

/// Lines of styled spans.
pub struct Text {
    lines: Vec<Vec<Span>>,
    wrap: Wrap,
    hang: u16,
    right: bool,
    /// The lines wrapped at the last width asked for: a layout measures a
    /// text a few times before it paints it.
    wrapped: std::cell::RefCell<Option<(u16, std::rc::Rc<[Vec<Span>]>)>>,
}

pub fn spans_width(spans: &[Span]) -> u16 {
    sum(spans.iter().map(|(t, _)| tw(t)))
}

/// Columns of plain text, as [`Surface::put`] draws it.
pub fn tw(s: &str) -> u16 {
    if s.bytes().all(|byte| (0x20..=0x7E).contains(&byte)) {
        return u16::try_from(s.len()).unwrap_or(u16::MAX);
    }
    sum(s.graphemes(true).map(|g| crate::surface::drawn(g).1))
}

/// `text` in pieces of at most `w` columns, broken between any two
/// graphemes, spaces kept: nothing of it is left out.
pub fn chunks(text: &str, w: u16) -> Vec<std::ops::Range<usize>> {
    let w = w.max(2);
    if text.is_empty() {
        return vec![0..0];
    }
    let mut out = Vec::new();
    let (mut start, mut used) = (0, 0u16);
    for (at, g) in text.grapheme_indices(true) {
        let cols = crate::surface::drawn(g).1.min(w);
        if used + cols > w {
            out.push(start..at);
            (start, used) = (at, 0);
        }
        used += cols;
    }
    out.push(start..text.len());
    out
}

fn push_span(row: &mut Vec<Span>, text: &str, st: St) {
    match row.last_mut() {
        Some((t, last)) if *last == st => t.push_str(text),
        _ => row.push((text.to_owned(), st)),
    }
}

/// `line` broken into rows of at most `w` columns at spaces, a word
/// longer than a row broken by graphemes, the rows after the first
/// starting `hang` columns in. Spaces at a break are dropped.
pub fn wrap(line: &[Span], w: u16, hang: u16) -> Vec<Vec<Span>> {
    let w = w.max(1);
    let hang = if hang >= w { 0 } else { hang };
    if spans_width(line) <= w {
        return vec![line.to_vec()];
    }
    let mut out = Vec::new();
    let mut row: Vec<Span> = Vec::new();
    let mut used = 0u16;
    let room = w;
    // Trailing spaces go: they would count past the width, and cut the row.
    fn trim(row: &mut Vec<Span>) {
        while let Some((t, _)) = row.last_mut() {
            let trimmed = t.trim_end_matches(' ').len();
            if trimmed == 0 {
                row.pop();
            } else {
                t.truncate(trimmed);
                break;
            }
        }
    }
    fn break_row(out: &mut Vec<Vec<Span>>, row: &mut Vec<Span>, used: &mut u16, hang: u16) {
        trim(row);
        out.push(std::mem::take(row));
        if hang > 0 {
            row.push((" ".repeat(usize::from(hang)), St::default()));
        }
        *used = hang;
    }
    for (text, st) in line {
        for word in text.split_inclusive(' ') {
            let bare = word.trim_end_matches(' ');
            let ww = tw(bare);
            if used > hang && used.saturating_add(ww) > room {
                break_row(&mut out, &mut row, &mut used, hang);
            }
            if used == hang && bare.is_empty() && !out.is_empty() {
                continue;
            }
            if used.saturating_add(ww) <= room {
                push_span(&mut row, word, *st);
                used = used.saturating_add(tw(word));
                continue;
            }
            // Longer than a whole row: by graphemes.
            for g in word.graphemes(true) {
                let gw = tw(g);
                if used.saturating_add(gw) > room && used > hang {
                    break_row(&mut out, &mut row, &mut used, hang);
                    if g == " " {
                        continue;
                    }
                }
                push_span(&mut row, g, *st);
                used = used.saturating_add(gw);
            }
        }
    }
    if row.iter().any(|(t, _)| !t.trim().is_empty()) || out.is_empty() {
        trim(&mut row);
        out.push(row);
    }
    out
}

impl Text {
    pub fn new(lines: Vec<Vec<Span>>, wrap: Wrap, hang: u16) -> Self {
        Self { lines, wrap, hang, right: false, wrapped: Default::default() }
    }

    fn wrapped(&self, w: u16) -> std::rc::Rc<[Vec<Span>]> {
        if let Some((at, rows)) = &*self.wrapped.borrow()
            && *at == w
        {
            return rows.clone();
        }
        let rows: std::rc::Rc<[Vec<Span>]> = self.lines.iter().flat_map(|line| wrap(line, w, self.hang)).collect();
        *self.wrapped.borrow_mut() = Some((w, rows.clone()));
        rows
    }
}

impl W for Text {
    fn width(&self) -> u16 {
        self.lines.iter().map(|l| spans_width(l)).max().unwrap_or(0)
    }

    fn height(&self, w: u16) -> u32 {
        match self.wrap {
            Wrap::Elide => count(self.lines.len()),
            Wrap::Words => count(self.wrapped(w).len()),
        }
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let wrapped = (self.wrap == Wrap::Words).then(|| self.wrapped(r.w));
        let rows = wrapped.as_deref().unwrap_or(&self.lines);
        // Only the rows that show.
        let above = s.clip().y.saturating_sub(r.y).max(0) as usize;
        for (i, row) in rows.iter().enumerate().skip(above) {
            let y = down(r.y, count(i));
            if y >= r.bottom().min(s.clip().bottom()) {
                break;
            }
            let total = spans_width(row);
            let mut x = if self.right { r.x + i32::from(r.w.saturating_sub(total)) } else { r.x };
            let mut room = r.w;
            let cut = total > r.w;
            for (t, st) in row {
                let width = tw(t);
                if cut && width >= room {
                    let used = s.put(x, y, t, *st, room.saturating_sub(1));
                    s.put(x + i32::from(used), y, "\u{2026}", *st, 1);
                    break;
                }
                let used = s.put(x, y, t, *st, room);
                x += i32::from(used);
                room = room.saturating_sub(used);
            }
        }
    }
}

/// Children left to right at their own width, wrapping onto the next row
/// when one would cross the edge: chips, tags.
pub struct Flow<'a> {
    pub items: Vec<El<'a>>,
    pub gap: u16,
}

impl Flow<'_> {
    /// Each child's rect relative to the flow's corner at width `w`: rows
    /// of one line touch, a row taller than that has a blank row under it.
    fn places(&self, w: u16) -> Vec<Rect> {
        let (mut x, mut y, mut tall) = (0u16, 0u32, 0u32);
        let mut out = Vec::with_capacity(self.items.len());
        for item in &self.items {
            let iw = item.width().min(w);
            if x > 0 && x.saturating_add(iw) > w {
                x = 0;
                // A row of blocks (a wrapped button) keeps a blank row under it.
                y = y.saturating_add(tall).saturating_add(u32::from(tall > 1));
                tall = 0;
            }
            let ih = item.height(iw);
            out.push(Rect::new(i32::from(x), down(0, y), iw, ih));
            tall = tall.max(ih);
            x = x.saturating_add(iw).saturating_add(self.gap);
        }
        out
    }
}

impl W for Flow<'_> {
    fn width(&self) -> u16 {
        sum(self.items.iter().map(|item| item.width())).saturating_add(gaps(self.gap, self.items.len()))
    }

    fn height(&self, w: u16) -> u32 {
        self.places(w).iter().map(|place| place.bottom().max(0) as u32).max().unwrap_or(0)
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        for (item, place) in self.items.iter().zip(self.places(r.w)) {
            let at = Rect::new(r.x + place.x, r.y + place.y, place.w, place.h);
            s.push_clip(at);
            item.paint(s, at);
            s.pop_clip();
        }
    }
}

/// `one` where its natural width fits, else `many` (a pill that wraps
/// into a block on a narrow width).
pub struct Fit<'a> {
    pub one: El<'a>,
    pub many: El<'a>,
}

impl Fit<'_> {
    fn at(&self, w: u16) -> &dyn W {
        if self.one.width() <= w { &*self.one } else { &*self.many }
    }
}

impl W for Fit<'_> {
    fn width(&self) -> u16 {
        self.one.width()
    }

    fn height(&self, w: u16) -> u32 {
        self.at(w).height(w)
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        self.at(r.w).paint(s, r);
    }
}

/// Says which rows of its child a frame painted (`Surface::seen`), under
/// `0`. Rows cut at a side don't count.
pub struct Watched<'a>(pub u64, pub El<'a>);

impl W for Watched<'_> {
    fn width(&self) -> u16 {
        self.1.width()
    }

    fn height(&self, w: u16) -> u32 {
        self.1.height(w)
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let rows = self.1.height(r.w);
        s.watch((self.0, r.w), Rect::new(r.x, r.y, r.w, rows), 0, rows, true);
        self.1.paint(s, r);
    }
}

/// Nothing, `w` columns wide and `h` rows tall.
pub struct Gap(pub u16, pub u32);

impl W for Gap {
    fn width(&self) -> u16 {
        self.0
    }

    fn height(&self, _: u16) -> u32 {
        self.1
    }

    fn paint(&self, _: &mut Surface, _: Rect) {}
}

/// Paints its child and names the rect it got, for an overlay to attach.
pub struct Anchor<'a>(pub u32, pub El<'a>);

impl W for Anchor<'_> {
    fn width(&self) -> u16 {
        self.1.width()
    }

    fn height(&self, w: u16) -> u32 {
        self.1.height(w)
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let h = self.1.height(r.w).min(r.h);
        s.anchors.push((self.0, Rect::new(r.x, r.y, r.w, h)));
        self.1.paint(s, r);
    }
}

/// A focusable control: its id joins the focus order (Tab), with the
/// group the arrows move inside. The control paints itself lit when the
/// state says it has the focus.
pub struct Focusable<'a> {
    pub id: u32,
    pub group: u32,
    pub child: El<'a>,
}

impl W for Focusable<'_> {
    fn width(&self) -> u16 {
        self.child.width()
    }

    fn height(&self, w: u16) -> u32 {
        self.child.height(w)
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        s.focus.push(Focus { id: self.id, group: self.group });
        self.child.paint(s, r);
    }
}

/// A clickable child: its target covers the rect it gets, as tall as
/// the child.
pub struct Click<'a>(pub u32, pub Role, pub El<'a>);

impl W for Click<'_> {
    fn width(&self) -> u16 {
        self.2.width()
    }

    fn height(&self, w: u16) -> u32 {
        self.2.height(w)
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let h = self.2.height(r.w).min(r.h);
        s.target(Rect::new(r.x, r.y, r.w, h), self.0, self.1);
        self.2.paint(s, r);
    }
}

/// A layer over the base: painted after it at an anchor's rect, below it
/// or above it when there is no room, `w` columns wide, moved `dx`
/// columns, kept on the surface. It hides the targets under it, so it
/// wins a click.
pub struct Overlay<'a> {
    pub anchor: u32,
    pub child: El<'a>,
    pub w: u16,
    pub dx: i32,
}

/// Paints `overlays` over what is painted, each at its anchor (one whose
/// anchor did not show is left out).
pub fn paint_overlays(s: &mut Surface, overlays: &[Overlay<'_>]) {
    for o in overlays {
        let Some((_, at)) = s.anchors.iter().find(|(id, _)| *id == o.anchor).copied() else { continue };
        let w = o.w.min(s.w);
        let h = o.child.height(w).min(s.h.into());
        let below = at.bottom();
        let y = if down(below, h) <= i32::from(s.h) { below } else { at.y.saturating_sub_unsigned(h).max(0) };
        let x = (at.x + o.dx).min(i32::from(s.w) - i32::from(w)).max(0);
        let rect = Rect::new(x, y, w, h);
        s.targets.retain(|(target, ..)| !target.overlaps(&rect));
        // An overlay paints over the whole surface, not its anchor's clip.
        let saved = std::mem::replace(&mut s.anchors, Vec::new());
        s.push_clip(rect);
        o.child.paint(s, rect);
        s.pop_clip();
        s.anchors = saved;
    }
}

/// Paints `root` over the whole of a new surface, then `overlays`.
pub fn paint(root: &dyn W, overlays: &[Overlay<'_>], w: u16, h: u16, fg: Rgb, bg: Rgb) -> Surface {
    let mut s = Surface::new(w, h, fg, bg);
    root.paint(&mut s, Rect::new(0, 0, w, h.into()));
    paint_overlays(&mut s, overlays);
    s
}

// Builders.

pub fn text(lines: Vec<Vec<Span>>, wrap: Wrap) -> El<'static> {
    Box::new(Text::new(lines, wrap, 0))
}

/// One line, cut with `…` when it is too long.
pub fn line(spans: Vec<Span>) -> El<'static> {
    Box::new(Text::new(vec![spans], Wrap::Elide, 0))
}

/// One line, wrapped at words.
pub fn para(spans: Vec<Span>) -> El<'static> {
    Box::new(Text::new(vec![spans], Wrap::Words, 0))
}

/// One line, wrapped, the rows after the first `hang` columns in.
pub fn hanging(spans: Vec<Span>, hang: u16) -> El<'static> {
    Box::new(Text::new(vec![spans], Wrap::Words, hang))
}

/// One line against the right edge.
pub fn right(spans: Vec<Span>) -> El<'static> {
    Box::new(Text { right: true, ..Text::new(vec![spans], Wrap::Elide, 0) })
}

pub fn sp(text: impl Into<String>, st: St) -> Span {
    (text.into(), st)
}

pub fn col(items: Vec<(Sz, El<'_>)>) -> El<'_> {
    Box::new(Col { items, gap: 0 })
}

pub fn row(items: Vec<(Sz, El<'_>)>) -> El<'_> {
    Box::new(Row { items, gap: 0 })
}

pub fn row_gap(items: Vec<(Sz, El<'_>)>, gap: u16) -> El<'_> {
    Box::new(Row { items, gap })
}

pub fn auto(el: El<'_>) -> (Sz, El<'_>) {
    (Sz::Auto, el)
}

pub fn fill(el: El<'_>) -> (Sz, El<'_>) {
    (Sz::Fill(1), el)
}

pub fn px(n: u16, el: El<'_>) -> (Sz, El<'_>) {
    (Sz::Px(n), el)
}

/// `h` blank rows.
pub fn gap(h: u16) -> El<'static> {
    Box::new(Gap(0, h.into()))
}

/// `w` blank columns.
pub fn hgap(w: u16) -> El<'static> {
    Box::new(Gap(w, 1))
}

pub fn focusable<'a>(id: u32, group: u32, child: El<'a>) -> El<'a> {
    Box::new(Focusable { id, group, child })
}

pub fn click<'a>(id: u32, role: Role, child: El<'a>) -> El<'a> {
    Box::new(Click(id, role, child))
}

/// A control: focusable in `group` and clickable, under one id.
pub fn control<'a>(id: u32, group: u32, role: Role, child: El<'a>) -> El<'a> {
    focusable(id, group, click(id, role, child))
}

pub fn frame(child: El<'_>) -> Frame<'_> {
    Frame { child, pad: [0; 4], bg: None, border: Border::None, title: None, action: None }
}

impl<'a> Frame<'a> {
    pub fn pad(mut self, t: u16, r: u16, b: u16, l: u16) -> Self {
        self.pad = [t, r, b, l];
        self
    }

    pub fn bg(mut self, bg: Rgb) -> Self {
        self.bg = Some(bg);
        self
    }

    pub fn border(mut self, border: Border) -> Self {
        self.border = border;
        self
    }

    pub fn title(mut self, text: impl Into<String>, st: St) -> Self {
        self.title = Some((text.into(), st));
        self
    }

    pub fn action(mut self, action: u32, role: Role) -> Self {
        self.action = Some((action, role));
        self
    }

    pub fn el(self) -> El<'a> {
        Box::new(self)
    }
}
