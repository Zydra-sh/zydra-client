// SPDX-License-Identifier: AGPL-3.0-only
//! The overview, drawn from the window list as the desktop lays it out for
//! a terminal ([`super::overview`]). A click on a card focuses its
//! window.
//!
//! Painted (the Kitty tier), the cards are the painter's pictures of the
//! windows, as over SSH: their cells here are clear, with the default
//! background, so the pictures under them show; the zoom between the
//! desktop and the grid ([`zoom`]) clears the desktop's rows the same way.
//! Meanwhile every pixel window's picture stays placed, off the screen at
//! its tile's size, so the terminal keeps it and closing the overview
//! sends no pixels. Otherwise each card is a box of cells with the
//! window's title above it and its app's name in it.

use zydra_proto::Rect;
use zydra_proto::scene::{Overview, window_flags};

use super::overview::{self as grid, Card};
use super::slide::Zoom;
use super::{Colors, View, fit, outline, picture_commit, text, width};
use crate::frame::{Cell, DEFAULT_BG, Frame, Hit, ImageKey, ImageSource, Placement, z};

pub fn draw(frame: &mut Frame, view: &View, colors: &Colors, overview: Overview) {
    let Some(scene) = view.mirror.scene() else { return };
    let screen = frame.screen;
    frame.fill(Rect { left: 0, top: 0, width: screen.cols, height: screen.rows }, &Cell::blank(colors.foreground, colors.background));
    let (_, rows) = grid::area(screen);
    for card in grid::cards(view.mirror, screen, overview) {
        let Some(window) = scene.windows.iter().find(|window| window.handle == card.handle) else { continue };
        let rect = card.rect;
        if view.painted {
            clear(frame, colors, rect, rows);
        } else {
            let selected = overview.selected == Some(card.handle);
            let accent = colors.accent(window.place.chrome.map_or(0, |chrome| chrome.accent));
            let (fg, bg) = if selected { (colors.on(accent), accent) } else { (colors.foreground, colors.background) };
            frame.fill(Rect { height: 1, ..rect }, &Cell::blank(fg, bg));
            let title = fit(&window.title, rect.width);
            text(frame, &title, rect.left, rect.top, width(&title), fg, bg, if selected { zydra_proto::attrs::BOLD } else { 0 });
            if rect.height > 1 {
                let card = Rect { top: rect.top + 1, height: rect.height - 1, ..rect };
                frame.fill(card, &Cell::blank(colors.muted(), colors.surface()));
                outline(frame, card, if selected { accent } else { colors.muted() }, [true; 4]);
                let label = fit(&window.app, card.width.saturating_sub(2));
                let cells = width(&label);
                let middle = card.top + i32::from(card.height / 2);
                text(frame, &label, card.left + i32::from((card.width - cells) / 2), middle, cells, colors.muted(), colors.surface(), 0);
            }
        }
        frame.hits.push(rect, Hit::Overview { source: view.ui.source(), window: card.handle });
    }
    if view.painted {
        keep_pictures(frame, view);
    }
}

/// The overview zooming in or out, painted: the desktop's rows clear for
/// the painter's pictures on their way. Zooming in, the cards already take
/// clicks where they come to rest.
pub fn zoom(frame: &mut Frame, view: &View, colors: &Colors, zoom: Zoom) {
    if view.mirror.scene().is_none() {
        return;
    }
    let screen = frame.screen;
    frame.fill(Rect { left: 0, top: 0, width: screen.cols, height: screen.rows }, &Cell::blank(colors.foreground, colors.background));
    let desktop = Rect { left: 0, top: 0, width: screen.cols, height: screen.rows.saturating_sub(1) };
    clear(frame, colors, desktop, i32::from(desktop.height));
    if zoom.opening {
        for Card { handle, rect, .. } in grid::cards(view.mirror, screen, zoom.overview) {
            frame.hits.push(rect, Hit::Overview { source: view.ui.source(), window: handle });
        }
    }
    keep_pictures(frame, view);
}

/// `rect`'s cells above row `rows` blank in the default background: the
/// pictures under them show.
fn clear(frame: &mut Frame, colors: &Colors, rect: Rect, rows: i32) {
    let shown = Rect { height: (rows - rect.top).clamp(0, i32::from(rect.height)) as u16, ..rect };
    frame.fill(shown, &Cell { attrs: DEFAULT_BG, ..Cell::blank(colors.foreground, colors.background) });
}

/// Every pixel window's picture placed as the desktop places it (its
/// tile's size and mask), off the screen: the terminal keeps it, and its
/// commits keep coming as frame edits.
fn keep_pictures(frame: &mut Frame, view: &View) {
    let Some(scene) = view.mirror.scene() else { return };
    for window in &scene.windows {
        let Some(commit) = picture_commit(view, window) else { continue };
        // The desktop shows no picture of a window that is only its title
        // or hides its content.
        if window.flags & (window_flags::TITLE_ONLY | window_flags::CONTENT_HIDDEN) != 0 {
            continue;
        }
        let (rect, rounded) = match window.place.chrome {
            Some(chrome) => (chrome.tile, Some(chrome.corners)),
            None => (window.place.rect, None),
        };
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        let cells = Rect { left: -i32::from(rect.width) - 1, ..rect };
        frame.images.push(Placement { key: ImageKey::tile(view.ui.source(), window.handle, commit), cells, z: z::PICTURE, source: ImageSource::Tile { source: view.ui.source(), window: window.handle, commit }, rounded });
    }
}
