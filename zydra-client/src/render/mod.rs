// SPDX-License-Identifier: AGPL-3.0-only
//! The renderer: the mirror and the client's own state in, one [`Frame`]
//! out. Owner: outcome 6.
//!
//! What it draws, the web app's modules being the reference for behaviour:
//! - The desktop as the scene lays it out ([`tiling`]: each window's content
//!   at `Place.rect` with its frame from `Place.chrome`; [`cosmoja`]: the
//!   wallpaper, the windows by `z` with their title bars, the top bar, the
//!   dock and the snap preview), the overview when it is open
//!   ([`cards`], laid out by [`overview`]), and the `--plain` layout of
//!   plan decision 1 ([`plain`]).
//! - Panes ([`panes`]): rows of runs padded or clipped to their cells, wide
//!   graphemes over two cells, the selection, the cursor of the focused
//!   pane, local scrollback over the history the mirror holds.
//! - Panels ([`panels`]) over everything: their rows, their detail's fills
//!   and lines as cells, their graphics as the frame's marks, hit targets;
//!   under Cosmoja the Zydra menu as its drop-down ([`dropdown`]).
//! - Toasts for notifications that arrived while connected
//!   ([`notifications`]).
//! - The client's own state ([`Ui`]): hover, the drag preview, scrollback
//!   positions. Hover lights cells and sets the pointer shape at once; the
//!   moves also go to the guest, as over SSH.
//!
//! Every string reaches the frame as [`CellText`], whose constructor drops
//! control characters, so nothing the stream holds can make a presenter
//! write an escape sequence of the server's choosing.

mod cards;
mod cosmoja;
pub mod cell_rows;
mod dropdown;
pub mod navigate;
pub mod empty;
pub mod host_menu;
pub mod gaps;
mod notifications;
pub(crate) mod overview;
mod panels;
pub mod mixed;
mod panes;
pub mod past;
mod plain;
mod predict;
pub mod slide;
mod theme;
mod tiling;
mod ui;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use zydra_proto::cosmoja::{FrameHit, LayoutMode};
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{Content, PointerShape, Window};
use zydra_proto::{Rect, Row, Screen};

use crate::frame::{Cell, CellText, CursorPlace, DEFAULT_BG, Frame, Hit, ImageKey, ImageSource, Link, Placement, Rgb, z};
use crate::local::links::PaneLinks;
pub use theme::Colors;
pub use gaps::gap_under;
pub use ui::Ui;

/// What one frame of the desktop shows.
pub struct View<'a> {
    pub screen: Screen,
    pub mirror: &'a Mirror,
    /// `--plain`: the focused pane alone.
    pub plain: bool,
    /// The chrome is painted under the text (the Kitty tier's paint
    /// layers): box-drawing chrome is left out, text stays.
    pub painted: bool,
    pub ui: &'a Ui,
    /// The code of this client's own address (`crate::qr::Code::own`),
    /// which the Zydra menu's "Continue from your phone" shows.
    pub phone: Option<&'a std::sync::Arc<crate::qr::Code>>,
}

/// The colours of the client's own text: the terminal's grey on black.
const FOREGROUND: Rgb = Rgb { r: 0xd0, g: 0xd0, b: 0xd0 };
const BACKGROUND: Rgb = Rgb { r: 0, g: 0, b: 0 };

/// A screen of the client's own colours, for before the first scene.
pub fn blank(screen: Screen) -> Frame {
    Frame::new(screen, &Cell::blank(FOREGROUND, BACKGROUND))
}

/// The focused window and its pane, if it shows one.
pub fn focus(mirror: &Mirror) -> Option<(u32, Option<u32>)> {
    let scene = mirror.scene()?;
    let window = scene.windows.iter().find(|window| Some(window.handle) == scene.focus)?;
    let pane = match window.content {
        Content::Cells { pane } => Some(pane),
        _ => None,
    };
    Some((window.handle, pane))
}

/// The desktop as the mirror holds it; `None` before the first scene.
#[cfg(test)]
pub fn render(view: &View) -> Option<Frame> {
    render_with_menu(view, None)
}

/// The desktop, with the host menu the client runs (`menu`,
/// `zydra_proto::menus::Menus::drawn`) over the scene's panels as one of
/// them ([`host_menu`]); `None` before the first scene.
pub fn render_with_menu(view: &View, menu: Option<&mut zydra_proto::menus::Drawn<'_>>) -> Option<Frame> {
    let scene = view.mirror.scene()?;
    let colors = Colors::new(&scene.theme);
    let mut frame = Frame::new(view.screen, &Cell::blank(colors.foreground, colors.background));
    frame.drawn.scene = scene.revision;
    frame.pointer = scene.pointer;
    if view.plain {
        plain::draw(&mut frame, view, &colors);
        if let Some(menu) = menu {
            host_menu::draw(&mut frame, view, &colors, menu);
        }
        return Some(frame);
    }
    let overview = view.mirror.rich().and_then(|rich| rich.overview);
    let cosmoja = view.mirror.cosmoja().filter(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA);
    // The overview's zoom is the painter's pictures moving: a tier without
    // them goes between the desktop and the grid at once.
    let zoom = view.ui.slides().zoom().filter(|_| view.painted);
    match (zoom, overview, cosmoja) {
        (Some(zoom), _, _) => cards::zoom(&mut frame, view, &colors, zoom),
        (None, Some(overview), _) => cards::draw(&mut frame, view, &colors, overview),
        (None, None, Some(cosmoja)) => cosmoja::draw(&mut frame, view, &colors, cosmoja),
        (None, None, None) => {
            tiling::draw(&mut frame, view, &colors);
            past::draw(&mut frame, view, &colors);
        }
    }
    let pane_cursor = frame.cursor;
    panels::draw(&mut frame, view, &colors);
    if let Some(menu) = menu {
        host_menu::draw(&mut frame, view, &colors, menu);
    }
    // Kitty draws its cursor over every cell: a pane's cursor under a
    // panel or the menu would show through it. A panel's own caret stays.
    if let Some(cursor) = frame.cursor.filter(|cursor| Some(*cursor) == pane_cursor) {
        let (col, row) = (i32::from(cursor.col), i32::from(cursor.row));
        let covered = frame.panels.iter().any(|(_, rect)| {
            (rect.left..rect.left + i32::from(rect.width)).contains(&col) && (rect.top..rect.top + i32::from(rect.height)).contains(&row)
        });
        if covered {
            frame.cursor = None;
        }
    }
    notifications::draw(&mut frame, view, &colors);
    hover(&mut frame, view, &colors);
    Some(frame)
}

/// A window's content in `rect`: its pane, or a pixel window's picture
/// (placed under the cells at [`z::PICTURE`] with the mask `rounded`
/// names, its cells showing it with [`DEFAULT_BG`], so whatever is drawn
/// over them later hides it; `--plain` places none), its title on a quiet
/// fill until a commit shows.
#[allow(clippy::too_many_arguments)]
fn content(frame: &mut Frame, view: &View, colors: &Colors, window: &Window, rect: Rect, focused: bool, rounded: Option<u8>) {
    match window.content {
        Content::Cells { pane } => panes::draw(frame, view, colors, window.handle, pane, rect, focused),
        Content::Pixels | Content::Empty => {
            let fill = colors.surface();
            let commit = picture_commit(view, window);
            match commit {
                Some(commit) => {
                    frame.fill(rect, &Cell { attrs: DEFAULT_BG, ..Cell::blank(colors.muted(), fill) });
                    frame.images.push(Placement {
                        key: ImageKey::tile(view.ui.source(), window.handle, commit),
                        cells: rect,
                        z: z::PICTURE,
                        source: ImageSource::Tile { source: view.ui.source(), window: window.handle, commit },
                        rounded,
                    });
                }
                _ if !view.painted && rect.height > 0 => {
                    frame.fill(rect, &Cell::blank(colors.muted(), fill));
                    let label = if window.content == Content::Empty { format!("{} (starting)", window.title) } else { window.title.clone() };
                    let width = UnicodeWidthStr::width(label.as_str()).min(usize::from(rect.width)) as u16;
                    let left = rect.left + i32::from((rect.width - width) / 2);
                    text(frame, &label, left, rect.top + i32::from(rect.height / 2), rect.width, colors.muted(), fill, 0);
                }
                _ => frame.fill(rect, &Cell::blank(colors.muted(), fill)),
            }
            frame.hits.push(rect, Hit::Window { source: view.ui.source(), window: window.handle });
        }
    }
}

/// The commit a pixel window's picture shows, `None` while it has none or
/// under `--plain`.
fn picture_commit(view: &View, window: &Window) -> Option<u64> {
    if view.plain || window.content != Content::Pixels {
        return None;
    }
    view.mirror.tile(window.handle)?.last_commit()
}

/// A pane's pictures (`window_flags::OVERLAY`): drawn with their pane, not
/// as windows of their own.
pub fn is_overlay(window: &Window) -> bool {
    window.flags & zydra_proto::scene::window_flags::OVERLAY != 0
}

/// The window `handle` stands for: an overlay's pane, else itself.
pub fn owner_of(scene: &zydra_proto::scene::SceneSnapshot, handle: u32) -> u32 {
    scene.windows.iter().find(|window| window.handle == handle).filter(|window| is_overlay(window)).map_or(handle, |overlay| overlay.place.column)
}

/// The pictures over `owner`'s text, its content drawn `shift` cells from
/// where the scene puts it (it eases to its place, or is dragged).
fn overlays(frame: &mut Frame, view: &View, colors: &Colors, scene: &zydra_proto::scene::SceneSnapshot, owner: u32, shift: (i32, i32)) {
    // Only once its first picture is here: no title fill in its place.
    for overlay in scene.windows.iter().filter(|window| is_overlay(window) && window.place.column == owner && picture_commit(view, window).is_some()) {
        let rect = Rect { left: overlay.place.rect.left + shift.0, top: overlay.place.rect.top + shift.1, ..overlay.place.rect };
        content(frame, view, colors, overlay, rect, false, None);
    }
}

/// The local hover: the clickable area under the pointer lights up at
/// once, and the pointer takes the shape that says what a press does
/// there. The hover also goes to the desktop ([`Ui`]), which moves a
/// list's selection to it as over SSH; once it has, the desktop's
/// selection is the one highlight.
fn hover(frame: &mut Frame, view: &View, colors: &Colors) {
    let Some((col, row)) = view.ui.pointer() else { return };
    if view.ui.dragging() {
        frame.pointer = PointerShape::GRABBING;
        return;
    }
    // A Tiling gap: dragging it resizes both columns.
    if view.ui.gap_drag().is_some() || (frame.hits.at(col, row).is_none() && gap_under(view.mirror, (col, row)).is_some()) {
        frame.pointer = PointerShape::RESIZE_COLUMN;
        return;
    }
    let Some((rect, hit)) = frame.hits.area(col, row) else { return };
    // The desktop's selection already on the item, or moved since the
    // pointer came there (the desktop follows the hover, by its own rows).
    let selected = |panel: u32, action: u32| {
        view.mirror.scene().and_then(|scene| scene.panels.iter().find(|shown| shown.id == panel)).is_some_and(|shown| shown.selected == Some(action) || view.ui.hover_answered(panel, shown.selected))
    };
    let (lit, shape) = match hit {
        Hit::Panel { panel, action: Some(action) } if selected(panel, action) => (false, PointerShape::HAND),
        // Painted, the card under the pointer is lifted by the painter's
        // veil, as over SSH; lit cells would hide its picture.
        Hit::Overview { .. } if view.painted => (false, PointerShape::HAND),
        Hit::Panel { action: Some(_), .. } | Hit::Dock { .. } | Hit::Overview { .. } | Hit::Toast { .. } | Hit::Live { .. } | Hit::BackToLive => (true, PointerShape::HAND),
        Hit::TopBar { action } if action != 0 => (true, PointerShape::HAND),
        Hit::Chrome { part: FrameHit::Close | FrameHit::Minimise | FrameHit::Maximise | FrameHit::Ask, .. } => (true, PointerShape::HAND),
        Hit::Chrome { part: FrameHit::Title, .. } => (false, PointerShape::GRAB),
        Hit::Chrome { part: FrameHit::Resize(edges), .. } => {
            let across = edges & (zydra_proto::cosmoja::edges::LEFT | zydra_proto::cosmoja::edges::RIGHT) != 0;
            (false, if across { PointerShape::RESIZE_COLUMN } else { PointerShape::RESIZE_ROW })
        }
        _ => return,
    };
    frame.pointer = shape;
    if !lit {
        return;
    }
    let close = matches!(hit, Hit::Chrome { part: FrameHit::Close, .. });
    let bg = if close { theme::mix(colors.resolve(zydra_proto::Color::Indexed(1), colors.foreground), colors.background, 3, 4) } else { colors.raised() };
    let fg = colors.on(bg);
    for row in rect.top..rect.top + i32::from(rect.height) {
        for col in rect.left..rect.left + i32::from(rect.width) {
            if let Some(cell) = frame.cell_mut(col, row) {
                cell.bg = bg;
                cell.fg = fg;
            }
        }
    }
}

/// Places the terminal's cursor at `col`, `row` if that is on screen.
fn place_cursor(frame: &Frame, col: i32, row: i32) -> Option<CursorPlace> {
    frame.cell(col, row)?;
    Some(CursorPlace { col: col as u16, row: row as u16, ..CursorPlace::default() })
}

/// A row of styled runs from `left`, `top`, at most `width` cells; a run's
/// default background is `background`. Runs are padded or clipped to their
/// `cols`, so a width table that disagrees with the server's moves nothing
/// after the run. A run's link reaches its cells only past the scheme gate
/// (`links`: the pane's table, empty for panels).
#[allow(clippy::too_many_arguments)]
fn draw_row(frame: &mut Frame, row: &Row, colors: &Colors, links: &mut PaneLinks, left: i32, top: i32, width: u16, background: Rgb) {
    let mut col: u16 = 0;
    for run in &row.runs {
        if col >= width {
            break;
        }
        let fg = colors.resolve(run.style.fg, colors.foreground);
        let bg = colors.resolve(run.style.bg, background);
        let end = col.saturating_add(run.cols).min(width);
        let link = links.get(run.link);
        let mut at = col;
        for grapheme in run.text.graphemes(true) {
            let cells = match UnicodeWidthStr::width(grapheme) {
                0 => continue,
                1 => 1,
                _ => 2,
            };
            if at + cells > end {
                break;
            }
            put(frame, left + i32::from(at), top, CellText::new(grapheme), fg, bg, run.style.attrs, link.clone());
            if cells == 2 {
                put(frame, left + i32::from(at) + 1, top, CellText::default(), fg, bg, run.style.attrs, link.clone());
            }
            at += cells;
        }
        for blank in at..end {
            put(frame, left + i32::from(blank), top, CellText::default(), fg, bg, run.style.attrs, None);
        }
        col = end;
    }
}

#[allow(clippy::too_many_arguments)]
fn put(frame: &mut Frame, col: i32, row: i32, text: CellText, fg: Rgb, bg: Rgb, attrs: u16, link: Option<Link>) {
    if let Some(cell) = frame.cell_mut(col, row) {
        *cell = Cell { text, fg, bg, attrs, link };
    }
}

/// Text from `left` on one row, at most `width` cells; returns the cells
/// drawn. A wide grapheme that would not fit whole is left out.
#[allow(clippy::too_many_arguments)]
fn text(frame: &mut Frame, text: &str, left: i32, top: i32, width: u16, fg: Rgb, bg: Rgb, attrs: u16) -> u16 {
    let mut at: u16 = 0;
    for grapheme in text.graphemes(true) {
        let cells = match UnicodeWidthStr::width(grapheme) {
            0 => continue,
            1 => 1,
            _ => 2,
        };
        if at + cells > width {
            break;
        }
        put(frame, left + i32::from(at), top, CellText::new(grapheme), fg, bg, attrs, None);
        if cells == 2 {
            put(frame, left + i32::from(at) + 1, top, CellText::default(), fg, bg, attrs, None);
        }
        at += cells;
    }
    at
}

/// The cells `text` takes.
fn width(text: &str) -> u16 {
    UnicodeWidthStr::width(text).min(usize::from(u16::MAX)) as u16
}

/// `text` cut to at most `cells` cells, with an ellipsis when cut.
fn fit(text: &str, cells: u16) -> String {
    if width(text) <= cells {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let wide = width(grapheme);
        if used + wide + 1 > cells {
            break;
        }
        out.push_str(grapheme);
        used += wide;
    }
    if cells > 0 {
        out.push('…');
    }
    out
}

/// A box of light lines around `rect` (inside it), rounded where
/// `rounded` says, in `fg` over the cells' own background.
fn outline(frame: &mut Frame, rect: Rect, fg: Rgb, rounded: [bool; 4]) {
    if rect.width < 2 || rect.height < 2 {
        return;
    }
    let (left, top) = (rect.left, rect.top);
    let (right, bottom) = (left + i32::from(rect.width) - 1, top + i32::from(rect.height) - 1);
    let mut line = |col: i32, row: i32, glyph: &str| {
        if let Some(cell) = frame.cell_mut(col, row) {
            cell.text = CellText::new(glyph);
            cell.fg = fg;
            cell.attrs = 0;
            cell.link = None;
        }
    };
    for col in left + 1..right {
        line(col, top, "─");
        line(col, bottom, "─");
    }
    for row in top + 1..bottom {
        line(left, row, "│");
        line(right, row, "│");
    }
    let corner = |round: bool, rounded: &'static str, square: &'static str| if round { rounded } else { square };
    line(left, top, corner(rounded[0], "╭", "┌"));
    line(right, top, corner(rounded[1], "╮", "┐"));
    line(right, bottom, corner(rounded[2], "╯", "┘"));
    line(left, bottom, corner(rounded[3], "╰", "└"));
}

/// A Boxy tile's frame in cells: a square line on the edges `edges`
/// names (the wire's `DRAW_*` bits shifted down: left 1, top 2, right 4,
/// bottom 8), corners only where two drawn edges meet.
fn boxy_outline(frame: &mut Frame, rect: Rect, fg: Rgb, edges: u8) {
    if rect.width < 2 || rect.height < 2 {
        return;
    }
    let (left_on, top_on, right_on, bottom_on) = (edges & 1 != 0, edges & 2 != 0, edges & 4 != 0, edges & 8 != 0);
    let (left, top) = (rect.left, rect.top);
    let (right, bottom) = (left + i32::from(rect.width) - 1, top + i32::from(rect.height) - 1);
    let mut line = |col: i32, row: i32, glyph: &str| {
        if let Some(cell) = frame.cell_mut(col, row) {
            cell.text = CellText::new(glyph);
            cell.fg = fg;
            cell.attrs = 0;
            cell.link = None;
        }
    };
    for col in left..=right {
        if top_on {
            line(col, top, "─");
        }
        if bottom_on {
            line(col, bottom, "─");
        }
    }
    for row in top..=bottom {
        if left_on {
            line(left, row, "│");
        }
        if right_on {
            line(right, row, "│");
        }
    }
    for (col, row, on, glyph) in [(left, top, left_on && top_on, "┌"), (right, top, right_on && top_on, "┐"), (right, bottom, right_on && bottom_on, "┘"), (left, bottom, left_on && bottom_on, "└")] {
        if on {
            line(col, row, glyph);
        }
    }
}

#[cfg(test)]
mod tests;
