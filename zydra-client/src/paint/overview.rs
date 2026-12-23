// SPDX-License-Identifier: AGPL-3.0-only
//! The overview on Kitty, as the SSH compositor draws it for the owner's
//! terminal (`compositor/overview.rs`): every window a copy shrunk into its
//! card with its own shape, at the terminal's own pixels per cell, rounded,
//! with a plain border; its title tag in the workspace's accent centred on
//! the card's top border; the selected card ringed in the accent; the card
//! under the pointer lifted by the hover veil (F26).
//!
//! A pixel window's copy is its picture as the tile family composed it, a
//! terminal's is its pane's rows drawn at the cell size over its tile the
//! way the desktop insets them. A copy is drawn again when its window
//! changes, at most every [`REDRAW`], so a window that keeps changing shows
//! fewer of its frames, never none. Copies stay stored while they are
//! not shown: the overview opening again places them and draws nothing.
//!
//! While the overview zooms in or out ([`Zoom`]) each window's copy is
//! stretched over its way between its tile on the desktop and its card;
//! the tags, the ring and the veil show once it rests.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use unicode_width::UnicodeWidthChar;
use zydra_desktop_paint::canvas::{Canvas, GlyphCache, IconFrame, PixelRect, cell_font, draw_icon, draw_title_tag, title_tag_rect};
use zydra_desktop_paint::chrome::{Emphasis, apply_inner_rounded_mask, chrome_border, hover_veil, rounded_border_rgba, rounded_chrome_rgba};
use zydra_desktop_paint::frame::PixelFrame;
use zydra_desktop_paint::layout::CornerMask;
use zydra_desktop_paint::palette::{Colors, ThemeColors};
use zydra_proto::Rect;
use zydra_proto::mirror::{Mirror, PaneMirror};
use zydra_proto::scene::{Content, Overview, SceneSnapshot, Window, window_flags};

use super::{Kept, Painter, cell_px, layer, place, z};
use crate::frame::{Frame, Hit, ImageKey, ImageStore, Rgb, SourceId, WindowKey};
use crate::render::Colors as CellColors;
use crate::render::overview::{self as grid, Card, between};
use crate::render::slide::Zoom;

/// A copy whose window changed is drawn again at most this often.
const REDRAW: Duration = Duration::from_millis(100);
/// The selection ring (`RING_STROKE`, `RING_RADIUS`).
const RING_STROKE: u32 = 2;
const RING_RADIUS: u32 = 8;
/// The title tag's copy: the title row and the card's first row.
const TAG_BAND_ROWS: u16 = 2;
/// The overview's pictures, back to front, all under the cells: the
/// renderer gives the cards' cells the default background. First the
/// canvas over the desktop's rows: those cells show the terminal's own
/// background, which need not be the desktop's.
const GROUND_Z: i8 = z::WALLPAPER;
const CARD_Z: i8 = z::WALLPAPER + 1;
const BAND_Z: i8 = CARD_Z + 1;
const VEIL_Z: i8 = BAND_Z + 1;
const RING_Z: i8 = VEIL_Z + 1;

/// What a card's copy is drawn from.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct CardKey {
    /// The card's cells in pixels, and where the window shows in them.
    size: (u32, u32),
    at: PixelRect,
    source: Source,
    canvas: [u8; 3],
    border: [u8; 4],
}

/// The window a copy shows, as of when.
#[derive(Clone, Debug, PartialEq)]
enum Source {
    /// Nothing to show yet: the card is its ground.
    Empty,
    /// A pixel window's picture as of `commit`.
    Pixels { commit: u64 },
    /// A terminal's pane at `revision`, its content at `inset` in its
    /// tile of `tile` cells, in these colours, with the pictures a program
    /// drew over its text (`window_flags::OVERLAY`): each one's window,
    /// commit and cells in the tile.
    Cells { pane: u32, revision: u64, tile: (u16, u16), inset: Rect, theme: zydra_proto::scene::Theme, overlays: Vec<(u32, u64, Rect)> },
}

/// What a title tag's copy is drawn from.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct BandKey {
    size: (u32, u32),
    title: String,
    accent: [u8; 3],
    canvas: [u8; 3],
    border_y: u32,
}

/// What the selection ring is drawn from: its size, the card's shape in
/// it, the hole the title tag leaves and the accent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RingKey {
    size: (u32, u32),
    inner: PixelRect,
    hole: Option<PixelRect>,
    accent: [u8; 3],
}

/// The overview's copies kept drawn.
#[derive(Default)]
pub(super) struct OverviewCopies {
    /// Each window's card and when it was drawn, by source too: the
    /// painter draws whichever source shows.
    cards: HashMap<WindowKey, (Kept<CardKey>, Instant)>,
    bands: HashMap<u32, Kept<BandKey>>,
    ring: Option<Kept<RingKey>>,
    /// The hover veil in its last sizes.
    veil: Vec<Kept<(u32, u32, PixelRect)>>,
    /// The canvas colour's ground.
    ground: Option<Kept<[u8; 3]>>,
    /// When a card that waited for [`REDRAW`] is drawn again.
    pub(super) next: Option<Instant>,
    glyphs: GlyphCache,
}

impl OverviewCopies {
    /// Every copy held.
    pub(super) fn keys(&self) -> impl Iterator<Item = ImageKey> + '_ {
        let cards = self.cards.values().map(|(kept, _)| kept.key);
        cards.chain(self.ground.iter().map(|kept| kept.key)).chain(self.bands.values().map(|kept| kept.key)).chain(self.ring.iter().map(|kept| kept.key)).chain(self.veil.iter().map(|kept| kept.key))
    }
}

impl Painter {
    /// The open overview's cards, or the zoom between them and the desktop.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn overview(&mut self, frame: &mut Frame, source: SourceId, scene: &SceneSnapshot, mirror: &Mirror, overview: Overview, zoom: Option<Zoom>, hovered: Option<Hit>, images: &mut ImageStore, used: &mut HashSet<ImageKey>) -> Result<(), String> {
        let screen = frame.screen;
        let cell = cell_px(screen);
        let colors = super::colors(&scene.theme);
        let now = Instant::now();
        let mut copies = std::mem::take(&mut self.overview_copies);
        copies.next = None;
        let cards = grid::cards(mirror, screen, overview);
        let mut failed = None;
        // The desktop's canvas over its rows, under the cards.
        let canvas = colors.canvas();
        match self.keep(copies.ground.take(), canvas, images, || PixelFrame::new(8, 8, [canvas[0], canvas[1], canvas[2], 255].repeat(64).into())) {
            Ok(kept) => {
                place(frame, used, kept.key, Rect { left: 0, top: 0, width: screen.cols, height: screen.rows.saturating_sub(1) }, GROUND_Z, layer::OVERVIEW, 0);
                copies.ground = Some(kept);
            }
            Err(error) => failed = Some(error),
        }
        for card in &cards {
            let Some(window) = scene.windows.iter().find(|window| window.handle == card.handle) else { continue };
            let body = card.card();
            if !card.title_only && body.height > 0 {
                match self.card(&mut copies, source, window, card, scene, mirror, &colors, cell, now, zoom.is_some(), images) {
                    Ok(key) => {
                        let rect = zoom.map_or(body, |zoom| between(card.tile, body, zoom.progress()));
                        place(frame, used, key, rect, CARD_Z, layer::OVERVIEW, card.handle);
                    }
                    Err(error) => failed = Some(error),
                }
            }
            if zoom.is_some() {
                continue;
            }
            // The title tag, over the title row and the card's top edge.
            let band = Rect { height: card.rect.height.min(TAG_BAND_ROWS), ..card.rect };
            let what = BandKey {
                size: (u32::from(band.width) * cell.0, u32::from(band.height) * cell.1),
                title: window.title.clone(),
                accent: colors.accent_color(window.place.chrome.map_or(0, |chrome| chrome.accent)),
                canvas: colors.canvas(),
                border_y: title_border_y(card.rect, cell),
            };
            let kept = copies.bands.remove(&card.handle);
            match self.keep(kept, what.clone(), images, || {
                let mut canvas = Canvas::new(what.size.0.max(1), what.size.1.max(1))?;
                draw_title_tag(&mut canvas, &what.title, what.accent, what.canvas, what.border_y, cell.0, cell.1);
                Ok(canvas.into_frame())
            }) {
                Ok(kept) => {
                    place(frame, used, kept.key, band, BAND_Z, layer::OVERVIEW_TAG, card.handle);
                    copies.bands.insert(card.handle, kept);
                }
                Err(error) => failed = Some(error),
            }
            let shape = card_shape(card, cell);
            if hovered == Some(Hit::Overview { source, window: card.handle }) && !card.title_only {
                let what = (u32::from(body.width) * cell.0, u32::from(body.height) * cell.1, shape);
                let held = std::mem::take(&mut copies.veil);
                match self.keep_looks(held, what, 2, images, used, || hover_veil(what.0, what.1, CornerMask::ALL, Some(shape))) {
                    Ok(looks) => {
                        place(frame, used, looks[0].key, body, VEIL_Z, layer::OVERVIEW_VEIL, card.handle);
                        copies.veil = looks;
                    }
                    Err(error) => failed = Some(error),
                }
            }
            if overview.selected == Some(card.handle) && !card.title_only {
                let what = RingKey {
                    size: (u32::from(body.width) * cell.0, u32::from(body.height) * cell.1),
                    inner: shape,
                    hole: ring_hole(card, &window.title, cell),
                    accent: colors.ui_accent(),
                };
                let kept = copies.ring.take();
                match self.keep(kept, what, images, || ring(&what)) {
                    Ok(kept) => {
                        place(frame, used, kept.key, body, RING_Z, layer::OVERVIEW_RING, card.handle);
                        copies.ring = Some(kept);
                    }
                    Err(error) => failed = Some(error),
                }
            }
        }
        // Copies of windows that are gone go; the others stay stored for
        // the next time they show.
        copies.cards.retain(|key, _| key.source != source || scene.windows.iter().any(|window| window.handle == key.window));
        copies.bands.retain(|handle, _| scene.windows.iter().any(|window| window.handle == *handle));
        // (`Painter::paint` keeps them all.)
        self.overview_copies = copies;
        failed.map_or(Ok(()), Err)
    }

    /// `card`'s copy of `window`: kept, or drawn when its window changed,
    /// not sooner than [`REDRAW`] after the last one unless `zooming`
    /// (the zoom shows every card's newest copy).
    #[allow(clippy::too_many_arguments)]
    fn card(&mut self, copies: &mut OverviewCopies, source: SourceId, window: &Window, card: &Card, scene: &SceneSnapshot, mirror: &Mirror, colors: &Colors, cell: (u32, u32), now: Instant, zooming: bool, images: &mut ImageStore) -> Result<ImageKey, String> {
        let body = card.card();
        let size = (u32::from(body.width) * cell.0, u32::from(body.height) * cell.1);
        let at = card_shape(card, cell);
        let content = window.place.rect;
        let window_key = WindowKey { source, window: window.handle };
        let shows = match window.content {
            // A commit whose picture the store does not hold (yet) is
            // nothing to show: the card is drawn again once it is there.
            Content::Pixels => match mirror.tile(window.handle).and_then(|tile| tile.last_commit()) {
                Some(commit) if images.contains(ImageKey::tile(source, window.handle, commit)) => Source::Pixels { commit },
                _ => Source::Empty,
            },
            Content::Cells { pane } => match mirror.pane(pane) {
                Some(state) => Source::Cells {
                    pane,
                    revision: state.revision(),
                    tile: (card.tile.width, card.tile.height),
                    inset: Rect { left: content.left - card.tile.left, top: content.top - card.tile.top, ..content },
                    theme: scene.theme.clone(),
                    overlays: scene
                        .windows
                        .iter()
                        .filter(|shown| shown.flags & window_flags::OVERLAY != 0 && shown.place.column == window.handle)
                        .filter_map(|shown| {
                            let commit = mirror.tile(shown.handle)?.last_commit()?;
                            let rect = shown.place.rect;
                            images.contains(ImageKey::tile(source, shown.handle, commit)).then_some((shown.handle, commit, Rect { left: rect.left - card.tile.left, top: rect.top - card.tile.top, ..rect }))
                        })
                        .collect(),
                },
                None => Source::Empty,
            },
            Content::Empty => Source::Empty,
        };
        let what = CardKey { size, at, source: shows, canvas: colors.canvas(), border: chrome_border(colors, Emphasis::Plain) };
        if let Some((kept, drawn)) = copies.cards.remove(&window_key)
            && images.contains(kept.key)
        {
            // A window that keeps changing: its last copy shows a moment
            // longer.
            let waits = !zooming && kept.what.size == what.size && kept.what.at == what.at && now < drawn + REDRAW;
            if kept.what == what || waits {
                if kept.what != what {
                    copies.next = Some(copies.next.map_or(drawn + REDRAW, |next| next.min(drawn + REDRAW)));
                }
                let stored = kept.key;
                copies.cards.insert(window_key, (kept, drawn));
                return Ok(stored);
            }
        }
        let picture = match &what.source {
            Source::Empty => None,
            Source::Pixels { commit } => {
                let key = ImageKey::tile(source, window.handle, *commit);
                match (images.size(key), images.rgba(key)) {
                    (Some((width, height)), Some(rgba)) => Some((rgba.to_vec(), width, height)),
                    _ => None,
                }
            }
            Source::Cells { pane, tile, inset, overlays, .. } => match mirror.pane(*pane) {
                Some(state) => {
                    let (mut rgba, width, height) = pane_picture(state, &CellColors::new(&scene.theme), *tile, *inset, cell, &mut copies.glyphs).map_err(|error| format!("{error:#}"))?;
                    for &(handle, commit, at) in overlays {
                        let key = ImageKey::tile(source, handle, commit);
                        if let (Some(size), Some(picture)) = (images.size(key), images.rgba(key)) {
                            let at = (i64::from(at.left) * i64::from(cell.0), i64::from(at.top) * i64::from(cell.1), u32::from(at.width) * cell.0, u32::from(at.height) * cell.1);
                            overlay(&mut rgba, (width, height), &picture, size, at);
                        }
                    }
                    Some((rgba, width, height))
                }
                None => None,
            },
        };
        let drawn = self.timed(|| card_picture(picture, what.size, what.at, what.canvas, what.border))?;
        let stored = self.store(&drawn, images)?;
        copies.cards.insert(window_key, (Kept { what, key: stored }, now));
        Ok(stored)
    }
}

/// Where `card`'s title tag is centred, in pixels from its top: on the
/// card's top border, or low in a title-only row (`title_border_y`).
fn title_border_y(tile: Rect, cell: (u32, u32)) -> u32 {
    if tile.height >= 2 { cell.1 } else { cell.1 / 2 + cell.1 / 4 }
}

/// Where a window `shape` pixels large shows in a `card` of pixels: as
/// large as fits with the window's own shape, centred across and at the
/// top, under the title tag (`fit`).
fn fit(shape: (u32, u32), card: (u32, u32)) -> PixelRect {
    let (width, height) = (u64::from(shape.0.max(1)), u64::from(shape.1.max(1)));
    let (card_width, card_height) = (u64::from(card.0), u64::from(card.1));
    let (fitted_width, fitted_height) = if width * card_height <= card_width * height {
        (((width * card_height + height / 2) / height).clamp(1, card_width.max(1)), card_height)
    } else {
        (card_width, ((height * card_width + width / 2) / width).clamp(1, card_height.max(1)))
    };
    PixelRect::new(((card_width - fitted_width) / 2) as u32, 0, fitted_width as u32, fitted_height as u32)
}

/// Where `card`'s copy draws in its card cells' pixels: the window's own
/// shape, which the grid matched to the cell (`card_shape`).
fn card_shape(card: &Card, cell: (u32, u32)) -> PixelRect {
    let body = card.card();
    let shape = (u32::from(card.tile.width).max(1) * cell.0, u32::from(card.tile.height).max(1) * cell.1);
    fit(shape, (u32::from(body.width).max(1) * cell.0, u32::from(body.height).max(1) * cell.1))
}

/// The part of the ring under `card`'s title tag, in ring pixels: the tag
/// shows whole over the ring (`ring_hole`).
fn ring_hole(card: &Card, title: &str, cell: (u32, u32)) -> Option<PixelRect> {
    let width = u32::from(card.rect.width).max(1) * cell.0;
    let tag = title_tag_rect(title, width, title_border_y(card.rect, cell), cell.0, cell.1)?;
    let card_top = if card.rect.height >= 2 { cell.1 } else { 0 };
    let bottom = tag.y + tag.height;
    if bottom <= card_top {
        return None;
    }
    let top = tag.y.max(card_top);
    Some(PixelRect::new(tag.x, top - card_top, tag.width, bottom - top))
}

/// The selection ring: the accent, two pixels wide with 8 px corners,
/// hugging the card's shape, clear under the title tag.
fn ring(what: &RingKey) -> anyhow::Result<PixelFrame> {
    let (width, height) = (what.size.0.max(1), what.size.1.max(1));
    let inner = what.inner;
    let [r, g, b] = what.accent;
    let border = rounded_border_rgba(inner.width, inner.height, RING_RADIUS, RING_STROKE, [r, g, b, 255], CornerMask::ALL);
    let mut rgba = vec![0; width as usize * height as usize * 4];
    let row = inner.width.min(width.saturating_sub(inner.x)) as usize * 4;
    for (y, line) in border.chunks_exact(inner.width.max(1) as usize * 4).enumerate().take(height.saturating_sub(inner.y) as usize) {
        let at = ((inner.y as usize + y) * width as usize + inner.x as usize) * 4;
        rgba[at..at + row].copy_from_slice(&line[..row]);
    }
    if let Some(hole) = what.hole {
        let right = hole.x.saturating_add(hole.width).min(width);
        let bottom = hole.y.saturating_add(hole.height).min(height);
        for y in hole.y.min(bottom)..bottom {
            let start = (y * width) as usize * 4;
            rgba[start + hole.x.min(right) as usize * 4..start + right as usize * 4].fill(0);
        }
    }
    PixelFrame::new(width, height, rgba.into())
}

/// A card's copy (`render_card`): `size` pixels, clear but for the window
/// (`source`, straight RGBA with its size) shrunk to `at` over the canvas,
/// under rounded corners and a plain border.
fn card_picture(source: Option<(Vec<u8>, u32, u32)>, size: (u32, u32), at: PixelRect, canvas: [u8; 3], border: [u8; 4]) -> anyhow::Result<PixelFrame> {
    let (width, height) = (at.width.max(1), at.height.max(1));
    let mut inner = match &source {
        Some((rgba, from_width, from_height)) => shrink(rgba, *from_width, *from_height, width, height, canvas),
        None => [canvas[0], canvas[1], canvas[2], 255].repeat(width as usize * height as usize),
    };
    apply_inner_rounded_mask(&mut inner, width, height, CornerMask::ALL)?;
    let mut framed = Canvas::new(size.0.max(1), size.1.max(1))?;
    for (y, row) in inner.chunks_exact(width as usize * 4).enumerate() {
        framed.blend_row(at.x, at.y + y as u32, row);
    }
    let edge = IconFrame::new(width, height, rounded_chrome_rgba(width, height, border, canvas, CornerMask::ALL, None))?;
    draw_icon(&mut framed, &edge, PixelRect::new(at.x, at.y, width, height));
    Ok(framed.into_frame())
}

/// `rgba` (`from_width` x `from_height`, straight) shrunk to `width` x
/// `height` by averaging the pixels each one covers, over `ground`: opaque.
fn shrink(rgba: &[u8], from_width: u32, from_height: u32, width: u32, height: u32, ground: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity(width as usize * height as usize * 4);
    if from_width == 0 || from_height == 0 || rgba.len() < from_width as usize * from_height as usize * 4 {
        return [ground[0], ground[1], ground[2], 255].repeat(width as usize * height as usize);
    }
    let span = |index: u32, to: u32, from: u32| {
        let start = (u64::from(index) * u64::from(from) / u64::from(to)) as u32;
        let end = ((u64::from(index + 1) * u64::from(from)).div_ceil(u64::from(to)) as u32).clamp(start + 1, from);
        (start, end)
    };
    let columns: Vec<(u32, u32)> = (0..width).map(|x| span(x, width, from_width)).collect();
    for y in 0..height {
        let (top, bottom) = span(y, height, from_height);
        for &(left, right) in &columns {
            let mut sum = [0u64; 4];
            for source_y in top..bottom {
                let row = &rgba[(source_y as usize * from_width as usize + left as usize) * 4..(source_y as usize * from_width as usize + right as usize) * 4];
                for pixel in row.chunks_exact(4) {
                    let alpha = u64::from(pixel[3]);
                    for channel in 0..3 {
                        sum[channel] += u64::from(pixel[channel]) * alpha + u64::from(ground[channel]) * (255 - alpha);
                    }
                    sum[3] += 1;
                }
            }
            let count = sum[3].max(1) * 255;
            out.extend_from_slice(&[(sum[0] / count) as u8, (sum[1] / count) as u8, (sum[2] / count) as u8, 255]);
        }
    }
    out
}

/// A terminal's copy: its pane's screen rows drawn at `cell` pixels per
/// cell over its tile of `tile` cells in the canvas colour, its content at
/// `inset` (the way the desktop insets it in its tile), as the guest draws
/// a terminal's cells for its card (`window_pixels`).
fn pane_picture(state: &PaneMirror, colors: &CellColors, tile: (u16, u16), inset: Rect, cell: (u32, u32), glyphs: &mut GlyphCache) -> anyhow::Result<(Vec<u8>, u32, u32)> {
    let (width, height) = (u32::from(tile.0).max(1) * cell.0, u32::from(tile.1).max(1) * cell.1);
    let mut canvas = Canvas::new(width, height)?;
    let ground = colors.background;
    canvas.fill(PixelRect::new(0, 0, width, height), [ground.r, ground.g, ground.b, 255]);
    let (size, baseline) = cell_font(cell.0, cell.1);
    let grid = state.size();
    let (cols, rows) = (inset.width.min(grid.cols), inset.height.min(grid.rows));
    let (left, top) = (i64::from(inset.left) * i64::from(cell.0), i64::from(inset.top) * i64::from(cell.1));
    let first = state.top();
    for slot in 0..rows {
        let Some(row) = state.row(first + u64::from(slot)) else { continue };
        let y = top + i64::from(slot) * i64::from(cell.1);
        let mut col: u16 = 0;
        for run in &row.runs {
            if col >= cols {
                break;
            }
            let end = col.saturating_add(run.cols).min(cols);
            let x = left + i64::from(col) * i64::from(cell.0);
            let bg = colors.resolve(run.style.bg, ground);
            if bg != ground
                && let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y))
            {
                canvas.fill(PixelRect::new(x, y, u32::from(end - col) * cell.0, cell.1), [bg.r, bg.g, bg.b, 255]);
            }
            let Rgb { r, g, b } = colors.resolve(run.style.fg, colors.foreground);
            let alpha = if run.style.attrs & zydra_proto::attrs::DIM != 0 { 160 } else { 255 };
            let text = clip(&run.text, end - col);
            if !text.trim().is_empty() {
                canvas.text_cached(x as i32, (y + i64::from(baseline)) as i32, &text, size, [r, g, b, alpha], glyphs);
            }
            col = end;
        }
    }
    let frame = canvas.into_frame();
    Ok((frame.rgba().to_vec(), width, height))
}

/// `picture` (`size` pixels, straight RGBA) blended over `rgba` (a
/// `target` pixels picture) stretched to `at` (left, top, width, height in
/// its pixels), each pixel from the nearest of the picture's: a picture
/// a program drew over a pane's text, at the pane's own cell size.
fn overlay(rgba: &mut [u8], target: (u32, u32), picture: &[u8], size: (u32, u32), (left, top, width, height): (i64, i64, u32, u32)) {
    if size.0 == 0 || size.1 == 0 || width == 0 || height == 0 || picture.len() < size.0 as usize * size.1 as usize * 4 {
        return;
    }
    for y in 0..height {
        let Ok(row) = u32::try_from(top + i64::from(y)) else { continue };
        if row >= target.1 {
            break;
        }
        let from_y = (u64::from(y) * u64::from(size.1) / u64::from(height)) as usize;
        for x in 0..width {
            let Ok(col) = u32::try_from(left + i64::from(x)) else { continue };
            if col >= target.0 {
                break;
            }
            let from_x = (u64::from(x) * u64::from(size.0) / u64::from(width)) as usize;
            let source = &picture[(from_y * size.0 as usize + from_x) * 4..][..4];
            let at = (row as usize * target.0 as usize + col as usize) * 4;
            let alpha = u32::from(source[3]);
            for channel in 0..3 {
                let under = u32::from(rgba[at + channel]);
                rgba[at + channel] = ((u32::from(source[channel]) * alpha + under * (255 - alpha) + 127) / 255) as u8;
            }
        }
    }
}

/// `text` cut to the characters that fit `cells` cells.
fn clip(text: &str, cells: u16) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|character| {
            used += character.width().unwrap_or(0);
            used <= usize::from(cells)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shrunk_copy_averages_what_each_pixel_covers() {
        // Two columns, black and white, into one: their mean.
        let rgba = [0, 0, 0, 255, 255, 255, 255, 255];
        assert_eq!(shrink(&rgba, 2, 1, 1, 1, [9, 9, 9]), vec![127, 127, 127, 255]);
        // A clear pixel is the ground.
        assert_eq!(shrink(&[1, 2, 3, 0], 1, 1, 1, 1, [9, 9, 9]), vec![9, 9, 9, 255]);
    }

    #[test]
    fn a_window_fits_its_card_in_its_own_shape_at_the_top() {
        assert_eq!(fit((1600, 900), (320, 200)), PixelRect::new(0, 0, 320, 180));
        assert_eq!(fit((900, 1600), (320, 200)), PixelRect::new(103, 0, 113, 200));
    }

    #[test]
    fn a_panes_picture_is_stretched_over_its_cells_in_the_copy() {
        let mut rgba = [0, 0, 0, 255].repeat(8);
        overlay(&mut rgba, (4, 2), &[200, 0, 0, 255], (1, 1), (2, 0, 2, 2));
        let red: Vec<bool> = rgba.chunks_exact(4).map(|pixel| pixel[0] == 200).collect();
        assert_eq!(red, [false, false, true, true, false, false, true, true]);
        // Off the copy's edge it is cut.
        overlay(&mut rgba, (4, 2), &[0, 0, 200, 255], (1, 1), (-1, 1, 2, 5));
        assert_eq!(&rgba[16..20], &[0, 0, 200, 255]);
    }

    #[test]
    fn a_run_longer_than_its_cells_is_cut() {
        assert_eq!(clip("abcdef", 3), "abc");
        assert_eq!(clip("\u{4e2d}\u{4e2d}", 3), "\u{4e2d}");
    }

    /// The open overview on Kitty: each window a copy in its card (the
    /// terminal's rows drawn, the pixel window's picture shrunk), its title
    /// tag, and the ring round the selected card, all under the cells.
    #[test]
    fn every_window_shows_its_copy_in_its_card_with_its_tag_and_the_ring() {
        use crate::frame::{Cell, ImageSource};
        use crate::render::slide::Slides;
        use zydra_proto::pane::{Pane, PaneSnapshot};
        use zydra_proto::scene::{Chrome, Place, Rich, RichSnapshot, Scene, Theme};
        use zydra_proto::tile::{Damage, TileFormat};
        use zydra_proto::{GridSize, Message, PixelRect as WirePixels, Row, Run, Screen, Style, Tile};
        let screen = Screen { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
        let chrome = |tile: Rect| Some(Chrome { tile, corners: 0b1111, separator: false, accent: 0 });
        let window = |handle: u32, left: i32, content: Content| Window {
            handle,
            id: format!("w{handle}"),
            app: "app".into(),
            title: format!("window {handle}"),
            place: Place { rect: Rect { left: left + 1, top: 2, width: 38, height: 20 }, chrome: chrome(Rect { left, top: 1, width: 40, height: 22 }), ..Place::default() },
            flags: 0,
            content,
        };
        let theme = Theme { foreground: [220, 220, 220], background: [0, 0, 0], accents: vec![[200, 0, 200]], ..Theme::default() };
        let scene = SceneSnapshot { revision: 1, screen, theme, windows: vec![window(1, 0, Content::Cells { pane: 1 }), window(2, 40, Content::Pixels)], focus: Some(2), ..SceneSnapshot::default() };
        let rich = Rich { overview: Some(Overview { selected: Some(2) }), ..Rich::default() };
        let text = Row { runs: vec![Run { style: Style::default(), text: "$ ls -la /nix/store".into(), cols: 18, link: 0 }], wrapped: false };
        let pane = PaneSnapshot { pane: 1, revision: 1, size: GridSize { cols: 38, rows: 20 }, rows: vec![text], ..PaneSnapshot::default() };
        let (width, height) = (320, 352);
        let damage = Damage { window: 2, commit: 1, keyframe: true, last: true, width, height, rect: WirePixels { x: 0, y: 0, width, height }, format: TileFormat::Png, data: vec![1] };
        let mut mirror = Mirror::new();
        for message in [
            Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich })),
            Message::Pane(Pane::Snapshot(pane)),
            Message::Tile(Tile::Size { window: 2, width, height }),
            Message::Tile(Tile::Damage(damage.clone())),
        ] {
            assert!(mirror.apply(&message).resync.is_empty(), "{message:?}");
        }
        let mut images = ImageStore::default();
        images.insert_rgba(ImageKey::tile(SourceId(0), 2, 1), width, height, [0, 200, 0, 255].repeat((width * height) as usize).into()).unwrap();
        let mut frame = Frame::new(screen, &Cell::default());
        let mut painter = Painter::default();
        painter.paint(&mut frame, SourceId(0), &mirror, &Slides::default(), None, None, None, &mut images);
        assert_eq!(painter.take_error(), None);
        let cards = grid::cards(&mirror, screen, Overview { selected: Some(2) });
        for card in &cards {
            let copy = frame.images.iter().find(|placement| placement.cells == card.card() && placement.z == CARD_Z).unwrap_or_else(|| panic!("{card:?}: {:?}", frame.images));
            assert!(matches!(copy.source, ImageSource::Paint { layer: layer::OVERVIEW, .. }));
            let (w, h) = images.size(copy.key).unwrap();
            let rgba = images.rgba(copy.key).unwrap();
            let middle = ((h / 2 * w + w / 2) * 4) as usize;
            if card.handle == 2 {
                assert_eq!(&rgba[middle..middle + 4], &[0, 200, 0, 255], "the picture, shrunk");
            } else {
                let lit = rgba.chunks_exact(4).filter(|pixel| pixel[0] > 100).count();
                assert!(lit > 0, "the terminal's text is drawn");
            }
            assert!(frame.images.iter().any(|placement| placement.z == BAND_Z && placement.cells.top == card.rect.top), "the title tag");
        }
        let ring: Vec<_> = frame.images.iter().filter(|placement| placement.z == RING_Z).collect();
        assert_eq!(ring.len(), 1);
        assert_eq!(ring[0].cells, cards[1].card());
        // The canvas under the cards, whatever the terminal's own background.
        assert!(frame.images.iter().any(|placement| placement.z == GROUND_Z && placement.cells == Rect { left: 0, top: 0, width: 80, height: 23 }));
        assert!(frame.images.iter().all(|placement| placement.z <= crate::frame::z::UNDER_CELLS));
    }
}
