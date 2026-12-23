// SPDX-License-Identifier: AGPL-3.0-only
//! Components: pills (keycaps, buttons, badges, tabs), the header
//! segment, section titles, cards, switches, dropdowns and their menu,
//! segmented choices, tables, the working line. All cells, so every
//! desktop draws them; the pill ends are U+E0B6 and U+E0B4, which Kitty
//! and the web app draw themselves.

use zydra_desktop_paint::palette::mix;
use zydra_proto::scene::Role;

use crate::diff::Diff;
use crate::layout::*;
use crate::state::UiState;
use crate::surface::{Rect, Rgb, St, Surface};
use crate::theme::Theme;

pub const LEFT_CAP: &str = "\u{E0B6}";
pub const RIGHT_CAP: &str = "\u{E0B4}";
pub const ARROW: &str = "\u{E0B0}";

/// What components read besides their arguments: the theme and the state
/// (which control has the focus, which menu is open).
#[derive(Clone, Copy)]
pub struct Cx<'a> {
    pub t: &'a Theme,
    pub ui: &'a UiState,
}

impl Cx<'_> {
    pub fn lit(&self, id: u32) -> bool {
        self.ui.focused(id)
    }
}

/// A rounded chip: `label` in `fg` on `face`, half-disc ends.
pub fn pill(label: &str, fg: Rgb, face: Rgb, bold: bool) -> El<'static> {
    let mut st = St::on(fg, face);
    st.bold = bold;
    line(vec![sp(LEFT_CAP, St::fg(face)), sp(label, st), sp(RIGHT_CAP, St::fg(face))])
}

/// A keycap as the desktop's status bar draws it: the desktop-paint keycap
/// graphic (a picture on the tiers that draw them, `[key]` elsewhere),
/// in the bar's colours.
pub fn keycap_cell(t: &Theme, label: &str) -> zydra_desktop_paint::cells::GraphicCell {
    use zydra_desktop_paint::cells::{CellStyle, GraphicCell, KeycapColors};
    let [r, g, b] = t.text;
    let colors = KeycapColors { text: [r, g, b, 235], face: [r, g, b, 18], border: [r, g, b, 64] };
    GraphicCell::keycap(label, colors, CellStyle::plain(t.muted, t.base))
}

/// Keys and their words, as the status bar shows them: a chord's keys
/// (`Shift+Enter`) are caps side by side, the hints two columns apart.
/// Where they don't all fit, whole hints go from the end; none is cut.
pub struct Hints {
    t: Theme,
    groups: Vec<(Vec<String>, String)>,
}

impl Hints {
    fn group_width(keys: &[String], word: &str) -> u16 {
        keys.iter().map(|key| tw(key).max(1) + 2).sum::<u16>() + 1 + tw(word)
    }

    /// How many hints fit in `w` columns.
    fn fitting(&self, w: u16) -> usize {
        let mut used = 0u16;
        let mut n = 0;
        for (i, (keys, word)) in self.groups.iter().enumerate() {
            let need = Self::group_width(keys, word) + if i > 0 { 2 } else { 0 };
            if used + need > w {
                break;
            }
            used += need;
            n += 1;
        }
        n
    }
}

impl W for Hints {
    fn width(&self) -> u16 {
        self.groups.iter().enumerate().map(|(i, (keys, word))| Self::group_width(keys, word) + if i > 0 { 2 } else { 0 }).sum()
    }

    fn height(&self, _: u16) -> u32 {
        1
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let [red, green, blue] = self.t.text;
        let label = zydra_desktop_paint::cells::over([red, green, blue, 200], self.t.base);
        let mut x = r.x;
        for (i, (keys, word)) in self.groups.iter().take(self.fitting(r.w)).enumerate() {
            if i > 0 {
                x += 2;
            }
            for key in keys {
                x += i32::from(s.put_graphic(x, r.y, keycap_cell(&self.t, key)));
            }
            x += i32::from(s.put(x, r.y, &format!(" {word}"), St::fg(label), r.w));
        }
    }
}

pub fn hints(t: &Theme, keys: &[(&str, &str)]) -> El<'static> {
    Box::new(Hints { t: *t, groups: keys.iter().map(|(key, word)| (key.split('+').map(str::to_lowercase).collect(), (*word).to_owned())).collect() })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The accent fill: what Enter does.
    Primary,
    Plain,
    Danger,
    /// Not to be pressed yet.
    Waiting,
}

/// A pill button in focus group `group`. The focused one is lit with the
/// segment tint; a primary one keeps the accent while nothing else has
/// the focus and dims when another control has it. A label too long for
/// the width wraps onto more rows in a square block of the same face,
/// never cut.
pub fn button(cx: Cx<'_>, label: &str, kind: Kind, id: u32, group: u32) -> El<'static> {
    let t = cx.t;
    let lit = cx.lit(id);
    let (fg, face, role) = match kind {
        Kind::Primary if lit || cx.ui.focus.is_none() => (t.on_accent, t.accent_fill, Role::DEFAULT),
        Kind::Primary => (t.text, mix(t.lifted, t.accent_fill, 0.35), Role::DEFAULT),
        Kind::Plain if lit => (t.segment_text, t.segment, Role::BUTTON),
        Kind::Plain => (t.text, t.lifted, Role::BUTTON),
        Kind::Waiting => (t.muted, if lit { t.segment } else { t.lifted }, Role::BUTTON),
        Kind::Danger if lit => (t.danger, t.segment, Role::DANGER),
        Kind::Danger => (t.danger, t.lifted, Role::DANGER),
    };
    let bold = kind == Kind::Primary || lit;
    let st = St { bold, ..St::on(fg, face) };
    let many = frame(para(vec![sp(label, st)])).bg(face).pad(0, 1, 0, 1).el();
    control(id, group, role, Box::new(Fit { one: pill(&format!(" {label} "), fg, face, bold), many }))
}

/// A tinted label: `color` text on `color` mixed into the ground.
pub fn badge(t: &Theme, text: &str, color: Rgb, ground: Rgb) -> El<'static> {
    let face = mix(ground, color, if t.dark { 0.2 } else { 0.14 });
    pill(text, color, face, false)
}

/// The view's segment and arrow, as the bar's workspace draws it, then
/// `rest`, then `tail` at the right.
pub fn header<'a>(t: &Theme, name: &str, rest: El<'a>, tail: El<'a>) -> El<'a> {
    let seg = St { bold: true, ..St::on(t.segment_text, t.segment) };
    row(vec![auto(line(vec![sp(format!(" {name} "), seg), sp(ARROW, St::on(t.segment, t.base))])), auto(hgap(1)), fill(rest), auto(tail)])
}

/// A tab as a chip: the shown one filled with the segment tint, a closable
/// one with its `×` as a target of its own.
pub fn tab(cx: Cx<'_>, label: &str, shown: bool, id: u32, close: Option<u32>, group: u32) -> El<'static> {
    let t = cx.t;
    let lit = shown || cx.lit(id);
    let face = if shown { t.segment } else { t.lifted };
    let fg = if lit { t.segment_text } else { t.muted };
    let body: El<'static> = if lit {
        let mut items = vec![auto(line(vec![sp(LEFT_CAP, St::fg(face)), sp(format!("{label} "), St { bold: shown, ..St::on(fg, face) })]))];
        if let Some(close) = close {
            items.push(auto(click(close, Role::CANCEL, line(vec![sp("\u{00D7}", St::on(fg, face))]))));
        }
        items.push(auto(line(vec![sp(RIGHT_CAP, St::fg(face))])));
        row(items)
    } else {
        let mut items = vec![auto(line(vec![sp(format!(" {label} "), St::fg(fg))]))];
        if let Some(close) = close {
            items.push(auto(click(close, Role::CANCEL, line(vec![sp("\u{00D7} ", St::fg(t.faint))]))));
        }
        row(items)
    };
    control(id, group, Role::PLAIN, body)
}

/// A section's title with a hairline to the right edge and `right` after.
pub fn section(t: &Theme, title: &str, right: &str) -> El<'static> {
    struct Rule(Rgb);
    impl W for Rule {
        fn height(&self, _: u16) -> u32 {
            1
        }
        fn paint(&self, s: &mut Surface, r: Rect) {
            let n = r.w.saturating_sub(1);
            s.put(r.x + 1, r.y, &"\u{2500}".repeat(usize::from(n)), St::fg(self.0), n);
        }
    }
    let mut items = vec![auto(line(vec![sp(title, St::fg(t.muted).bold())])), fill(Box::new(Rule(t.hairline)))];
    if !right.is_empty() {
        items.push(auto(line(vec![sp(format!(" {right}"), St::fg(t.muted))])));
    }
    row(items)
}

/// A block raised off the panel with a coloured bar on its left.
pub fn card<'a>(t: &Theme, edge: Rgb, body: El<'a>) -> El<'a> {
    frame(body).bg(t.raised).border(Border::Edge(edge, "\u{258E}")).pad(0, 1, 0, 1).el()
}

/// A switch: on is the accent with the knob right, off the face with the
/// knob left; lit with the segment ring when focused.
pub fn toggle(cx: Cx<'_>, on: bool, id: u32) -> El<'static> {
    let t = cx.t;
    let lit = cx.lit(id);
    let (face, knob, spans) = if on { (t.accent_fill, t.on_accent, "  \u{25CF}") } else { (if lit { t.segment } else { t.lifted }, if lit { t.segment_text } else { t.muted }, "\u{25CF}  ") };
    let mut parts = vec![sp(LEFT_CAP, St::fg(face)), sp(spans, St::on(knob, face).bold()), sp(RIGHT_CAP, St::fg(face))];
    if lit {
        parts.insert(0, sp("\u{203A}", St::fg(t.accent)));
    } else {
        parts.insert(0, sp(" ", St::default()));
    }
    control(id, id, Role::TOGGLE, line(parts))
}

/// A dropdown's closed face: the value, a muted note, `▾`, on a pill;
/// lit while focused or while its menu is open. Its menu attaches to it
/// as an overlay anchored at `id`.
pub fn dropdown(cx: Cx<'_>, value: &str, note: &str, id: u32) -> El<'static> {
    let t = cx.t;
    let lit = cx.lit(id) || cx.ui.menu_open(id);
    let face = if lit { t.segment } else { t.lifted };
    let fg = if lit { t.segment_text } else { t.text };
    let mut spans = vec![sp(LEFT_CAP, St::fg(face)), sp(format!("{value} "), St { bold: lit, ..St::on(fg, face) })];
    if !note.is_empty() {
        spans.push(sp(format!("{note} "), St::on(t.muted, face)));
    }
    spans.push(sp("\u{25BE}", St::on(fg, face)));
    spans.push(sp(RIGHT_CAP, St::fg(face)));
    Box::new(Anchor(id, control(id, id, Role::BUTTON, line(spans))))
}

/// One row of a menu.
pub struct MenuRow<'a> {
    pub icon: &'a str,
    pub label: &'a str,
    pub note: &'a str,
    pub chosen: bool,
    pub id: u32,
}

/// A menu's row: a target and a place in the menu's key order.
struct Item<'a>(u32, El<'a>);

impl W for Item<'_> {
    fn width(&self) -> u16 {
        self.1.width()
    }
    fn height(&self, w: u16) -> u32 {
        self.1.height(w)
    }
    fn paint(&self, s: &mut Surface, r: Rect) {
        s.menu.push(self.0);
        s.target(Rect::new(r.x, r.y, r.w, r.h.min(1)), self.0, Role::ROW);
        self.1.paint(s, r);
    }
}

/// The menu of an open dropdown: rows of icon, label and note, the chosen
/// one ticked, the lit one (the arrows move it) in the segment tint.
pub fn menu(cx: Cx<'_>, rows: &[MenuRow<'_>]) -> El<'static> {
    let t = cx.t;
    let lit_row = cx.ui.menu.map_or(0, |menu| menu.lit);
    let mut items: Vec<(Sz, El<'static>)> = Vec::new();
    for (i, item) in rows.iter().enumerate() {
        let lit = i == lit_row;
        let (fg, bg) = if lit { (t.segment_text, t.segment) } else { (t.text, t.raised) };
        let mut cells = Vec::new();
        if !item.icon.is_empty() {
            cells.push(auto(line(vec![sp(format!("{} ", item.icon), St::fg(if lit { fg } else { t.accent }))])));
        }
        cells.push(auto(line(vec![sp(item.label, St { bold: lit, ..St::fg(fg) })])));
        cells.push(fill(line(vec![sp(format!("  {}", item.note), St::fg(if lit { fg } else { t.muted }))])));
        cells.push(auto(line(vec![sp(if item.chosen { " \u{2713}" } else { "  " }, St::fg(if lit { fg } else { t.ok }))])));
        items.push(auto(Box::new(Item(item.id, frame(row(cells)).bg(bg).pad(0, 1, 0, 1).el()))));
    }
    frame(col(items)).bg(t.raised).border(Border::Round(t.hairline)).el()
}

/// One choice of several, joined: the chosen one in the accent, the
/// focused one ringed in the segment tint. `options` are labels and ids;
/// they share focus group `group`, so the arrows move between them.
pub fn segmented(cx: Cx<'_>, options: &[(&str, u32)], chosen: usize, group: u32) -> El<'static> {
    let t = cx.t;
    let mut items: Vec<(Sz, El<'static>)> = Vec::new();
    let n = options.len();
    for (i, (label, id)) in options.iter().enumerate() {
        let on = i == chosen;
        let lit = cx.lit(*id);
        let (fg, face) = if on {
            (t.on_accent, t.accent_fill)
        } else if lit {
            (t.segment_text, t.segment)
        } else {
            (t.text, t.lifted)
        };
        let mut spans = Vec::new();
        if i == 0 {
            spans.push(sp(LEFT_CAP, St::fg(face)));
        }
        let mark = if lit && on { "\u{203A}" } else { " " };
        spans.push(sp(format!("{mark}{label} "), St { bold: on || lit, underline: lit && on, ..St::on(fg, face) }));
        if i + 1 == n {
            spans.push(sp(RIGHT_CAP, St::fg(face)));
        } else {
            spans.push(sp("\u{2502}", St::on(t.base, face)));
        }
        items.push(auto(control(*id, group, Role::TOGGLE, line(spans))));
    }
    row(items)
}

/// A column of a [`table`]: its head, its size, right-aligned or not. An
/// `Auto` column is as wide as its widest cell (or head); where they don't
/// all fit, the widest gives way first.
pub struct Column<'a> {
    pub head: &'a str,
    pub size: Sz,
    pub right: bool,
}

/// Columns between a table's cells.
const TABLE_GAP: u16 = 2;

/// A list with columns: a muted head, then rows, each a target (and a
/// focusable row of group `group`) with its id; the selected or focused
/// row lit. Every row lays its cells out at the same widths.
pub fn table<'a>(cx: Cx<'_>, cols: &[Column<'_>], rows: Vec<(u32, Vec<El<'a>>)>, selected: Option<u32>, group: u32) -> El<'a> {
    let t = cx.t;
    let head: Vec<El<'a>> = cols
        .iter()
        .map(|c| {
            let spans = vec![sp(c.head, St::fg(t.muted))];
            if c.right { right(spans) } else { line(spans) }
        })
        .collect();
    let natural: Vec<u16> = (0..cols.len())
        .map(|index| head[index].width().max(rows.iter().filter_map(|(_, cells)| cells.get(index)).map(|cell| cell.width()).max().unwrap_or(0)))
        .collect();
    let layout = std::rc::Rc::new(TableLayout { sizes: cols.iter().map(|c| c.size).collect(), natural, last: Default::default() });
    let mut items: Vec<(Sz, El<'a>)> = Vec::new();
    items.push(auto(frame(Box::new(TableRow { cells: head, layout: layout.clone() })).pad(0, 1, 0, 1).el()));
    for (id, cells) in rows {
        let mut f = frame(Box::new(TableRow { cells, layout: layout.clone() })).pad(0, 1, 0, 1);
        if selected == Some(id) || cx.lit(id) {
            f = f.bg(t.lifted);
        }
        items.push(auto(control(id, group, Role::ROW, f.el())));
    }
    col(items)
}

/// A table's column sizes and its `Auto` columns' content widths.
struct TableLayout {
    sizes: Vec<Sz>,
    natural: Vec<u16>,
    /// The last widths worked out: every row asks for the same ones.
    last: std::cell::RefCell<Option<(u16, std::rc::Rc<[u16]>)>>,
}

impl TableLayout {
    /// The columns' widths in `w`: fixed ones as given, `Auto` ones as
    /// wide as their content (the widest narrowed first while they don't
    /// fit), `Fill` ones sharing what is left by weight.
    fn widths(&self, w: u16) -> std::rc::Rc<[u16]> {
        if let Some((at, widths)) = &*self.last.borrow()
            && *at == w
        {
            return widths.clone();
        }
        let widths: std::rc::Rc<[u16]> = self.measured(w).into();
        *self.last.borrow_mut() = Some((w, widths.clone()));
        widths
    }

    fn measured(&self, w: u16) -> Vec<u16> {
        let room = w.saturating_sub(TABLE_GAP.saturating_mul(u16::try_from(self.sizes.len().saturating_sub(1)).unwrap_or(u16::MAX)));
        let mut widths: Vec<u16> = self.sizes.iter().zip(&self.natural).map(|(size, natural)| match size {
            Sz::Px(n) => *n,
            Sz::Auto => *natural,
            Sz::Fill(_) => 0,
        }).collect();
        let total = |widths: &[u16]| widths.iter().map(|w| u32::from(*w)).sum::<u32>();
        if total(&widths) > u32::from(room) {
            // The `Auto` columns share what the others leave: each is at
            // most `level` wide, the last ones a column more while it lasts.
            let mut autos: Vec<usize> = (0..widths.len()).filter(|index| self.sizes[*index] == Sz::Auto).collect();
            let fixed: u32 = total(&widths) - autos.iter().map(|index| u32::from(widths[*index])).sum::<u32>();
            autos.sort_by_key(|index| widths[*index]);
            let mut left = u32::from(room).saturating_sub(fixed);
            let mut level = 0;
            let mut wide = autos.len();
            for (at, index) in autos.iter().enumerate() {
                let share = left / (autos.len() - at) as u32;
                if u32::from(widths[*index]) > share {
                    level = share.max(1);
                    left = left.saturating_sub(level * (autos.len() - at) as u32);
                    wide = at;
                    break;
                }
                left -= u32::from(widths[*index]);
            }
            let mut wide = autos.split_off(wide);
            wide.sort_unstable();
            for index in wide.into_iter().rev() {
                let more = u32::from(left > 0 && u32::from(widths[index]) > level);
                left -= more;
                widths[index] = u32::from(widths[index]).min(level + more) as u16;
            }
        }
        let left = u16::try_from(u32::from(room).saturating_sub(total(&widths))).unwrap_or(0);
        let weights: u32 = self.sizes.iter().map(|size| if let Sz::Fill(n) = size { u32::from(*n) } else { 0 }).sum();
        if weights > 0 {
            let mut given = 0u16;
            let last = self.sizes.iter().rposition(|size| matches!(size, Sz::Fill(_)));
            for (index, size) in self.sizes.iter().enumerate() {
                if let Sz::Fill(n) = size {
                    let share = if Some(index) == last { left - given } else { u16::try_from(u32::from(left) * u32::from(*n) / weights).unwrap_or(0) };
                    widths[index] = share;
                    given = given.saturating_add(share);
                }
            }
        }
        widths
    }
}

/// One row of a [`table`]: its cells at the table's widths.
struct TableRow<'a> {
    cells: Vec<El<'a>>,
    layout: std::rc::Rc<TableLayout>,
}

impl W for TableRow<'_> {
    fn width(&self) -> u16 {
        let natural = self.layout.sizes.iter().zip(&self.layout.natural).map(|(size, natural)| if let Sz::Px(n) = size { *n } else { *natural });
        natural.fold(0u16, u16::saturating_add).saturating_add(TABLE_GAP.saturating_mul(u16::try_from(self.cells.len().saturating_sub(1)).unwrap_or(u16::MAX)))
    }

    fn height(&self, w: u16) -> u32 {
        self.cells.iter().zip(self.layout.widths(w).iter()).map(|(cell, cw)| cell.height(*cw)).max().unwrap_or(0)
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let mut x = r.x;
        for (cell, w) in self.cells.iter().zip(self.layout.widths(r.w).iter().copied()) {
            let at = Rect::new(x, r.y, w, r.h);
            if w > 0 {
                s.push_clip(at);
                cell.paint(s, at);
                s.pop_clip();
            }
            x = x.saturating_add(i32::from(w)).saturating_add(i32::from(TABLE_GAP));
        }
    }
}

/// The braille spinner's frame `phase`.
pub fn spinner(phase: u8) -> &'static str {
    ["\u{280B}", "\u{2819}", "\u{2839}", "\u{2838}", "\u{283C}", "\u{2834}", "\u{2826}", "\u{2827}"][usize::from(phase % 8)]
}

/// The working line: fading squares, then what it is doing, `right` at
/// the right.
pub fn working<'a>(t: &Theme, phase: u8, text: &str, right_el: El<'a>) -> El<'a> {
    let mut spans = Vec::new();
    for i in 0..8u8 {
        let d = (i + 8 - phase % 8) % 8;
        let c = mix(mix(t.base, t.muted, 0.6), t.accent, (1.0 - f32::from(d) / 5.0).max(0.0));
        spans.push(sp("\u{25A0}", St::fg(c)));
    }
    spans.push(sp(format!("  {text}"), St::fg(t.muted)));
    row(vec![fill(line(spans)), auto(right_el)])
}

/// The composer: a raised block with the accent's bar, the message's
/// lines (or the placeholder) with the caret, and under them who answers
/// and, at the right, `right`.
pub struct Composer {
    pub t: Theme,
    /// The lines shown, already wrapped to [`Composer::text_width`].
    pub lines: Vec<String>,
    pub placeholder: String,
    /// Column and line of the caret among `lines`, when it shows.
    pub caret: Option<(u16, u16)>,
    pub who: Vec<Span>,
    pub right: Vec<Span>,
}

impl Composer {
    /// The columns its text gets in a composer `w` wide.
    pub const fn text_width(w: u16) -> u16 {
        w.saturating_sub(4)
    }

    fn shown(&self) -> u16 {
        u16::try_from(self.lines.len().max(1)).unwrap_or(u16::MAX)
    }
}

impl W for Composer {
    fn height(&self, _: u16) -> u32 {
        u32::from(self.shown()) + 3
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let t = &self.t;
        s.fill(r, t.raised);
        for y in r.y..r.bottom() {
            s.put(r.x, y, "\u{258E}", St::fg(t.accent), 1);
        }
        let inner = r.inset(1, 2, 0, 2);
        let empty = self.lines.iter().all(String::is_empty);
        if empty {
            s.put(inner.x, inner.y, &self.placeholder, St::fg(t.muted).italic(), inner.w);
        }
        for (i, text) in self.lines.iter().enumerate() {
            s.put(inner.x, inner.y + i as i32, text, St::fg(t.text), inner.w);
        }
        if let Some((cx, cy)) = self.caret {
            let (x, y) = (inner.x + i32::from(cx), inner.y + i32::from(cy));
            let under = if empty {
                self.placeholder.chars().next().map_or_else(|| " ".to_owned(), |c| c.to_string())
            } else {
                use unicode_segmentation::UnicodeSegmentation as _;
                let text = self.lines.get(usize::from(cy)).map_or("", String::as_str);
                let mut col = 0u16;
                text.graphemes(true).find(|g| {
                    let at = col;
                    col = col.saturating_add(tw(g));
                    at >= cx
                }).map_or_else(|| " ".to_owned(), str::to_owned)
            };
            s.put(x, y, &under, St::on(t.raised, t.text), 2);
            if s.clip().contains(x, y) {
                s.caret = Some((x, y));
            }
        }
        let wy = inner.y + i32::from(self.shown()) + 1;
        let rw = spans_width(&self.right);
        let mut x = inner.x;
        let end = inner.right() - i32::from(rw) - 1;
        for (text, st) in &self.who {
            x += i32::from(s.put(x, wy, text, *st, (end - x).max(0) as u16));
        }
        let mut x = inner.right() - i32::from(rw);
        for (text, st) in &self.right {
            x += i32::from(s.put(x, wy, text, *st, rw));
        }
    }
}

/// A diff's lines, each with its number, sign and text in syntax colours
/// over a full-width tint, the changed words lit, cut with `…` at the edge;
/// a `⋯` between hunks. Only the lines on screen are drawn. With `whole` a
/// longer line goes on in rows under it, without a number.
struct DiffRows {
    t: Theme,
    diff: std::sync::Arc<Diff>,
    lang: Option<crate::syntax::Lang>,
    /// Columns of the number.
    digits: u16,
    whole: bool,
    /// The first row of each line at the last width asked for, and of the
    /// end.
    starts: std::cell::RefCell<(u16, std::rc::Rc<[u32]>)>,
}

impl DiffRows {
    /// The columns a line's text gets.
    fn room(&self, w: u16) -> u16 {
        w.saturating_sub(self.digits + 5)
    }

    fn starts(&self, w: u16) -> std::rc::Rc<[u32]> {
        let (at, starts) = &*self.starts.borrow();
        if *at == w && !starts.is_empty() {
            return starts.clone();
        }
        let room = self.room(w);
        let mut row = 0u32;
        let mut out = Vec::new();
        for (index, hunk) in self.diff.hunks.iter().enumerate() {
            row = row.saturating_add(u32::from(index > 0));
            for line in hunk {
                out.push(row);
                row = row.saturating_add(if self.whole && tw(&line.text) > room { count(chunks(&line.text, room).len()) } else { 1 });
            }
        }
        out.push(row);
        out.into()
    }

    fn keep(&self, w: u16) -> std::rc::Rc<[u32]> {
        let starts = self.starts(w);
        *self.starts.borrow_mut() = (w, starts.clone());
        starts
    }
}

impl W for DiffRows {
    fn height(&self, w: u16) -> u32 {
        self.keep(w).last().copied().unwrap_or(0)
    }

    fn paint(&self, s: &mut Surface, r: Rect) {
        let t = &self.t;
        let starts = self.keep(r.w);
        let (top, bottom) = (s.clip().y, s.clip().bottom());
        let mut index = 0;
        for (nth, hunk) in self.diff.hunks.iter().enumerate() {
            let y = down(r.y, starts[index]);
            if nth > 0 && y > top && y <= bottom {
                s.fill(Rect::new(r.x, y - 1, r.w, 1), t.sunken);
                s.put(r.x, y - 1, &format!("{:>w$}", "\u{22EF}", w = usize::from(self.digits) + 1), St::fg(t.faint), r.w);
            }
            for line in hunk {
                let (from, to) = (down(r.y, starts[index]), down(r.y, starts[index + 1]));
                index += 1;
                if from >= bottom {
                    return;
                }
                if to <= top {
                    continue;
                }
                if !self.whole || starts[index] - starts[index - 1] <= 1 {
                    self.line(s, Rect::new(r.x, from, r.w, 1), line, 0..line.text.len());
                    continue;
                }
                for (row, piece) in chunks(&line.text, self.room(r.w)).into_iter().enumerate() {
                    let y = down(from, count(row));
                    if y >= top && y < bottom {
                        self.line(s, Rect::new(r.x, y, r.w, 1), line, piece);
                    }
                }
            }
        }
    }
}

impl DiffRows {
    /// The part `shown` of `line`: its number and sign go with its start.
    fn line(&self, s: &mut Surface, r: Rect, line: &crate::diff::Line, shown: std::ops::Range<usize>) {
        use crate::diff::Change;
        let t = &self.t;
        let (bg, word, sign, gutter) = match line.change {
            Change::Same => (t.sunken, t.sunken, " ", t.faint),
            Change::Add => (t.add_bg, t.add_word, "+", t.add_fg),
            Change::Del => (t.del_bg, t.del_word, "-", t.del_fg),
        };
        s.fill(r, bg);
        let number = line.new.or(line.old).filter(|_| shown.start == 0).map_or_else(String::new, |n| n.to_string());
        let mut x = r.x + 1;
        x += i32::from(s.put(x, r.y, &format!("{number:>w$} ", w = usize::from(self.digits)), St::fg(gutter), r.w));
        x += i32::from(s.put(x, r.y, &format!("{sign} "), St::fg(gutter).bold(), 2));
        let text = &line.text;
        let pieces: Vec<(std::ops::Range<usize>, crate::syntax::Tok)> = match self.lang {
            // Each line on its own: a diff's lines are not one text.
            Some(lang) => crate::syntax::Lexer::new(lang).line(text),
            None => vec![(0..text.len(), crate::syntax::Tok::Plain)],
        };
        let room = |x: i32| (r.right() - x - 1).max(0) as u16;
        let total = tw(&text[shown.clone()]);
        let cut = r.x + 1 + i32::from(self.digits) + 3 + i32::from(total) > r.right();
        for (range, tok) in pieces {
            // Split the piece where the lit words begin and end.
            let range = range.start.max(shown.start)..range.end.min(shown.end);
            if range.is_empty() {
                continue;
            }
            let mut bounds = vec![range.start, range.end];
            for lit in &line.lit {
                for b in [lit.start, lit.end] {
                    if b > range.start && b < range.end {
                        bounds.push(b);
                    }
                }
            }
            bounds.sort_unstable();
            bounds.dedup();
            for pair in bounds.windows(2) {
                let piece = &text[pair[0]..pair[1]];
                let lit = line.lit.iter().any(|l| l.start <= pair[0] && pair[1] <= l.end);
                let mut st = crate::syntax::style(t, tok);
                if lit {
                    st.bg = Some(word);
                }
                let limit = if cut { room(x) } else { room(x) + 1 };
                x += i32::from(s.put(x, r.y, piece, st, limit));
            }
        }
        if cut {
            s.put(r.right() - 1, r.y, "\u{2026}", St::fg(t.muted), 1);
        }
    }
}

/// A file's diff, unified: the path and `+n −m` on top (with `head`),
/// then each hunk's lines with their numbers, a `⋯` between hunks. Long
/// lines and a long path are cut at the edge, or with `whole` go on in rows
/// of their own: what is asked about is never cut.
pub fn diff_view<'a>(t: &Theme, path: &str, diff: std::sync::Arc<Diff>, head: bool, whole: bool) -> El<'a> {
    let widest = diff.hunks.iter().flatten().filter_map(|line| line.new.or(line.old)).max().unwrap_or(0);
    let digits = tw(&widest.to_string()).max(2);
    let mut items: Vec<(Sz, El<'a>)> = Vec::new();
    if head {
        let top = row(vec![fill(if whole { para(vec![sp(path, St::fg(t.text))]) } else { line(vec![sp(path, St::fg(t.text))]) }), auto(line(vec![sp(format!(" +{}", diff.added), St::fg(t.add_fg)), sp(format!(" \u{2212}{}", diff.removed), St::fg(t.del_fg))]))]);
        items.push(auto(frame(top).bg(t.sunken).pad(0, 1, 0, 1).el()));
    }
    items.push(auto(Box::new(DiffRows { t: *t, diff, lang: crate::syntax::Lang::of(path), digits, whole, starts: Default::default() })));
    col(items)
}

/// A tool call's status as a mark in its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Done,
    Failed,
    Running,
    Waiting,
}

pub fn status_mark(t: &Theme, status: Status) -> Span {
    match status {
        Status::Done => sp("\u{2713}", St::fg(t.ok)),
        Status::Failed => sp("\u{2717}", St::fg(t.danger)),
        Status::Running => sp(spinner(3), St::fg(t.accent)),
        Status::Waiting => sp("\u{25CB}", St::fg(t.warning)),
    }
}

/// A tool call: one line folded (mark, verb, target, what it came to,
/// `▸`); open, the same line with `▾` over its body behind a hairline.
/// The line is a control under `id`: a click or Enter opens or folds it.
pub fn tool<'a>(cx: Cx<'_>, status: Status, verb: &str, target: &str, meta: &str, body: Option<El<'a>>, id: u32, group: u32) -> El<'a> {
    let t = cx.t;
    let open = body.is_some();
    let lit = if open || cx.lit(id) { t.text } else { t.muted };
    let mut head = frame(row(vec![
        auto(line(vec![status_mark(t, status), sp(format!(" {verb} "), St::fg(lit).bold())])),
        fill(line(vec![sp(target, St::fg(lit))])),
        auto(line(vec![sp(format!(" {meta} "), St::fg(t.muted)), sp(if open { "\u{25BE}" } else { "\u{25B8}" }, St::fg(t.muted))])),
    ]));
    if cx.lit(id) {
        head = head.bg(t.lifted);
    }
    let head = control(id, group, Role::ROW, head.el());
    match body {
        None => head,
        Some(body) => col(vec![auto(head), auto(frame(body).border(Border::Edge(t.hairline, "\u{2502}")).pad(0, 0, 0, 1).el())]),
    }
}

/// Your message: raised, the accent's bar on its left, what went with it
/// as badges under it.
pub fn message<'a>(t: &Theme, body: El<'a>, attached: &[String]) -> El<'a> {
    let mut items = vec![auto(body)];
    if !attached.is_empty() {
        let badges: Vec<El<'a>> = attached.iter().map(|a| badge(t, &format!("\u{2261} {a}"), t.muted, t.raised)).collect();
        items.push(auto(Box::new(Flow { items: badges, gap: 1 })));
    }
    frame(col(items)).bg(t.raised).border(Border::Edge(t.accent, "\u{258E}")).pad(0, 1, 0, 1).el()
}

/// Output or input as it was: sunk into the panel, cut at the edge, with
/// how many lines went before it.
pub fn output<'a>(t: &Theme, text: &str, more: u32, shown: usize) -> El<'a> {
    let all: Vec<&str> = text.lines().collect();
    let skip = all.len().saturating_sub(shown);
    let mut lines: Vec<Vec<Span>> = Vec::new();
    let before = u64::from(more) + skip as u64;
    if before > 0 {
        lines.push(vec![sp(format!("\u{2026} {before} more lines"), St::fg(t.muted).italic())]);
    }
    lines.extend(all[skip..].iter().map(|l| vec![sp(*l, St::fg(t.text))]));
    frame(text_el(lines)).bg(t.sunken).pad(0, 1, 0, 1).el()
}

fn text_el(lines: Vec<Vec<Span>>) -> El<'static> {
    crate::layout::text(lines, Wrap::Elide)
}
