// SPDX-License-Identifier: AGPL-3.0-only
//! The Cosmoja desktop as cells: the wallpaper's colour over the work
//! area, the windows back to front by `z` with their title bars (close,
//! minimise and maximise at the columns `cosmoja::metrics` names), the top
//! bar, the dock and the snap preview. A window being dragged shows where
//! the shared rules (`zydra_proto::cosmoja::drag`) put it, before the
//! guest answers; its snap preview too.
//!
//! Hit tests follow `cosmoja::hit_frame`: the title bar, its buttons, the
//! content, and the resize band one cell outside a frame that is not
//! maximised.

use zydra_proto::Rect;
use zydra_proto::cosmoja::{
    Cosmoja, CosmojaWindow, DockItem, DockKind, FrameHit, TOP_BAR_MENU, WindowState, content_rect, dock_item_rects, dock_shelf_rect, edges, frame_rect, metrics, window_frame,
};
use zydra_proto::scene::{SceneSnapshot, Tone, corner_bits};

use super::{Colors, View, content, fit, outline, text, width};
use crate::frame::{Cell, Frame, Hit, Rgb, SourceId};

/// The Zydra menu's label at the top bar's left, `TOP_BAR_MENU_COLS` wide:
/// the Zydra mark in the interface accent, then the label, as the guest's
/// top bar draws it (`desktop-paint` `cosmoja::bar`).
const MENU: &str = " \u{25C6} Zydra";

/// A Cosmoja window's picture is rounded at every corner: the guest's
/// floating layout rounds them all (`CornerMask::ALL`), and sends its
/// windows with no `Place.chrome` to say so.
const ROUNDED: u8 = corner_bits::TOP_LEFT | corner_bits::TOP_RIGHT | corner_bits::BOTTOM_RIGHT | corner_bits::BOTTOM_LEFT;

pub fn draw(frame: &mut Frame, view: &View, colors: &Colors, cosmoja: &Cosmoja) {
    let Some(scene) = view.mirror.scene() else { return };
    let work = cosmoja.layout.work_area;
    frame.fill(work, &Cell::blank(colors.foreground, colors.wallpaper()));
    let mut windows: Vec<&CosmojaWindow> = cosmoja.windows.iter().filter(|window| window.state != WindowState::MINIMISED).collect();
    windows.sort_by_key(|window| window.z);
    let dragged = view.ui.drag_preview();
    for placed in windows {
        let (rect, state) = match dragged {
            Some(preview) if preview.window == placed.handle => (window_frame(preview.geometry, WindowState::NORMAL, work), WindowState::NORMAL),
            _ => (placed.frame, placed.state),
        };
        draw_window(frame, view, colors, scene, placed, rect, state);
    }
    // A window the Cosmoja layout does not hold (the recorded picture of the
    // past a viewer granted `PAST_PICTURE` gets) lies over the windows at
    // its place, unframed. A pane's pictures are drawn with their window.
    for window in scene.windows.iter().filter(|window| !super::is_overlay(window) && !cosmoja.windows.iter().any(|placed| placed.handle == window.handle)) {
        super::content(frame, view, colors, window, window.place.rect, false, None);
    }
    let snap = match dragged {
        Some(preview) => preview.snap,
        None => cosmoja.snap.map(|snap| snap.frame),
    };
    if let Some(snap) = snap
        && !view.painted
    {
        outline(frame, snap, colors.accent(0), [true; 4]);
    }
    top_bar(frame, colors, scene, cosmoja);
    dock(frame, colors, cosmoja);
}

/// The snap zone a drop would land in, as the drag preview shows it.
pub fn snap_frame(zone: zydra_proto::cosmoja::SnapZone, geometry: zydra_proto::cosmoja::Geometry, work: Rect) -> Rect {
    if zone == zydra_proto::cosmoja::SnapZone::MAXIMISE { work } else { frame_rect(geometry, work) }
}

fn draw_window(frame: &mut Frame, view: &View, colors: &Colors, scene: &SceneSnapshot, placed: &CosmojaWindow, rect: Rect, state: WindowState) {
    let handle = placed.handle;
    let Some(window) = scene.windows.iter().find(|window| window.handle == handle) else { return };
    let focused = scene.focus == Some(handle);
    if state != WindowState::MAXIMISED {
        band(frame, view.ui.source(), handle, rect);
    }
    let bar = Rect { height: metrics::TITLE_BAR_ROWS.min(rect.height), ..rect };
    let accent = colors.accent(window.place.chrome.map_or(0, |chrome| chrome.accent));
    let bg = if focused { super::theme::mix(accent, colors.background, 1, 3) } else { colors.surface() };
    let fg = if focused { colors.on(bg) } else { colors.muted() };
    frame.fill(bar, &Cell::blank(fg, bg));
    frame.hits.push(bar, Hit::Chrome { source: view.ui.source(), window: handle, part: FrameHit::Title });
    let buttons = [(FrameHit::Close, "×", 1u8), (FrameHit::Minimise, "−", 3), (FrameHit::Maximise, if state == WindowState::MAXIMISED { "❐" } else { "□" }, 2)];
    let first = metrics::FIRST_BUTTON_COL + metrics::BUTTON_STRIDE * buttons.len() as u16;
    // The Ask button two cells in from the right, where the title bar has
    // room for it clear of the others (`cosmoja::hit_frame_with`).
    let ask = zydra_proto::cosmoja::ask_col(rect);
    let ask = (view.ui.ask_button() && ask > rect.left + i32::from(first)).then_some(ask);
    let room = rect.width.saturating_sub(first + 1).saturating_sub(if ask.is_some() { metrics::ASK_FROM_RIGHT + 1 } else { 0 });
    let title = fit(&window.title, room);
    let cells = width(&title);
    let left = rect.left + i32::from(first) + i32::from((room - cells) / 2);
    text(frame, &title, left, rect.top, cells, fg, bg, if focused { zydra_proto::attrs::BOLD } else { 0 });
    for (index, (part, glyph, color)) in buttons.into_iter().enumerate() {
        let col = rect.left + i32::from(metrics::FIRST_BUTTON_COL + metrics::BUTTON_STRIDE * index as u16);
        if col >= rect.left + i32::from(rect.width) {
            break;
        }
        let button = if focused { colors.resolve(zydra_proto::Color::Indexed(color), fg) } else { fg };
        text(frame, glyph, col, rect.top, 1, button, bg, 0);
        frame.hits.push(Rect { left: col, top: rect.top, width: 1, height: 1 }, Hit::Chrome { source: view.ui.source(), window: handle, part });
    }
    if let Some(col) = ask {
        let spark = if focused { colors.resolve(zydra_proto::Color::Indexed(5), fg) } else { fg };
        text(frame, zydra_desktop_paint::status::ASK_MARK, col, rect.top, 1, spark, bg, 0);
        frame.hits.push(Rect { left: col, top: rect.top, width: 1, height: 1 }, Hit::Chrome { source: view.ui.source(), window: handle, part: FrameHit::Ask });
    }
    let body = content_rect(rect);
    if body.height > 0 {
        // The body between the frame and the content's inset (a terminal's
        // clear column each side) in the window's ground.
        frame.fill(body, &Cell::blank(colors.foreground, colors.background));
        let inside = inset(placed.frame, window.place.rect, rect);
        content(frame, view, colors, window, inside, focused, Some(ROUNDED));
        // Its pictures over its text, moved with a dragged frame; not while
        // the frame shows at another size.
        if (inside.width, inside.height) == (window.place.rect.width, window.place.rect.height) {
            super::overlays(frame, view, colors, scene, handle, (inside.left - window.place.rect.left, inside.top - window.place.rect.top));
        }
    }
}

/// Where a window's content goes when its frame shows at `shown`: the
/// guest's `Place.rect` (the app's insets in its frame: the title bar, a
/// clear column each side for a terminal) at the same insets from `shown`,
/// so a dragged window keeps them; the body under the title bar when the
/// guest's place does not lie in its frame.
pub fn inset(frame: Rect, place: Rect, shown: Rect) -> Rect {
    let body = content_rect(shown);
    let (left, top) = (place.left - frame.left, place.top - frame.top);
    let right = (frame.left + i32::from(frame.width)) - (place.left + i32::from(place.width));
    let bottom = (frame.top + i32::from(frame.height)) - (place.top + i32::from(place.height));
    let width = i32::from(shown.width) - left - right;
    let height = i32::from(shown.height) - top - bottom;
    if left < 0 || right < 0 || top < i32::from(metrics::TITLE_BAR_ROWS) || bottom < 0 || width <= 0 || height <= 0 || place.width == 0 || place.height == 0 {
        return body;
    }
    Rect { left: shown.left + left, top: shown.top + top, width: width as u16, height: height as u16 }
}

/// The resize band: the cells just outside the frame, each edge and
/// corner its own area, as `hit_frame` reads them.
fn band(frame: &mut Frame, source: SourceId, window: u32, rect: Rect) {
    let (left, top) = (rect.left - 1, rect.top - 1);
    let (right, bottom) = (rect.left + i32::from(rect.width), rect.top + i32::from(rect.height));
    let mut push = |left: i32, top: i32, width: u16, height: u16, bits: u8| {
        frame.hits.push(Rect { left, top, width, height }, Hit::Chrome { source, window, part: FrameHit::Resize(bits) });
    };
    push(rect.left, top, rect.width, 1, edges::TOP);
    push(rect.left, bottom, rect.width, 1, edges::BOTTOM);
    push(left, rect.top, 1, rect.height, edges::LEFT);
    push(right, rect.top, 1, rect.height, edges::RIGHT);
    push(left, top, 1, 1, edges::LEFT | edges::TOP);
    push(right, top, 1, 1, edges::RIGHT | edges::TOP);
    push(left, bottom, 1, 1, edges::LEFT | edges::BOTTOM);
    push(right, bottom, 1, 1, edges::RIGHT | edges::BOTTOM);
}

fn tone(colors: &Colors, tone: Tone, plain: Rgb) -> Rgb {
    match tone {
        Tone::ACCENT => colors.tone(Tone::ACCENT),
        Tone::DANGER => colors.resolve(zydra_proto::Color::Indexed(1), plain),
        _ => plain,
    }
}

/// The top bar: the Zydra menu, the focused app's name, the status items
/// on the right.
fn top_bar(frame: &mut Frame, colors: &Colors, _scene: &SceneSnapshot, cosmoja: &Cosmoja) {
    let rows = metrics::TOP_BAR_ROWS.min(frame.screen.rows);
    if rows == 0 {
        return;
    }
    let cols = frame.screen.cols;
    let bar = Rect { left: 0, top: 0, width: cols, height: rows };
    let bg = colors.surface();
    frame.fill(bar, &Cell::blank(colors.foreground, bg));
    frame.hits.push(bar, Hit::TopBar { action: 0 });
    let menu = Rect { left: 0, top: 0, width: metrics::TOP_BAR_MENU_COLS.min(cols), height: 1 };
    text(frame, MENU, 0, 0, menu.width, colors.foreground, bg, zydra_proto::attrs::BOLD);
    // The mark, unbolded, in the accent.
    text(frame, "\u{25C6}", 1, 0, 1, colors.tone(Tone::ACCENT), bg, 0);
    frame.hits.push(menu, Hit::TopBar { action: TOP_BAR_MENU });
    let mut right = i32::from(cols) - 1;
    let mut items = Vec::new();
    for item in cosmoja.top_bar.items.iter().rev() {
        let label = fit(&item.text, 24);
        let cells = width(&label);
        if cells == 0 {
            continue;
        }
        let left = right - i32::from(cells);
        if left <= i32::from(menu.width) + 2 {
            break;
        }
        items.push((left, label, cells, item.tone, item.action));
        right = left - 2;
    }
    // The app's name a gap of two after the menu, as the guest's bar sets it.
    let app_room = u16::try_from(right - i32::from(menu.width) - 2).unwrap_or(0);
    let app = fit(&cosmoja.top_bar.app, app_room);
    let used = text(frame, &app, i32::from(menu.width) + 2, 0, app_room, colors.foreground, bg, zydra_proto::attrs::BOLD);
    // The app's name: the Workspaces page, or the overview where the host
    // offers no mouse-first panels, as over SSH (the guest's
    // `top_bar_action::APP`).
    if used > 0 {
        frame.hits.push(Rect { left: i32::from(menu.width) + 2, top: 0, width: used, height: 1 }, Hit::TopBar { action: crate::host_menus::TOP_BAR_APP });
    }
    for (left, label, cells, item_tone, action) in items {
        text(frame, &label, left, 0, cells, tone(colors, item_tone, colors.muted()), bg, 0);
        frame.hits.push(Rect { left, top: 0, width: cells, height: 1 }, Hit::TopBar { action });
    }
}

/// What a dock item shows in its top row: its kind's mark, else the
/// first two letters of its title.
fn mark(item: &DockItem) -> String {
    match item.kind {
        DockKind::LAUNCHER => "⊞".into(),
        DockKind::MAILBOX => "✉".into(),
        DockKind::WELCOME => "\u{2302}".into(),
        _ => {
            let mut letters = item.title.chars().filter(|char| char.is_alphanumeric());
            let first = letters.next().map(|char| char.to_uppercase().collect::<String>()).unwrap_or_default();
            let second = letters.next().map(|char| char.to_lowercase().collect::<String>()).unwrap_or_default();
            first + &second
        }
    }
}

/// The dock: its shelf, each item's mark and, under it, whether it runs.
fn dock(frame: &mut Frame, colors: &Colors, cosmoja: &Cosmoja) {
    let screen = frame.screen;
    let count = cosmoja.dock.items.len();
    if screen.rows < metrics::DOCK_ROWS + metrics::TOP_BAR_ROWS {
        return;
    }
    let shelf = dock_shelf_rect(screen.cols, screen.rows, count);
    frame.fill(Rect { left: 0, top: shelf.top, width: screen.cols, height: shelf.height }, &Cell::blank(colors.foreground, colors.background));
    let surface = colors.surface();
    frame.fill(shelf, &Cell::blank(colors.foreground, surface));
    for (item, rect) in cosmoja.dock.items.iter().zip(dock_item_rects(screen.cols, screen.rows, count)) {
        let bg = if item.focused { colors.accent(0) } else { surface };
        let fg = if item.minimised { colors.muted() } else { colors.on(bg) };
        frame.fill(rect, &Cell::blank(fg, bg));
        let label = fit(&mark(item), rect.width);
        let cells = width(&label);
        text(frame, &label, rect.left + i32::from((rect.width - cells) / 2), rect.top, cells, fg, bg, zydra_proto::attrs::BOLD);
        if rect.height > 1 && item.running {
            let dot = if item.minimised { "◦" } else { "•" };
            text(frame, dot, rect.left + i32::from(rect.width / 2), rect.top + 1, 1, fg, bg, 0);
        }
        frame.hits.push(rect, Hit::Dock { item: item.id });
    }
}
