// SPDX-License-Identifier: AGPL-3.0-only
//! Draws the native window's frame from its [`Layout`]: the top bar, each
//! pane's tab strip, hairlines, terminal text, GUI apps' pictures and the
//! docks' panels, in Zydra's brand palette (`brand/README.md`: the paper
//! ground with a few elevation steps, purple for focus, crema for the
//! workspace segment; no blue, no green). Terminal content keeps the
//! desktop theme's colours. Each region is repainted only when what it
//! shows changed, and the changed regions are the present's damage.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use zydra_proto::common::{Color, Row, attrs};
use zydra_proto::mirror::Mirror;
use zydra_proto::pane::CursorShape;
use zydra_proto::provider::{ProvidedDock, ProvidedWindow, ProviderSnapshot, window_flags};
use zydra_proto::scene::{Content, Decoration, Graphic, Panel, PanelDetail, Theme};

use zydra_desktop_paint::brand::{self, Brand, Terminal};

use super::fb::{Fb, PxRect, from_rgb, mix, rgb};
use super::font::Fonts;
use super::gui::Gui;
use super::select::Marked;
use super::view::{Boxed, CardBox, Layout};

/// The chrome's colours as pixels, all from the shared brand
/// ([`zydra_desktop_paint::brand`]), which ZPKM's terminal desktop draws
/// with too.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// The window's ground and the top bar (paper).
    pub ground: u32,
    /// Tab strips: one step up.
    pub strip: u32,
    /// A pane's own ground around its content, a shown tab.
    pub raised: u32,
    /// Docks and cards: one more.
    pub dock: u32,
    /// Hovered and selected (foam).
    pub lift: u32,
    pub hair: u32,
    pub ink: u32,
    pub muted: u32,
    pub purple: u32,
    pub purple_lit: u32,
    pub crema: u32,
    pub tip: u32,
    pub danger: u32,
    pub orange: u32,
}

const fn px([r, g, b]: [u8; 3]) -> u32 {
    rgb((r as u32) << 16 | (g as u32) << 8 | b as u32)
}

impl Palette {
    pub const fn of(brand: &Brand) -> Self {
        Self {
            ground: px(brand.paper),
            strip: px(brand.strip),
            raised: px(brand.raised),
            dock: px(brand.dock),
            lift: px(brand.foam),
            hair: px(brand.hairline),
            ink: px(brand.ink),
            muted: px(brand.muted),
            purple: px(brand.purple),
            purple_lit: px(brand.purple_lit),
            crema: px(brand.crema),
            tip: px(brand.tip),
            danger: px(brand.danger),
            orange: px(brand.orange),
        }
    }
}

/// The dark scheme.
pub const DARK: Palette = Palette::of(&brand::DARK);

/// One source's picture of a pixel window: size, straight RGBA, commit.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub commit: u64,
}

/// What the top bar shows besides the focused title.
#[derive(Clone, Debug, Default, Hash)]
pub struct Status {
    /// The workspace segment's name (the desktop's).
    pub workspace: String,
    pub clock: String,
    pub agent: bool,
    pub connected: bool,
    /// Something that happened (a saved file), for a few seconds.
    pub notice: String,
}

pub struct Scene<'a> {
    pub provider: Option<&'a ProviderSnapshot>,
    pub mirror: &'a Mirror,
    pub pictures: &'a dyn Fn(u32) -> Option<Picture>,
    pub status: &'a Status,
    /// Text marked in a pane.
    pub marked: Option<&'a Marked>,
}

#[derive(Default)]
pub struct Painter {
    /// Each region's signature as last painted.
    signatures: HashMap<u64, u64>,
    geometry: u64,
    /// Draw every box's rects as outlines (`ZYDRA_WINDOW_OUTLINES=1`).
    pub outlines: bool,
    pub palette: Option<Palette>,
}

/// What a paint did.
#[derive(Debug, Default)]
pub struct Painted {
    pub damage: Vec<PxRect>,
    /// Pixel windows' commits now on screen.
    pub shown: Vec<(u32, u64)>,
}

fn hash(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

impl Painter {
    /// Forget what was painted: the next paint is whole.
    pub fn invalidate(&mut self) {
        self.signatures.clear();
        self.geometry = 0;
    }

    pub fn paint(&mut self, fb: &mut Fb, fonts: &mut Fonts, gui: &mut Gui, layout: &Layout, scene: &Scene) -> Painted {
        let p = self.palette.unwrap_or(DARK);
        let scale = layout.scale;
        let mut painted = Painted::default();
        let geometry = hash((layout.width, layout.height, layout.scale.to_bits(), fonts.cell, &layout.hairlines, layout.boxes.iter().map(|boxed| (boxed.rect, boxed.content, boxed.text)).collect::<Vec<_>>(), &layout.cards, self.outlines));
        let whole = geometry != self.geometry || (fb.width, fb.height) != (layout.width, layout.height);
        if whole {
            fb.resize(layout.width, layout.height);
            self.signatures.clear();
            self.geometry = geometry;
            fb.fill(fb.bounds(), p.ground, fb.bounds());
            for &line in &layout.hairlines {
                fb.fill(line, p.hair, line);
            }
            painted.damage.push(fb.bounds());
        }
        let focused_title = layout.boxes.iter().find(|boxed| boxed.focused && boxed.pane.is_some()).and_then(|boxed| boxed.tabs.iter().find(|tab| tab.shown)).map(|tab| tab.title.clone());
        let top = hash((&focused_title, scene.status, gui.chrome.open, gui.chrome.hover));
        if self.signatures.insert(u64::MAX, top) != Some(top) {
            {
                let (mut cx, _, chrome) = gui.cx(scale, &p);
                chrome.build(&mut cx, layout.top_bar, focused_title.as_deref(), scene.status, fb.bounds());
            }
            gui.chrome.bar.paint(fb, &mut gui.text, 0, layout.top_bar);
            if !whole {
                painted.damage.push(layout.top_bar);
            }
        }
        let images = scene.provider.map_or(&[][..], |provider| provider.images.as_slice());
        for boxed in &layout.boxes {
            let chat = chat_model(boxed, scene);
            let tab_hover = gui.tab_hover.filter(|(window, _)| boxed.tabs.iter().any(|tab| tab.window == *window));
            let signature = hash((boxed.focused, &boxed.tabs, content_signature(boxed, scene), chat.map(|model| format!("{model:?}")), chat.map(|model| super::gui::chat::pictures_signature(model, images)), chat.map(|_| gui.chat.signature()), tab_hover));
            if self.signatures.insert(u64::from(boxed.window), signature) == Some(signature) {
                if let Some(picture) = picture_of(boxed, scene) {
                    painted.shown.push((boxed.window, picture.commit));
                }
                painted.shown.extend(overlays(boxed, scene).into_iter().filter_map(|(window, picture)| Some((window.handle, picture?.commit))));
                continue;
            }
            if let Some(model) = chat {
                let area = PxRect::from_edges(boxed.strip.x, boxed.strip.y, boxed.content.right(), boxed.content.bottom());
                {
                    let (mut cx, view, _) = gui.cx(scale, &p);
                    cx.images = images;
                    view.build(&mut cx, area, boxed.strip.h, model);
                }
                gui.chat.paint(fb, &mut gui.text, area);
            } else {
                let mut list = super::gui::List::default();
                {
                    let (mut cx, _, _) = gui.cx(scale, &p);
                    super::gui::chrome::strip(&mut cx, &mut list, boxed, tab_hover);
                }
                list.paint(fb, &mut gui.text, 0, boxed.strip);
            }
            if chat.is_none() {
                if let Some(commit) = content(fb, fonts, boxed, scene, &p) {
                    painted.shown.push((boxed.window, commit));
                }
                draw_overlays(fb, fonts, boxed, scene, &mut painted.shown);
            }
            if self.outlines {
                fb.outline(boxed.rect, 1, rgb(0xff00ff), boxed.rect);
                fb.outline(boxed.content, 1, rgb(0x00ffff), boxed.content);
                fb.outline(boxed.text, 1, rgb(0xffff00), boxed.content);
            }
            if !whole {
                painted.damage.push(PxRect::from_edges(boxed.rect.x, boxed.rect.y, boxed.content.right(), boxed.content.bottom()));
            }
        }
        if !layout.boxes.iter().any(|boxed| chat_model(boxed, scene).is_some()) {
            gui.chat.gate.hidden(0);
        }
        // Cards over everything: again whenever anything under them changed.
        if !layout.cards.is_empty() && !painted.damage.is_empty() {
            for each in &layout.cards {
                card(fb, fonts, each, &p);
                if !whole {
                    painted.damage.push(each.rect);
                }
            }
        }
        // The open menu over all of it.
        if let Some(rect) = gui.chrome.menu_rect
            && !painted.damage.is_empty()
        {
            gui.chrome.menu.paint(fb, &mut gui.text, 0, rect);
            if !whole {
                painted.damage.push(rect);
            }
        }
        painted
    }
}

/// A card: raised, square, a hairline round it and the purple line on top;
/// its entries as rows, its buttons as keycaps.
fn card(fb: &mut Fb, fonts: &mut Fonts, card: &CardBox, p: &Palette) {
    let clip = card.rect;
    let cell_w = fonts.cell.0 as i32;
    fb.fill(clip, p.dock, clip);
    fb.outline(clip, 1, p.lift, clip);
    fb.fill(PxRect::new(clip.x, clip.y, clip.w, 2), p.purple, clip);
    let title = PxRect::new(clip.x + 2 * cell_w, clip.y + fonts.cell.1 as i32, clip.w.saturating_sub(4 * cell_w as u32), fonts.cell.1);
    line(fb, fonts, title.intersect(clip), title.x, &card.title, p.ink, true);
    for (rect, text) in &card.lines {
        line(fb, fonts, rect.intersect(clip), rect.x, text, p.ink, false);
    }
    for (rect, label, note, action) in &card.entries {
        let rect = rect.intersect(clip);
        let x = line(fb, fonts, rect, rect.x + cell_w, label, if action.is_some() { p.ink } else { p.muted }, false);
        if !note.is_empty() {
            line(fb, fonts, rect, x + 2 * cell_w, note, p.muted, false);
        }
    }
    for (rect, label, _) in &card.buttons {
        let rect = rect.intersect(clip);
        fb.fill(rect, p.lift, clip);
        fb.outline(rect, 1, mix(p.lift, p.ink, 40), clip);
        line(fb, fonts, rect, rect.x + cell_w, label, p.ink, false);
    }
}

fn picture_of(boxed: &Boxed, scene: &Scene) -> Option<Picture> {
    let window = scene.provider?.window(boxed.window)?;
    (window.content == Content::Pixels).then(|| (scene.pictures)(boxed.window)).flatten()
}

/// A pane's pictures (`window_flags::OVERLAY` windows, its program's Kitty
/// pictures: Brain's graph) with their pictures now, when they have one.
fn overlays<'a>(boxed: &Boxed, scene: &Scene<'a>) -> Vec<(&'a ProvidedWindow, Option<Picture>)> {
    let Some(provider) = scene.provider else { return Vec::new() };
    if boxed.pane.is_none() {
        return Vec::new();
    }
    provider.windows.iter().filter(|window| window.parent == Some(boxed.window) && window.flags & window_flags::OVERLAY != 0).map(|window| (window, (scene.pictures)(window.handle))).collect()
}

/// Draws a pane's pictures over its text, each at its cells, scaled to
/// them when the desktop drew it at another cell size; the commits shown.
fn draw_overlays(fb: &mut Fb, fonts: &Fonts, boxed: &Boxed, scene: &Scene, shown: &mut Vec<(u32, u64)>) {
    let (cell_w, cell_h) = fonts.cell;
    for (window, picture) in overlays(boxed, scene) {
        let Some(picture) = picture else { continue };
        let x = boxed.text.x + i32::from(window.at.col) * cell_w as i32;
        let y = boxed.text.y + i32::from(window.at.row) * cell_h as i32;
        let (w, h) = (u32::from(window.size.cols) * cell_w, u32::from(window.size.rows) * cell_h);
        let clip = boxed.text.intersect(boxed.content);
        if (picture.width, picture.height) == (w, h) {
            fb.rgba(x, y, w, h, w, &picture.rgba, clip);
        } else if let Ok(frame) = zydra_desktop_paint::frame::PixelFrame::new(picture.width, picture.height, picture.rgba.clone()) {
            let scaled = zydra_desktop_paint::frame::resample(&frame, w, h);
            fb.rgba(x, y, w, h, w, scaled.rgba(), clip);
        }
        shown.push((window.handle, picture.commit));
    }
}

/// What a box's content shows now, as a number that changes with it.
fn content_signature(boxed: &Boxed, scene: &Scene) -> u64 {
    let Some(provider) = scene.provider else { return 0 };
    if let Some(dock) = provider.dock(boxed.window) {
        return hash((dock.title.as_str(), dock.focused, format!("{:?}", dock.panel.rows).len(), &dock.panel.rows.iter().map(|row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>()).collect::<Vec<_>>(), dock.detail.as_ref().map(|detail| detail.decorations.len())));
    }
    match provider.window(boxed.window).map(|window| (window.content, window.title.as_str())) {
        Some((Content::Cells { pane }, title)) => {
            let state = scene.mirror.pane(pane);
            let pictures: Vec<(u32, Option<u64>)> = overlays(boxed, scene).into_iter().map(|(window, picture)| (window.handle, picture.map(|picture| picture.commit))).collect();
            hash((title, state.map(|state| state.revision()), state.map(|state| (state.cursor().row, state.cursor().col, state.cursor().visible)), &provider.theme.background, pictures, scene.marked.filter(|marked| marked.window == boxed.window).map(|marked| (marked.from.row, marked.from.col, marked.to.row, marked.to.col))))
        }
        Some((Content::Pixels, title)) => hash((title, picture_of(boxed, scene).map(|picture| picture.commit))),
        Some((Content::Empty, title)) => hash(title),
        None => 0,
    }
}

/// Text in one line of `rect`, vertically centred, from `x`.
#[allow(clippy::too_many_arguments)]
fn line(fb: &mut Fb, fonts: &mut Fonts, rect: PxRect, x: i32, text: &str, color: u32, bold: bool) -> i32 {
    let top = rect.y + (rect.h as i32 - fonts.cell.1 as i32) / 2;
    let room = ((rect.right() - x).max(0) as u32) / fonts.cell.0.max(1);
    let used = fonts.draw(fb, x, top, text, room, color, bold, rect);
    x + (used * fonts.cell.0) as i32
}

/// The powerline arrow: a right-pointing triangle filling `rect`.
fn arrow(fb: &mut Fb, rect: PxRect, color: u32, clip: PxRect) {
    super::gui::triangle(fb, rect, false, color, clip);
}

/// The side chat's model, when the desktop sends one (`CHAT_MODEL`) and its
/// page is the transcript: the GUI draws it.
pub fn chat_model<'a>(boxed: &Boxed, scene: &Scene<'a>) -> Option<&'a zydra_proto::chat::ChatModel> {
    boxed.dock?;
    let model = scene.provider?.chat(boxed.window)?;
    (model.page == zydra_proto::chat::ChatPage::Chat).then_some(model)
}

/// The box's content; a pixel window's commit when its picture showed.
fn content(fb: &mut Fb, fonts: &mut Fonts, boxed: &Boxed, scene: &Scene, p: &Palette) -> Option<u64> {
    let clip = boxed.content;
    let Some(provider) = scene.provider else {
        fb.fill(clip, p.raised, clip);
        return None;
    };
    if let Some(dock) = provider.dock(boxed.window) {
        fb.fill(clip, p.dock, clip);
        dock_panel(fb, fonts, boxed, dock, &provider.theme, p);
        return None;
    }
    let Some(window) = provider.window(boxed.window) else {
        fb.fill(clip, p.raised, clip);
        return None;
    };
    match window.content {
        Content::Cells { pane } => {
            let background = from_rgb(provider.theme.background);
            fb.fill(clip, background, clip);
            if let Some(state) = scene.mirror.pane(pane) {
                let top = state.top();
                for slot in 0..state.size().rows.min(boxed.rows) {
                    if let Some(row) = state.row(top + u64::from(slot)) {
                        let y = boxed.text.y + i32::from(slot) * fonts.cell.1 as i32;
                        cells(fb, fonts, boxed.text.x, y, row, boxed.cols, &provider.theme, None, clip);
                    }
                    if let Some(marked) = scene.marked.filter(|marked| marked.window == boxed.window) {
                        let columns = marked.columns(top + u64::from(slot), boxed.cols);
                        let (cell_w, cell_h) = fonts.cell;
                        let y = boxed.text.y + i32::from(slot) * cell_h as i32;
                        fb.blend_fill(PxRect::new(boxed.text.x + i32::from(columns.start) * cell_w as i32, y, columns.len() as u32 * cell_w, cell_h), super::gui::SELECTION, 110, clip);
                    }
                }
                let cursor = state.cursor();
                if cursor.visible && cursor.row < boxed.rows && cursor.col < boxed.cols {
                    let (cell_w, cell_h) = fonts.cell;
                    let at = PxRect::new(boxed.text.x + i32::from(cursor.col) * cell_w as i32, boxed.text.y + i32::from(cursor.row) * cell_h as i32, cell_w, cell_h);
                    let color = from_rgb(provider.theme.cursor);
                    match (boxed.focused, cursor.shape) {
                        (false, _) => fb.outline(at, 1, color, clip),
                        (true, CursorShape::Bar) => fb.fill(PxRect { w: 2, ..at }, color, clip),
                        (true, CursorShape::Underline) => fb.fill(PxRect::new(at.x, at.bottom() - 2, at.w, 2), color, clip),
                        (true, _) => {
                            fb.fill(at, color, clip);
                            if let Some(text) = state.row(top + u64::from(cursor.row)).and_then(|row| grapheme_at(row, cursor.col)) {
                                fonts.draw(fb, at.x, at.y, &text, 2, background, false, at);
                            }
                        }
                    }
                }
            }
            None
        }
        Content::Pixels => match picture_of(boxed, scene) {
            Some(picture) => {
                fb.rgba(clip.x, clip.y, picture.width, picture.height, picture.width, &picture.rgba, clip);
                // A picture a step behind a resize: the rest is ground.
                let (right, bottom) = (clip.x + picture.width as i32, clip.y + picture.height as i32);
                fb.fill(PxRect::from_edges(right, clip.y, clip.right(), clip.bottom()), p.raised, clip);
                fb.fill(PxRect::from_edges(clip.x, bottom, right.min(clip.right()), clip.bottom()), p.raised, clip);
                Some(picture.commit)
            }
            None => {
                fb.fill(clip, p.raised, clip);
                centred(fb, fonts, clip, &window.title, p.muted);
                None
            }
        },
        Content::Empty => {
            fb.fill(clip, p.raised, clip);
            centred(fb, fonts, clip, &format!("{} (starting)", window.title), p.muted);
            None
        }
    }
}

fn centred(fb: &mut Fb, fonts: &mut Fonts, rect: PxRect, text: &str, color: u32) {
    let cols = Fonts::columns(text) as i32;
    let x = rect.x + (rect.w as i32 - cols * fonts.cell.0 as i32).max(0) / 2;
    let y = rect.y + (rect.h as i32 - fonts.cell.1 as i32) / 2;
    fonts.draw(fb, x, y, text, rect.w / fonts.cell.0.max(1), color, false, rect);
}

fn grapheme_at(row: &Row, col: u16) -> Option<String> {
    let mut at = 0u16;
    for run in &row.runs {
        if col < at + run.cols {
            use unicode_width::UnicodeWidthChar;
            let mut cell = at;
            for character in run.text.chars() {
                let width = character.width().unwrap_or(0) as u16;
                if width == 0 {
                    continue;
                }
                if col < cell + width {
                    return Some(character.to_string());
                }
                cell += width;
            }
            return None;
        }
        at += run.cols;
    }
    None
}

fn color_of(color: Color, default: [u8; 3], theme: &Theme) -> u32 {
    from_rgb(match color {
        Color::Default => default,
        Color::Indexed(index) if index < 16 => theme.palette[usize::from(index)],
        Color::Indexed(index) => zydra_desktop_paint::palette::indexed_color(index),
        Color::Rgb(rgb) => rgb,
    })
}

/// One row of cells from `x`, `y`: run backgrounds (unless `no_bg`, a
/// panel with a detail paints its own), then text, underline and strike.
/// `skip`: columns a graphic covers.
#[allow(clippy::too_many_arguments)]
fn cells(fb: &mut Fb, fonts: &mut Fonts, x: i32, y: i32, row: &Row, cols: u16, theme: &Theme, panel: Option<(&[std::ops::Range<u16>], u32, Option<[u8; 3]>)>, clip: PxRect) {
    let (cell_w, cell_h) = (fonts.cell.0 as i32, fonts.cell.1 as i32);
    let default_fg = panel.map_or(theme.foreground, |(_, ink, _)| [(ink >> 16) as u8, (ink >> 8) as u8, ink as u8]);
    let mut at: u16 = 0;
    for run in &row.runs {
        if at >= cols {
            break;
        }
        let span = run.cols.min(cols - at);
        let left = x + i32::from(at) * cell_w;
        let rect = PxRect::new(left, y, u32::from(span) * cell_w as u32, cell_h as u32);
        // A panel with a detail paints its own ground: no cell takes it again.
        let bg = color_of(run.style.bg, theme.background, theme);
        let no_bg = panel.is_some_and(|(_, _, base)| base.is_some_and(|base| from_rgb(base) == bg));
        if run.style.bg != Color::Default && !no_bg {
            fb.fill(rect, bg, clip);
        }
        let mut fg = color_of(run.style.fg, default_fg, theme);
        if run.style.attrs & attrs::DIM != 0 {
            fg = mix(fg, color_of(run.style.bg, theme.background, theme), 110);
        }
        let bold = run.style.attrs & attrs::BOLD != 0;
        match panel.map(|(skip, _, _)| skip) {
            Some(skip) if !skip.is_empty() => {
                // Graphemes one by one, leaving the graphics' columns.
                use unicode_width::UnicodeWidthChar;
                let mut cell = at;
                let mut buffer = [0u8; 4];
                for character in run.text.chars() {
                    let width = character.width().unwrap_or(0) as u16;
                    if width == 0 {
                        continue;
                    }
                    if cell + width > at + span {
                        break;
                    }
                    if !skip.iter().any(|range| range.contains(&cell)) {
                        fonts.draw(fb, x + i32::from(cell) * cell_w, y, character.encode_utf8(&mut buffer), u32::from(width), fg, bold, clip);
                    }
                    cell += width;
                }
            }
            _ => {
                fonts.draw(fb, left, y, &run.text, u32::from(span), fg, bold, clip);
            }
        }
        if run.style.attrs & attrs::UNDERLINE != 0 {
            fb.fill(PxRect::new(left, y + cell_h - 2, rect.w, 1), fg, clip);
        }
        if run.style.attrs & attrs::STRIKE != 0 {
            fb.fill(PxRect::new(left, y + cell_h / 2, rect.w, 1), fg, clip);
        }
        at += run.cols;
    }
}

/// A dock's panel as the desktop drew it, lowered to pixels: its
/// decorations (fills, rules, the diff cards' shading) under its cells,
/// keycaps and arrows as shapes, square corners.
fn dock_panel(fb: &mut Fb, fonts: &mut Fonts, boxed: &Boxed, dock: &ProvidedDock, theme: &Theme, p: &Palette) {
    let clip = boxed.content;
    let (cell_w, cell_h) = (fonts.cell.0 as i32, fonts.cell.1 as i32);
    let origin = (boxed.text.x, boxed.text.y);
    let cell_rect = |rect: zydra_proto::Rect| PxRect::new(origin.0 + rect.left * cell_w, origin.1 + rect.top * cell_h, u32::from(rect.width) * cell_w as u32, u32::from(rect.height) * cell_h as u32);
    let panel: &Panel = &dock.panel;
    let detail: Option<&PanelDetail> = dock.detail.as_ref();
    let rgba = |color: [u8; 4]| (from_rgb([color[0], color[1], color[2]]), color[3]);
    if let Some(detail) = detail {
        for decoration in &detail.decorations {
            match decoration {
                Decoration::Fill { rect, color, .. } => {
                    let (color, alpha) = rgba(*color);
                    fb.blend_fill(cell_rect(*rect), color, alpha, clip);
                }
                Decoration::Outline { rect, color, .. } => {
                    let (color, alpha) = rgba(*color);
                    let rect = cell_rect(*rect);
                    fb.outline(rect, 1, mix(p.dock, color, alpha), clip);
                }
                Decoration::Edge { row, left, right, color } => {
                    let (color, alpha) = rgba(*color);
                    let y = origin.1 + i32::from(*row) * cell_h;
                    fb.blend_fill(PxRect::from_edges(origin.0 + i32::from(*left) * cell_w, y, origin.0 + i32::from(*right) * cell_w, y + 1), color, alpha, clip);
                }
                Decoration::Rule { row, left, right, color } => {
                    let (color, alpha) = rgba(*color);
                    let y = origin.1 + i32::from(*row) * cell_h + cell_h / 2;
                    fb.blend_fill(PxRect::from_edges(origin.0 + i32::from(*left) * cell_w, y, origin.0 + i32::from(*right) * cell_w, y + 1), color, alpha, clip);
                }
                Decoration::Divider { col, top, bottom, color } | Decoration::Seam { col, top, bottom, color } => {
                    let (color, alpha) = rgba(*color);
                    let middle = if matches!(decoration, Decoration::Divider { .. }) { cell_w / 2 } else { 0 };
                    let x = origin.0 + i32::from(*col) * cell_w + middle;
                    fb.blend_fill(PxRect::from_edges(x, origin.1 + i32::from(*top) * cell_h, x + 1, origin.1 + i32::from(*bottom) * cell_h), color, alpha, clip);
                }
                Decoration::Caret { row, col, color } => {
                    let (color, _) = rgba(*color);
                    fb.fill(PxRect::new(origin.0 + i32::from(*col) * cell_w, origin.1 + i32::from(*row) * cell_h, 2, cell_h as u32), color, clip);
                }
                Decoration::Selection { rect, tone, .. } => {
                    let color = if tone.0 == 2 { p.danger } else if tone.0 == 1 { p.purple } else { p.lift };
                    let alpha = if tone.0 == 0 { 255 } else { 70 };
                    fb.blend_fill(cell_rect(*rect), color, alpha, clip);
                }
                Decoration::Dots { row, right, colors, .. } => {
                    let size = (cell_h / 2).max(2);
                    let mut x = origin.0 + i32::from(*right) * cell_w;
                    for color in colors.iter().rev() {
                        x -= size + 2;
                        fb.fill(PxRect::new(x, origin.1 + i32::from(*row) * cell_h + (cell_h - size) / 2, size as u32, size as u32), from_rgb(*color), clip);
                    }
                }
                Decoration::Qr { .. } => {}
            }
        }
    }
    // Graphics this renderer draws as shapes; their columns' text substitutes
    // stay unpainted.
    let mut skips: Vec<Vec<std::ops::Range<u16>>> = vec![Vec::new(); panel.rows.len()];
    if let Some(detail) = detail {
        for graphic in &detail.graphics {
            let drawn = match &graphic.graphic {
                Graphic::Keycap { .. } | Graphic::Arrow { .. } | Graphic::Check { .. } | Graphic::Progress { .. } => true,
                Graphic::Icon { symbol } => zydra_desktop_paint::symbols::icon(symbol.0, [0, 0, 0]).is_some(),
                _ => false,
            };
            if !drawn {
                continue;
            }
            for row in graphic.row..graphic.row + graphic.rows.max(1) {
                if let Some(skip) = skips.get_mut(usize::from(row)) {
                    skip.push(graphic.col..graphic.col + graphic.cols);
                }
            }
        }
    }
    for (index, row) in panel.rows.iter().enumerate().take(usize::from(boxed.rows)) {
        let y = origin.1 + index as i32 * cell_h;
        cells(fb, fonts, origin.0, y, row, boxed.cols, theme, Some((&skips[index], p.ink, detail.map(|detail| [detail.base[0], detail.base[1], detail.base[2]]))), clip);
    }
    if let Some(detail) = detail {
        for graphic in &detail.graphics {
            let rect = cell_rect(zydra_proto::Rect { left: i32::from(graphic.col), top: i32::from(graphic.row), width: graphic.cols, height: graphic.rows.max(1) });
            match &graphic.graphic {
                Graphic::Keycap { legend } => {
                    let chip = PxRect::new(rect.x + 1, rect.y + 2, rect.w.saturating_sub(2), rect.h.saturating_sub(4));
                    fb.fill(chip, p.lift, clip);
                    fb.outline(chip, 1, mix(p.lift, p.ink, 40), clip);
                    let cols = Fonts::columns(legend) as i32;
                    let x = chip.x + (chip.w as i32 - cols * cell_w).max(0) / 2;
                    fonts.draw(fb, x, rect.y, legend, rect.w / fonts.cell.0.max(1), p.ink, false, chip.intersect(clip));
                }
                Graphic::Arrow { fill } => {
                    let (color, _) = rgba(*fill);
                    arrow(fb, rect, color, clip);
                }
                Graphic::Check { checked } => {
                    let size = (cell_h - 6).max(4) as u32;
                    let check = PxRect::new(rect.x + (rect.w as i32 - size as i32) / 2, rect.y + (cell_h - size as i32) / 2, size, size);
                    fb.outline(check, 1, p.ink, clip);
                    if *checked {
                        fb.fill(PxRect::new(check.x + 3, check.y + 3, size.saturating_sub(6), size.saturating_sub(6)), p.purple, clip);
                    }
                }
                Graphic::Progress { percent, fill, track, .. } => {
                    let bar = PxRect::new(rect.x, rect.y + cell_h / 2 - 2, rect.w, 4);
                    let (track, alpha) = rgba(*track);
                    fb.blend_fill(bar, track, alpha, clip);
                    let (fill, _) = rgba(*fill);
                    let done = bar.w * u32::from(percent.unwrap_or(30).min(100)) / 100;
                    fb.fill(PxRect { w: done, ..bar }, fill, clip);
                }
                Graphic::Icon { symbol } => {
                    let ink = [(p.ink >> 16) as u8, (p.ink >> 8) as u8, p.ink as u8];
                    let size = rect.h.min(rect.w).saturating_sub(2).max(4);
                    if let Some(icon) = zydra_desktop_paint::symbols::icon(symbol.0, ink)
                        && let Ok(picture) = zydra_desktop_paint::cells::icon_picture(&icon, size, size, false)
                    {
                        let x = rect.x + (rect.w as i32 - size as i32) / 2;
                        let y = rect.y + (rect.h as i32 - size as i32) / 2;
                        fb.blend_rgba(x, y, size, size, picture.rgba(), clip);
                    }
                }
                _ => {}
            }
        }
    }
}

/// The terminal colours the window reports to the desktop (a native
/// window has no terminal of its own to ask): the brand's dark terminal on
/// the panes' ground, so terminals sit one step above the window's paper
/// and the desktop's accent (palette 4) is the brand purple.
pub const TERMINAL: Terminal = Terminal { background: brand::DARK.raised, ..brand::DARK.terminal };
