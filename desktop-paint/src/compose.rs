// SPDX-License-Identifier: AGPL-3.0-only
//! A recorded desktop (format 1.1) drawn at full size, as the compositor
//! sends it and Kitty draws it: the web player shows recordings with this.
//!
//! The layers go in Kitty's order. First the cell backgrounds of the text
//! plane, then the images below the text (window pictures under their
//! rounded masks and the empty workspace's slot at z -3, the status bar's
//! glass at z -2, its keycap chips at z -1), then the text in the vendored
//! font at the size [`cell_font`] picks, then the images above it (each
//! window's border and title tag, z 1). The status bar shows the recorded
//! workspace label and focused title with the recording indicator and the
//! default key hints; the timeline lives in the player's own bar.
//!
//! Each step uses the drawing the compositor uses for that layer
//! ([`chrome_image`], [`apply_inner_rounded_mask`], [`status::footer`],
//! [`WorkspacePlaceholder::visit_ring`], [`GraphicCell::raster`]), so a
//! recording at its own cell size comes out as the desktop showed it
//! (`ui::session_tests::timeline::past` checks it pixel for pixel).
//!
//! A [`Composer`] keeps its last composition. What depends only on the
//! layout and the hovered window (chrome, title tags, the status bar, the
//! placeholder, the hover veil) is drawn once for them; a later frame with
//! the same layout redraws only the rectangles whose cells or pictures
//! changed, every layer in them, so the pixels are the ones a full
//! composition gives. A hover that moved redraws the two tiles.
//!
//! The hovered tile is lit as on the desktop: the hovered border, and the
//! veil ([`hover_veil`]) between the images below the text and the text.
//! Kitty composites the veil in linear light, so it is applied that way
//! here while the other layers blend in sRGB.
use crate::{
    canvas::{Canvas, GlyphCache, PixelRect, cell_font, font_ready},
    cells::{Cell as RowCell, CellRow, GraphicCell},
    chrome::{ChromeGeometry, ChromeLook, Emphasis, HOVER_LIFT_ALPHA, apply_inner_rounded_mask, chrome_border, chrome_geometry, chrome_image, chrome_separator, hover_veil},
    frame::{AppSize, PixelFrame, resample},
    inline::rect_pixel_geometry,
    layout::{CornerMask, Rect, Visible, desktop_area, signed, visible},
    palette::ThemeColors,
    placeholder::{WorkspacePlaceholder, placeholder_color, placeholder_fill},
    status::{self, FooterColors, FooterInput, TimelineIndicator},
};
use anyhow::{Result, ensure};
use std::sync::LazyLock;
use unicode_width::UnicodeWidthStr as _;
use zydra_timeline_format::model::{attrs, corner_bits, window_flags};
use zydra_timeline_format::{Color, Grid, Layout, PaneId, Window};

/// The desktop's default key bindings as the status bar shows them
/// (`ui::keymap`, `Command::defaults`; the backend checks they agree).
pub const MENU_KEYS: [&str; 2] = ["alt", "m"];
pub const LAUNCHER_KEYS: [&str; 2] = ["alt", "p"];
pub const BINDINGS_KEYS: [&str; 2] = ["alt", "/"];
pub const OVERVIEW_KEYS: [&str; 2] = ["alt", "space"];

/// What a recorded window shows: its terminal's cells, its picture (the
/// recorded region of the decoded video, at any size), or the picture it
/// showed in the [`Composer`]'s last composition.
#[derive(Clone, Copy)]
pub enum Content<'a> {
    Cells(&'a Grid),
    Pixels(&'a PixelFrame),
    /// The picture this window showed last time, if the composer kept one
    /// at this size ([`Composer::keeps`]); otherwise the window shows none.
    Kept,
}

/// The terminal a layout recorded at `screen`'s columns and rows shows with
/// `cell` sized cells.
pub fn screen_size(layout: &Layout, cell: (u32, u32)) -> Result<AppSize> {
    let (cols, rows) = (layout.screen.cols, layout.screen.rows);
    ensure!(cols > 0 && rows > 0 && cell.0 > 0 && cell.1 > 0, "the recorded screen has no cells");
    let pixels = |cells: u16, size: u32| u16::try_from(u32::from(cells) * size).ok();
    match (pixels(cols, cell.0), pixels(rows, cell.1)) {
        (Some(pixel_width), Some(pixel_height)) => Ok(AppSize { cols, rows, pixel_width, pixel_height }),
        _ => anyhow::bail!("the composed desktop would be too large"),
    }
}

fn rect(rect: zydra_timeline_format::Rect) -> Rect {
    Rect::new(rect.left as isize, rect.top as isize, rect.width, rect.height)
}

fn corners(bits: u8) -> CornerMask {
    CornerMask {
        top_left: bits & corner_bits::TOP_LEFT != 0,
        top_right: bits & corner_bits::TOP_RIGHT != 0,
        bottom_right: bits & corner_bits::BOTTOM_RIGHT != 0,
        bottom_left: bits & corner_bits::BOTTOM_LEFT != 0,
    }
}

/// Whether `window`'s content shows (it is not a title-only or hidden one).
fn content_shown(window: &Window) -> bool {
    window.flags & (window_flags::TITLE_ONLY | window_flags::CONTENT_HIDDEN) == 0
}

/// Where the compositor draws `window`'s picture, in pixels of the desktop
/// area: a cell app's content inside its tile's one-cell inset, any other
/// app's whole tile. None without chrome.
pub fn picture_rect(window: &Window, area: AppSize) -> Option<(i64, i64, u32, u32)> {
    let tile = rect(window.chrome?.tile);
    let content = rect(window.rect);
    let inset = Rect::new(tile.left + 1, tile.top + 1, tile.width.saturating_sub(2), tile.height.saturating_sub(2));
    let drawn = if tile != content && content == inset { content } else { tile };
    Some(rect_pixel_geometry(drawn, area))
}

/// The pixel size each shown picture of `layout` is drawn at with `cell`
/// sized cells, by pane: a picture of that size goes in unscaled.
pub fn picture_sizes(layout: &Layout, cell: (u32, u32)) -> Result<Vec<(PaneId, u32, u32)>> {
    let area = desktop_area(screen_size(layout, cell)?);
    Ok(layout
        .windows
        .iter()
        .filter(|window| content_shown(window))
        .filter_map(|window| picture_rect(window, area).map(|(_, _, width, height)| (window.pane, width, height)))
        .filter(|(_, width, height)| *width > 0 && *height > 0)
        .collect())
}

/// One cell of the text plane: what the terminal shows there.
#[derive(Clone, Copy)]
struct Shown<'s> {
    text: &'s str,
    color: [u8; 3],
    /// A cell left at the default background shows what is under the text.
    back: Option<[u8; 3]>,
}

struct Plane<'s> {
    cols: u16,
    rows: u16,
    cells: Vec<Option<Shown<'s>>>,
}

impl<'s> Plane<'s> {
    fn put(&mut self, col: isize, row: isize, shown: Shown<'s>) {
        if (0..signed(self.cols)).contains(&col) && (0..signed(self.rows)).contains(&row) {
            self.cells[row as usize * usize::from(self.cols) + col as usize] = Some(shown);
        }
    }

    /// `row`'s cells from column `left`: text cells as text, graphics by
    /// their background (their chips are images below the text).
    fn put_row(&mut self, row: u16, left: u16, cells: &'s CellRow) {
        for (offset, cell) in cells.positioned() {
            let col = left.saturating_add(offset);
            let style = cell.style();
            let text = match cell {
                RowCell::Text { grapheme, .. } => grapheme,
                RowCell::Graphic(_) => "",
            };
            for extra in 0..cell.columns() {
                let text = if extra == 0 { text } else { "" };
                self.put(signed(col.saturating_add(extra)), signed(row), Shown { text, color: style.fg, back: Some(style.bg) });
            }
        }
    }
}

/// The graphic cells of `cells` placed on `row` from column `left`: the
/// key cap chips, drawn as images below the text.
fn chips_of(row: u16, left: u16, cells: &CellRow) -> impl Iterator<Item = (u16, u16, &GraphicCell)> {
    cells.positioned().filter_map(move |(offset, cell)| match cell {
        RowCell::Graphic(graphic) => Some((row, left.saturating_add(offset), graphic)),
        RowCell::Text { .. } => None,
    })
}

/// Images on one side of the text over the pixels of `area`, composed
/// among themselves as Kitty stacks them, in straight alpha.
struct Layer {
    area: PixelRect,
    rgba: Vec<u8>,
}

impl Layer {
    fn new(area: PixelRect) -> Self {
        Self { area, rgba: vec![0; area.width as usize * area.height as usize * 4] }
    }

    fn put(&mut self, x: i64, y: i64, pixel: [u8; 4], bottom: u32) {
        let (left, top) = (x - i64::from(self.area.x), y - i64::from(self.area.y));
        if left < 0 || top < 0 || left >= i64::from(self.area.width) || top >= i64::from(self.area.height) || y >= i64::from(bottom) {
            return;
        }
        let at = (top as usize * self.area.width as usize + left as usize) * 4;
        over(&mut self.rgba[at..at + 4], &pixel);
    }

    /// An image of `width` px rows with its top-left pixel at `x`, `y`,
    /// nothing below row `bottom`.
    fn image(&mut self, rgba: &[u8], width: u32, (x, y): (i64, i64), bottom: u32) {
        let (width, height) = (i64::from(width), (rgba.len() / (width as usize * 4).max(1)) as i64);
        let area_bottom = i64::from(self.area.y + self.area.height).min(i64::from(bottom));
        let rows = (i64::from(self.area.y) - y).max(0)..(area_bottom - y).min(height);
        let columns = (i64::from(self.area.x) - x).max(0)..(i64::from(self.area.x + self.area.width) - x).min(width);
        if columns.is_empty() {
            return;
        }
        let stride = self.area.width as usize * 4;
        let left = (x + columns.start - i64::from(self.area.x)) as usize * 4;
        for row in rows {
            let source = &rgba[((row * width + columns.start) * 4) as usize..((row * width + columns.end) * 4) as usize];
            let start = (y + row - i64::from(self.area.y)) as usize * stride + left;
            let target = &mut self.rgba[start..start + source.len()];
            for (below, pixel) in target.chunks_exact_mut(4).zip(source.chunks_exact(4)) {
                over(below, pixel);
            }
        }
    }

    /// The pixels of `area`, which lies inside this layer, blended onto
    /// `canvas`, which covers `area`.
    fn blend_onto(&self, area: PixelRect, canvas: &mut Canvas) {
        let stride = self.area.width as usize;
        for y in 0..area.height {
            let start = ((area.y - self.area.y + y) as usize * stride + (area.x - self.area.x) as usize) * 4;
            canvas.blend_row(0, y, &self.rgba[start..start + area.width as usize * 4]);
        }
    }
}

/// `pixel` over `below` in straight alpha, as Kitty stacks two images.
#[inline]
fn over(below: &mut [u8], pixel: &[u8]) {
    let (alpha, behind) = (u32::from(pixel[3]), u32::from(below[3]));
    if alpha == 0 {
        return;
    }
    if alpha == 255 || behind == 0 {
        below.copy_from_slice(pixel);
        return;
    }
    let combined = alpha * 255 + behind * (255 - alpha);
    for channel in 0..3 {
        let mixed = u32::from(pixel[channel]) * alpha * 255 + u32::from(below[channel]) * behind * (255 - alpha);
        below[channel] = ((mixed + combined / 2) / combined) as u8;
    }
    below[3] = ((combined + 127) / 255) as u8;
}

/// A recorded cell colour as the terminal shows it: indexed colours in
/// the theme's palette, as Kitty draws them in its own.
fn cell_color(color: Color, theme: &impl ThemeColors) -> Option<[u8; 3]> {
    match color {
        Color::Default => None,
        Color::Indexed(index) => Some(theme.indexed(index)),
        Color::Rgb(rgb) => Some(rgb),
    }
}

/// The status bar row: the recorded workspace label and focused title, the
/// recording indicator and the default key hints.
pub fn status_row(layout: &Layout, theme: &impl ThemeColors) -> CellRow {
    let label = layout.scene.as_ref().map_or("", |scene| scene.label.as_str());
    let focused = layout.focus.and_then(|focus| layout.windows.iter().find(|window| window.pane == focus)).map(|window| window.title.trim());
    let input = FooterInput {
        cols: layout.screen.cols,
        label,
        editor: None,
        focused: focused.filter(|title| !title.is_empty()),
        focused_phone: false,
        name: None,
        avatar: None,
        maintenance: None,
        agent_warning: None,
        hint: None,
        menu_keys: &MENU_KEYS,
        launcher_keys: &LAUNCHER_KEYS,
        bindings_keys: &BINDINGS_KEYS,
        overview_keys: &OVERVIEW_KEYS,
        timeline: Some(TimelineIndicator::Recording),
        timeline_bar: None,
        agent: None,
        connection: None,
        update_waiting: false,
        covered: 0,
        // A recording's bar shows no publishing.
        published: None,
    };
    status::footer(&input, &FooterColors::new(theme)).row
}

/// What a chrome image is drawn from; its place on the screen aside.
#[derive(Clone, PartialEq)]
struct ChromeKey {
    geometry: ChromeGeometry,
    look: ChromeLook,
    corners: u8,
    title: String,
}

/// Chrome images kept from earlier layouts besides the current one's.
const KEPT_CHROME: usize = 32;

/// What a composition draws from its layout and hovered window alone,
/// drawn once per layout, hover and cell size.
struct Statics {
    layout: Layout,
    cell: (u32, u32),
    size: AppSize,
    area: AppSize,
    /// The text's pixel size and its top in the cell (`cell_font`).
    font: (u32, u32),
    status: CellRow,
    /// The empty workspace's launcher hint: its row, first column and cells.
    hint: Option<(u16, u16, CellRow)>,
    /// The cells inside the placeholder's ring, and their fill.
    inside: Option<(Visible, [u8; 3])>,
    /// The placeholder's ring, pixel by pixel, below the text.
    ring: Vec<(i64, i64, [u8; 4])>,
    /// The status bar's glass and its top.
    glass: (PixelFrame, i64),
    /// Key cap chips and where they go.
    chips: Vec<(PixelFrame, (i64, i64))>,
    /// Every window's border and title tag, above the text.
    above: Layer,
    /// The hovered window ([`hover_target`]) and the screen part of its
    /// tile, which the hover changes.
    hovered: Option<PaneId>,
    hover_tile: Option<PixelRect>,
    /// The hover veil over its tile while its content shows, and where it goes.
    veil: Option<(PixelFrame, (i64, i64))>,
}

impl Statics {
    fn new(layout: &Layout, cell: (u32, u32), size: AppSize, theme: &impl ThemeColors, hovered: Option<PaneId>, chrome: &mut Vec<(ChromeKey, PixelFrame)>) -> Result<Self> {
        let area = desktop_area(size);
        let (width, height) = (u32::from(size.pixel_width), u32::from(size.pixel_height));
        let desktop_bottom = u32::from(area.pixel_height);
        let canvas_color = theme.canvas();
        let status = status_row(layout, theme);

        // The empty workspace's slot: its ring below the text, its inside
        // filled by the text plane, the launcher hint on its middle row.
        let (mut ring, mut inside, mut hint) = (Vec::new(), None, None);
        let placeholder = layout.scene.as_ref().and_then(|scene| scene.placeholder).map(|slot| WorkspacePlaceholder {
            rect: rect(slot),
            color: placeholder_color(theme),
        });
        if let Some(placeholder) = placeholder {
            placeholder.visit_ring(theme, size, |x, y, pixel| ring.push((x, y, pixel)))?;
            inside = placeholder.inside(area).map(|visible| (visible, placeholder_fill(theme)));
            let slot = placeholder.rect;
            if let (Ok(row), Ok(left)) = (u16::try_from(slot.top + signed(slot.height / 2)), u16::try_from(slot.left + 1)) {
                let cells = status::launcher_hint(&LAUNCHER_KEYS, &FooterColors::new(theme));
                let inner = slot.width.saturating_sub(2);
                if row.saturating_add(1) < size.rows && cells.width() <= inner {
                    hint = Some((row, left + (inner - cells.width()) / 2, cells));
                }
            }
        }

        // The status bar: its glass, then the chips of the hint and the bar.
        let fills: Vec<_> = status
            .fills()
            .into_iter()
            .map(|(columns, fill)| (u32::from(columns.start) * cell.0, u32::from(columns.end - columns.start) * cell.0, fill))
            .collect();
        let glass = status::status_strip(canvas_color, width, cell.1, &fills)?;
        let mut chips = Vec::new();
        let hint_chips = hint.iter().flat_map(|(row, left, cells)| chips_of(*row, *left, cells));
        for (row, col, graphic) in hint_chips.chain(chips_of(size.rows - 1, 0, &status)) {
            chips.push((graphic.raster(cell)?, (i64::from(u32::from(col) * cell.0), i64::from(u32::from(row) * cell.1))));
        }

        // Chrome above the text, each window's border and title tag; the
        // hovered window's veil.
        let mut above = Layer::new(PixelRect::new(0, 0, width, height));
        let mut drawn: Vec<(ChromeKey, PixelFrame)> = Vec::new();
        let (mut hover_tile, mut veil) = (None, None);
        for window in &layout.windows {
            let Some(tile) = window.chrome else { continue };
            let geometry = chrome_geometry(rect(tile.tile), area);
            if visible(geometry.rect, area).is_none() || geometry.width == 0 || geometry.height == 0 {
                continue;
            }
            let emphasis = if layout.focus == Some(window.pane) {
                Emphasis::Focused
            } else if hovered == Some(window.pane) {
                Emphasis::Hovered
            } else {
                Emphasis::Plain
            };
            let border = chrome_border(theme, emphasis);
            let look = ChromeLook {
                border,
                separator: chrome_separator(border, tile.separator),
                canvas: canvas_color,
                accent: theme.accent_color(tile.accent),
            };
            let key = ChromeKey {
                geometry: ChromeGeometry { rect: Rect::new(0, 0, 0, 0), ..geometry },
                look,
                corners: tile.corners,
                title: window.title.clone(),
            };
            let found = match drawn.iter().find(|(drawn, _)| *drawn == key) {
                Some((_, image)) => Some(image.clone()),
                None => chrome.iter().position(|(kept, _)| *kept == key).map(|index| chrome.remove(index).1),
            };
            let image = match found {
                Some(image) => image,
                None => chrome_image(&geometry, look, corners(tile.corners), &window.title, None)?.0,
            };
            let (x, y, _, _) = rect_pixel_geometry(geometry.rect, area);
            above.image(image.rgba(), image.width(), (x, y), desktop_bottom);
            drawn.push((key, image));
            if emphasis == Emphasis::Hovered {
                // As the desktop's `compose_hover` places the veil.
                let place = rect_pixel_geometry(rect(tile.tile), area);
                hover_tile = screen_part(place, width, desktop_bottom);
                let (x, y, w, h) = place;
                if content_shown(window) && visible(rect(tile.tile), area).is_some() && w > 0 && h > 0 {
                    veil = Some((hover_veil(w, h, corners(tile.corners), None)?, (x, y)));
                }
            }
        }
        drawn.extend(chrome.drain(..).take(KEPT_CHROME));
        *chrome = drawn;

        Ok(Self {
            layout: layout.clone(),
            cell,
            size,
            area,
            font: cell_font(cell.0, cell.1),
            status,
            hint,
            inside,
            ring,
            glass: (glass, i64::from(u32::from(size.rows - 1) * cell.1)),
            chips,
            above,
            hovered,
            hover_tile,
            veil,
        })
    }

    /// The text plane: the windows' cells, back to front, then the
    /// placeholder's inside and hint, then the status bar.
    fn plane<'p>(&'p self, layout: &Layout, shown: &[Option<Content<'p>>], theme: &impl ThemeColors) -> Plane<'p> {
        let (size, area) = (self.size, self.area);
        let (canvas_color, foreground) = (theme.canvas(), theme.foreground());
        let mut plane = Plane { cols: size.cols, rows: size.rows, cells: vec![None; usize::from(size.cols) * usize::from(size.rows)] };
        for (window, shown) in layout.windows.iter().zip(shown) {
            let Some(Content::Cells(grid)) = shown else { continue };
            let rect = rect(window.rect);
            if visible(rect, area).is_none() {
                continue;
            }
            for row in 0..rect.height {
                if rect.top + signed(row) >= signed(area.rows) {
                    break;
                }
                for col in 0..rect.width {
                    let at = (row < grid.rows && col < grid.cols).then(|| &grid.cells[usize::from(row) * usize::from(grid.cols) + usize::from(col)]);
                    let (abs_col, abs_row) = (rect.left + signed(col), rect.top + signed(row));
                    let Some(cell) = at else {
                        plane.put(abs_col, abs_row, Shown { text: " ", color: foreground, back: None });
                        continue;
                    };
                    // A wide character cut by the right edge shows as a blank.
                    let text = if cell.text.width() > 1 && col + 1 >= rect.width { " " } else { cell.text.as_str() };
                    let (fg, bg) = (cell_color(cell.fg, theme), cell_color(cell.bg, theme));
                    // The terminal swaps a reversed cell's colours itself.
                    let shown = if cell.attrs & attrs::REVERSE != 0 {
                        Shown { text, color: bg.unwrap_or(canvas_color), back: Some(fg.unwrap_or(foreground)) }
                    } else {
                        Shown { text, color: fg.unwrap_or(foreground), back: bg }
                    };
                    plane.put(abs_col, abs_row, shown);
                }
            }
        }
        if let Some((inside, fill)) = self.inside {
            for row in inside.top..inside.top + inside.height {
                for col in inside.left..inside.left + inside.width {
                    plane.put(signed(col), signed(row), Shown { text: " ", color: foreground, back: Some(fill) });
                }
            }
        }
        if let Some((row, left, cells)) = &self.hint {
            plane.put_row(*row, *left, cells);
        }
        plane.put_row(size.rows - 1, 0, &self.status);
        plane
    }

    /// Composes the pixels of `region` into `frame` (rows of the screen's
    /// width), every layer in Kitty's order: backgrounds, images below,
    /// text, images above. A cell's glyphs reach at most `reach` columns
    /// past it.
    #[allow(clippy::too_many_arguments)]
    fn render(&self, region: PixelRect, plane: &Plane, reach: u32, pictures: &[Picture], canvas_color: [u8; 3], glyphs: &mut GlyphCache, frame: &mut [u8]) -> Result<()> {
        let (cell_width, cell_height) = self.cell;
        let (cols, rows) = (u32::from(self.size.cols), u32::from(self.size.rows));
        let height = u32::from(self.size.pixel_height);
        let desktop_bottom = u32::from(self.area.pixel_height);
        let (right, bottom) = (region.x + region.width, region.y + region.height);
        let mut canvas = Canvas::new(region.width, region.height)?;
        let [r, g, b] = canvas_color;
        canvas.fill(PixelRect::new(0, 0, region.width, region.height), [r, g, b, 255]);

        let columns = region.x / cell_width..right.div_ceil(cell_width).min(cols);
        let lines = region.y / cell_height..bottom.div_ceil(cell_height).min(rows);
        for row in lines.clone() {
            for col in columns.clone() {
                let Some([r, g, b]) = plane.cells[(row * cols + col) as usize].and_then(|shown| shown.back) else { continue };
                let (left, top) = ((col * cell_width).max(region.x), (row * cell_height).max(region.y));
                let (end, foot) = (((col + 1) * cell_width).min(right), ((row + 1) * cell_height).min(bottom));
                canvas.fill(PixelRect::new(left - region.x, top - region.y, end - left, foot - top), [r, g, b, 255]);
            }
        }

        let mut below = Layer::new(region);
        for picture in pictures {
            below.image(picture.masked.rgba(), picture.masked.width(), picture.at, desktop_bottom);
        }
        for &(x, y, pixel) in &self.ring {
            below.put(x, y, pixel, desktop_bottom);
        }
        below.image(self.glass.0.rgba(), self.glass.0.width(), (0, self.glass.1), height);
        for (raster, at) in &self.chips {
            below.image(raster.rgba(), raster.width(), *at, height);
        }
        below.blend_onto(region, &mut canvas);
        if let Some((veil, at)) = &self.veil {
            lift_under(veil, *at, region, desktop_bottom, &mut canvas);
        }

        // A glyph may reach past its cell: draw those of the cells around
        // the region too, in the plane's order, clipped to it.
        let (font_size, top) = self.font;
        let text_lines = lines.start.saturating_sub(GLYPH_REACH_ROWS)..(lines.end + GLYPH_REACH_ROWS).min(rows);
        let text_columns = columns.start.saturating_sub(reach)..(columns.end + reach).min(cols);
        for row in text_lines {
            for col in text_columns.clone() {
                let Some(shown) = plane.cells[(row * cols + col) as usize].filter(|shown| !shown.text.is_empty() && shown.text != " ") else { continue };
                let [r, g, b] = shown.color;
                let (x, y) = ((col * cell_width) as i32 - region.x as i32, (row * cell_height + top) as i32 - region.y as i32);
                canvas.text_cached(x, y, shown.text, font_size, [r, g, b, 255], glyphs);
            }
        }

        self.above.blend_onto(region, &mut canvas);
        canvas.write_straight(frame, cols * cell_width, region.x, region.y);
        Ok(())
    }
}

/// How many rows a glyph may reach past its cell's: the font's accents and
/// descenders go 2 px past the cell's top and bottom.
const GLYPH_REACH_ROWS: u32 = 1;

/// How many columns a cell's text may reach past its own: a combining mark
/// alone in its cell goes up to one cell left, and each further character
/// of a grapheme is drawn one advance right.
fn glyph_reach(text: &str) -> u32 {
    (text.chars().filter(|character| !character.is_control()).count() as u32).max(2)
}

/// The pane `pointer` lights in `layout`: a window with chrome that is not
/// the focused one (the desktop's emphasis order).
fn hover_target(layout: &Layout, pointer: Option<PaneId>) -> Option<PaneId> {
    pointer.filter(|&pane| layout.focus != Some(pane) && layout.windows.iter().any(|window| window.pane == pane && window.chrome.is_some()))
}

/// The part of the pixel rectangle `(x, y, width, height)` on a screen
/// `width` px wide above row `bottom`.
fn screen_part((x, y, w, h): (i64, i64, u32, u32), width: u32, bottom: u32) -> Option<PixelRect> {
    let (left, top) = (x.max(0), y.max(0));
    let (right, foot) = ((x + i64::from(w)).min(i64::from(width)), (y + i64::from(h)).min(i64::from(bottom)));
    (left < right && top < foot).then(|| PixelRect::new(left as u32, top as u32, (right - left) as u32, (foot - top) as u32))
}

/// What Kitty shows of each sRGB channel value under the hover veil, by
/// the veil's alpha (its rounded mask scales it below `HOVER_LIFT_ALPHA`).
static VEIL_LIFTS: LazyLock<[[u8; 256]; HOVER_LIFT_ALPHA as usize + 1]> = LazyLock::new(|| std::array::from_fn(|alpha| linear_lift(alpha as u8)));

/// Each sRGB channel value under white at `alpha`, composited in linear
/// light as Kitty composites images: `srgb(lin(c) * (1 - a) + a)`.
fn linear_lift(alpha: u8) -> [u8; 256] {
    let to_linear = |value: f64| if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) };
    let to_srgb = |linear: f64| if linear <= 0.003_130_8 { linear * 12.92 } else { 1.055 * linear.powf(1.0 / 2.4) - 0.055 };
    let alpha = f64::from(alpha) / 255.0;
    std::array::from_fn(|value| (to_srgb(to_linear(value as f64 / 255.0) * (1.0 - alpha) + alpha) * 255.0).round().clamp(0.0, 255.0) as u8)
}

/// `veil`, its top-left pixel at `x`, `y`, over the pixels of `region` in
/// `canvas` (which covers `region`) above row `bottom`, in linear light.
fn lift_under(veil: &PixelFrame, (x, y): (i64, i64), region: PixelRect, bottom: u32, canvas: &mut Canvas) {
    let (left, right) = (x.max(region.x.into()), (x + i64::from(veil.width())).min(i64::from(region.x + region.width)));
    let (top, foot) = (y.max(region.y.into()), (y + i64::from(veil.height())).min(i64::from((region.y + region.height).min(bottom))));
    if left >= right {
        return;
    }
    let lifts = &*VEIL_LIFTS;
    for row in top..foot {
        let start = (((row - y) * i64::from(veil.width()) + left - x) * 4) as usize;
        let pixels = &veil.rgba()[start..start + (right - left) as usize * 4];
        let tables = pixels.chunks_exact(4).map(|pixel| lifts.get(usize::from(pixel[3])).filter(|_| pixel[3] != 0));
        canvas.remap_row((left - i64::from(region.x)) as u32, (row - i64::from(region.y)) as u32, tables);
    }
}

/// A window's picture as the last composition drew it: at its size, and
/// under its tile's rounded mask.
struct Picture {
    pane: PaneId,
    at: (i64, i64),
    corners: u8,
    sized: PixelFrame,
    masked: PixelFrame,
}

impl Picture {
    fn new(pane: PaneId, at: (i64, i64), corners: u8, sized: PixelFrame) -> Result<Self> {
        let mut masked = sized.clone();
        apply_inner_rounded_mask(masked.pixels_mut(), sized.width(), sized.height(), self::corners(corners))?;
        Ok(Self { pane, at, corners, sized, masked })
    }

    fn bounds(&self) -> (i64, i64, u32, u32) {
        (self.at.0, self.at.1, self.sized.width(), self.sized.height())
    }
}

/// The box around the pixels that differ between two pictures of one size,
/// as `(x, y, width, height)` in their pixels.
fn changed_box(old: &[u8], new: &[u8], width: u32) -> Option<(u32, u32, u32, u32)> {
    let stride = width as usize * 4;
    let (mut top, mut bottom, mut left, mut right) = (None, 0, width, 0);
    for (row, (before, after)) in old.chunks_exact(stride).zip(new.chunks_exact(stride)).enumerate() {
        if before == after {
            continue;
        }
        top.get_or_insert(row as u32);
        bottom = row as u32 + 1;
        let differs = |(a, b): (&[u8], &[u8])| a != b;
        let pixels = || before.chunks_exact(4).zip(after.chunks_exact(4));
        left = left.min(pixels().position(differs).unwrap_or(0) as u32);
        right = right.max(pixels().rposition(differs).map_or(width, |last| last as u32 + 1));
    }
    top.map(|top| (left, top, right - left, bottom - top))
}

/// A cell of the last composition's text plane, its text in `Composer::text`.
#[derive(Clone, Copy)]
struct KeptCell {
    text: (u32, u32),
    color: [u8; 3],
    back: Option<[u8; 3]>,
}

/// Damage covering more of the screen than this share is redrawn whole.
const WHOLE_SCREEN_PERCENT: u64 = 70;

/// The desktop's compositor for one recording at a time: it keeps the
/// last composition, the layout's chrome and status bar, and the glyphs,
/// and redraws only what changed (see the module). Use one theme with it.
#[derive(Default)]
pub struct Composer {
    glyphs: GlyphCache,
    statics: Option<Statics>,
    chrome: Vec<(ChromeKey, PixelFrame)>,
    pictures: Vec<Picture>,
    cells: Vec<Option<KeptCell>>,
    text: String,
    /// The widest glyph reach (`glyph_reach`) of the last composition's cells.
    reach: u32,
    width: u32,
    height: u32,
    frame: Vec<u8>,
    damage: Vec<PixelRect>,
    /// The pane under the pointer (`set_hovered`).
    hovered: Option<PaneId>,
}

impl Composer {
    /// Whether the last composition showed a picture of `pane` at
    /// `width` x `height`, which [`Content::Kept`] shows again.
    pub fn keeps(&self, pane: PaneId, (width, height): (u32, u32)) -> bool {
        self.pictures.iter().any(|picture| picture.pane == pane && (picture.sized.width(), picture.sized.height()) == (width, height))
    }

    /// Lights `pane`'s tile in the next compositions as the desktop does
    /// under the pointer, unless it is the focused one: a brighter border,
    /// and its content lifted under its text. A composition after a hover
    /// change redraws only the tiles it left and entered.
    pub fn set_hovered(&mut self, pane: Option<PaneId>) {
        self.hovered = pane;
    }

    /// The last composition: its width, height and opaque RGBA.
    pub fn frame(&self) -> (u32, u32, &[u8]) {
        (self.width, self.height, &self.frame)
    }

    /// `layout` composed with `cell` sized cells into [`Self::frame`];
    /// `content` gives what each window showed (a window without content
    /// shows its chrome only). Answers the rectangles that were redrawn:
    /// the rest of the frame is as the last composition left it.
    pub fn compose<'a>(&mut self, layout: &Layout, content: impl Fn(PaneId) -> Option<Content<'a>>, cell: (u32, u32), theme: &impl ThemeColors) -> Result<&[PixelRect]> {
        ensure!(layout.recomposable(), "a recording before format 1.1 keeps no window chrome");
        ensure!(font_ready(), "the font is not loaded");
        let size = screen_size(layout, cell)?;
        let (width, height) = (u32::from(size.pixel_width), u32::from(size.pixel_height));
        let hovered = hover_target(layout, self.hovered);
        let fresh = self.statics.as_ref().is_none_or(|statics| statics.cell != cell || statics.layout != *layout);
        let left_tile = self.statics.as_ref().filter(|statics| !fresh && statics.hovered != hovered).map(|statics| statics.hover_tile);
        if fresh || left_tile.is_some() {
            self.statics = None;
            self.statics = Some(Statics::new(layout, cell, size, theme, hovered, &mut self.chrome)?);
        }
        if (self.width, self.height) != (width, height) {
            self.frame = vec![0; width as usize * height as usize * 4];
            (self.width, self.height) = (width, height);
        }
        let Self { glyphs, statics, pictures, cells, text, reach, frame, damage, .. } = self;
        let statics = statics.as_ref().expect("the layout's statics were just drawn");
        let area = statics.area;
        let desktop_bottom = u32::from(area.pixel_height);
        damage.clear();
        // A hover that moved: the tiles it left and entered.
        if let Some(left_tile) = left_tile {
            damage.extend(left_tile.into_iter().chain(statics.hover_tile));
        }
        // The screen part of a picture's place, as damage.
        let mut damage_picture = |place: (i64, i64, u32, u32)| damage.extend(screen_part(place, width, desktop_bottom));

        // Window content, back to front: pictures below the text, cells
        // in the text plane.
        let shown: Vec<_> = layout.windows.iter().map(|window| (window.chrome.is_some() && content_shown(window)).then(|| content(window.pane)).flatten()).collect();
        let mut previous: Vec<Option<Picture>> = std::mem::take(pictures).into_iter().map(Some).collect();
        for (window, shown) in layout.windows.iter().zip(&shown) {
            let Some(chrome) = window.chrome else { continue };
            let new = match shown {
                Some(Content::Pixels(picture)) => Some(*picture),
                Some(Content::Kept) => None,
                _ => continue,
            };
            let Some((x, y, w, h)) = picture_rect(window, area) else { continue };
            if w == 0 || h == 0 || visible(rect(chrome.tile), area).is_none() {
                continue;
            }
            let old = previous.iter_mut().find(|old| old.as_ref().is_some_and(|old| old.pane == window.pane)).and_then(Option::take);
            let picture = match (new, old) {
                (Some(picture), old) => {
                    let sized = if (picture.width(), picture.height()) == (w, h) { picture.clone() } else { resample(picture, w, h) };
                    let picture = Picture::new(window.pane, (x, y), chrome.corners, sized)?;
                    match old {
                        Some(old) if old.bounds() == picture.bounds() => {
                            if let Some((left, top, width, height)) = changed_box(old.masked.rgba(), picture.masked.rgba(), w) {
                                damage_picture((x + i64::from(left), y + i64::from(top), width, height));
                            }
                        }
                        Some(old) => {
                            damage_picture(old.bounds());
                            damage_picture(picture.bounds());
                        }
                        None => damage_picture(picture.bounds()),
                    }
                    picture
                }
                (None, Some(old)) if (old.sized.width(), old.sized.height()) == (w, h) => {
                    let mut kept = if old.corners == chrome.corners { old } else { Picture::new(window.pane, old.at, chrome.corners, old.sized)? };
                    if kept.at != (x, y) {
                        damage_picture(kept.bounds());
                        kept.at = (x, y);
                        damage_picture(kept.bounds());
                    }
                    kept
                }
                (None, old) => {
                    if let Some(old) = old {
                        damage_picture(old.bounds());
                    }
                    continue;
                }
            };
            pictures.push(picture);
        }
        for old in previous.into_iter().flatten() {
            damage_picture(old.bounds());
        }

        // The text plane, and the cells that changed since the last frame.
        let plane = statics.plane(layout, &shown, theme);
        let compare = !fresh && cells.len() == plane.cells.len();
        if !compare {
            cells.clear();
            cells.resize(plane.cells.len(), None);
        }
        let mut spans: Vec<Option<(u32, u32)>> = vec![None; usize::from(size.rows)];
        let mut kept_text = String::with_capacity(text.len());
        let cols = u32::from(size.cols);
        // Old glyphs and new ones may reach as far as either frame's widest.
        let reach_now = plane.cells.iter().flatten().map(|shown| glyph_reach(shown.text)).max().unwrap_or(2);
        let wide = (*reach).max(reach_now);
        *reach = reach_now;
        for (index, (now, before)) in plane.cells.iter().zip(cells.iter_mut()).enumerate() {
            let kept = now.map(|shown| {
                let start = kept_text.len() as u32;
                kept_text.push_str(shown.text);
                KeptCell { text: (start, shown.text.len() as u32), color: shown.color, back: shown.back }
            });
            if compare {
                let same = match (*before, now) {
                    (None, None) => true,
                    (Some(before), Some(now)) => {
                        let (start, len) = (before.text.0 as usize, before.text.1 as usize);
                        before.color == now.color && before.back == now.back && text[start..start + len] == *now.text
                    }
                    _ => false,
                };
                if !same {
                    let (col, row) = (index as u32 % cols, index as u32 / cols);
                    let span = &mut spans[row as usize];
                    *span = Some(span.map_or((col, col), |(first, last)| (first.min(col), last.max(col))));
                }
            }
            *before = kept;
        }
        *text = kept_text;
        let (cell_width, cell_height) = cell;
        for (row, span) in spans.iter().enumerate() {
            let Some((first, last)) = *span else { continue };
            // The cells around them too: an old glyph may have reached there.
            let columns = first.saturating_sub(wide)..(last + 1 + wide).min(cols);
            let lines = (row as u32).saturating_sub(GLYPH_REACH_ROWS)..(row as u32 + 1 + GLYPH_REACH_ROWS).min(u32::from(size.rows));
            damage.push(PixelRect::new(columns.start * cell_width, lines.start * cell_height, columns.len() as u32 * cell_width, lines.len() as u32 * cell_height));
        }

        merge(damage);
        let area_of = |rect: &PixelRect| u64::from(rect.width) * u64::from(rect.height);
        let damaged: u64 = damage.iter().map(area_of).sum();
        if fresh || damaged * 100 > u64::from(width) * u64::from(height) * WHOLE_SCREEN_PERCENT {
            damage.clear();
            damage.push(PixelRect::new(0, 0, width, height));
        }
        let canvas_color = theme.canvas();
        for region in damage.iter() {
            statics.render(*region, &plane, reach_now, pictures, canvas_color, glyphs, frame)?;
        }
        Ok(damage)
    }

    /// The last composition as a frame.
    pub fn into_frame(self) -> Result<PixelFrame> {
        PixelFrame::new(self.width, self.height, self.frame.into())
    }
}

/// Joins overlapping rectangles into the box around them, until none overlap.
fn merge(rects: &mut Vec<PixelRect>) {
    let overlap = |a: &PixelRect, b: &PixelRect| a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;
    let mut index = 0;
    while index < rects.len() {
        let found = (index + 1..rects.len()).find(|&other| overlap(&rects[index], &rects[other]));
        match found {
            Some(other) => {
                let (a, b) = (rects[index], rects.swap_remove(other));
                let (left, top) = (a.x.min(b.x), a.y.min(b.y));
                let (right, bottom) = ((a.x + a.width).max(b.x + b.width), (a.y + a.height).max(b.y + b.height));
                rects[index] = PixelRect::new(left, top, right - left, bottom - top);
                // The grown box may now overlap one already passed.
                index = 0;
            }
            None => index += 1,
        }
    }
}

/// `layout` composed with `cell` sized cells, opaque RGBA. `content` gives
/// what each window showed; a window without content shows its chrome
/// only.
pub fn compose<'a>(layout: &Layout, content: impl Fn(PaneId) -> Option<Content<'a>>, cell: (u32, u32), theme: &impl ThemeColors) -> Result<PixelFrame> {
    let mut composer = Composer::default();
    composer.compose(layout, content, cell, theme)?;
    composer.into_frame()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::Colors;
    use zydra_timeline_format::model::{Cell, Rect as CellRect, Scene, Screen, WindowChrome};

    fn window(pane: u8, tile: CellRect, content: CellRect, app: &str, title: &str) -> Window {
        let chrome = WindowChrome { tile, corners: 15, separator: false, accent: pane, float: None };
        Window { pane: PaneId([pane; 16]), rect: content, title: title.into(), app: app.into(), flags: 0, row: 0, chrome: Some(chrome) }
    }

    fn layout() -> Layout {
        let terminal = window(1, CellRect { left: 0, top: 0, width: 20, height: 11 }, CellRect { left: 1, top: 1, width: 18, height: 9 }, "terminal", "shell");
        let tile = CellRect { left: 20, top: 0, width: 20, height: 11 };
        let browser = window(2, tile, tile, "browser", "Prices · Site");
        Layout {
            screen: Screen { cols: 40, rows: 12, cell_width: 10, cell_height: 20 },
            windows: vec![terminal, browser],
            overlays: Vec::new(),
            focus: Some(PaneId([1; 16])),
            attached: true,
            scene: Some(Scene { label: "main".into(), placeholder: None, cosmoja: None }),
        }
    }

    fn grid(lines: &[&str]) -> Grid {
        let mut cells = vec![Cell::default(); 18 * 9];
        for (row, line) in lines.iter().enumerate() {
            for (col, character) in line.chars().enumerate() {
                cells[row * 18 + col].text = character.to_string();
            }
        }
        Grid { cols: 18, rows: 9, cells, cursor: None }
    }

    fn picture(width: u32, height: u32, shade: u8) -> PixelFrame {
        let rgba: Vec<u8> = (0..width * height).flat_map(|index| [(index % width) as u8, (index / width) as u8, shade, 255]).collect();
        PixelFrame::new(width, height, rgba.into()).unwrap()
    }

    /// Composes `frames` one after another with one composer; after each,
    /// its frame must equal a fresh composition of the same moment. Answers
    /// whether each frame was redrawn whole.
    fn compose_in_turn(cell: (u32, u32), frames: &[(Layout, Grid, Option<PixelFrame>)]) -> Vec<bool> {
        let browser = PaneId([2; 16]);
        let mut composer = Composer::default();
        let mut shown_picture: Option<PixelFrame> = None;
        let mut whole = Vec::new();
        for (index, (layout, grid, picture)) in frames.iter().enumerate() {
            let size = picture_sizes(layout, cell).unwrap().into_iter().find(|(pane, _, _)| *pane == browser).map(|(_, w, h)| (w, h));
            // The same picture again is handed over as kept, as the page does.
            let kept = picture.is_some() && *picture == shown_picture && size.is_some_and(|size| composer.keeps(browser, size));
            let incremental = |pane: PaneId| match pane {
                pane if pane != browser => Some(Content::Cells(grid)),
                _ if kept => Some(Content::Kept),
                _ => picture.as_ref().map(Content::Pixels),
            };
            let damage = composer.compose(layout, incremental, cell, &Colors::DEFAULT).unwrap().to_vec();
            let (width, height, _) = composer.frame();
            whole.push(damage == [PixelRect::new(0, 0, width, height)]);
            shown_picture = picture.clone();
            let full = |pane: PaneId| match pane {
                pane if pane != browser => Some(Content::Cells(grid)),
                _ => picture.as_ref().map(Content::Pixels),
            };
            let fresh = compose(layout, full, cell, &Colors::DEFAULT).unwrap();
            let differing = composer.frame().2.chunks_exact(4).zip(fresh.rgba().chunks_exact(4)).filter(|(a, b)| a != b).count();
            assert_eq!(differing, 0, "frame {index} at {cell:?}: the redrawn parts leave {differing} pixels unlike a full composition ({damage:?})");
        }
        whole
    }

    #[test]
    fn a_composer_redraws_only_what_changed_and_gets_the_full_compositions_pixels() {
        let first = layout();
        let mut focused = layout();
        focused.focus = Some(PaneId([2; 16]));
        focused.windows[0].title = "shell · make".into();
        let text = grid(&["$ make", "building", "", "done in 3s"]);
        let mut typed = grid(&["$ make", "building", "", "done in 3s", "$ ls -l"]);
        // A wide character, a reversed cell and a coloured background.
        typed.cells[5 * 18 + 3].text = "漢".into();
        typed.cells[5 * 18 + 4].text = String::new();
        typed.cells[6 * 18].attrs = attrs::REVERSE;
        typed.cells[6 * 18 + 1].bg = Color::Indexed(4);
        typed.cells[2 * 18 + 17].text = "@".into();
        // Glyphs that reach past their cells: up (Ǘ), left (a combining
        // mark alone), right (↔), and a grapheme of five characters.
        typed.cells[7 * 18 + 2].text = "Ǘ".into();
        typed.cells[7 * 18 + 5].text = "\u{301}".into();
        typed.cells[7 * 18 + 8].text = "↔".into();
        typed.cells[8 * 18 + 4].text = "e\u{301}\u{302}\u{303}\u{304}".into();
        for cell in [(10, 20), (7, 15)] {
            let (_, w, h) = picture_sizes(&first, cell).unwrap()[1];
            let calm = picture(w, h, 40);
            let mut moved = calm.clone();
            for y in 30..37 {
                for x in 50..63 {
                    moved.pixels_mut()[((y * w + x) * 4) as usize..][..3].copy_from_slice(&[250, 10, 10]);
                }
            }
            let frames = [
                (first.clone(), text.clone(), Some(calm.clone())),
                // Typing in the terminal, the picture kept.
                (first.clone(), typed.clone(), Some(calm.clone())),
                // A change in the picture.
                (first.clone(), typed.clone(), Some(moved.clone())),
                // Nothing changed.
                (first.clone(), typed.clone(), Some(moved.clone())),
                // The picture is gone, then back.
                (first.clone(), typed.clone(), None),
                (first.clone(), typed.clone(), Some(calm)),
                // Another layout: the focus and a title.
                (focused.clone(), text.clone(), Some(moved.clone())),
                (focused.clone(), typed.clone(), Some(moved)),
            ];
            let whole = compose_in_turn(cell, &frames);
            assert_eq!(whole, [true, false, false, false, false, false, true, false], "at {cell:?}");
        }
    }

    /// sRGB `value` under white at `alpha` composited in linear light.
    fn lifted(value: u8, alpha: u8) -> u8 {
        let linear = |v: f64| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        let a = f64::from(alpha) / 255.0;
        let mixed = linear(f64::from(value) / 255.0) * (1.0 - a) + a;
        let encoded = if mixed <= 0.003_130_8 { mixed * 12.92 } else { 1.055 * mixed.powf(1.0 / 2.4) - 0.055 };
        (encoded * 255.0).round() as u8
    }

    fn tile_pixels(layout: &Layout, pane: u8, cell: (u32, u32)) -> PixelRect {
        let window = layout.windows.iter().find(|window| window.pane == PaneId([pane; 16])).unwrap();
        let (x, y, w, h) = rect_pixel_geometry(rect(window.chrome.unwrap().tile), desktop_area(screen_size(layout, cell).unwrap()));
        PixelRect::new(x as u32, y as u32, w, h)
    }

    fn composed<'a>(layout: &Layout, content: impl Fn(PaneId) -> Option<Content<'a>>, hovered: Option<PaneId>, cell: (u32, u32)) -> PixelFrame {
        let mut composer = Composer::default();
        composer.set_hovered(hovered);
        composer.compose(layout, content, cell, &Colors::DEFAULT).unwrap();
        composer.into_frame().unwrap()
    }

    #[test]
    fn a_hovered_window_gets_the_hovered_border_and_its_content_lifted_in_linear_light_under_its_text() {
        let cell = (10, 20);
        let mut plain = layout();
        plain.focus = Some(PaneId([2; 16]));
        let mut text = grid(&["$ make", "building"]);
        for cell in &mut text.cells[5 * 18..] {
            cell.bg = Color::Rgb([7, 7, 7]);
        }
        let (_, w, h) = picture_sizes(&plain, cell).unwrap()[1];
        let shot = picture(w, h, 40);
        let content = |pane: PaneId| Some(if pane == PaneId([1; 16]) { Content::Cells(&text) } else { Content::Pixels(&shot) });
        let before = composed(&plain, content, None, cell);
        let after = composed(&plain, content, Some(PaneId([1; 16])), cell);
        let width = before.width();
        let pixel = |frame: &PixelFrame, x: u32, y: u32| -> [u8; 3] { frame.rgba()[((y * width + x) * 4) as usize..][..3].try_into().unwrap() };

        // The border on the tile's left edge.
        let border = |emphasis| -> [u8; 3] { chrome_border(&Colors::DEFAULT, emphasis)[..3].try_into().unwrap() };
        assert_eq!(pixel(&before, 0, 110), border(Emphasis::Plain));
        assert_eq!(pixel(&after, 0, 110), border(Emphasis::Hovered));
        // A cell with a dark background, and the canvas in the tile's inset.
        let lift = |value: u8| lifted(value, HOVER_LIFT_ALPHA);
        assert_eq!(lift(7), 31, "Kitty lifts sRGB 7 to 31");
        assert_eq!(pixel(&before, 150, 170), [7, 7, 7]);
        assert_eq!(pixel(&after, 150, 170), [31, 31, 31]);
        assert_eq!(pixel(&before, 5, 110), [0, 0, 0]);
        assert_eq!(pixel(&after, 5, 110), [lift(0); 3]);
        // The text drawn on it is not lifted.
        let ink: Vec<_> = (20..60).flat_map(|y| (10..190).map(move |x| (x, y))).filter(|&(x, y)| pixel(&before, x, y) == [255, 255, 255]).collect();
        assert!(ink.len() > 20, "the text has fully inked pixels ({})", ink.len());
        assert!(ink.iter().all(|&(x, y)| pixel(&after, x, y) == [255, 255, 255]), "the text stays as it was");
        // The focused window beside it is as it was.
        for y in 0..240 {
            for x in 200..400 {
                assert_eq!(pixel(&before, x, y), pixel(&after, x, y), "the focused window changed at {x},{y}");
            }
        }
        // Hovering the focused window changes nothing.
        assert!(composed(&plain, content, Some(PaneId([2; 16])), cell).rgba() == before.rgba(), "the focused window takes no hover");
    }

    #[test]
    fn moving_the_hover_redraws_only_the_two_tiles_and_gets_a_fresh_compositions_pixels() {
        let cell = (10, 20);
        // Room beside the tiles, so two of them stay under the whole-screen share.
        let mut layout = layout();
        layout.focus = None;
        layout.screen.cols = 80;
        let text = grid(&["$ make", "building", "", "done in 3s"]);
        let (_, w, h) = picture_sizes(&layout, cell).unwrap()[1];
        let shot = picture(w, h, 40);
        let content = |pane: PaneId| Some(if pane == PaneId([1; 16]) { Content::Cells(&text) } else { Content::Pixels(&shot) });
        let tiles = [tile_pixels(&layout, 1, cell), tile_pixels(&layout, 2, cell)];
        let inside = |rect: &PixelRect, tile: &PixelRect| rect.x >= tile.x && rect.y >= tile.y && rect.x + rect.width <= tile.x + tile.width && rect.y + rect.height <= tile.y + tile.height;

        let mut composer = Composer::default();
        composer.compose(&layout, content, cell, &Colors::DEFAULT).unwrap();
        for (hovered, allowed) in [(Some(1), vec![tiles[0]]), (Some(2), tiles.to_vec()), (None, vec![tiles[1]])] {
            let pane = hovered.map(|pane| PaneId([pane; 16]));
            composer.set_hovered(pane);
            let damage = composer.compose(&layout, content, cell, &Colors::DEFAULT).unwrap().to_vec();
            assert!(!damage.is_empty(), "hover {hovered:?}: the hover change is redrawn");
            assert!(damage.iter().all(|rect| allowed.iter().any(|tile| inside(rect, tile))), "hover {hovered:?}: {damage:?} leaves {allowed:?}");
            let fresh = composed(&layout, content, pane, cell);
            let differing = composer.frame().2.chunks_exact(4).zip(fresh.rgba().chunks_exact(4)).filter(|(a, b)| a != b).count();
            assert_eq!(differing, 0, "hover {hovered:?}: {differing} pixels unlike a fresh composition");
        }
    }
}
