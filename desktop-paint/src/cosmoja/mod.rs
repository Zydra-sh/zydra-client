// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja, the floating layout, as the SSH compositor draws it: each
//! window's image (its shadow, rounded body, title bar and 1 px stroke),
//! the top bar, the dock, the wallpaper, the snap zone preview and the text
//! tier's box-character chrome. Every painter takes plain values (pixel
//! rectangles, titles, items), so the layout model can feed it from
//! anywhere and tests can draw it without a desktop.
//!
//! How the images stack in Kitty:
//!
//! - The wallpaper and every window's image lie under the cells that set a
//!   background ([`UNDER_CELLS_Z`]): a cell with the terminal's default
//!   background shows them, an app's cell with a set background covers
//!   them. So a terminal window's own colours always show, and the text
//!   plane alone decides which terminal window is in front. Each stacking
//!   position has its own z ([`window_z`]), so a higher window's shadow
//!   falls on the lower windows' default-background cells.
//! - A graphical window's picture stays at [`PICTURE_Z`] like today, placed
//!   only where no higher window covers it ([`visible_parts`]).
//! - Under Frosted glass each window's title bar is also a strip of its
//!   own ([`title_strip_z`]) drawn from the blurred wallpaper under it.
//!   It depends on where the window is, so it is drawn again only when a
//!   drag ends; while dragging, the window image's own tinted title shows.
//! - The top bar's glass and the dock lie below the text ([`GLASS_Z`]),
//!   drawn from the wallpaper under them, so they are opaque.
//! - The snap zone preview floats above the text ([`SNAP_Z`]), with the
//!   dragged window's frame cut out of it, so that window shows over it
//!   whole, as on the web.
//!
//! The glass look ([`Glass`]) decides how the top bar, the dock and the
//! title bars show the wallpaper: Clear (see-through, no blur), Frosted
//! (blurred) or Solid.
//!
//! None of a window's image depends on where the window is, so a move
//! re-places one image and sends no pixels.
pub mod bar;
pub mod chrome;
pub mod dock;
pub mod glass;
pub mod preview;
pub mod text;
pub mod wallpaper;

pub use glass::Glass;

use crate::{
    canvas::{Canvas, PixelRect},
    cells::over,
    chrome::{SourceRect, rounded_coverage, rounded_full_span},
    layout::CornerMask,
    palette::ThemeColors,
    status::{dark, light_border},
};

/// Kitty draws an image whose z is below this under every cell that sets
/// a background colour, and over cells with the default background.
pub const UNDER_CELLS_Z: i32 = -1_073_741_824;
/// Stacking positions with a z of their own; windows past the last share
/// the top one.
pub const MAX_STACK: usize = 4096;
/// The wallpaper: the lowest image.
pub const WALLPAPER_Z: i32 = UNDER_CELLS_Z - 2 - 2 * MAX_STACK as i32;
/// Window content pictures: above the cells' backgrounds, below the text.
pub const PICTURE_Z: i32 = -3;
/// The top bar's glass and the dock.
pub const GLASS_Z: i32 = -2;
/// The snap zone preview, above the windows and their text.
pub const SNAP_Z: i32 = 2;

/// The z of the image of the window at stacking position `index` (0 at the
/// bottom). Each position has two: the window's image, then its frosted
/// title strip.
pub fn window_z(index: usize) -> i32 {
    WALLPAPER_Z + 1 + 2 * index.min(MAX_STACK - 1) as i32
}

/// The z of the frosted title strip of the window at stacking position
/// `index`: over its own image, under the next window's.
pub fn title_strip_z(index: usize) -> i32 {
    window_z(index) + 1
}

/// Where Cosmoja's fixed parts lie on a screen of `screen` pixels with
/// `cell` sized cells: the top bar is the first cell row, the dock the last
/// two, the work area the rows between. Pixels below the last whole row
/// show the wallpaper.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Metrics {
    pub screen: (u32, u32),
    pub cell: (u32, u32),
}

// The chrome sizes in cells. They mirror `zydra_proto::cosmoja::metrics`
// (the guest's hit tests and the web app read those); the compositor's
// tests check the two agree, so what is drawn is what a click hits.
/// Cell rows the dock takes.
pub const DOCK_ROWS: u32 = 2;
/// The title bar's buttons' columns in a frame: close, minimise, maximise.
pub const BUTTON_COLUMNS: [u32; 3] = [1, 3, 5];
/// The Ask button's cell, this many columns in from a frame's right edge.
pub const ASK_FROM_RIGHT: u32 = 2;
/// A dock item's columns, and the columns between items.
pub const DOCK_ITEM_COLS: u32 = 4;
pub const DOCK_ITEM_GAP: u32 = 2;

/// The cells of `count` dock items on a `cols` x `rows` screen, centred
/// along its last [`DOCK_ROWS`] rows: `(left column, top row)` of each
/// [`DOCK_ITEM_COLS`] x [`DOCK_ROWS`] item, as
/// `zydra_proto::cosmoja::dock_item_rects` places them.
pub fn dock_item_cells(cols: u32, rows: u32, count: usize) -> Vec<(u32, u32)> {
    let count = count as u32;
    let stride = DOCK_ITEM_COLS + DOCK_ITEM_GAP;
    let width = (count * stride).saturating_sub(DOCK_ITEM_GAP);
    let left = cols.saturating_sub(width) / 2;
    let top = rows.saturating_sub(DOCK_ROWS);
    (0..count).map(|index| (left + index * stride, top)).collect()
}

impl Metrics {
    pub fn new(screen: (u32, u32), cell: (u32, u32)) -> Self {
        Self { screen, cell: (cell.0.max(1), cell.1.max(1)) }
    }

    pub fn cols(&self) -> u32 {
        self.screen.0 / self.cell.0
    }

    pub fn rows(&self) -> u32 {
        self.screen.1 / self.cell.1
    }

    pub fn top_bar(&self) -> PixelRect {
        PixelRect::new(0, 0, self.screen.0, self.cell.1.min(self.screen.1))
    }

    /// The band the dock is centred in: its two rows, the screen's width.
    pub fn dock_band(&self) -> PixelRect {
        let rows = self.rows();
        let top = rows.saturating_sub(DOCK_ROWS) * self.cell.1;
        PixelRect::new(0, top, self.screen.0, (rows.min(DOCK_ROWS)) * self.cell.1)
    }

    /// The rows between the top bar and the dock, the screen's width.
    pub fn work_area(&self) -> PixelRect {
        let rows = self.rows();
        let height = rows.saturating_sub(1 + DOCK_ROWS) * self.cell.1;
        PixelRect::new(0, self.cell.1, self.screen.0, height)
    }

    /// A window's title bar: one cell row.
    pub fn title_height(&self) -> u32 {
        self.cell.1
    }

    /// A rectangle of cells in pixels.
    pub fn cells(&self, left: i32, top: i32, cols: u32, rows: u32) -> PixelRect {
        PixelRect::new(left.max(0) as u32 * self.cell.0, top.max(0) as u32 * self.cell.1, cols * self.cell.0, rows * self.cell.1)
    }
}

/// The three buttons at a title bar's left end, as macOS has them.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TitleButton {
    Close,
    Minimise,
    Maximise,
    /// The Ask button at the title bar's right (`WindowChrome::ask`); not
    /// in [`Self::ALL`].
    Ask,
}

impl TitleButton {
    pub const ALL: [Self; 3] = [Self::Close, Self::Minimise, Self::Maximise];
}

/// A window's state in the layout model.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum WindowState {
    #[default]
    Normal,
    Maximised,
    Minimised,
}

/// The colours Cosmoja takes from the theme.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Look {
    pub dark: bool,
    /// The terminal's default background: a window's body.
    pub canvas: [u8; 3],
    pub text: [u8; 3],
    pub muted: [u8; 3],
    pub title_focused: [u8; 3],
    pub title_unfocused: [u8; 3],
    pub border_focused: [u8; 4],
    pub border: [u8; 4],
    pub hairline: [u8; 4],
    pub close: [u8; 3],
    pub minimise: [u8; 3],
    pub maximise: [u8; 3],
    /// An unfocused window's buttons.
    pub button_idle: [u8; 3],
    pub accent: [u8; 3],
    /// The shadow's darkest alpha, focused and unfocused.
    pub shadow: (u8, u8),
    /// How the top bar, the dock and the title bars show the wallpaper.
    pub glass: Glass,
}

/// The close button's red where the theme's own is grey (a terminal that
/// reported no colours), as macOS draws it.
const CLOSE_RED: [u8; 3] = [255, 95, 87];
const MINIMISE_AMBER: [u8; 3] = [254, 188, 46];
/// The theme binds no success colour, so the maximise button keeps
/// macOS's green.
const MAXIMISE_GREEN: [u8; 3] = [40, 200, 64];
/// Where the theme's accent is grey, the snap preview's blue.
const SNAP_BLUE: [u8; 3] = [56, 145, 255];

/// Whether a colour is near grey: a theme role a terminal left unreported
/// falls back to white or grey.
fn greyish([r, g, b]: [u8; 3]) -> bool {
    r.max(g).max(b) - r.min(g).min(b) < 40
}

impl Look {
    pub fn new(theme: &impl ThemeColors) -> Self {
        let canvas = theme.canvas();
        let fg = theme.foreground();
        let dark = dark(canvas);
        let tint = |alpha: u8| over([fg[0], fg[1], fg[2], alpha], canvas);
        let border = |alpha: u8| {
            let [r, g, b] = tint(alpha);
            [r, g, b, 255]
        };
        let pick = |colour: [u8; 3], fallback: [u8; 3]| if greyish(colour) { fallback } else { colour };
        // On a light ground the lights are lifted toward the paper, as the
        // web draws them (72 % of the colour).
        let paper = crate::status::panel_base(canvas);
        let light = |colour: [u8; 3]| if dark { colour } else { over([colour[0], colour[1], colour[2], 184], paper) };
        Self {
            dark,
            canvas,
            text: fg,
            muted: tint(150),
            title_focused: if dark { tint(30) } else { tint(18) },
            title_unfocused: if dark { tint(16) } else { tint(9) },
            border_focused: if dark { border(90) } else { border(70) },
            border: if dark { border(48) } else { border(40) },
            hairline: light_border(canvas),
            close: light(pick(theme.danger(), CLOSE_RED)),
            minimise: light(pick(theme.warning(), MINIMISE_AMBER)),
            maximise: light(MAXIMISE_GREEN),
            button_idle: if dark { tint(60) } else { tint(45) },
            accent: pick(theme.ui_accent(), SNAP_BLUE),
            shadow: if dark { (150, 90) } else { (70, 40) },
            glass: Glass::default(),
        }
    }

    /// This look with the glass `glass`.
    pub fn with_glass(self, glass: Glass) -> Self {
        Self { glass, ..self }
    }

    /// The paper the top bar's and the title bars' glass tints with
    /// ([`ChromePalette`]).
    pub fn paper(&self) -> [u8; 3] {
        ChromePalette::new(self.dark).top_bar_paper
    }

    /// The paper `part`'s glass tints with: the dock has its own.
    pub fn paper_for(&self, part: glass::Part) -> [u8; 3] {
        let palette = ChromePalette::new(self.dark);
        if part == glass::Part::Dock { palette.dock_paper } else { palette.top_bar_paper }
    }

    /// The paper's alpha for `part` in this look's glass: light papers sit
    /// a little thicker ([`ChromePalette`]). The light dock keeps 78 %
    /// (Clear) and 70 % (Frosted) while the dark one is thinner, 66 % and
    /// 56 %.
    pub fn tint(&self, part: glass::Part) -> u8 {
        let extra = match (self.dark, self.glass, part) {
            (false, Glass::Clear, glass::Part::TopBar) => 15,
            (false, Glass::Clear, glass::Part::Dock) => 31,
            (false, Glass::Frosted, glass::Part::TopBar) => 10,
            (false, Glass::Frosted, glass::Part::Dock) => 36,
            _ => 0,
        };
        self.glass.tint(part).saturating_add(extra)
    }

    /// The ink text moves toward to read: white on dark, black on light.
    pub fn ink(&self) -> [u8; 3] {
        if self.dark { [255; 3] } else { [0; 3] }
    }
}

/// The top bar's and the dock's colours, one neutral set per theme
/// brightness, shared with the web: the wallpaper and the theme's accent
/// carry the colour, the papers have no hue of their own. The web's CSS
/// uses the same values. The dark dock's paper is a lighter #4a413a (the
/// web's `--cj-dock`), since #1b1512 made the dock read too dark; its rim,
/// edge and shadow match that paper.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChromePalette {
    pub top_bar_paper: [u8; 3],
    /// The dock's paper, which the timeline's sheet over it shares.
    pub dock_paper: [u8; 3],
    pub text: [u8; 3],
    pub muted: [u8; 3],
    /// The top bar's bottom hairline.
    pub hairline: [u8; 4],
    /// The 1 px rim just inside see-through glass.
    pub rim: [u8; 4],
    /// The dock's 1 px edge just outside its rim.
    pub dock_edge: [u8; 4],
    /// The dock's soft shadow at its darkest, its drop and its reach, in
    /// px at the web's 44 px dock (CSS `0 <drop> <reach> rgb(0 0 0 / a)`).
    pub shadow_alpha: u8,
    pub shadow_drop: u8,
    pub shadow_reach: u8,
    /// A hovered dock square.
    pub hover: [u8; 4],
    /// A running window's dot: the text at this alpha; the focused one's
    /// is the accent.
    pub dot_alpha: u8,
}

impl ChromePalette {
    pub fn new(dark: bool) -> Self {
        if dark {
            Self {
                top_bar_paper: [0x16, 0x11, 0x0e],
                dock_paper: [0x4a, 0x41, 0x3a],
                text: [0xed, 0xe3, 0xd6],
                muted: [0xb3, 0xa5, 0x95],
                hairline: [255, 255, 255, 18],
                rim: [255, 255, 255, 41],
                dock_edge: [0, 0, 0, 77],
                shadow_alpha: 77,
                shadow_drop: 8,
                shadow_reach: 24,
                hover: [255, 255, 255, 23],
                dot_alpha: 179,
            }
        } else {
            Self {
                top_bar_paper: [0xf6, 0xf0, 0xe7],
                dock_paper: [0xfa, 0xf5, 0xee],
                text: [0x2a, 0x21, 0x1a],
                muted: [0x6b, 0x5c, 0x4f],
                hairline: [0, 0, 0, 20],
                rim: [0, 0, 0, 26],
                dock_edge: [0, 0, 0, 31],
                shadow_alpha: 51,
                shadow_drop: 10,
                shadow_reach: 28,
                hover: [0, 0, 0, 15],
                dot_alpha: 153,
            }
        }
    }
}

/// The parts of `rect` that no rectangle of `above` covers, as disjoint
/// rectangles: where a graphical window's picture is placed under higher
/// windows.
pub fn visible_parts(rect: PixelRect, above: &[PixelRect]) -> Vec<PixelRect> {
    let mut parts = vec![rect];
    for cover in above {
        let mut next = Vec::with_capacity(parts.len() + 3);
        for part in parts {
            subtract(part, *cover, &mut next);
        }
        parts = next;
        if parts.is_empty() {
            break;
        }
    }
    parts
}

fn subtract(part: PixelRect, cover: PixelRect, out: &mut Vec<PixelRect>) {
    let (pr, pb) = (part.x + part.width, part.y + part.height);
    let (cr, cb) = (cover.x.saturating_add(cover.width), cover.y.saturating_add(cover.height));
    if cover.width == 0 || cover.height == 0 || cover.x >= pr || cr <= part.x || cover.y >= pb || cb <= part.y {
        out.push(part);
        return;
    }
    let (top, bottom) = (cover.y.max(part.y), cb.min(pb));
    if top > part.y {
        out.push(PixelRect::new(part.x, part.y, part.width, top - part.y));
    }
    if bottom < pb {
        out.push(PixelRect::new(part.x, bottom, part.width, pb - bottom));
    }
    if cover.x > part.x {
        out.push(PixelRect::new(part.x, top, cover.x - part.x, bottom - top));
    }
    if cr < pr {
        out.push(PixelRect::new(cr, top, pr - cr, bottom - top));
    }
}

/// `color` over `rect` with its corners rounded to `radius`, blended by
/// each pixel's coverage. Unlike [`Canvas::rounded_panel`] it leaves the
/// pixels outside the corners as they are. A radius past half the shorter
/// side is that half: a full pill.
pub fn rounded_fill(canvas: &mut Canvas, rect: PixelRect, radius: u32, color: [u8; 4]) {
    let radius = pill_radius(rect, radius);
    let source = SourceRect { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
    for y in rect.y..rect.y.saturating_add(rect.height) {
        for x in rect.x..rect.x.saturating_add(rect.width) {
            let coverage = rounded_coverage(source, radius, CornerMask::ALL, x, y);
            if coverage != 0 {
                let alpha = (u32::from(color[3]) * u32::from(coverage) / 255) as u8;
                canvas.blend(x as i32, y as i32, [color[0], color[1], color[2], alpha]);
            }
        }
    }
}

/// `radius` clamped to half of `rect`'s shorter side, as every client
/// clamps a fill's radius (a guest sends 255 for a full pill).
pub fn pill_radius(rect: PixelRect, radius: u32) -> u32 {
    radius.min(rect.width / 2).min(rect.height / 2)
}

/// The ring between `rect`'s rounded outline and the outline `width` px
/// in, in `color`.
pub(crate) fn ring(canvas: &mut Canvas, rect: PixelRect, radius: u32, width: u32, color: [u8; 4]) {
    let radius = pill_radius(rect, radius);
    let outer = SourceRect { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
    let inner = SourceRect {
        x: rect.x.saturating_add(width),
        y: rect.y.saturating_add(width),
        width: rect.width.saturating_sub(width * 2),
        height: rect.height.saturating_sub(width * 2),
    };
    let inner_radius = radius.saturating_sub(width);
    for y in rect.y..rect.y.saturating_add(rect.height) {
        // Where the inner outline covers a pixel whole the ring has none.
        let hollow = rounded_full_span(inner, inner_radius, y);
        for x in (rect.x..rect.x.saturating_add(rect.width)).filter(|x| !hollow.contains(x)) {
            let coverage = rounded_coverage(outer, radius, CornerMask::ALL, x, y).saturating_sub(rounded_coverage(inner, inner_radius, CornerMask::ALL, x, y));
            if coverage != 0 {
                canvas.blend(x as i32, y as i32, [color[0], color[1], color[2], (u32::from(color[3]) * u32::from(coverage) / 255) as u8]);
            }
        }
    }
}

/// The box around two rectangles.
pub fn union(a: PixelRect, b: PixelRect) -> PixelRect {
    let (left, top) = (a.x.min(b.x), a.y.min(b.y));
    let right = (a.x + a.width).max(b.x + b.width);
    let bottom = (a.y + a.height).max(b.y + b.height);
    PixelRect::new(left, top, right - left, bottom - top)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::Colors;

    #[test]
    fn layers_keep_kitty_order() {
        assert!(WALLPAPER_Z < window_z(0));
        assert!(window_z(MAX_STACK + 5) < UNDER_CELLS_Z);
        assert!(window_z(1) > window_z(0));
        assert!(UNDER_CELLS_Z < PICTURE_Z && PICTURE_Z < GLASS_Z && GLASS_Z < SNAP_Z);
    }

    #[test]
    fn metrics_split_the_screen_into_bar_work_area_and_dock() {
        let metrics = Metrics::new((1440, 900), (9, 20));
        assert_eq!(metrics.top_bar(), PixelRect::new(0, 0, 1440, 20));
        assert_eq!(metrics.work_area(), PixelRect::new(0, 20, 1440, 42 * 20));
        assert_eq!(metrics.dock_band(), PixelRect::new(0, 43 * 20, 1440, 40));
        assert_eq!(metrics.cells(2, 1, 3, 2), PixelRect::new(18, 20, 27, 40));
        // Three dock items of 4 columns with 2 between, centred on 160.
        assert_eq!(dock_item_cells(160, 45, 3), vec![(72, 43), (78, 43), (84, 43)]);
    }

    #[test]
    fn visible_parts_cut_out_higher_windows() {
        let base = PixelRect::new(0, 0, 100, 100);
        let parts = visible_parts(base, &[PixelRect::new(50, 50, 100, 100)]);
        let area: u32 = parts.iter().map(|part| part.width * part.height).sum();
        assert_eq!(area, 100 * 100 - 50 * 50);
        for part in &parts {
            assert!(part.x + part.width <= 50 || part.y + part.height <= 50);
        }
        assert!(visible_parts(base, &[PixelRect::new(0, 0, 100, 100)]).is_empty());
        assert_eq!(visible_parts(base, &[PixelRect::new(200, 0, 10, 10)]), vec![base]);
    }

    #[test]
    fn grey_terminal_roles_fall_back_to_traffic_lights() {
        let look = Look::new(&Colors::DEFAULT);
        assert_eq!(look.minimise, MINIMISE_AMBER);
        assert_eq!(look.close, Colors::DEFAULT.danger);
        assert!(look.dark);
        assert_ne!(look.title_focused, look.title_unfocused);
    }

    /// A guest's radius 255 makes a full pill: the radius is half the
    /// shorter side, the ends round, the middle full.
    #[test]
    fn a_radius_past_half_the_shorter_side_is_a_full_pill() {
        let rect = PixelRect::new(2, 3, 40, 12);
        assert_eq!(pill_radius(rect, 255), 6);
        assert_eq!(pill_radius(rect, 4), 4);
        assert_eq!(pill_radius(PixelRect::new(0, 0, 0, 7), 255), 0);
        let mut canvas = Canvas::new(50, 20).unwrap();
        rounded_fill(&mut canvas, rect, 255, [255, 0, 0, 255]);
        let mut half = Canvas::new(50, 20).unwrap();
        rounded_fill(&mut half, rect, 6, [255, 0, 0, 255]);
        assert_eq!(canvas, half, "255 draws as half the height");
        let frame = canvas.into_frame();
        let alpha = |x: u32, y: u32| frame.rgba()[((y * 50 + x) * 4 + 3) as usize];
        assert_eq!(alpha(2, 3), 0, "a round end");
        assert_eq!(alpha(22, 3), 255, "a full middle");
        assert_eq!(alpha(4, 9), 255, "the end's middle row reaches near the side");
    }
}
