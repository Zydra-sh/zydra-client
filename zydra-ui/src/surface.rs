// SPDX-License-Identifier: AGPL-3.0-only
//! The cells a panel paints into, with a clip per child, and what its
//! widgets declare while painting: click targets with their roles, the
//! focus order, menu rows, anchors for overlays, scroll extents and the
//! caret. [`Surface::lower`] turns it into the cell rows and targets every
//! desktop already draws.

use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;
use zydra_desktop_paint::cells::{CellRow, CellStyle, GraphicCell};
use zydra_proto::CellPoint;
use zydra_proto::scene::{HitTarget, Role, TargetRole};

pub type Rgb = [u8; 3];

/// A tab's columns, wherever it starts.
pub(crate) const TAB: u16 = 4;
const TAB_SPACES: &str = "    ";

/// A rectangle in cells. `x` and `y` may be negative: a scroll region
/// paints its content shifted up and the clip keeps it on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u16,
    /// A scrolled child is taller than any screen.
    pub h: u32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: u16, h: u32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x.saturating_add(i32::from(self.w))
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add_unsigned(self.h)
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn intersect(&self, other: &Rect) -> Rect {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let r = self.right().min(other.right());
        let b = self.bottom().min(other.bottom());
        Rect::new(x, y, u16::try_from(span(x, r)).unwrap_or(u16::MAX), span(y, b))
    }

    pub fn overlaps(&self, other: &Rect) -> bool {
        !self.intersect(other).is_empty()
    }

    /// `self` less `t`, `r`, `b`, `l` cells on each side, never negative.
    pub fn inset(&self, t: u16, r: u16, b: u16, l: u16) -> Rect {
        Rect::new(self.x.saturating_add(i32::from(l)), self.y.saturating_add(i32::from(t)), self.w.saturating_sub(l.saturating_add(r)), self.h.saturating_sub(u32::from(t) + u32::from(b)))
    }
}

/// `b - a` as a size: 0 when `b` is not past `a`.
fn span(a: i32, b: i32) -> u32 {
    if b > a { b.abs_diff(a) } else { 0 }
}

/// A style that may leave its colours to what is under it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct St {
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

impl St {
    pub const fn fg(fg: Rgb) -> Self {
        Self { fg: Some(fg), bg: None, bold: false, italic: false, underline: false }
    }

    pub const fn on(fg: Rgb, bg: Rgb) -> Self {
        Self { fg: Some(fg), bg: Some(bg), bold: false, italic: false, underline: false }
    }

    pub const fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    pub const fn italic(mut self) -> Self {
        self.italic = true;
        self
    }

    pub const fn underline(mut self) -> Self {
        self.underline = true;
        self
    }

    pub const fn with_bg(mut self, bg: Rgb) -> Self {
        self.bg = Some(bg);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Cell {
    g: String,
    /// 0: covered by the wide grapheme or graphic to its left.
    cols: u16,
    fg: Rgb,
    bg: Rgb,
    bold: bool,
    italic: bool,
    underline: bool,
    /// A picture over `cols` cells (a keycap), drawn as the desktop's bar
    /// draws it; `g` is unused then.
    graphic: Option<Box<GraphicCell>>,
}

impl Cell {
    fn blank(&mut self) {
        self.g.clear();
        self.g.push(' ');
        self.cols = 1;
        self.graphic = None;
    }
}

/// A focusable control as painted: its action and the group the arrows
/// move inside (its own id when it is alone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Focus {
    pub id: u32,
    pub group: u32,
}

/// How far a scroll region goes, and the rows of it that show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extent {
    pub most: u32,
    pub shown: u32,
    /// Rows it is scrolled from the top.
    pub at: u32,
}

/// The rows of a watched widget (`crate::layout::Watched`) a frame painted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub key: u64,
    /// Its columns: at another width it has other rows.
    pub width: u16,
    /// All its rows, and those that show: from, up to.
    pub rows: u32,
    pub from: u32,
    pub to: u32,
    /// Where on the surface the first of them is.
    pub left: u16,
    pub top: u16,
    /// They move with a scroll region.
    pub scrolls: bool,
}

/// Columns grapheme `g` takes as [`Surface::put`] draws it, and what it
/// draws. The one place that says so: what is measured (`crate::layout::tw`)
/// is what is drawn, grapheme by grapheme. A tab is [`TAB`] spaces, a line's
/// end one; a control or a mark with nothing to stand on shows as one
/// replacement character, never as nothing.
pub(crate) fn drawn(g: &str) -> (&str, u16) {
    match g {
        "\t" => (TAB_SPACES, TAB),
        "\n" | "\r\n" => (" ", 1),
        g if g.chars().any(char::is_control) => ("\u{FFFD}", 1),
        g => match g.width().min(2) as u16 {
            0 => ("\u{FFFD}", 1),
            cols => (g, cols),
        },
    }
}

pub struct Surface {
    pub w: u16,
    pub h: u16,
    cells: Vec<Cell>,
    clip: Vec<Rect>,
    /// Click targets in paint order, kept to what shows.
    pub targets: Vec<(Rect, u32, Role)>,
    /// Focusable controls in tree order.
    pub focus: Vec<Focus>,
    /// The open menu's rows, top to bottom.
    pub menu: Vec<u32>,
    /// Where each anchor's child was painted, by its id.
    pub anchors: Vec<(u32, Rect)>,
    /// Each scroll region's key, how far it scrolls at most and the rows it
    /// shows.
    pub scrolls: Vec<(u64, Extent)>,
    /// What was painted of each watched widget.
    pub seen: Vec<Seen>,
    pub caret: Option<(i32, i32)>,
    /// Pictures to draw over the cells, the parts that show
    /// (`crate::rich`).
    pub pictures: Vec<crate::rich::PictureAt>,
}

impl Surface {
    pub fn new(w: u16, h: u16, fg: Rgb, bg: Rgb) -> Self {
        let blank = Cell { g: " ".into(), cols: 1, fg, bg, bold: false, italic: false, underline: false, graphic: None };
        Self { w, h, cells: vec![blank; usize::from(w) * usize::from(h)], clip: vec![Rect::new(0, 0, w, h.into())], targets: Vec::new(), focus: Vec::new(), menu: Vec::new(), anchors: Vec::new(), scrolls: Vec::new(), seen: Vec::new(), caret: None, pictures: Vec::new() }
    }

    /// The rect painting is kept to now.
    pub fn clip(&self) -> Rect {
        *self.clip.last().expect("the surface's own rect")
    }

    /// Paints inside `r` (and the clip before) until [`Self::pop_clip`].
    pub fn push_clip(&mut self, r: Rect) {
        let c = self.clip().intersect(&r);
        self.clip.push(c);
    }

    pub fn pop_clip(&mut self) {
        if self.clip.len() > 1 {
            self.clip.pop();
        }
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        self.clip().contains(x, y).then(|| y as usize * usize::from(self.w) + x as usize)
    }

    /// The background at a cell of the surface (no clip).
    pub fn bg_at(&self, x: i32, y: i32) -> Option<Rgb> {
        Rect::new(0, 0, self.w, self.h.into()).contains(x, y).then(|| self.cells[y as usize * usize::from(self.w) + x as usize].bg)
    }

    /// Blank cells with background `bg` over `r`.
    pub fn fill(&mut self, r: Rect, bg: Rgb) {
        let r = self.clip().intersect(&r);
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                self.mend(x, y, 1);
                let i = y as usize * usize::from(self.w) + x as usize;
                let cell = &mut self.cells[i];
                cell.blank();
                cell.bg = bg;
                cell.bold = false;
                cell.italic = false;
                cell.underline = false;
            }
        }
    }

    /// Before something `cols` wide goes at `x`: a wide grapheme or a
    /// graphic it would cut becomes spaces.
    fn mend(&mut self, x: i32, y: i32, cols: u16) {
        let w = i32::from(self.w);
        let at = |x: i32| y as usize * usize::from(self.w) + x as usize;
        let mut lead = x;
        while lead > 0 && self.cells[at(lead)].cols == 0 {
            lead -= 1;
        }
        for k in lead..x {
            self.cells[at(k)].blank();
        }
        let mut end = x + i32::from(cols);
        while end < w && self.cells[at(end)].cols == 0 {
            self.cells[at(end)].blank();
            end += 1;
        }
    }

    /// Writes whole graphemes of `text` from `x`, `y` while they fit in
    /// `limit` columns; one that would cross the clip is left out.
    /// Returns the columns used.
    pub fn put(&mut self, x: i32, y: i32, text: &str, st: St, limit: u16) -> u16 {
        let mut used = 0u16;
        for g in text.graphemes(true) {
            let (g, cols) = drawn(g);
            if used.saturating_add(cols) > limit {
                break;
            }
            if cols == TAB {
                used += self.put(x.saturating_add(i32::from(used)), y, g, st, TAB);
                continue;
            }
            let at = x.saturating_add(i32::from(used));
            used += cols;
            let clip = self.clip();
            if !clip.contains(at, y) || !clip.contains(at + i32::from(cols) - 1, y) {
                continue;
            }
            self.mend(at, y, cols);
            for k in 0..i32::from(cols) {
                let i = self.index(at + k, y).expect("inside the clip");
                let cell = &mut self.cells[i];
                cell.g.clear();
                cell.graphic = None;
                if k == 0 {
                    cell.g.push_str(g);
                    cell.cols = cols;
                } else {
                    cell.cols = 0;
                }
                if let Some(fg) = st.fg {
                    cell.fg = fg;
                }
                if let Some(bg) = st.bg {
                    cell.bg = bg;
                }
                cell.bold = st.bold;
                cell.italic = st.italic;
                cell.underline = st.underline;
            }
        }
        used
    }

    /// Puts a graphic (a keycap) at `x`, `y`, whole or not at all. Returns
    /// its columns, shown or not.
    pub fn put_graphic(&mut self, x: i32, y: i32, graphic: GraphicCell) -> u16 {
        let cols = graphic.columns.max(1);
        let clip = self.clip();
        if !clip.contains(x, y) || !clip.contains(x + i32::from(cols) - 1, y) {
            return cols;
        }
        self.mend(x, y, cols);
        let style = graphic.style;
        for k in 0..i32::from(cols) {
            let i = self.index(x + k, y).expect("inside the clip");
            let cell = &mut self.cells[i];
            cell.g.clear();
            cell.cols = if k == 0 { cols } else { 0 };
            cell.bg = style.bg;
            cell.fg = style.fg;
            cell.bold = false;
            cell.italic = false;
            cell.underline = false;
            cell.graphic = None;
        }
        let i = self.index(x, y).expect("inside the clip");
        self.cells[i].graphic = Some(Box::new(graphic));
        cols
    }

    /// Changes the colours of the cells of `r` that show, keeping their
    /// text: a lit row, a tint over words.
    pub fn tint(&mut self, r: Rect, fg: Option<Rgb>, bg: Option<Rgb>) {
        let r = self.clip().intersect(&r);
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                let i = y as usize * usize::from(self.w) + x as usize;
                let cell = &mut self.cells[i];
                if let Some(fg) = fg {
                    cell.fg = fg;
                }
                if let Some(bg) = bg {
                    cell.bg = bg;
                }
            }
        }
    }

    /// Says which rows of `r` show, as rows `base` on of the `rows` that
    /// `key` has at `width` columns ([`Seen`]). Rows cut at a side don't
    /// count.
    pub fn watch(&mut self, (key, width): (u64, u16), r: Rect, base: u32, rows: u32, scrolls: bool) {
        let shown = self.clip().intersect(&r);
        if !shown.is_empty() && shown.w == r.w {
            let from = base + r.y.abs_diff(shown.y);
            self.seen.push(Seen { key, width, rows, from, to: from + shown.h, left: shown.x as u16, top: shown.y as u16, scrolls });
        }
    }

    /// A click target over `r`, kept to what shows.
    pub fn target(&mut self, r: Rect, action: u32, role: Role) {
        let shown = self.clip().intersect(&r);
        if !shown.is_empty() {
            self.targets.push((shown, action, role));
        }
    }

    /// The text of row `y`, wide graphemes once.
    pub fn row_text(&self, y: u16) -> String {
        let w = usize::from(self.w);
        self.cells[usize::from(y) * w..(usize::from(y) + 1) * w].iter().filter(|cell| cell.cols > 0).map(|cell| cell.graphic.as_ref().map_or(cell.g.as_str(), |graphic| &*graphic.substitute)).collect()
    }

    /// The style a cell shows: foreground, background, bold, italic,
    /// underline.
    pub fn style_at(&self, x: u16, y: u16) -> (Rgb, Rgb, bool, bool, bool) {
        let cell = &self.cells[usize::from(y) * usize::from(self.w) + usize::from(x)];
        (cell.fg, cell.bg, cell.bold, cell.italic, cell.underline)
    }

    /// The panel as the desktops draw it: one cell row per line, the
    /// targets and their roles, the caret.
    pub fn lower(&self) -> Painted {
        let mut rows = Vec::with_capacity(usize::from(self.h));
        for row in 0..self.h {
            let mut out = CellRow::default();
            for col in 0..self.w {
                let cell = &self.cells[usize::from(row) * usize::from(self.w) + usize::from(col)];
                if cell.cols == 0 {
                    continue;
                }
                if let Some(graphic) = &cell.graphic {
                    out.graphic((**graphic).clone());
                    continue;
                }
                let style = CellStyle { fg: cell.fg, bg: cell.bg, bold: cell.bold, fill: None, italic: cell.italic, underline: cell.underline };
                if out.text(&cell.g, style, cell.cols) == 0 {
                    out.spaces(cell.cols, style);
                }
            }
            rows.push(out);
        }
        let as_proto = |r: &Rect| zydra_proto::Rect { left: r.x, top: r.y, width: r.w, height: u16::try_from(r.h).unwrap_or(u16::MAX) };
        let mut roles: Vec<TargetRole> = Vec::new();
        for (_, action, role) in &self.targets {
            if !roles.iter().any(|known| known.action == *action) {
                roles.push(TargetRole { action: *action, role: *role });
            }
        }
        Painted {
            rows,
            targets: self.targets.iter().map(|(r, action, _)| HitTarget { rect: as_proto(r), action: *action }).collect(),
            roles,
            caret: self.caret.filter(|(x, y)| Rect::new(0, 0, self.w, self.h.into()).contains(*x, *y)).map(|(x, y)| CellPoint { col: x as u16, row: y as u16 }),
            pictures: self.pictures.clone(),
            seen: self.seen.clone(),
        }
    }
}

/// A painted panel, lowered: what `zydra_agent_ui::Drawn` carries besides
/// its place and tint.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Painted {
    pub rows: Vec<CellRow>,
    pub targets: Vec<HitTarget>,
    pub roles: Vec<TargetRole>,
    pub caret: Option<CellPoint>,
    /// Pictures over the cells (`crate::rich`), in the rows' cells.
    pub pictures: Vec<crate::rich::PictureAt>,
    /// What it shows of each watched widget.
    pub seen: Vec<Seen>,
}

impl Painted {
    /// The rows' text.
    pub fn text(&self) -> Vec<String> {
        self.rows.iter().map(CellRow::substitute_text).collect()
    }
}
