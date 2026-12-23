// SPDX-License-Identifier: AGPL-3.0-only
//! The client's own screens, outside the desktop: connecting, the
//! questions the connection asks, why nothing is connected, the Alt+Shift+Z
//! menu, and the line printed on leaving. They look like the host's own
//! screens over `ssh zydra.sh` (`backend/src/ssh/host_ui`): the terminal's
//! canvas, one card centred above the last row with a bold title, body
//! text and key chips, and the host's status bar on the last row (the
//! padlock, `zydra · <place>` on the accent's tint, the phase with its
//! sweep, keys on the right). Everything is drawn with `desktop-paint` in
//! the terminal's own colours (`term::probe::Capabilities::colors`).
//!
//! The Kitty tier draws the card's glass (the host modal's: rounded, its
//! light 1 px border, the tint over the canvas) and the bar's strip as
//! images under the cells, with the key chips, the padlock, the arrow, the
//! selection and the text field drawn into them; the text shows in cells
//! over them ([`DEFAULT_BG`]). The other tiers draw the same rows as cells:
//! the card on the glass's average colour inside a rounded box-drawing
//! frame, chips and icons as their text stand-ins (`[esc]`, `# `).

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use zydra_desktop_paint::canvas::{Canvas, PanelSpec, PixelRect, blurred_panel};
use zydra_desktop_paint::cells::{Cell as PaintCell, CellRow, CellStyle, Graphic, GraphicCell, KeycapColors, PROGRESS_PHASES, icon_picture, over};
use zydra_desktop_paint::chrome::{SourceRect, rounded_coverage};
use zydra_desktop_paint::cosmoja::rounded_fill;
use zydra_desktop_paint::frame::PixelFrame;
use zydra_desktop_paint::layout::CornerMask;
use zydra_desktop_paint::palette::{Colors, ThemeColors};
use zydra_desktop_paint::status::{FooterColors, GAP, MARGIN, MIN_TEXT, PROGRESS_COLUMNS, SEGMENT_ALPHA, glass_tint, key_hint, light_border, panel_base, status_strip};
use zydra_desktop_paint::symbols;
use zydra_proto::scene::Symbol;
use zydra_proto::{Rect, attrs};

use crate::frame::{Cell, CellText, CursorPlace, DEFAULT_BG, Frame, ImageKey, ImageSource, ImageStore, Placement, Rgb};
use crate::paint;

/// Image keys of this module ([`ImageKey::SIDE`] set).
const KEY_BIT: u64 = ImageKey::SIDE;
/// The paint layer of these images ([`ImageSource::Paint`]).
const LAYER: u16 = 16;
/// Columns between the card's edge and its text (the host dialog's
/// `DIALOG_PADDING`).
const PAD: u16 = 4;
/// The card's width bounds: never narrower than a host dialog's minimum,
/// and body text wraps at [`TEXT`] columns.
const MIN_WIDTH: u16 = 52;
const TEXT: u16 = 64;
/// Columns between two key hints (the loading screen's `KEY_GAP`).
const KEY_GAP: u16 = 3;
/// The host modal's corner radius and the selection's (`OVERLAY_RADIUS`,
/// `SELECTION_RADIUS`).
const RADIUS: u32 = 10;
const SELECTION_RADIUS: u32 = 4;
/// The guest's selection alpha over the accent.
const SELECT_ALPHA: u8 = 64;
/// The veil over a frozen desktop (the host's `VEIL`).
const VEIL: [u8; 4] = [0, 0, 0, 96];
/// Where these images sit (`crate::frame::z`): all under the cells, the
/// veil over a frozen desktop's images (which [`Side::frozen`] lowers to
/// [`FROZEN_TOP`] at most), the card and the bar over the veil, the sweep
/// over the bar.
const FROZEN_TOP: i8 = -68;
const Z_VEIL: i8 = -67;
const Z_GLASS: i8 = -66;
const Z_SWEEP: i8 = crate::frame::z::UNDER_CELLS;
/// The padlock's text stand-in, the host bar's (`Symbol::Lock`).
const LOCK_TEXT: &str = "# ";

/// What text on the card says by its colour.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Tone {
    #[default]
    Body,
    Muted,
}

/// Keys, then what they do: `[esc] close`.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Hint {
    pub keys: Vec<String>,
    pub label: String,
}

impl Hint {
    pub fn new(keys: &[&str], label: &str) -> Self {
        Self { keys: keys.iter().map(|key| (*key).to_owned()).collect(), label: label.to_owned() }
    }
}

/// A row to pick (the Alt+Shift+Z menu): its label, a muted note after
/// it, its key's chip at the right end.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Item {
    pub key: char,
    pub label: String,
    pub note: String,
    pub selected: bool,
}

/// One card: what the screen is about and what the keys do.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct Card {
    pub title: String,
    /// Muted, at the right end of the title's row.
    pub aside: String,
    /// Wrapped to the card's text width.
    pub lines: Vec<(String, Tone)>,
    /// A text field under the lines, showing this (a passphrase as dots),
    /// the caret after it.
    pub field: Option<String>,
    pub items: Vec<Item>,
    pub hints: Vec<Hint>,
}

/// The last row: the host's status bar.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct Bar {
    /// After `zydra · `: `local`, a session's name, the host.
    pub place: String,
    pub phase: Option<String>,
    /// The sweep's position while something is under way.
    pub sweep: Option<u8>,
    /// How far something with a known end is (a fetch, an upgrade): the
    /// bar fills to it instead of sweeping.
    pub percent: Option<u8>,
    pub hints: Vec<Hint>,
}

/// Where a drawn card's parts landed, for clicks.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Placed {
    pub card: Rect,
    /// Each item's row, across the selection's width.
    pub items: Vec<Rect>,
}

/// The colours these screens take from the terminal: the host's
/// `PanelColors` and `FooterColors` over its canvas.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub theme: Colors,
    /// The Kitty tier: images under the cells.
    pub painted: bool,
}

impl Look {
    /// `colors` as the probe found them; a terminal that reported none
    /// gets the client's old guess, light grey on black, with xterm's
    /// palette.
    pub fn new(colors: Option<Colors>, painted: bool) -> Self {
        let palette = std::array::from_fn(|index| zydra_desktop_paint::palette::indexed_color(index as u8));
        Self { theme: colors.unwrap_or_else(|| Colors::from_terminal([0xd0; 3], [0; 3], palette)), painted }
    }

    fn canvas(&self) -> [u8; 3] {
        self.theme.canvas()
    }

    fn card(&self) -> CardColors {
        CardColors::new(&self.theme)
    }
}

#[derive(Clone, Copy, Debug)]
struct CardColors {
    base: [u8; 3],
    text: [u8; 3],
    body: [u8; 3],
    muted: [u8; 3],
    keycap: KeycapColors,
    select: [u8; 4],
    field: [u8; 4],
    edge: [u8; 4],
    /// The text tier's frame.
    frame: [u8; 3],
}

impl CardColors {
    fn new(theme: &Colors) -> Self {
        let base = panel_base(theme.canvas());
        let [r, g, b] = theme.foreground();
        let accent = theme.ui_accent();
        Self {
            base,
            text: [r, g, b],
            body: over([r, g, b, 180], base),
            muted: over([r, g, b, 150], base),
            keycap: KeycapColors { text: [r, g, b, 235], face: [r, g, b, 18], border: [r, g, b, 64] },
            select: [accent[0], accent[1], accent[2], SELECT_ALPHA],
            field: [r, g, b, 16],
            edge: [accent[0], accent[1], accent[2], 170],
            frame: over(light_border(theme.canvas()), base),
        }
    }

    fn plain(&self, fg: [u8; 3]) -> CellStyle {
        CellStyle::plain(fg, self.base)
    }

    fn tone(&self, tone: Tone) -> [u8; 3] {
        match tone {
            Tone::Body => self.body,
            Tone::Muted => self.muted,
        }
    }
}

/// The card's rows, laid out.
struct Laid {
    rows: Vec<CellRow>,
    width: u16,
    /// Rows holding items, by item.
    items: Vec<u16>,
    /// The field's row and the caret's column, card-relative.
    caret: Option<(u16, u16)>,
    /// The field's cells, card-relative, for its outline.
    field: Option<Rect>,
}

/// These screens' images, kept while they stay the same.
#[derive(Default)]
pub struct Side {
    kept: HashMap<u64, ImageKey>,
    used: HashSet<ImageKey>,
    next: u64,
}

impl Side {
    /// The terminal's canvas over the whole frame, in place of whatever
    /// it held: a desktop's cells and its pictures go.
    pub fn canvas(&mut self, frame: &mut Frame, look: &Look) {
        let [r, g, b] = look.canvas();
        let [fr, fg, fb] = look.theme.foreground();
        let screen = frame.screen;
        frame.fill(Rect { left: 0, top: 0, width: screen.cols, height: screen.rows }, &Cell::blank(Rgb { r: fr, g: fg, b: fb }, Rgb { r, g, b }));
        frame.images.clear();
        frame.cursor = None;
    }

    /// A desktop drawn earlier, frozen under these screens: its cells
    /// dimmed and, on Kitty, its images under the veil.
    pub fn frozen(&mut self, frame: &mut Frame, look: &Look, images: &mut ImageStore) {
        let dim = |color: Rgb| {
            let [r, g, b] = over(VEIL, [color.r, color.g, color.b]);
            Rgb { r, g, b }
        };
        for cell in &mut frame.cells {
            cell.fg = dim(cell.fg);
            cell.bg = dim(cell.bg);
        }
        frame.cursor = None;
        if !look.painted {
            return;
        }
        for placement in &mut frame.images {
            placement.z = placement.z.min(FROZEN_TOP);
        }
        let screen = frame.screen;
        if let Some(key) = self.image(hash(&("veil", VEIL)), images, || PixelFrame::new(4, 4, VEIL.repeat(16).into()).ok()) {
            place(frame, key, Rect { left: 0, top: 0, width: screen.cols, height: screen.rows }, Z_VEIL, 3);
        }
    }

    /// The status bar on the last row.
    pub fn bar(&mut self, frame: &mut Frame, look: &Look, bar: &Bar, images: &mut ImageStore) {
        let screen = frame.screen;
        if screen.rows == 0 || screen.cols == 0 {
            return;
        }
        let colors = FooterColors::new(&look.theme);
        let row = bar_row(bar, screen.cols, &colors, look.painted);
        let top = i32::from(screen.rows) - 1;
        let graphics = put_row(frame, &row, 0, top, look.painted);
        if !look.painted {
            return;
        }
        ensure_font();
        let cell = paint::cell_px(screen);
        let (width, height) = (u32::from(screen.cols) * cell.0, cell.1);
        let fills: Vec<(u32, u32, [u8; 4])> = row.fills().into_iter().map(|(columns, fill)| (u32::from(columns.start) * cell.0, u32::from(columns.end - columns.start) * cell.0, fill)).collect();
        let still: Vec<&(u16, GraphicCell)> = graphics.iter().filter(|(_, graphic)| !matches!(graphic.graphic, Graphic::Progress { .. })).collect();
        let what = hash(&("bar", look.canvas(), width, height, &fills, still.iter().map(|(col, graphic)| (*col, graphic.key(cell))).collect::<Vec<_>>()));
        let strip = self.image(what, images, || {
            let strip = status_strip(look.canvas(), width, height, &fills).ok()?;
            let mut canvas = Canvas::from_rgba(width, height, strip.rgba().to_vec()).ok()?;
            for (col, graphic) in &still {
                if let Some(picture) = raster(graphic, cell) {
                    blit(&mut canvas, &picture, u32::from(*col) * cell.0, 0);
                }
            }
            Some(canvas.into_frame())
        });
        if let Some(key) = strip {
            place(frame, key, Rect { left: 0, top, width: screen.cols, height: 1 }, Z_GLASS, 1);
        }
        for (col, graphic) in &graphics {
            let Graphic::Progress { percent, phase, fill, track } = graphic.graphic else { continue };
            let size = (u32::from(graphic.columns) * cell.0, cell.1);
            let what = hash(&("sweep", percent, phase, fill, track, graphic.style.bg, size));
            if let Some(key) = self.image(what, images, || sweep(size, percent, phase, over(fill, graphic.style.bg), over(track, graphic.style.bg), graphic.style.bg)) {
                place(frame, key, Rect { left: i32::from(*col), top, width: graphic.columns, height: 1 }, Z_SWEEP, 2);
            }
        }
    }

    /// `card` centred above the last row; `None` when the screen has no
    /// room for it.
    pub fn card(&mut self, frame: &mut Frame, look: &Look, card: &Card, images: &mut ImageStore) -> Option<Placed> {
        let screen = frame.screen;
        let colors = look.card();
        let max_width = screen.cols.saturating_sub(4).max(screen.cols.min(20));
        let max_height = screen.rows.saturating_sub(1);
        let laid = lay(card, &colors, max_width, max_height, look.painted);
        let height = laid.rows.len() as u16;
        if laid.width < 8 || height < 3 {
            return None;
        }
        let area = Rect { left: i32::from((screen.cols - laid.width) / 2), top: i32::from((max_height - height) / 2), width: laid.width, height };
        let mut graphics = Vec::new();
        for (index, row) in laid.rows.iter().enumerate() {
            let at = area.top + index as i32;
            graphics.extend(put_row(frame, row, area.left, at, look.painted).into_iter().map(|(col, graphic)| (col, index as u16, graphic)));
        }
        if look.painted {
            ensure_font();
            let cell = paint::cell_px(screen);
            let fills: Vec<(u16, std::ops::Range<u16>, [u8; 4])> = laid.rows.iter().enumerate().flat_map(|(index, row)| row.fills().into_iter().map(move |(columns, fill)| (index as u16, columns, fill))).collect();
            let what = hash(&(
                "card",
                look.canvas(),
                cell,
                (laid.width, height),
                &fills,
                laid.field.map(|rect| (rect.left, rect.top, rect.width, rect.height)),
                colors.edge,
                graphics.iter().map(|(col, row, graphic)| (*col, *row, graphic.key(cell))).collect::<Vec<_>>(),
            ));
            let canvas_color = look.canvas();
            let glass = self.image(what, images, || {
                let (width, height) = (u32::from(laid.width) * cell.0, u32::from(height) * cell.1);
                let [r, g, b] = canvas_color;
                let backdrop = PixelFrame::new(width, height, [r, g, b, 255].repeat((width * height) as usize).into()).ok()?;
                // A flat backdrop blurs to itself: the smallest blur draws
                // the host's glass over the canvas.
                let spec = PanelSpec {
                    rect: PixelRect::new(0, 0, width, height),
                    corners: CornerMask::ALL,
                    radius: RADIUS,
                    blur_radius: 1,
                    damping: glass_tint(canvas_color),
                    border: light_border(canvas_color),
                    ground: canvas_color,
                };
                let pixels = |rect: Rect| PixelRect::new(rect.left as u32 * cell.0, rect.top as u32 * cell.1, u32::from(rect.width) * cell.0, u32::from(rect.height) * cell.1);
                blurred_panel(&backdrop, &spec, |canvas| {
                    for (row, columns, fill) in &fills {
                        let rect = Rect { left: i32::from(columns.start), top: i32::from(*row), width: columns.end - columns.start, height: 1 };
                        rounded_fill(canvas, pixels(rect), SELECTION_RADIUS, *fill);
                    }
                    if let Some(field) = laid.field {
                        outline(canvas, pixels(field), SELECTION_RADIUS, colors.edge);
                    }
                    for (col, row, graphic) in &graphics {
                        if let Some(picture) = raster(graphic, cell) {
                            blit(canvas, &picture, u32::from(*col) * cell.0, u32::from(*row) * cell.1);
                        }
                    }
                })
                .ok()
            });
            if let Some(key) = glass {
                place(frame, key, area, Z_GLASS, 0);
            }
        } else {
            draw_frame(frame, area, colors.frame, colors.base);
        }
        if let Some((row, col)) = laid.caret {
            frame.cursor = Some(CursorPlace { col: (area.left + i32::from(col)) as u16, row: (area.top + i32::from(row)) as u16, ..CursorPlace::default() });
        } else if frame.cursor.is_some_and(|cursor| inside(area, cursor.col, cursor.row)) {
            frame.cursor = None;
        }
        let select = PAD - 2;
        let items = laid.items.iter().map(|row| Rect { left: area.left + i32::from(select), top: area.top + i32::from(*row), width: laid.width - 2 * select, height: 1 }).collect();
        Some(Placed { card: area, items })
    }

    /// Drops the images no screen drew since the last call. Call it once
    /// a frame, after everything was drawn.
    pub fn finish(&mut self, images: &mut ImageStore) {
        let used = std::mem::take(&mut self.used);
        images.retain(|key| key.0 & KEY_BIT == 0 || used.contains(&key));
        self.kept.retain(|_, key| used.contains(key));
    }

    /// The image drawn from `what`, kept or drawn now.
    fn image(&mut self, what: u64, images: &mut ImageStore, draw: impl FnOnce() -> Option<PixelFrame>) -> Option<ImageKey> {
        let key = match self.kept.get(&what) {
            Some(key) if images.contains(*key) => *key,
            _ => {
                let picture = draw()?;
                let key = ImageKey(KEY_BIT | self.next);
                self.next += 1;
                images.insert_png(key, paint::encode_png(&picture).ok()?.into()).ok()?;
                self.kept.insert(what, key);
                key
            }
        };
        self.used.insert(key);
        Some(key)
    }
}

fn place(frame: &mut Frame, key: ImageKey, cells: Rect, z: i8, tile: u32) {
    frame.images.push(Placement { key, cells, z, source: ImageSource::Paint { layer: LAYER, tile }, rounded: None });
}

fn hash(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Keycap legends need the font the painter sets.
fn ensure_font() {
    if !zydra_desktop_paint::canvas::font_ready() {
        let _ = zydra_desktop_paint::canvas::set_font(paint::FONT);
    }
}

/// The host bar's row (`ui::status::host_footer`): the padlock, `zydra ·
/// place` on the accent's tint and its arrow, the phase with its sweep,
/// the keys at the right end.
fn bar_row(bar: &Bar, cols: u16, colors: &FooterColors, painted: bool) -> CellRow {
    let available = cols.saturating_sub(MARGIN * 2);
    let plain = colors.plain(colors.text);
    let segment = colors.segment();
    let mut row = CellRow::default();
    row.spaces(MARGIN, segment);
    if available >= 8 {
        match symbols::icon(Symbol::LOCK.0, segment.fg) {
            Some(icon) if painted => row.graphic(GraphicCell::icon(icon, 2, false, LOCK_TEXT, segment)),
            _ => {
                row.text(LOCK_TEXT, segment, 2);
            }
        }
    }
    row.text("zydra", CellStyle { bold: true, ..segment }, available.saturating_sub(row.width()));
    if !bar.place.is_empty() {
        let room = (MARGIN + available).saturating_sub(row.width() + 4);
        if room >= 3 + bar.place.width() as u16 {
            row.text(" \u{B7} ", segment, 3);
            row.text(&bar.place, segment, bar.place.width() as u16);
        }
    }
    if row.width() + 2 <= MARGIN + available {
        row.spaces(1, segment);
        row.graphic(GraphicCell::arrow(colors.fill(colors.accent, SEGMENT_ALPHA), plain));
    }
    let mut keys = CellRow::default();
    for (index, hint) in bar.hints.iter().enumerate() {
        if index > 0 {
            keys.spaces(GAP, plain);
        }
        let caps: Vec<&str> = hint.keys.iter().map(String::as_str).collect();
        keys.append(key_hint(&caps, &hint.label, colors));
    }
    let keys = (row.width() + keys.width() + GAP <= MARGIN + available).then_some(keys);
    let right = MARGIN + available - keys.as_ref().map_or(0, CellRow::width);
    if let Some(label) = &bar.phase {
        let mut item = CellRow::default();
        if bar.sweep.is_some() || bar.percent.is_some() {
            item.graphic(GraphicCell::progress(bar.percent, bar.sweep.unwrap_or(0), PROGRESS_COLUMNS, colors.fill(colors.accent, 255), colors.fill(colors.text, 40), plain));
            item.spaces(1, plain);
        }
        let room = right.saturating_sub(row.width() + GAP + item.width());
        if room >= MIN_TEXT.min(label.width() as u16) {
            item.text_elided(label, plain, room);
            row.spaces(GAP, plain);
            row.append(item);
        }
    }
    row.spaces(right.saturating_sub(row.width()), plain);
    if let Some(keys) = keys {
        row.append(keys);
    }
    row.spaces(cols.saturating_sub(row.width()), plain);
    row
}

/// The card's rows: a blank, the title (and its aside), a blank, the
/// lines, the field, the items, a blank, the hints, a blank, as the host's
/// loading card stacks them. At most `max_height` rows; the lines give way
/// first.
fn lay(card: &Card, colors: &CardColors, max_width: u16, max_height: u16, painted: bool) -> Laid {
    let keycap = |key: &str| GraphicCell::keycap(key, colors.keycap, colors.plain(colors.muted));
    let item_width = |item: &Item| {
        let note = if item.note.is_empty() { 0 } else { item.note.width() + 3 };
        item.label.width() + note + 2 + keycap(&item.key.to_string()).columns as usize
    };
    let hints = hints_row(&card.hints, colors, keycap);
    let aside = if card.aside.is_empty() { 0 } else { card.aside.width() + 2 };
    let content = [card.title.width() + aside, hints.width() as usize, if card.field.is_some() { 32 } else { 0 }]
        .into_iter()
        .chain(card.lines.iter().map(|(line, _)| line.width().min(usize::from(TEXT))))
        .chain(card.items.iter().map(item_width))
        .max()
        .unwrap_or(0);
    let width = (content.min(usize::from(u16::MAX)) as u16 + 2 * PAD).clamp(MIN_WIDTH.min(max_width), max_width);
    let text = width.saturating_sub(2 * PAD);
    let blank = || {
        let mut row = CellRow::default();
        row.spaces(width, colors.plain(colors.text));
        row
    };
    let padded = |cells: CellRow| {
        let mut row = CellRow::default();
        row.spaces(PAD, colors.plain(colors.text));
        let used = cells.width().min(text);
        row.append(cells);
        row.spaces(width.saturating_sub(PAD + used), colors.plain(colors.text));
        row
    };
    let mut title = CellRow::default();
    let used = title.text_elided(&card.title, CellStyle { bold: true, ..colors.plain(colors.text) }, text.saturating_sub(aside as u16));
    if aside > 0 {
        title.spaces(text.saturating_sub(used + card.aside.width() as u16), colors.plain(colors.text));
        title.text(&card.aside, colors.plain(colors.muted), card.aside.width() as u16);
    }
    let mut body: Vec<CellRow> = Vec::new();
    for (line, tone) in &card.lines {
        for piece in wrap(line, usize::from(text.max(1))) {
            let mut row = CellRow::default();
            row.text(&piece, colors.plain(colors.tone(*tone)), text);
            body.push(padded(row));
        }
    }
    let fixed = 4 + if card.field.is_some() { 2 } else { 0 } + if card.items.is_empty() { 0 } else { 1 + card.items.len() } + if card.hints.is_empty() { 0 } else { 2 };
    body.truncate(usize::from(max_height).saturating_sub(fixed));
    let mut rows = vec![blank(), padded(title), blank()];
    rows.extend(body);
    let mut caret = None;
    let mut field_rect = None;
    if let Some(shown) = &card.field {
        rows.push(blank());
        let mut cells = CellRow::default();
        let style = CellStyle::filled(colors.text, colors.base, colors.field);
        cells.spaces(PAD - 1, colors.plain(colors.text));
        cells.spaces(1, style);
        let room = text.saturating_sub(1);
        // The field's end of the text: the caret stays in view.
        let mut tail: String = shown.chars().rev().scan(0usize, |used, char| {
            *used += char.width().unwrap_or(0);
            (*used <= usize::from(room)).then_some(char)
        }).collect();
        tail = tail.chars().rev().collect();
        let used = cells.text(&tail, style, room);
        cells.spaces(text + 1 - used, style);
        cells.spaces(width.saturating_sub(cells.width()), colors.plain(colors.text));
        let row = rows.len() as u16;
        caret = Some((row, PAD + used));
        field_rect = painted.then_some(Rect { left: i32::from(PAD - 1), top: i32::from(row), width: text + 2, height: 1 });
        rows.push(cells);
    }
    let mut items = Vec::new();
    if !card.items.is_empty() {
        // The title's blank serves when no lines come between.
        if rows.len() > 3 {
            rows.push(blank());
        }
        for item in &card.items {
            let ground = if item.selected { CellStyle::filled(colors.text, colors.base, colors.select) } else { colors.plain(colors.text) };
            let on = |fg: [u8; 3]| CellStyle { fg, ..ground };
            let mut cells = CellRow::default();
            cells.spaces(PAD - 2, colors.plain(colors.text));
            cells.spaces(2, ground);
            let chip = GraphicCell::keycap(&item.key.to_string(), colors.keycap, CellStyle { fg: colors.muted, ..ground });
            let room = text.saturating_sub(chip.columns + 2);
            let mut used = cells.text_elided(&item.label, on(colors.text), room);
            if !item.note.is_empty() && used + 3 < room {
                used += cells.text(" \u{B7} ", on(colors.muted), 3);
                used += cells.text_elided(&item.note, on(colors.muted), room - used);
            }
            cells.spaces(text.saturating_sub(used + chip.columns), ground);
            cells.graphic(chip);
            cells.spaces(2, ground);
            cells.spaces(width.saturating_sub(cells.width()), colors.plain(colors.text));
            items.push(rows.len() as u16);
            rows.push(cells);
        }
    }
    if !card.hints.is_empty() {
        rows.push(blank());
        rows.push(padded(hints));
    }
    rows.push(blank());
    rows.truncate(usize::from(max_height));
    items.retain(|row| usize::from(*row) < rows.len());
    if caret.is_some_and(|(row, _)| usize::from(row) >= rows.len()) {
        caret = None;
        field_rect = None;
    }
    Laid { rows, width, items, caret, field: field_rect }
}

fn hints_row(hints: &[Hint], colors: &CardColors, keycap: impl Fn(&str) -> GraphicCell) -> CellRow {
    let mut row = CellRow::default();
    for (index, hint) in hints.iter().enumerate() {
        if index > 0 {
            row.spaces(KEY_GAP, colors.plain(colors.text));
        }
        for key in &hint.keys {
            row.graphic(keycap(key));
        }
        row.spaces(1, colors.plain(colors.text));
        row.text(&hint.label, colors.plain(colors.body), hint.label.width() as u16);
    }
    row
}

/// Writes `row` into the frame from `left`, `top`; returns its graphics by
/// column. `painted`: every cell shows the images under it, and graphics
/// leave theirs blank for their pictures; else graphics show their text
/// stand-ins.
fn put_row(frame: &mut Frame, row: &CellRow, left: i32, top: i32, painted: bool) -> Vec<(u16, GraphicCell)> {
    let mut graphics = Vec::new();
    let rgb = |[r, g, b]: [u8; 3]| Rgb { r, g, b };
    let shows = if painted { DEFAULT_BG } else { 0 };
    for (col, cell) in row.positioned() {
        let at = left + i32::from(col);
        match cell {
            PaintCell::Text { grapheme, columns, style } => {
                let style_attrs = if style.bold { attrs::BOLD } else { 0 } | if style.underline { attrs::UNDERLINE } else { 0 };
                let fg = rgb(style.fg);
                if let Some(target) = frame.cell_mut(at, top) {
                    *target = Cell { text: CellText::new(grapheme), fg, bg: rgb(style.bg), attrs: style_attrs | shows, link: None };
                }
                for extra in 1..i32::from(*columns) {
                    if let Some(target) = frame.cell_mut(at + extra, top) {
                        *target = Cell { attrs: shows, ..Cell::blank(fg, rgb(style.bg)) };
                    }
                }
            }
            PaintCell::Graphic(graphic) => {
                let substitute: Vec<char> = graphic.substitute.chars().collect();
                for index in 0..i32::from(graphic.columns) {
                    let Some(target) = frame.cell_mut(at + index, top) else { continue };
                    let bg = rgb(graphic.style.bg);
                    *target = if painted {
                        Cell { attrs: DEFAULT_BG, ..Cell::blank(rgb(graphic.style.fg), bg) }
                    } else {
                        let fg = graphic.substitute_fg.as_ref().and_then(|fgs| fgs.get(index as usize).copied()).unwrap_or(graphic.style.fg);
                        let text = substitute.get(index as usize).map(|char| char.to_string()).unwrap_or_default();
                        Cell { text: CellText::new(&text), fg: rgb(fg), bg, attrs: 0, link: None }
                    };
                }
                graphics.push((col, graphic.clone()));
            }
        }
    }
    graphics
}

/// A graphic's picture over its cells' ground. The client's
/// `desktop-paint` (no `live-desktop`) rasters chips and arrows; icons go
/// through [`icon_picture`].
fn raster(graphic: &GraphicCell, cell: (u32, u32)) -> Option<PixelFrame> {
    match &graphic.graphic {
        Graphic::Icon { icon, round } => icon_picture(icon, cell.0 * u32::from(graphic.columns), cell.1, *round).ok(),
        Graphic::Progress { .. } => None,
        _ => graphic.raster(cell).ok(),
    }
}

/// The bar's progress picture on `bg`: a pill track lit from its left end
/// to `percent`, or (the host bar's `Some(None)` phase) a third of it lit,
/// moving right over [`PROGRESS_PHASES`] steps.
fn sweep((width, height): (u32, u32), percent: Option<u8>, phase: u8, fill: [u8; 3], track: [u8; 3], bg: [u8; 3]) -> Option<PixelFrame> {
    let mut canvas = Canvas::new(width.max(1), height.max(1)).ok()?;
    canvas.fill(PixelRect::new(0, 0, width, height), [bg[0], bg[1], bg[2], 255]);
    let bar = (height / 4).max(3).min(height);
    let y = (height - bar) / 2;
    rounded_fill(&mut canvas, PixelRect::new(0, y, width, bar), bar, [track[0], track[1], track[2], 255]);
    let (left, right) = match percent {
        Some(percent) => (0, width * u32::from(percent.min(100)) / 100),
        None => {
            let lit = (width / 3).max(bar);
            let travel = width + lit;
            let start = (u32::from(phase % PROGRESS_PHASES) * travel / u32::from(PROGRESS_PHASES)) as i64 - i64::from(lit);
            (start.max(0) as u32, (start + i64::from(lit)).clamp(0, i64::from(width)) as u32)
        }
    };
    if right > left {
        rounded_fill(&mut canvas, PixelRect::new(left, y, right - left, bar), bar, [fill[0], fill[1], fill[2], 255]);
    }
    Some(canvas.into_frame())
}

/// A 1 px rounded outline inside `rect`.
fn outline(canvas: &mut Canvas, rect: PixelRect, radius: u32, color: [u8; 4]) {
    let radius = radius.min(rect.width / 2).min(rect.height / 2);
    let outer = SourceRect { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
    let inner = SourceRect { x: rect.x + 1, y: rect.y + 1, width: rect.width.saturating_sub(2), height: rect.height.saturating_sub(2) };
    for y in rect.y..rect.y + rect.height {
        for x in rect.x..rect.x + rect.width {
            let coverage = rounded_coverage(outer, radius, CornerMask::ALL, x, y).saturating_sub(rounded_coverage(inner, radius.saturating_sub(1), CornerMask::ALL, x, y));
            if coverage != 0 {
                canvas.blend(x as i32, y as i32, [color[0], color[1], color[2], (u32::from(color[3]) * u32::from(coverage) / 255) as u8]);
            }
        }
    }
}

fn blit(canvas: &mut Canvas, picture: &PixelFrame, x: u32, y: u32) {
    let row = picture.width() as usize * 4;
    for (index, pixels) in picture.rgba().chunks_exact(row).enumerate() {
        canvas.blend_row(x, y + index as u32, pixels);
    }
}

/// The text tier's frame: a rounded box-drawing outline on the card's
/// outer ring, which its blank first and last rows and side padding keep
/// free.
fn draw_frame(frame: &mut Frame, area: Rect, color: [u8; 3], base: [u8; 3]) {
    let (fg, bg) = (Rgb { r: color[0], g: color[1], b: color[2] }, Rgb { r: base[0], g: base[1], b: base[2] });
    let (right, bottom) = (area.left + i32::from(area.width) - 1, area.top + i32::from(area.height) - 1);
    let mut put = |col: i32, row: i32, glyph: &str| {
        if let Some(cell) = frame.cell_mut(col, row) {
            *cell = Cell { text: CellText::new(glyph), fg, bg, attrs: 0, link: None };
        }
    };
    for col in area.left + 1..right {
        put(col, area.top, "\u{2500}");
        put(col, bottom, "\u{2500}");
    }
    for row in area.top + 1..bottom {
        put(area.left, row, "\u{2502}");
        put(right, row, "\u{2502}");
    }
    put(area.left, area.top, "\u{256D}");
    put(right, area.top, "\u{256E}");
    put(area.left, bottom, "\u{2570}");
    put(right, bottom, "\u{256F}");
}

fn inside(area: Rect, col: u16, row: u16) -> bool {
    let (col, row) = (i32::from(col), i32::from(row));
    (area.left..area.left + i32::from(area.width)).contains(&col) && (area.top..area.top + i32::from(area.height)).contains(&row)
}

/// `text`'s lines broken at spaces to at most `width` cells, a longer
/// word cut.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let fits = line.width() + usize::from(!line.is_empty()) + word.width() <= width;
            if !line.is_empty() && !fits {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            for char in word.chars() {
                if line.width() + char.width().unwrap_or(0) > width {
                    lines.push(std::mem::take(&mut line));
                }
                line.push(char);
            }
        }
        lines.push(line);
    }
    lines
}

/// The line printed after the terminal is restored, the bar's segment in
/// front: `zydra · place ▌ text`, in the terminal's colours when `color`
/// (24-bit SGR; stderr is a terminal and NO_COLOR is unset), plain text
/// otherwise.
pub fn farewell(theme: &Colors, place: &str, text: &str, color: bool) -> String {
    let label = if place.is_empty() { "zydra".to_owned() } else { format!("zydra \u{B7} {place}") };
    if !color {
        return format!("{label}: {text}");
    }
    let colors = FooterColors::on_canvas(theme);
    let segment = colors.segment();
    let sgr = |fg: [u8; 3], bg: [u8; 3]| format!("\x1b[38;2;{};{};{};48;2;{};{};{}m", fg[0], fg[1], fg[2], bg[0], bg[1], bg[2]);
    let arrow = over(colors.fill(colors.accent, SEGMENT_ALPHA), colors.base);
    format!(
        "{} \x1b[1m{label}\x1b[22m \x1b[0m\x1b[38;2;{};{};{}m\u{258C}\x1b[0m {text}",
        sgr(segment.fg, segment.bg),
        arrow[0],
        arrow[1],
        arrow[2],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use zydra_proto::Screen;

    fn screen(cols: u16, rows: u16) -> Screen {
        Screen { cols, rows, cell_width: 10, cell_height: 20, ..Screen::default() }
    }

    fn text(frame: &Frame) -> String {
        (0..frame.screen.rows)
            .map(|row| frame.row(row).unwrap().iter().map(|cell| if cell.text.is_empty() { " " } else { cell.text.as_str() }).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn card() -> Card {
        Card {
            title: "No SSH key".into(),
            lines: vec![("zydra signs in with an SSH key, and this computer has none to offer.".into(), Tone::Body)],
            hints: vec![Hint::new(&["r"], "try again"), Hint::new(&["q"], "quit")],
            ..Card::default()
        }
    }

    fn bar() -> Bar {
        Bar { place: "zydra.sh".into(), phase: Some("Connecting".into()), sweep: Some(3), percent: None, hints: vec![Hint::new(&["ctrl", "c"], "quit")] }
    }

    #[test]
    fn wraps_at_spaces_and_cuts_long_words() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("a\nb", 10), ["a", "b"]);
        assert_eq!(wrap("", 10), [""]);
    }

    #[test]
    fn the_text_tier_frames_the_card_and_writes_the_bar_as_text() {
        let look = Look::new(None, false);
        let mut frame = Frame::new(screen(100, 30), &Cell::default());
        let mut images = ImageStore::default();
        let mut side = Side::default();
        side.canvas(&mut frame, &look);
        side.bar(&mut frame, &look, &bar(), &mut images);
        let placed = side.card(&mut frame, &look, &card(), &mut images).expect("room");
        side.finish(&mut images);
        let drawn = text(&frame);
        assert!(drawn.contains("\u{256D}\u{2500}"), "{drawn}");
        assert!(drawn.contains("No SSH key"), "{drawn}");
        assert!(drawn.contains("[r] try again   [q] quit"), "{drawn}");
        let last = drawn.lines().last().unwrap();
        assert!(last.contains("# zydra \u{B7} zydra.sh \u{258C}"), "{last}");
        assert!(last.contains("Connecting") && last.trim_end().ends_with("[ctrl][c] quit"), "{last}");
        assert!(frame.images.is_empty() && images.is_empty(), "no pictures in the text tier");
        // Centred above the bar, on the glass's average colour.
        assert_eq!(placed.card.left, i32::from((100 - placed.card.width) / 2));
        let base = panel_base([0; 3]);
        let inner = frame.cell(placed.card.left + 1, placed.card.top + 1).unwrap();
        assert_eq!((inner.bg.r, inner.bg.g, inner.bg.b), (base[0], base[1], base[2]));
        assert!(frame.cells.iter().all(|cell| !cell.shows_under()));
    }

    #[test]
    fn the_kitty_tier_draws_the_glass_and_the_strip_under_blank_cells_and_keeps_them() {
        let look = Look::new(None, true);
        let mut images = ImageStore::default();
        let mut side = Side::default();
        let draw = |side: &mut Side, images: &mut ImageStore| {
            let mut frame = Frame::new(screen(100, 30), &Cell::default());
            side.canvas(&mut frame, &look);
            side.bar(&mut frame, &look, &bar(), images);
            let placed = side.card(&mut frame, &look, &card(), images).expect("room");
            side.finish(images);
            (frame, placed)
        };
        let (frame, placed) = draw(&mut side, &mut images);
        // The glass, the strip and the sweep.
        assert_eq!(frame.images.len(), 3, "{:?}", frame.images);
        assert!(frame.images.iter().all(|placement| placement.key.0 & KEY_BIT != 0 && placement.z <= crate::frame::z::UNDER_CELLS));
        let glass = frame.images.iter().find(|placement| placement.cells == placed.card).expect("the glass");
        assert_eq!(images.size(glass.key), Some((u32::from(placed.card.width) * 10, u32::from(placed.card.height) * 20)));
        // Card cells show the glass; chips are blank over their pictures.
        let card_text = text(&frame);
        assert!(card_text.contains("No SSH key") && card_text.contains("try again") && !card_text.contains("[r]"), "{card_text}");
        assert!(frame.cell(placed.card.left + 1, placed.card.top + 1).unwrap().shows_under());
        // The same screen again sends nothing new.
        let keys: Vec<ImageKey> = frame.images.iter().map(|placement| placement.key).collect();
        let (again, _) = draw(&mut side, &mut images);
        assert_eq!(again.images.iter().map(|placement| placement.key).collect::<Vec<_>>(), keys);
        assert_eq!(images.len(), 3);
        // Nothing drawn: every image of this module goes.
        side.finish(&mut images);
        assert!(images.is_empty());
    }

    #[test]
    fn items_take_the_selection_and_the_field_the_caret() {
        let look = Look::new(None, false);
        let mut frame = Frame::new(screen(80, 24), &Cell::default());
        let mut images = ImageStore::default();
        let mut card = card();
        card.field = Some("\u{2022}\u{2022}\u{2022}".into());
        card.items = vec![
            Item { key: 'd', label: "Detach".into(), note: "the desktop keeps running".into(), selected: false },
            Item { key: 'y', label: "Copy diagnostics".into(), note: String::new(), selected: true },
        ];
        let placed = Side::default().card(&mut frame, &look, &card, &mut images).expect("room");
        assert_eq!(placed.items.len(), 2);
        let row = |rect: Rect| (rect.left..rect.left + i32::from(rect.width)).map(|col| frame.cell(col, rect.top).unwrap().text.as_str().to_owned()).collect::<String>();
        assert!(row(placed.items[0]).contains("Detach \u{B7} the desktop keeps running") && row(placed.items[0]).trim_end().ends_with("[d]"));
        let selected = frame.cell(placed.items[1].left + 1, placed.items[1].top).unwrap().bg;
        let plain = frame.cell(placed.items[0].left + 1, placed.items[0].top).unwrap().bg;
        assert_ne!(selected, plain, "the selection fills its row");
        let cursor = frame.cursor.expect("the caret");
        assert_eq!(frame.cell(i32::from(cursor.col) - 1, i32::from(cursor.row)).unwrap().text.as_str(), "\u{2022}");
    }

    #[test]
    fn a_tiny_screen_draws_what_fits() {
        let look = Look::new(None, true);
        let mut images = ImageStore::default();
        let mut side = Side::default();
        for (cols, rows) in [(1, 1), (5, 3), (20, 4), (300, 2), (30, 10)] {
            let mut frame = Frame::new(screen(cols, rows), &Cell::default());
            side.canvas(&mut frame, &look);
            side.bar(&mut frame, &look, &bar(), &mut images);
            let _ = side.card(&mut frame, &look, &card(), &mut images);
            assert_eq!(frame.cells.len(), usize::from(cols) * usize::from(rows));
        }
    }

    #[test]
    fn the_farewell_names_the_place_in_colour_or_plainly() {
        let theme = Look::new(None, false).theme;
        assert_eq!(farewell(&theme, "local", "Detached.", false), "zydra \u{B7} local: Detached.");
        let coloured = farewell(&theme, "local", "Detached.", true);
        assert!(coloured.contains("zydra \u{B7} local") && coloured.ends_with("\x1b[0m Detached."), "{coloured:?}");
    }
}
