// SPDX-License-Identifier: AGPL-3.0-only
//! Paint layers: the images the SSH compositor draws with `desktop-paint`,
//! drawn locally for the tiers that show images, so the native client looks
//! like `ssh zydra.sh`. Owner: outcome 7.
//!
//! The renderer draws the frame's cells (with `View::painted`, no
//! box-drawing chrome) and places the pixel windows' pictures;
//! [`Painter::paint`] then adds the paint layers, puts every picture in its
//! place in the stack, and fixes the cells the images show through:
//!
//! - Cosmoja (`desktop-paint`'s `cosmoja`): the wallpaper, each window's
//!   image (shadow, rounded body, title bar with its buttons, icon and
//!   title, 1 px stroke), Frosted title strips, the top bar's glass, the
//!   dock with its icons, the snap zone while a window is dragged, and a
//!   glass panel's sheet. Title rows and the dock's rows are blanked (the
//!   images draw them); the wallpaper's cells, the top bar's row, a
//!   terminal's cells in its default background, a pixel window's cells and
//!   a glass panel's ground get [`DEFAULT_BG`].
//! - Tiling: each tile's chrome (rounded border and title tag,
//!   `chrome::chrome_image` as its four strips, `chrome::chrome_part`) over
//!   its picture; the tile's border ring and the tag's row are blanked. The
//!   gap under the pointer or a drag (`zydra_desktop_paint::guide`) and an
//!   empty workspace's moving dashes (`render::empty`).
//!
//! Every image lies in Kitty's band under the cells that set a background
//! ([`crate::frame::z::UNDER_CELLS`]), each window's at its own stacking
//! position, except the snap zone, which floats over the text as on the
//! web. So a panel's or a toast's cells, which set their background, hide
//! whatever lies under them, a terminal app's own colours always show, and
//! the text plane alone decides what is in front, as the SSH compositor
//! arranges it (the `desktop-paint` `cosmoja` module's notes).
//!
//! How pixel windows are composed is not this module's business: the
//! renderer places them (`ImageKey::tile`, `crate::surfaces`) and this
//! only moves them in the stack. [`Tiles`] is a separate log of the tile
//! commits as they came, for the Kitty presenter's frame edits.
//!
//! The wallpaper is the guest's own picture ([`crate::wallpaper`]); the
//! title bar button and dock item under the pointer light up, drawn here
//! from the frame's hits with nothing sent; the dock carries the timeline's
//! line (`Rich.strip`) and rises while the timeline's sheet is open, as
//! `desktop-paint` draws them for the guest. While the sheet is up it holds
//! the line, as over SSH: its branches (the sheet's `Graphic::Tree`) and,
//! along their bottom edge, the line stretched over their columns are drawn
//! on the sheet's glass, and the dock draws no line.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use zydra_desktop_paint::canvas::{Canvas, DashedOutline, IconFrame, PanelSpec, PixelRect, TagChip, finalize_blurred_panel, prepare_blurred_panel};
use zydra_desktop_paint::cells::{
    CellStyle, Graphic as CellGraphic, GraphicCell, Limb, STRIP_LEVELS, StripColors, TimelineStrip, TimelineTree, draw_sheet_line, draw_tree_row, icon_picture, level_height,
    sheet_knob_margin,
};
use zydra_desktop_paint::chrome::{ChromeGeometry, ChromeLook, Emphasis, ROUNDED_RADIUS, SourceRect, chrome_border, chrome_geometry, chrome_part, chrome_part_chips, chrome_separator, hover_veil, rounded_coverage};
use zydra_desktop_paint::cosmoja::bar::top_bar_glass;
use zydra_desktop_paint::cosmoja::chrome::{SnapHole, WindowChrome, body_stroke, snap_preview, title_strip, window_image};
use zydra_desktop_paint::cosmoja::dock::{DockItem, DockKind, DockState, dock_image};
use zydra_desktop_paint::cosmoja::glass::{Part, finish_sheet, glass_base, sheet_glass};
use zydra_desktop_paint::cosmoja::wallpaper::WallpaperCache;
use zydra_desktop_paint::cosmoja::{Glass, Look, Metrics, TitleButton};
use zydra_desktop_paint::frame::{AppSize, PixelFrame};
use zydra_desktop_paint::guide::GapGuide;
use zydra_desktop_paint::placeholder::{ANIMATION_FRAMES, FRAME_GAP_MS, OutlineKey, WorkspacePlaceholder, placeholder_color};
use zydra_desktop_paint::layout::{CornerMask, Edges};
use zydra_desktop_paint::palette::{Colors, ThemeColors};
use zydra_desktop_paint::status::{glass_tint, light_border, sheet_tint};
use zydra_desktop_paint::symbols;
use zydra_proto::client::CommitReady;
use zydra_proto::cosmoja::{self as wire, FrameHit, LayoutMode, WindowState};
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{Content, Decoration, Graphic, Image, PanelDetail, PanelKind, SceneSnapshot, Strip, Theme, Tone, Tree};
use zydra_proto::tile::TileFormat;
use zydra_proto::{Rect, Screen};

use crate::render::empty;
use crate::render::gaps::{self, Gap};
use crate::render::slide::Slides;
use crate::render::gap_under;
use crate::frame::{Cell, CellText, DEFAULT_BG, Frame, Hit, ImageKey, ImageSource, ImageStore, Placement, Rgb, Shape, SourceId, WindowKey, corner_mask};
use crate::wallpaper;

#[path = "paint/timeline.rs"]
mod timeline;
#[path = "paint/overview.rs"]
mod overview;

/// The paint layers' places in the frame's z scheme ([`crate::frame::z`]):
/// every one in the band under the cells but the snap zone, which floats
/// over the text.
pub mod z {
    /// Cosmoja's wallpaper, the lowest image.
    pub const WALLPAPER: i8 = -128;
    /// Stacking positions with z values of their own; windows past the last
    /// share the top one.
    pub const STACK: usize = 29;
    /// Cosmoja's top bar and dock, over every window.
    pub const BARS: i8 = -69;
    /// The snap zone preview, over the windows and their text.
    pub const SNAP: i8 = 2;

    /// The z of the window at stacking position `index` (0 at the back):
    /// Cosmoja's window image, a tile's picture.
    pub fn window(index: usize) -> i8 {
        -127 + 2 * index.min(STACK - 1) as i8
    }

    /// Just over [`window`]: a Cosmoja pixel window's picture and its
    /// Frosted title strip, a tile's chrome over its picture.
    pub fn inside(index: usize) -> i8 {
        window(index) + 1
    }

    /// Panel `index`'s glass (0 at the back), over the bars.
    pub fn panel(index: usize) -> i8 {
        -68 + index.min(2) as i8
    }

    /// A panel's marks (icons, key chips, the phone's code): over every
    /// panel's glass, the highest z under the cells, so cells drawn over
    /// them later (a toast, the local menu) hide them.
    pub const MARK: i8 = crate::frame::z::UNDER_CELLS;

    /// The hovered tile's veil: over the text, as the guest places it over
    /// the tile's cells.
    pub const VEIL: i8 = 0;

    /// A pixel window's tile chrome, over its picture and the text.
    pub const CHROME_OVER: i8 = 1;

    /// Tiling's lit gap: over every tile's chrome, a pixel window's too,
    /// as the guest's overlay lies over them (Tiling has no snap zone).
    pub const GUIDE: i8 = CHROME_OVER + 1;

    /// Tiling's timeline line on the status bar's top edge: over window
    /// content, chrome and their text, as the guest places it.
    pub const TIMELINE_LINE: i8 = GUIDE + 1;

    /// The timeline's tooltip, over everything.
    pub const TOOLTIP: i8 = TIMELINE_LINE + 1;

    /// The empty workspace's border ring, the lowest image under Tiling
    /// (Cosmoja's wallpaper's place).
    pub const PLACEHOLDER: i8 = WALLPAPER;
}

/// The paint layers' numbers in [`ImageSource::Paint`]; `tile` is the
/// window handle or panel id the image belongs to, 0 for the screen's own.
pub mod layer {
    pub const WALLPAPER: u16 = 0;
    pub const TOP_BAR: u16 = 1;
    pub const DOCK: u16 = 2;
    pub const WINDOW: u16 = 3;
    pub const TITLE_STRIP: u16 = 4;
    pub const SNAP: u16 = 5;
    pub const PANEL: u16 = 6;
    pub const CHROME: u16 = 7;
    pub const MARK: u16 = 8;
    pub const VEIL: u16 = 9;
    pub const GUIDE: u16 = 10;
    pub const PLACEHOLDER: u16 = 11;
    pub const OUTLINE: u16 = 12;
    pub const TIMELINE_LINE: u16 = 13;
    pub const TOOLTIP: u16 = 14;
    pub const OVERVIEW: u16 = 15;
    pub const OVERVIEW_TAG: u16 = 16;
    pub const OVERVIEW_VEIL: u16 = 17;
    pub const OVERVIEW_RING: u16 = 18;
}

/// A Cosmoja window the user is dragging, where the renderer shows it
/// (`render::Ui::drag_preview`): its frame and the snap zone a drop would
/// land in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Moving {
    pub window: u32,
    pub frame: Rect,
    pub snap: Option<Rect>,
}

/// One damage rect of a pixel window's surface, as the tile family sent it.
#[derive(Clone, Debug)]
pub struct Edit {
    pub commit: u64,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub format: TileFormat,
    pub data: Arc<[u8]>,
}

/// A pixel window's surface as it came: its keyframe and the damage rects
/// after it, in arrival order. `serial` is new for each keyframe.
#[derive(Clone, Debug)]
pub struct Surface {
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    pub edits: Vec<Edit>,
}

impl Surface {
    /// The newest commit it holds.
    pub fn commit(&self) -> u64 {
        self.edits.last().map_or(0, |edit| edit.commit)
    }

    /// Starts the log again at its newest commit, as one whole rect of the
    /// composed picture in `images` (raw RGBA, shared with the store). The
    /// serial stays: the pixels at each commit are the same, so a reader
    /// part way through gets the whole rect as its next edit. False when
    /// the store has no such picture.
    fn restart(&mut self, window: WindowKey, images: &mut ImageStore) -> bool {
        self.start_at(window, self.commit(), images)
    }

    /// The log as the composed picture of `commit` alone ([`Self::restart`]).
    fn start_at(&mut self, window: WindowKey, commit: u64, images: &mut ImageStore) -> bool {
        let key = ImageKey::tile(window.source, window.window, commit);
        if images.size(key) != Some((self.width, self.height)) {
            return false;
        }
        let Some(rgba) = images.rgba(key) else { return false };
        self.edits = vec![Edit { commit, x: 0, y: 0, width: self.width, height: self.height, format: TileFormat::Rgba, data: rgba }];
        true
    }
}

/// `rect`'s RGBA rows of `picture`, a surface `width` pixels wide.
fn crop(picture: &[u8], width: u32, rect: zydra_proto::PixelRect) -> Vec<u8> {
    let (stride, span) = (width as usize * 4, rect.width as usize * 4);
    let mut rows = Vec::with_capacity(span * rect.height as usize);
    for y in rect.y..rect.y + rect.height {
        let start = y as usize * stride + rect.x as usize * 4;
        rows.extend_from_slice(&picture[start..start + span]);
    }
    rows
}

/// The tile commits as they came, by window ([`WindowKey`]): what the Kitty
/// presenter sends without decoding (a keyframe's PNG as the upload, each
/// later rect as a frame edit). A window's log starts at a keyframe. A
/// commit that does not follow the log, or holds rects Kitty cannot take
/// as frame edits (copied rects, the block cache), starts the log again
/// at itself as the store's composed picture, so the commits after it are
/// frame edits again. Once the rects after a log's whole first picture
/// hold as many bytes as the raw picture it starts again at the newest
/// commit, as the store's composed picture: servers send keyframes only
/// on a resize or a resync, so an animated window's log grew with every
/// rect (27 MB/s of client memory on an animated page, 2026-12-13). The
/// whole first picture does not count (it once did: a log started again
/// was already full, so every commit after went as a whole picture).
#[derive(Clone, Debug, Default)]
pub struct Tiles(Arc<Mutex<Log>>);

#[derive(Debug, Default)]
pub struct Log {
    windows: HashMap<WindowKey, Surface>,
    serials: u64,
}

impl Log {
    pub fn get(&self, window: WindowKey) -> Option<&Surface> {
        self.windows.get(&window)
    }
}

impl Tiles {
    pub fn lock(&self) -> MutexGuard<'_, Log> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a batch of `source`'s finished commits (`Events::tiles`); `images` holds
    /// their composed pictures (`Surfaces::apply`).
    pub fn commits(&self, source: SourceId, commits: &[CommitReady], images: &mut ImageStore) {
        let mut log = self.lock();
        for commit in commits.iter().filter(|commit| !commit.rects.is_empty()) {
            let window = WindowKey { source, window: commit.window };
            // Pictures in shared memory are no frame edits: the presenter
            // takes the store's composed picture until the next keyframe.
            if commit.rects.iter().any(|damage| damage.format == TileFormat::Shared) {
                log.windows.remove(&window);
                continue;
            }
            // Nor are copied rects (Kitty's own copy reads its current
            // frame) or cached blocks. Kitty reads no zstd: such a rect is
            // a raw edit, cut from the composed picture.
            let composed = commit
                .rects
                .iter()
                .any(|damage| damage.format == TileFormat::Zstd)
                .then(|| images.rgba(ImageKey::tile(source, commit.window, commit.commit)).filter(|rgba| rgba.len() == commit.width as usize * commit.height as usize * 4));
            let edits_only = !commit.rects.iter().any(|damage| matches!(damage.format, TileFormat::Copy | TileFormat::Cached)) && !matches!(composed, Some(None));
            let composed = composed.flatten();
            let edits = commit.rects.iter().map(|damage| Edit {
                commit: damage.commit,
                x: damage.rect.x,
                y: damage.rect.y,
                width: damage.rect.width,
                height: damage.rect.height,
                format: if damage.format == TileFormat::Zstd { TileFormat::Rgba } else { damage.format },
                data: match (&composed, damage.format) {
                    (Some(picture), TileFormat::Zstd) => crop(picture, commit.width, damage.rect).into(),
                    _ => damage.data.as_slice().into(),
                },
            });
            if commit.keyframe && edits_only {
                log.serials += 1;
                let surface = Surface { serial: log.serials, width: commit.width, height: commit.height, edits: edits.collect() };
                log.windows.insert(window, surface);
                continue;
            }
            if edits_only
                && let Some(surface) = log.windows.get_mut(&window).filter(|surface| (surface.width, surface.height) == (commit.width, commit.height))
            {
                let seen = surface.commit();
                surface.edits.extend(edits.filter(|edit| edit.commit > seen));
                let raw = surface.width as usize * surface.height as usize * 4;
                let base = usize::from(surface.edits.first().is_some_and(|edit| (edit.x, edit.y, edit.width, edit.height) == (0, 0, surface.width, surface.height)));
                if surface.edits[base..].iter().map(|edit| edit.data.len()).sum::<usize>() >= raw && !surface.restart(window, images) {
                    log.windows.remove(&window);
                }
                continue;
            }
            // The log starts again at this commit, as its composed picture
            // (the store keeps the newest commit's per window): a log of
            // the same size keeps its serial, as `restart`.
            let same = log.windows.get(&window).is_some_and(|surface| (surface.width, surface.height) == (commit.width, commit.height));
            if !same {
                log.serials += 1;
                let surface = Surface { serial: log.serials, width: commit.width, height: commit.height, edits: Vec::new() };
                log.windows.insert(window, surface);
            }
            if !log.windows.get_mut(&window).is_some_and(|surface| surface.start_at(window, commit.commit, images)) {
                log.windows.remove(&window);
            }
        }
    }

    /// Keeps only the windows `keep` holds to.
    pub fn retain(&self, mut keep: impl FnMut(WindowKey) -> bool) {
        self.lock().windows.retain(|window, _| keep(*window));
    }

    /// A new connection: every window's log goes.
    pub fn clear(&self) {
        self.lock().windows.clear();
    }
}

/// An image drawn from `what`, kept while `what` stays the same.
struct Kept<K> {
    what: K,
    key: ImageKey,
}

#[derive(Clone, Debug, PartialEq)]
struct WindowLook {
    size: (u32, u32),
    cell: (u32, u32),
    title: String,
    icon: Option<u32>,
    focused: bool,
    maximised: bool,
    hovered: Option<TitleButton>,
    ask: bool,
    look: Look,
}

/// What a Cosmoja window's body stroke over the text is drawn from.
#[derive(Clone, Debug, PartialEq)]
struct StrokeKey {
    size: (u32, u32),
    cell: (u32, u32),
    focused: bool,
    look: Look,
}

#[derive(Clone, Debug, PartialEq)]
struct StripKey {
    window: WindowLook,
    at: (i32, i32),
    wallpaper: (String, (u32, u32)),
}

#[derive(Clone, Debug, PartialEq)]
struct DockKey {
    wallpaper: (String, (u32, u32)),
    cell: (u32, u32),
    look: Look,
    items: Vec<wire::DockItem>,
    hover: Option<usize>,
    raised: bool,
    strip: Option<Strip>,
}

#[derive(Clone, Debug, PartialEq)]
struct SheetKey {
    wallpaper: (String, (u32, u32)),
    rect: (u32, u32, u32, u32),
    cell: (u32, u32),
    look: Look,
    timeline: Option<SheetTimeline>,
    /// The side chat's: flush and square, its inner edge's hairline only.
    square: bool,
}

/// The timeline's sheet holding the line: its branches' graphic and the
/// line it draws along their bottom edge.
#[derive(Clone, Debug, PartialEq)]
struct SheetTimeline {
    panel: u32,
    /// The branches' cells in the panel: its left column and top row, as
    /// many columns and rows; their bottom edge is the line.
    tree_at: Rect,
    tree: Tree,
    strip: Option<Strip>,
}

/// One strip of a tile's chrome as drawn (`chrome_part`): which, its size
/// in pixels, and what its pixels depend on. A side does not depend on the
/// card's width once the far side is out of its reach, nor the top and
/// bottom on its height, so those count as 0 then.
#[derive(Clone, Debug, PartialEq)]
struct ChromeKey {
    strip: ChromeStrip,
    part: (u32, u32),
    card: (u32, u32),
    border_y: u32,
    look: ChromeLook,
    corners: u8,
    /// The top's title tag; empty for the other strips.
    title: String,
}


/// One pane of the mixed view (`render::mixed`) as its chrome is painted:
/// the Tiling tile's frame and tag around it, in its source's colour.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneChrome {
    /// The pane's id in the client's layout: its pictures are kept by it.
    pub pane: u32,
    /// Its cells, border included; the tag straddles its top line.
    pub tile: Rect,
    /// [`zydra_proto::scene::corner_bits`], with Boxy's edges above them.
    pub corners: u8,
    /// The border's and the source chip's colour.
    pub accent: Rgb,
    /// The source chip, then a chip per tab.
    pub chips: Vec<TagChip>,
    /// Its stacking position, 0 at the back.
    pub index: usize,
}

/// One strip of a mixed pane's chrome as drawn (`chrome_part_chips`).
#[derive(Clone, Debug, PartialEq)]
struct PaneChromeKey {
    strip: ChromeStrip,
    part: (u32, u32),
    card: (u32, u32),
    border_y: u32,
    look: ChromeLook,
    corners: u8,
    /// The top's chips; empty for the other strips.
    chips: Vec<TagChip>,
}
/// The strips a tile's chrome goes as: the top two rows (the title tag's
/// row and the tile's top edge), the bottom row and the two sides between;
/// a tile too small for them goes whole.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ChromeStrip {
    Top,
    Bottom,
    Left,
    Right,
    Whole,
}

/// `geometry`'s strips: each with its cells on screen (`rect` is the
/// chrome's) and its pixels in the chrome image.
fn chrome_strips(geometry: &ChromeGeometry, rect: Rect) -> Vec<(ChromeStrip, Rect, PixelRect)> {
    let (cell_width, cell_height) = geometry.cell;
    let (width, height) = (geometry.width, geometry.height);
    let whole = |rect: Rect| vec![(ChromeStrip::Whole, rect, PixelRect::new(0, 0, width, height))];
    // Integral cells (the painter's own) and room for sides between.
    if rect.height < 4 || rect.width < 3 || width != u32::from(rect.width) * cell_width || height != u32::from(rect.height) * cell_height {
        return whole(rect);
    }
    let (left, top, cols, rows) = (rect.left, rect.top, rect.width, rect.height);
    let cells = |col: i32, row: i32, width: u16, height: u16| Rect { left: left + col, top: top + row, width, height };
    let sides = rows - 3;
    vec![
        (ChromeStrip::Top, cells(0, 0, cols, 2), PixelRect::new(0, 0, width, 2 * cell_height)),
        (ChromeStrip::Bottom, cells(0, i32::from(rows) - 1, cols, 1), PixelRect::new(0, height - cell_height, width, cell_height)),
        (ChromeStrip::Left, cells(0, 2, 1, sides), PixelRect::new(0, 2 * cell_height, cell_width, u32::from(sides) * cell_height)),
        (ChromeStrip::Right, cells(i32::from(cols) - 1, 2, 1, sides), PixelRect::new(width - cell_width, 2 * cell_height, cell_width, u32::from(sides) * cell_height)),
    ]
}

/// What a mark's picture is drawn from: its shape, its cells and their
/// colours, and for an image its pixels' hash (a new picture under the
/// same id draws anew).
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct MarkKey {
    shape: Shape,
    size: (u16, u16),
    cell: (u32, u32),
    fg: Rgb,
    /// The cells' background: what a key chip's face is composed over.
    bg: Rgb,
    /// Whether the cells show the image under them (a glass panel's
    /// ground): the picture is then clear around its ink, else drawn onto
    /// `bg`, as the guest draws its graphics cells.
    clear: bool,
    pixels: u64,
}

/// What a Tiling glass panel's image is drawn from: its pixel size, the
/// canvas colour, whether it is the timeline's sheet, its accent
/// selection's pixels, tint and edge, its hairlines' pixels and colours,
/// and the timeline sheet's branches (their cells and the drawing).
type TilingSheetKey = ((u32, u32), [u8; 3], bool, u8, Option<(PixelRect, [u8; 4], [u8; 4])>, Vec<(PixelRect, [u8; 4])>, Option<(Rect, Tree)>);

/// A wallpaper by its id and the screen's pixel size.
type WallpaperId = (String, (u32, u32));
/// What the top bar's glass is drawn from: the wallpaper, the cell, the look.
type BarKey = (WallpaperId, (u32, u32), Look);
/// What the snap preview is drawn from: its pixel size, the look, the hole.
type SnapKey = ((u32, u32), Look, Option<SnapHole>);

/// A panel the client draws itself over the scene's, as one of them (the
/// host menu, `render::host_menu`): its id in the frame, whether it is
/// glass, its detail (the selection and hairlines on the Tiling glass) and
/// the images its marks name, which are not the scene's.
#[derive(Clone, Copy, Debug)]
pub struct LocalPanel<'a> {
    pub id: u32,
    pub glass: bool,
    pub detail: Option<&'a PanelDetail>,
    pub images: &'a [Image],
}

impl LocalPanel<'_> {
    fn is_glass(this: Option<&Self>, id: u32) -> bool {
        this.is_some_and(|local| local.id == id && local.glass)
    }
}

/// Image `id` of `images` as an icon, kept in `cache` while its pixels stay.
fn cached_icon(cache: &mut HashMap<u32, IconFrame>, images: &[Image], id: u32) -> Option<IconFrame> {
    if id == 0 {
        return None;
    }
    let image = images.iter().find(|image| image.id == id)?;
    let fresh = cache.get(&id).is_none_or(|icon| (icon.width, icon.height) != (u32::from(image.width), u32::from(image.height)) || *icon.rgba != *image.rgba);
    if fresh {
        let icon = IconFrame::new(u32::from(image.width), u32::from(image.height), image.rgba.clone()).ok()?;
        cache.insert(id, icon);
    }
    cache.get(&id).cloned()
}

/// Draws a frame's paint layers (see the module) and keeps them while they
/// stay the same, so a move places an image again and sends no pixels.
#[derive(Default)]
pub struct Painter {
    next_key: u64,
    wallpaper: WallpaperCache,
    /// The name of the wallpaper on screen ([`wallpaper::Choice::name`]).
    shown_wallpaper: Option<String>,
    wallpaper_image: Option<Kept<WallpaperId>>,
    top_bar: Option<Kept<BarKey>>,
    dock: Option<(Kept<DockKey>, PixelRect)>,
    /// Each window's image and its frame's top-left pixel in it.
    /// Its last looks (focused, plain, a button lit), newest first.
    windows: HashMap<u32, Vec<(Kept<WindowLook>, (u32, u32))>>,
    strips: HashMap<u32, Option<Kept<StripKey>>>,
    /// The body stroke of each Cosmoja window showing a program's picture,
    /// drawn over the text (`body_stroke`).
    strokes: HashMap<u32, Kept<StrokeKey>>,
    snap: Option<Kept<SnapKey>>,
    /// Each glass panel area's sheet, by the panel's id and which of its
    /// areas it is.
    sheets: HashMap<(u32, usize), Kept<SheetKey>>,
    /// Under Tiling, each glass panel area's glass by its pixel size and
    /// the canvas colour, keyed like `sheets`.
    tiling_sheets: HashMap<(u32, usize), Vec<Kept<TilingSheetKey>>>,
    /// The Tiling glass's blur before its edges, selection and hairlines,
    /// by size and canvas colour: the same for every look of a panel. The
    /// newest [`GLASS_BASES`] (the menu, the launcher, a dialog).
    glass: Vec<GlassBase>,
    icons: HashMap<u32, IconFrame>,
    /// The local panel's avatars ([`LocalPanel::images`]) by id.
    local_icons: HashMap<u32, IconFrame>,
    /// The marks' pictures by what they are drawn from, one per use in a
    /// frame (an image has one placement).
    marks: HashMap<MarkKey, Vec<ImageKey>>,
    /// Each tile's chrome in its last looks (focused, plain, hovered),
    /// newest first.
    chrome: HashMap<(u32, ChromeStrip), Vec<Kept<ChromeKey>>>,
    /// The mixed view's panes' chrome, by pane, as `chrome`.
    panes: HashMap<(u32, ChromeStrip), Vec<Kept<PaneChromeKey>>>,
    /// The veil that lifts the hovered tile, by its pixel size and corners,
    /// in its last sizes: the pointer going between tiles of different
    /// sizes draws and sends each once.
    veil: Vec<Kept<(u32, u32, u8)>>,
    /// Tiling's lit gap in its last looks (hovered, dragged).
    guide: Vec<Kept<GapGuide>>,
    /// The empty workspace's border strips, each at each step of its
    /// dashes' round, while one shows; when it began showing, and when its
    /// dashes move next.
    placeholder: Vec<Kept<RingKey>>,
    placeholder_since: Option<Instant>,
    placeholder_next: Option<Instant>,
    /// The workspace name editor's moving outline: its looks, since when it
    /// shows and when it moves next.
    outline: Vec<Kept<((u32, u32), u32, [u8; 4])>>,
    outline_since: Option<Instant>,
    outline_next: Option<Instant>,
    /// Tiling's timeline line on the status bar's top edge, at its last
    /// levels (`timeline::line_picture`), newest first.
    line: Vec<Kept<timeline::LineKey>>,
    /// The timeline's tooltip beside the pointer.
    tip: Option<Kept<timeline::TipKey>>,
    error: Option<String>,
    /// The pictures drawn anew since the last [`Painter::take_drawn`].
    drawn: Drawn,
    /// The overview's copies of the windows, their title tags, the ring
    /// and the veil.
    overview_copies: overview::OverviewCopies,
    /// Cosmoja sheets of panels that closed, newest first, at most
    /// [`SHEET_CACHE`]: a menu opened again in the same place draws nothing.
    sheet_cache: Vec<Kept<SheetKey>>,
    /// The Frosted glass under the whole screen, straight RGBA, for the
    /// wallpaper, look and row height it was blurred for; and the thread
    /// blurring a new one ([`Painter::screen_glass`]).
    screen_glass: Option<(ScreenGlassKey, Arc<[u8]>)>,
    screen_glass_job: Option<(ScreenGlassKey, std::sync::mpsc::Receiver<Option<Vec<u8>>>)>,
}

/// What the screen's glass was blurred for: the wallpaper, the look, the
/// row height (the blur's radius).
type ScreenGlassKey = ((String, (u32, u32)), Look, u32);

/// New pictures the painter drew, for the log: how many, their pixels and
/// the time drawing them took.
#[derive(Clone, Copy, Debug, Default)]
pub struct Drawn {
    pub pictures: u32,
    pub pixels: u64,
    pub time: Duration,
}

/// The font `desktop-paint` sets titles and dock letters in, the vendored
/// JetBrains Mono. The client is built without `embedded-font` (the
/// fallback faces would add 3.6 MiB), so a glyph the font lacks draws as
/// its box.
pub(crate) const FONT: &[u8] = include_bytes!("../../ui/JetBrainsMono-Regular.ttf");

/// The cell size `desktop-paint` draws with when the terminal reported
/// none, as the guest assumes.
const FALLBACK_CELL: (u32, u32) = (8, 16);

/// Paint layer keys count up with the top bit clear (`ImageKey::tile`
/// sets it).
const TILE_BIT: u64 = 1 << 63;

/// The empty workspace's border ring as drawn: which strip, from which of
/// its cells (a strip partly off the screen), at which step of the dashes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RingKey {
    outline: OutlineKey,
    strip: usize,
    skip: (u32, u32),
    cells: (u16, u16),
    step: u32,
}

/// The name editor's outline moves two pixels this often (the guest's
/// footer phase) and keeps this many of its steps drawn.
const OUTLINE_STEP: Duration = Duration::from_millis(83);
const OUTLINE_LOOKS: usize = 8;

/// Every strip at every step of the dashes' round, and a few for a slot
/// sliding in.
const RING_LOOKS: usize = 4 * ANIMATION_FRAMES as usize + 8;

/// The looks of one window's chrome kept drawn (`Painter::keep_looks`).
const KEPT_LOOKS: usize = 3;
/// The looks of a Tiling panel's glass kept drawn: one per place of its
/// selection, so the pointer going up and down a menu (the desktop moves
/// the selection with it) draws and sends each look once.
const SHEET_LOOKS: usize = 16;
/// The glass blurs kept ([`GlassBase`]): one per panel size in use.
const GLASS_BASES: usize = 4;
/// Cosmoja sheets kept after their panel closed ([`Painter::sheet_cache`]).
const SHEET_CACHE: usize = 8;

impl Painter {
    /// The pictures drawn since the last call.
    pub fn take_drawn(&mut self) -> Drawn {
        std::mem::take(&mut self.drawn)
    }

    /// When the empty workspace's dashes or the name editor's outline move
    /// next, while one shows, or an overview card that waited is drawn.
    pub fn deadline(&self) -> Option<Instant> {
        self.placeholder_next.into_iter().chain(self.outline_next).chain(self.overview_copies.next).min()
    }

    /// The last drawing that failed since the last call, for the log. The
    /// frame went out without that image.
    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    /// Adds `frame`'s paint layers from the mirror of `source`, puts its
    /// pictures in the stack and fixes the cells the images show through
    /// (see the module). Call it after the renderer drew `frame` with
    /// `View::painted`;
    /// `moving` is the window the user drags, as the renderer drew it, and
    /// `pointer` the cell under the pointer: the title bar button or dock
    /// item there lights up at once, and a Tiling tile under it that is not
    /// focused is lifted (the guest's F26 hover).
    /// `slides`: the windows easing to their places under Tiling, drawn
    /// where the renderer drew them, and the overview's zoom. `gap`: the
    /// Tiling gap a held button drags, lit until it is let go; else the gap
    /// under the pointer is.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&mut self, frame: &mut Frame, source: SourceId, mirror: &Mirror, slides: &Slides, moving: Option<Moving>, pointer: Option<(u16, u16)>, gap: Option<Gap>, images: &mut ImageStore) {
        self.paint_with(frame, source, mirror, slides, moving, pointer, gap, images, None);
    }

    /// [`Painter::paint`] with `local` drawn by the renderer over the
    /// scene's panels as one of them.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_with(
        &mut self,
        frame: &mut Frame,
        source: SourceId,
        mirror: &Mirror,
        slides: &Slides,
        moving: Option<Moving>,
        pointer: Option<(u16, u16)>,
        gap: Option<Gap>,
        images: &mut ImageStore,
        local: Option<LocalPanel>,
    ) {
        let local = local.as_ref();
        // Tiling's moving dashes wake the loop only while it draws them.
        (self.placeholder_next, self.outline_next, self.overview_copies.next) = (None, None, None);
        let Some(scene) = mirror.scene() else { return };
        zydra_desktop_paint::canvas::set_font(FONT).expect("the vendored font parses");
        let colors = colors(&scene.theme);
        let mut used = HashSet::new();
        // Nothing lights up while a window is dragged, nor for another
        // source's window.
        let hovered = pointer.filter(|_| moving.is_none()).and_then(|(col, row)| frame.hits.at(col, row)).map(|at| at.hit).filter(|hit| hit.source().is_none_or(|of| of == source));
        let zoom = slides.zoom();
        let overview = zoom.map(|zoom| zoom.overview).or_else(|| mirror.rich().and_then(|rich| rich.overview));
        let result = match (overview, mirror.cosmoja().filter(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA)) {
            (Some(overview), _) => self.overview(frame, source, scene, mirror, overview, zoom, hovered, images, &mut used),
            (None, Some(cosmoja)) => self.cosmoja(frame, source, scene, mirror, cosmoja, moving, hovered, &colors, images, &mut used, local),
            (None, None) => self.tiling(frame, source, scene, mirror, slides, hovered, pointer, gap.map(|gap| (gap, true)).or_else(|| pointer.filter(|_| moving.is_none()).and_then(|cell| gap_under(mirror, cell)).map(|gap| (gap, false))), &colors, images, &mut used, local),
        };
        if let Err(error) = result {
            self.error = Some(error);
        }
        if let Err(error) = self.marks(frame, mirror, local, rgb(scene.theme.foreground), images, &mut used) {
            self.error = Some(error);
        }
        // The overview's copies stay for its next opening, as the SSH
        // compositor's stay on the terminal.
        used.extend(self.overview_copies.keys());
        // The client's own screens keep theirs (`ImageKey::SIDE`).
        images.retain(|key| key.0 & (TILE_BIT | ImageKey::SIDE) != 0 || used.contains(&key));
    }

    /// The mixed view's panes' chrome (`render::mixed`), placed under the
    /// cells at each pane's place in the stack: the renderer drew them with
    /// their border ring and tag row showing the images; and the marks of
    /// the bar (its key chips, the segment's arrow). `theme`: the terminal's
    /// colours. The painter's other pictures go.
    pub fn paint_panes(&mut self, frame: &mut Frame, panes: &[PaneChrome], theme: &Colors, images: &mut ImageStore) {
        (self.placeholder_next, self.outline_next, self.overview_copies.next) = (None, None, None);
        zydra_desktop_paint::canvas::set_font(FONT).expect("the vendored font parses");
        let mut used = HashSet::new();
        if let Err(error) = self.pane_chrome(frame, panes, theme.canvas(), images, &mut used) {
            self.error = Some(error);
        }
        // The bar's marks; it holds no image of a desktop's.
        if let Err(error) = self.marks(frame, &Mirror::new(), None, rgb(theme.foreground()), images, &mut used) {
            self.error = Some(error);
        }
        images.retain(|key| key.0 & (TILE_BIT | ImageKey::SIDE) != 0 || used.contains(&key));
    }

    fn pane_chrome(&mut self, frame: &mut Frame, panes: &[PaneChrome], canvas: [u8; 3], images: &mut ImageStore, used: &mut HashSet<ImageKey>) -> Result<(), String> {
        let screen = frame.screen;
        let cell = cell_px(screen);
        let area = AppSize {
            cols: screen.cols,
            rows: screen.rows,
            pixel_width: (u32::from(screen.cols) * cell.0).min(u32::from(u16::MAX)) as u16,
            pixel_height: (u32::from(screen.rows) * cell.1).min(u32::from(u16::MAX)) as u16,
        };
        let mut seen = HashSet::new();
        for pane in panes {
            let geometry = chrome_geometry(paint_rect(pane.tile), area);
            if geometry.width == 0 || geometry.height == 0 {
                continue;
            }
            seen.insert(pane.pane);
            let Rgb { r, g, b } = pane.accent;
            let look = ChromeLook { border: [r, g, b, 255], separator: None, canvas, accent: [r, g, b] };
            let rect = Rect { left: geometry.rect.left as i32, top: geometry.rect.top as i32, width: geometry.rect.width, height: geometry.rect.height };
            for (strip, cells, part) in chrome_strips(&geometry, rect) {
                let far = |extent: u32, span: u32| if extent >= 2 * span + 4 * ROUNDED_RADIUS { 0 } else { extent };
                let card = match strip {
                    ChromeStrip::Top | ChromeStrip::Bottom => (geometry.card_width, far(geometry.card_height, part.height)),
                    ChromeStrip::Left | ChromeStrip::Right => (far(geometry.card_width, part.width), geometry.card_height),
                    ChromeStrip::Whole => (geometry.card_width, geometry.card_height),
                };
                let chips = if matches!(strip, ChromeStrip::Top | ChromeStrip::Whole) { pane.chips.clone() } else { Vec::new() };
                let what = PaneChromeKey { strip, part: (part.width, part.height), card, border_y: geometry.border_y, look, corners: pane.corners, chips };
                let held = self.panes.remove(&(pane.pane, strip)).unwrap_or_default();
                let held = self.keep_looks(held, what, KEPT_LOOKS, images, used, || chrome_part_chips(&geometry, look, corner_mask(pane.corners), &pane.chips, part))?;
                place(frame, used, held[0].key, cells, z::inside(pane.index), layer::CHROME, pane.pane);
                self.panes.insert((pane.pane, strip), held);
            }
        }
        self.panes.retain(|(pane, _), _| seen.contains(pane));
        Ok(())
    }

    /// A new picture `draw`n, counted in [`Drawn`].
    fn timed(&mut self, draw: impl FnOnce() -> anyhow::Result<PixelFrame>) -> Result<PixelFrame, String> {
        let start = Instant::now();
        let frame = draw().map_err(|error| format!("{error:#}"))?;
        self.drawn.pictures += 1;
        self.drawn.pixels += u64::from(frame.width()) * u64::from(frame.height());
        self.drawn.time += start.elapsed();
        Ok(frame)
    }

    /// Stores `frame` under a new key as its pixels: the Kitty tier encodes
    /// it as a PNG on its encoder thread, so a new look (a focus change, a
    /// tile resized, the first hover) never holds up this thread and the
    /// input behind it; a tier that composes takes the pixels as they are.
    fn store(&mut self, frame: &PixelFrame, images: &mut ImageStore) -> Result<ImageKey, String> {
        let key = ImageKey(self.next_key);
        self.next_key += 1;
        images.insert_rgba(key, frame.width(), frame.height(), frame.shared_rgba().clone()).map_err(|error| error.to_string())?;
        Ok(key)
    }

    /// `kept`'s image if it was drawn from `what` and is still in the
    /// store, else `draw`n anew and stored.
    fn keep<K: PartialEq>(&mut self, kept: Option<Kept<K>>, what: K, images: &mut ImageStore, draw: impl FnOnce() -> anyhow::Result<PixelFrame>) -> Result<Kept<K>, String> {
        match kept {
            Some(kept) if kept.what == what && images.contains(kept.key) => Ok(kept),
            _ => {
                let frame = self.timed(draw)?;
                let key = self.store(&frame, images)?;
                Ok(Kept { what, key })
            }
        }
    }

    /// Like [`Painter::keep`], over the few looks of one thing kept drawn
    /// (a tile focused and not, a title button lit): the one drawn from
    /// `what` is used again or drawn; the others stay in the store, so a
    /// focus change back sends no pixels and draws nothing on this thread.
    /// The first of the result is `what`'s; at most `looks` are kept.
    #[allow(clippy::too_many_arguments)]
    fn keep_looks<K: PartialEq>(
        &mut self,
        held: Vec<Kept<K>>,
        what: K,
        looks: usize,
        images: &mut ImageStore,
        used: &mut HashSet<ImageKey>,
        draw: impl FnOnce() -> anyhow::Result<PixelFrame>,
    ) -> Result<Vec<Kept<K>>, String> {
        let mut held: Vec<Kept<K>> = held.into_iter().filter(|kept| images.contains(kept.key)).collect();
        let kept = match held.iter().position(|kept| kept.what == what) {
            Some(index) => held.remove(index),
            None => {
                let frame = self.timed(draw)?;
                let key = self.store(&frame, images)?;
                Kept { what, key }
            }
        };
        held.truncate(looks - 1);
        for other in &held {
            used.insert(other.key);
        }
        held.insert(0, kept);
        Ok(held)
    }

    /// The Frosted glass under the whole screen as straight RGBA, once a
    /// thread blurred it for this wallpaper, look and row height; None
    /// meanwhile (the thread starts here) and for the other looks, whose
    /// glass blurs nothing.
    fn screen_glass(&mut self, wallpaper: &PixelFrame, id: &(String, (u32, u32)), look: &Look, cell_height: u32) -> Option<Arc<[u8]>> {
        if look.glass != Glass::Frosted {
            return None;
        }
        let what: ScreenGlassKey = (id.clone(), *look, cell_height);
        if let Some((held, glass)) = &self.screen_glass
            && *held == what
        {
            return Some(glass.clone());
        }
        if let Some((held, job)) = &self.screen_glass_job
            && *held == what
        {
            return match job.try_recv() {
                Ok(Some(glass)) => {
                    let glass: Arc<[u8]> = glass.into();
                    self.screen_glass = Some((what, glass.clone()));
                    self.screen_glass_job = None;
                    Some(glass)
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
            };
        }
        let (send, receive) = std::sync::mpsc::channel();
        let (wallpaper, look) = (wallpaper.clone(), *look);
        let spawned = std::thread::Builder::new().name("zydra-glass".into()).spawn(move || {
            let full = PixelRect::new(0, 0, wallpaper.width(), wallpaper.height());
            let _ = send.send(glass_base(&wallpaper, full, &look, Part::Sheet, cell_height).ok().map(|glass| glass.to_straight()));
        });
        if spawned.is_ok() {
            self.screen_glass_job = Some((what, receive));
        }
        None
    }

    fn icon(&mut self, mirror: &Mirror, id: u32) -> Option<IconFrame> {
        cached_icon(&mut self.icons, &mirror.rich()?.images, id)
    }

    #[allow(clippy::too_many_arguments)]
    fn cosmoja(
        &mut self,
        frame: &mut Frame,
        source: SourceId,
        scene: &SceneSnapshot,
        mirror: &Mirror,
        cosmoja: &wire::Cosmoja,
        moving: Option<Moving>,
        hovered: Option<Hit>,
        colors: &Colors,
        images: &mut ImageStore,
        used: &mut HashSet<ImageKey>,
        local: Option<&LocalPanel>,
    ) -> Result<(), String> {
        let screen = frame.screen;
        let cell = cell_px(screen);
        let metrics = Metrics::new((u32::from(screen.cols) * cell.0, u32::from(screen.rows) * cell.1), cell);
        let look = Look::new(colors).with_glass(glass(cosmoja.layout.glass));
        let panels: Vec<Rect> = frame.panels.iter().map(|(_, rect)| *rect).collect();
        let whole = Rect { left: 0, top: 0, width: screen.cols, height: screen.rows };

        // The wallpaper: a built-in picture, the user's, or the gradient
        // (`crate::wallpaper`); while the user's has not come, the one on
        // screen stays.
        let shown = self.shown_wallpaper.as_deref().filter(|name| self.wallpaper.holds(name, metrics.screen));
        let choice = wallpaper::choose(&cosmoja.layout.wallpaper, mirror.cosmoja_picture(), shown);
        let wallpaper_id = (choice.name.clone(), metrics.screen);
        let wallpaper = self.wallpaper.covered(&choice.name, metrics.screen, || Ok(choice.picture())).map_err(|error| format!("the wallpaper: {error:#}"))?.clone();
        self.shown_wallpaper = Some(choice.name);
        let kept = self.wallpaper_image.take();
        let paper = wallpaper.clone();
        let kept = self.keep(kept, wallpaper_id.clone(), images, || Ok(paper))?;
        place(frame, used, kept.key, whole, z::WALLPAPER, layer::WALLPAPER, 0);
        self.wallpaper_image = Some(kept);

        // The windows back to front as the renderer stacks them, minimised
        // ones left out, a dragged one where the renderer shows it.
        let mut placed: Vec<&wire::CosmojaWindow> = cosmoja.windows.iter().filter(|window| window.state != WindowState::MINIMISED).collect();
        placed.sort_by_key(|window| window.z);
        let windows: Vec<(&zydra_proto::scene::Window, &wire::CosmojaWindow, Rect, bool)> = placed
            .into_iter()
            .filter_map(|place| {
                let window = scene.windows.iter().find(|window| window.handle == place.handle)?;
                Some(match moving.filter(|moving| moving.window == place.handle) {
                    Some(moving) => (window, place, moving.frame, false),
                    None => (window, place, place.frame, place.state == WindowState::MAXIMISED),
                })
            })
            .collect();
        let frames: Vec<Rect> = windows.iter().map(|(_, _, rect, _)| *rect).collect();
        let dragging = moving.map(|moving| moving.window).or(cosmoja.snap.map(|snap| snap.window));
        let mut seen = HashSet::new();
        for (index, (window, spot, rect, maximised)) in windows.iter().enumerate() {
            let (rect, maximised) = (*rect, *maximised);
            // A pixel window's picture and its pane's pictures, in its
            // window's place in the stack, covered or not: left where the
            // renderer placed them they would lie over every window (the
            // owner's GUI app over a fullscreen or maximised terminal).
            let mut pictured = false;
            for shown in scene.windows.iter().filter(|shown| shown.handle == window.handle || (shown.flags & zydra_proto::scene::window_flags::OVERLAY != 0 && shown.place.column == window.handle)) {
                pictured |= restack(frame, WindowKey { source, window: shown.handle }, z::inside(index)).is_some();
            }
            if covered(rect, &frames[index + 1..]) {
                continue;
            }
            seen.insert(window.handle);
            let size = (u32::from(rect.width) * cell.0, u32::from(rect.height) * cell.1);
            let icon = self.icon(mirror, spot.icon);
            let focused = scene.focus == Some(window.handle);
            let hovered = match hovered {
                Some(Hit::Chrome { window: handle, part, .. }) if handle == window.handle => match part {
                    FrameHit::Close => Some(TitleButton::Close),
                    FrameHit::Minimise => Some(TitleButton::Minimise),
                    FrameHit::Maximise => Some(TitleButton::Maximise),
                    FrameHit::Ask => Some(TitleButton::Ask),
                    _ => None,
                },
                _ => None,
            };
            // The cells drew the Ask button where it is granted and fits.
            let ask = frame.hits.has(Hit::Chrome { source, window: window.handle, part: FrameHit::Ask });
            let key = WindowLook { size, cell, title: window.title.clone(), icon: icon.is_some().then_some(spot.icon), focused, maximised, hovered, ask, look };
            let chrome = WindowChrome { size, title_height: cell.1, cell_width: cell.0, title: &window.title, icon: icon.as_ref(), focused, hovered, shadow: !maximised, ask };
            // Its looks kept drawn, as the tiles' chrome (`keep_looks`).
            let mut held: Vec<(Kept<WindowLook>, (u32, u32))> = self.windows.remove(&window.handle).unwrap_or_default();
            held.retain(|(kept, _)| images.contains(kept.key));
            let (kept, origin) = match held.iter().position(|(kept, _)| kept.what == key) {
                Some(index) => held.remove(index),
                None => {
                    let image = window_image(&chrome, &look).map_err(|error| format!("{error:#}"))?;
                    let stored = self.store(&image.frame, images)?;
                    (Kept { what: key.clone(), key: stored }, image.origin)
                }
            };
            held.truncate(KEPT_LOOKS - 1);
            for (other, _) in &held {
                used.insert(other.key);
            }
            // The image reaches whole cells past the frame on every side
            // (its shadow), as the SSH compositor places it.
            let grow = ((origin.0 / cell.0) as u16, (origin.1 / cell.1) as u16);
            let around = Rect {
                left: rect.left - i32::from(grow.0),
                top: rect.top - i32::from(grow.1),
                width: rect.width.saturating_add(2 * grow.0),
                height: rect.height.saturating_add(2 * grow.1),
            };
            place(frame, used, kept.key, around, z::window(index), layer::WINDOW, window.handle);
            held.insert(0, (kept, origin));
            self.windows.insert(window.handle, held);

            // Under Frosted, the title bar's strip of blurred wallpaper,
            // drawn where the window rests (not while it is dragged).
            if look.glass == Glass::Frosted && dragging != Some(window.handle) && rect.left >= 0 && rect.top >= 0 {
                let strip_key = StripKey { window: key, at: (rect.left, rect.top), wallpaper: wallpaper_id.clone() };
                let at = metrics.cells(rect.left, rect.top, u32::from(rect.width), u32::from(rect.height));
                let strip = match self.strips.remove(&window.handle).flatten() {
                    Some(kept) if kept.what == strip_key && images.contains(kept.key) => Some(kept),
                    _ => match title_strip(&wallpaper, at, &chrome, &look).map_err(|error| format!("a title strip: {error:#}"))? {
                        Some(drawn) => Some(Kept { what: strip_key, key: self.store(&drawn, images)? }),
                        None => None,
                    },
                };
                if let Some(strip) = &strip {
                    let bar = Rect { height: 1, ..rect };
                    place(frame, used, strip.key, bar, z::inside(index), layer::TITLE_STRIP, window.handle);
                }
                self.strips.insert(window.handle, strip);
            }

            // A program's picture in the body (a pixel window's, a pane's)
            // covers the window image's stroke: Kitty draws pictures shown
            // through placeholders over every image under the text. The
            // body's stroke goes over the text too, where no window, panel
            // or the dock lies over the body.
            let title = wire::metrics::TITLE_BAR_ROWS;
            let body = Rect { top: rect.top + i32::from(title), height: rect.height.saturating_sub(title), ..rect };
            let dock_top = i32::from(screen.rows.saturating_sub(wire::metrics::DOCK_ROWS));
            let clear = body.height > 0
                && body.top + i32::from(body.height) <= dock_top
                && !frames[index + 1..].iter().any(|above| overlaps(*above, body))
                && !panels.iter().any(|panel| overlaps(*panel, body));
            if pictured && clear {
                let stroke_key = StrokeKey { size, cell, focused, look };
                let kept = match self.strokes.remove(&window.handle) {
                    Some(kept) if kept.what == stroke_key && images.contains(kept.key) => kept,
                    _ => {
                        let drawn = body_stroke(&chrome, &look).map_err(|error| format!("a body stroke: {error:#}"))?;
                        Kept { what: stroke_key, key: self.store(&drawn, images)? }
                    }
                };
                place(frame, used, kept.key, body, z::CHROME_OVER, layer::CHROME, window.handle);
                self.strokes.insert(window.handle, kept);
            }
        }
        self.windows.retain(|handle, _| seen.contains(handle));
        self.strips.retain(|handle, _| seen.contains(handle));
        self.strokes.retain(|handle, _| seen.contains(handle));

        // The cells: which window each shows, back to front.
        let cols = usize::from(screen.cols);
        let mut owner: Vec<Option<usize>> = vec![None; cols * usize::from(screen.rows)];
        for (index, rect) in frames.iter().enumerate() {
            for_cells(*rect, screen, |col, row| owner[row * cols + col] = Some(index));
        }
        let dock_top = i32::from(screen.rows.saturating_sub(wire::metrics::DOCK_ROWS));
        let free = |col: i32, row: i32| !inside_any(col, row, &panels);
        // The wallpaper: the work area's cells no window shows, in the
        // renderer's wallpaper colour (a toast keeps its own). A panel's
        // cells don't count: a docked side chat has more cells than the
        // wallpaper round the windows, and its ground was taken for the
        // wallpaper's, which then stayed in its dark fill.
        let work = |row: i32| row >= i32::from(wire::metrics::TOP_BAR_ROWS) && row < dock_top;
        if let Some(wallpaper_colour) = ground(frame, whole, |col, row| work(row) && owner[row as usize * cols + col as usize].is_none() && free(col, row)) {
            mark_where(frame, whole, |col, row, cell| work(row) && owner[row as usize * cols + col as usize].is_none() && cell.bg == wallpaper_colour && free(col, row));
        }
        let background = rgb(scene.theme.background);
        for (index, ((window, _, rect, _), _)) in windows.iter().zip(&frames).enumerate() {
            let mine = |col: i32, row: i32| owner[row as usize * cols + col as usize] == Some(index) && free(col, row);
            // The title row: the image draws it.
            blank(frame, Rect { height: 1, ..*rect }, mine);
            // The body: a terminal's cells in its default background and
            // the clear columns of its inset; a pixel window's in the
            // renderer's fill, which its picture covers.
            let content = Rect { top: rect.top + 1, height: rect.height.saturating_sub(1), ..*rect };
            let fill = if window.content == Content::Pixels { ground(frame, content, |col, row| mine(col, row) && frame.cell(col, row).is_some_and(|cell| cell.bg != background)) } else { None };
            mark_where(frame, content, |col, row, cell| (cell.bg == background || Some(cell.bg) == fill) && mine(col, row));
        }

        // The top bar's glass, drawn from the wallpaper: its row's text
        // (the renderer's) lies on it.
        let what = (wallpaper_id.clone(), cell, look);
        let kept = self.top_bar.take();
        let kept = self.keep(kept, what, images, || top_bar_glass(&wallpaper, &metrics, &look))?;
        let bar = Rect { left: 0, top: 0, width: screen.cols, height: wire::metrics::TOP_BAR_ROWS };
        place(frame, used, kept.key, bar, z::BARS, layer::TOP_BAR, 0);
        self.top_bar = Some(kept);
        mark_where(frame, bar, |col, row, _| free(col, row));

        // The timeline's sheet, when one is up on glass with its branches:
        // it holds the line.
        let sheet_line = sheet_timeline(scene, mirror);

        // The dock and its icons, the item under the pointer lit, the
        // timeline's line along its top (`Rich.strip`, laid out for its own
        // columns, which the track maps onto its pixels as the guest's hit
        // test does) unless the sheet holds it, risen while the timeline's
        // sheet is open; its rows' cells are blank.
        let items = &cosmoja.dock.items;
        if items.is_empty() {
            self.dock = None;
        } else {
            let hover = match hovered {
                Some(Hit::Dock { item }) => items.iter().position(|entry| entry.id == item),
                _ => None,
            };
            let raised = scene.panels.iter().any(|panel| panel.kind == PanelKind::TIMELINE_SHEET);
            // The sheet holds the line while it is up (`sheet_holds_line` in
            // the guest's `timeline_desktop.rs`).
            let strip = mirror.rich().and_then(|rich| rich.strip.clone()).filter(|strip| strip.columns != 0 && sheet_line.is_none());
            let key = DockKey { wallpaper: wallpaper_id.clone(), cell, look, items: items.clone(), hover, raised, strip };
            let fresh = self.dock.as_ref().is_none_or(|(kept, _)| kept.what != key || !images.contains(kept.key));
            if fresh {
                let icons: Vec<Option<IconFrame>> = items.iter().map(|item| self.icon(mirror, item.icon)).collect();
                let painted: Vec<DockItem<'_>> = items
                    .iter()
                    .zip(&icons)
                    .map(|(item, icon)| DockItem {
                        kind: dock_kind(item.kind),
                        label: &item.title,
                        icon: icon.as_ref(),
                        running: item.running,
                        focused: item.focused,
                        minimised: item.minimised,
                    })
                    .collect();
                let line = key.strip.as_ref().map(timeline_strip);
                let state = DockState { hover, raised, timeline: line.as_ref().zip(key.strip.as_ref().map(|strip| strip.columns)) };
                let (drawn, layout) = dock_image(&wallpaper, &metrics, &painted, &state, &look).map_err(|error| format!("the dock: {error:#}"))?;
                let stored = self.store(&drawn, images)?;
                self.dock = Some((Kept { what: key, key: stored }, layout.image));
            }
            let (kept, area) = self.dock.as_ref().expect("the dock was kept");
            place(frame, used, kept.key, cell_rect(*area, cell), z::BARS, layer::DOCK, 0);
            let rows = Rect { left: 0, top: dock_top, width: screen.cols, height: wire::metrics::DOCK_ROWS };
            blank(frame, rows, free);
        }

        // The snap zone while a window is dragged, with the dragged
        // window's frame cut out: that window shows over it whole.
        let snap = match moving {
            Some(moving) => moving.snap.map(|snap| (snap, moving.window)),
            None => cosmoja.snap.map(|snap| (snap.frame, snap.window)),
        };
        match snap {
            Some((rect, dragged)) => {
                let px = (u32::from(rect.width) * cell.0, u32::from(rect.height) * cell.1);
                let hole = windows.iter().find(|(window, ..)| window.handle == dragged).map(|(_, _, frame, _)| SnapHole {
                    x: i64::from(frame.left - rect.left) * i64::from(cell.0),
                    y: i64::from(frame.top - rect.top) * i64::from(cell.1),
                    width: u32::from(frame.width) * cell.0,
                    height: u32::from(frame.height) * cell.1,
                });
                let kept = self.snap.take();
                let kept = self.keep(kept, (px, look, hole), images, || snap_preview(px.0, px.1, hole, &look))?;
                place(frame, used, kept.key, rect, z::SNAP, layer::SNAP, 0);
                self.snap = Some(kept);
            }
            None => self.snap = None,
        }

        // A glass panel's sheet, drawn from the wallpaper under it where the
        // renderer drew the panel (the drop-down's areas for the Zydra
        // menu): its cells in the panel's own ground show the glass. The
        // timeline's sheet draws its branches and the line on it; their
        // cells are blank.
        let mut sheets = HashSet::new();
        let drawn = frame.panels.clone();
        // The whole screen's glass, blurred once off this thread: a sheet
        // is its crop, finished (a menu's first opening drew its blur here,
        // 20 to 28 ms for a 0.14 Mpx drop-down, 2026-12-14).
        let screen_glass = self.screen_glass(&wallpaper, &wallpaper_id, &look, cell.1);
        for (index, &(id, rect)) in drawn.iter().enumerate() {
            if !LocalPanel::is_glass(local, id) && !scene.panels.iter().any(|panel| panel.id == id && panel.glass) {
                continue;
            }
            let Some(px) = pixel_rect(rect, screen, cell) else { continue };
            // A panel drawn in several areas has a sheet for each.
            let sheet = (id, drawn[..index].iter().filter(|(other, _)| *other == id).count());
            sheets.insert(sheet);
            let timeline = sheet_line.clone().filter(|line| line.panel == id);
            let square = id == zydra_agent_ui::side::SIDE_PANEL;
            let what = SheetKey { wallpaper: wallpaper_id.clone(), rect: (px.x, px.y, px.width, px.height), cell, look, timeline, square };
            let kept = match self.sheets.remove(&sheet) {
                Some(kept) if kept.what == what && images.contains(kept.key) => Some(kept),
                _ => self.sheet_cache.iter().position(|cached| cached.what == what && images.contains(cached.key)).map(|at| self.sheet_cache.remove(at)),
            };
            let content = what.timeline.clone();
            let full = screen_glass.clone();
            let kept = self.keep(kept, what, images, || {
                let (mut spec, base) = match full.as_deref().and_then(|full| cropped_sheet_glass(&wallpaper, full, px, &look, cell.1).transpose()) {
                    Some(cropped) => cropped?,
                    None => sheet_glass(&wallpaper, px, &look, cell.1)?,
                };
                if square {
                    // The side chat: flush with the screen's edge, square,
                    // one hairline on its inner edge, no margin or shadow.
                    spec.corners = CornerMask::boxy(Edges(Edges::RIGHT));
                    spec.radius = 0;
                    return finalize_blurred_panel(base, &spec, &wallpaper, |_| {});
                }
                finish_sheet(base, &spec, &wallpaper, &look, cell, |canvas| {
                    if let Some(timeline) = &content {
                        draw_sheet_timeline(canvas, timeline, rect, px, cell);
                    }
                })
            })?;
            place(frame, used, kept.key, cell_rect(px, cell), z::panel(index), layer::PANEL, id);
            let tree_at = kept.what.timeline.as_ref().map(|timeline| timeline.tree_at);
            self.sheets.insert(sheet, kept);
            let later: Vec<Rect> = drawn[index + 1..].iter().map(|(_, rect)| *rect).collect();
            if let Some(panel_ground) = ground(frame, rect, |col, row| !inside_any(col, row, &later)) {
                mark_where(frame, rect, |col, row, cell| cell.bg == panel_ground && !inside_any(col, row, &later));
            }
            if let Some(tree_at) = tree_at {
                let tree = Rect { left: rect.left + tree_at.left, top: rect.top + tree_at.top, ..tree_at };
                blank(frame, tree, |col, row| !inside_any(col, row, &later));
            }
        }
        // A closed panel's sheet stays for its next opening.
        let closed: Vec<(u32, usize)> = self.sheets.keys().filter(|sheet| !sheets.contains(sheet)).copied().collect();
        for sheet in closed {
            let kept = self.sheets.remove(&sheet).expect("a kept sheet");
            self.sheet_cache.insert(0, kept);
        }
        self.sheet_cache.truncate(SHEET_CACHE);
        used.extend(self.sheet_cache.iter().map(|kept| kept.key));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn tiling(&mut self, frame: &mut Frame, source: SourceId, scene: &SceneSnapshot, mirror: &Mirror, slides: &Slides, hovered: Option<Hit>, pointer: Option<(u16, u16)>, gap: Option<(Gap, bool)>, colors: &Colors, images: &mut ImageStore, used: &mut HashSet<ImageKey>, local: Option<&LocalPanel>) -> Result<(), String> {
        let screen = frame.screen;
        let cell = cell_px(screen);
        let area = AppSize {
            cols: screen.cols,
            rows: screen.rows,
            pixel_width: (u32::from(screen.cols) * cell.0).min(u32::from(u16::MAX)) as u16,
            pixel_height: (u32::from(screen.rows) * cell.1).min(u32::from(u16::MAX)) as u16,
        };
        let panels: Vec<Rect> = frame.panels.iter().map(|(_, rect)| *rect).collect();
        // Each window where it shows while it eases to its place.
        let windows: Vec<std::borrow::Cow<'_, zydra_proto::scene::Window>> = scene.windows.iter().map(|window| slides.shown(window).map_or(std::borrow::Cow::Borrowed(window), std::borrow::Cow::Owned)).collect();
        let contents: Vec<Rect> = windows.iter().map(|window| window.place.rect).collect();
        // The tile under the pointer that is not focused is lifted, its
        // border brighter and a faint veil over its card, as the guest's
        // compositor draws it over SSH (F26); not while a panel is open.
        // A pane's pictures lift the pane.
        let lifted = match hovered {
            Some(Hit::Pane { window, .. } | Hit::Window { window, .. }) => {
                let overlay = scene.windows.iter().find(|shown| shown.handle == window && shown.flags & zydra_proto::scene::window_flags::OVERLAY != 0);
                Some(overlay.map_or(window, |overlay| overlay.place.column))
            }
            _ => None,
        }
        .filter(|window| scene.focus != Some(*window))
        .filter(|_| scene.panels.iter().all(|panel| matches!(panel.kind, PanelKind::STATUS_BAR | PanelKind::TOAST)));
        let mut veiled = false;
        let mut seen = HashSet::new();
        // The windows a pane's pictures (`OVERLAY`) show in: the content's
        // last row is the frame's bottom line, which a program's picture
        // there covered (the owner's `zydra brain`, 2026-12-21).
        let pictured: HashSet<u32> = windows
            .iter()
            .filter(|window| window.flags & zydra_proto::scene::window_flags::OVERLAY != 0)
            .filter(|window| frame.images.iter().any(|placement| placement.source.tile().is_some_and(|(placed, _)| placed == WindowKey { source, window: window.handle })))
            .map(|window| window.place.column)
            .collect();
        for (index, window) in windows.iter().enumerate() {
            // The picture under the chrome; its cells in the renderer's
            // fill show it. A pane's pictures lie in their window's place.
            let owner = (window.flags & zydra_proto::scene::window_flags::OVERLAY != 0).then(|| windows.iter().position(|shown| shown.handle == window.place.column)).flatten();
            let picture = restack(frame, WindowKey { source, window: window.handle }, z::window(owner.unwrap_or(index)));
            if let Some(rect) = picture {
                let free = |col: i32, row: i32| !inside_any(col, row, &panels);
                if let Some(fill) = ground(frame, rect, free) {
                    mark_where(frame, rect, |col, row, cell| cell.bg == fill && free(col, row));
                }
            }
            let Some(chrome) = window.place.chrome else { continue };
            let geometry = chrome_geometry(paint_rect(chrome.tile), area);
            if geometry.width == 0 || geometry.height == 0 {
                continue;
            }
            seen.insert(window.handle);
            let emphasis = if scene.focus == Some(window.handle) {
                Emphasis::Focused
            } else if lifted == Some(window.handle) {
                Emphasis::Hovered
            } else {
                Emphasis::Plain
            };
            let border = chrome_border(colors, emphasis);
            let look = ChromeLook { border, separator: chrome_separator(border, chrome.separator), canvas: colors.canvas(), accent: colors.accent_color(chrome.accent) };
            let rect = Rect { left: geometry.rect.left as i32, top: geometry.rect.top as i32, width: geometry.rect.width, height: geometry.rect.height };
            // The chrome as its strips: a resize draws again only those it
            // changed (a wider tile, its top and bottom), not the whole
            // tile's picture, most of it clear.
            // Over a pixel window's picture, or a pane's, the chrome (its
            // border, rounded corners and title tag) goes over the text, as
            // the guest places it over SSH: Kitty draws a picture shown
            // through placeholders over every image under the text. Not
            // where a panel lies over the tile: the panel's cells would be
            // under it.
            let over = (picture.is_some() || pictured.contains(&window.handle)) && !panels.iter().any(|panel| overlaps(*panel, rect));
            // Boxy hangs a tile's tag inside its top line, over its content
            // (an editor's menu, a browser's reload button). The focused
            // tile, the one being worked in, has none: the status bar
            // names it.
            let tagged = !(matches!(emphasis, Emphasis::Focused) && corner_mask(chrome.corners).is_boxy());
            for (strip, cells, part) in chrome_strips(&geometry, rect) {
                let far = |extent: u32, span: u32| if extent >= 2 * span + 4 * ROUNDED_RADIUS { 0 } else { extent };
                let card = match strip {
                    ChromeStrip::Top | ChromeStrip::Bottom => (geometry.card_width, far(geometry.card_height, part.height)),
                    ChromeStrip::Left | ChromeStrip::Right => (far(geometry.card_width, part.width), geometry.card_height),
                    ChromeStrip::Whole => (geometry.card_width, geometry.card_height),
                };
                let title = if tagged && matches!(strip, ChromeStrip::Top | ChromeStrip::Whole) { window.title.clone() } else { String::new() };
                let what = ChromeKey { strip, part: (part.width, part.height), card, border_y: geometry.border_y, look, corners: chrome.corners, title };
                let held = self.chrome.remove(&(window.handle, strip)).unwrap_or_default();
                let held = self.keep_looks(held, what, KEPT_LOOKS, images, used, || chrome_part(&geometry, look, corner_mask(chrome.corners), if tagged { &window.title } else { "" }, part))?;
                place(frame, used, held[0].key, cells, if over { z::CHROME_OVER } else { z::inside(index) }, layer::CHROME, window.handle);
                self.chrome.insert((window.handle, strip), held);
            }
            if lifted == Some(window.handle) {
                let size = (u32::from(chrome.tile.width) * cell.0, u32::from(chrome.tile.height) * cell.1);
                let what = (size.0, size.1, chrome.corners);
                let held = std::mem::take(&mut self.veil);
                self.veil = self.keep_looks(held, what, KEPT_LOOKS, images, used, || hover_veil(size.0, size.1, corner_mask(chrome.corners), None))?;
                // Over the text: the tile's cells are opaque.
                place(frame, used, self.veil[0].key, chrome.tile, z::VEIL, layer::VEIL, window.handle);
                veiled = true;
            }
            // The tile's border ring and the tag's row above it show the
            // chrome: blank where no window's content or panel lies.
            blank(frame, rect, |col, row| !inside_any(col, row, &contents) && !inside_any(col, row, &panels));
        }
        self.chrome.retain(|(handle, _), _| seen.contains(handle));
        self.placeholder(frame, scene, mirror, slides, area, &panels, images, used)?;
        if !veiled {
            // Kept for the next hover.
            for kept in &self.veil {
                used.insert(kept.key);
            }
        }

        // The gap under the pointer or held by a drag, lit as one shape
        // between its columns, as the guest's gestures light it over SSH.
        let guide = gap.and_then(|(gap, active)| {
            let (before, after) = gaps::sides(scene, windows.iter().map(|window| &**window), gap)?;
            let cells = |tiles: Vec<(Rect, u8)>| tiles.into_iter().map(|(tile, corners)| (paint_rect(tile), corner_mask(corners))).collect();
            GapGuide::new(cells(before), cells(after), false, active, area)
        });
        match guide {
            Some(guide) => {
                let rect = Rect { left: guide.rect.left as i32, top: guide.rect.top as i32, width: guide.rect.width, height: guide.rect.height };
                let accent = rgb(scene.theme.selection);
                let held = std::mem::take(&mut self.guide);
                let size = (u32::from(rect.width) * cell.0, u32::from(rect.height) * cell.1);
                self.guide = self.keep_looks(held, guide.clone(), 2, images, used, || {
                    let mut canvas = Canvas::new(size.0.max(1), size.1.max(1))?;
                    guide.paint(&mut canvas, [accent.r, accent.g, accent.b]);
                    Ok(canvas.into_frame())
                })?;
                place(frame, used, self.guide[0].key, rect, z::GUIDE, layer::GUIDE, 0);
                // The gap's cells show it; the windows' text stays over it.
                blank(frame, rect, |col, row| !inside_any(col, row, &contents) && !inside_any(col, row, &panels));
            }
            None => {
                for kept in &self.guide {
                    used.insert(kept.key);
                }
            }
        }

        // Each glass panel (the menu, the launcher, a dialog) on the glass
        // SSH draws under it ([`overlay_glass`]); the status bar stays
        // opaque, as over SSH. Its cells in the panel's own ground show
        // the glass.
        // Boxy tiles: the panels square too, as the guest draws them.
        let boxy = scene.windows.iter().any(|window| window.place.chrome.is_some_and(|chrome| CornerMask::from_bits(chrome.corners).is_boxy()));
        let canvas = colors.canvas();
        let drawn = frame.panels.clone();
        let mut sheets = HashSet::new();
        // The timeline sheet's tip, drawn beside the pointer.
        let mut tip = None;
        for (index, &(id, rect)) in drawn.iter().enumerate() {
            if !LocalPanel::is_glass(local, id) && !scene.panels.iter().any(|panel| panel.id == id && panel.glass && panel.kind != PanelKind::STATUS_BAR) {
                continue;
            }
            let Some(px) = pixel_rect(rect, screen, cell) else { continue };
            let sheet = (id, drawn[..index].iter().filter(|(other, _)| *other == id).count());
            sheets.insert(sheet);
            // The accent selection on the glass, rounded with its edge, as
            // the guest's `PanelBuilder::select` draws it, and its hairlines
            // (edges, rules, dividers) as `PanelView::paint` draws them.
            let shown = scene.panels.iter().find(|panel| panel.id == id);
            let timeline = shown.is_some_and(|panel| panel.kind == PanelKind::TIMELINE_SHEET);
            let detail = match local.filter(|local| local.id == id) {
                Some(local) => local.detail,
                None => mirror.rich().and_then(|rich| rich.details.iter().find(|detail| detail.panel == id)),
            };
            let decorations = detail.map_or(&[][..], |detail| &detail.decorations[..]);
            // The timeline sheet's branches, drawn on its glass.
            let tree = detail.filter(|_| timeline).and_then(|detail| {
                detail.graphics.iter().find_map(|graphic| match &graphic.graphic {
                    Graphic::Tree(tree) if graphic.cols != 0 && graphic.rows != 0 => {
                        Some((Rect { left: i32::from(graphic.col), top: i32::from(graphic.row), width: graphic.cols, height: graphic.rows }, tree.clone()))
                    }
                    _ => None,
                })
            });
            let selection = decorations.iter().find_map(|decoration| match decoration {
                Decoration::Selection { rect: chosen, tone: Tone::ACCENT, pressed } => Some((*chosen, *pressed)),
                _ => None,
            });
            let [r, g, b] = scene.theme.selection;
            let tinted = selection.map(|(chosen, pressed)| {
                let at = PixelRect::new(u32::from(chosen.left.max(0) as u16) * cell.0, u32::from(chosen.top.max(0) as u16) * cell.1, u32::from(chosen.width) * cell.0, u32::from(chosen.height) * cell.1);
                (at, [r, g, b, if pressed { PRESSED_ALPHA } else { SELECT_ALPHA }], [r, g, b, SELECT_EDGE_ALPHA])
            });
            let (x, y) = (|col: u16| u32::from(col) * cell.0, |row: u16| u32::from(row) * cell.1);
            let lines: Vec<(PixelRect, [u8; 4])> = decorations
                .iter()
                .filter_map(|decoration| match *decoration {
                    Decoration::Edge { row, left, right, color } => Some((PixelRect::new(x(left), y(row), x(right).saturating_sub(x(left)), 1), color)),
                    Decoration::Rule { row, left, right, color } => Some((PixelRect::new(x(left), y(row) + cell.1 / 2, x(right).saturating_sub(x(left)), 1), color)),
                    Decoration::Divider { col, top, bottom, color } => Some((PixelRect::new(x(col) + cell.0 / 2, y(top), 1, y(bottom).saturating_sub(y(top))), color)),
                    _ => None,
                })
                .collect();
            let held = self.tiling_sheets.remove(&sheet).unwrap_or_default();
            let mut glass = std::mem::take(&mut self.glass);
            // The side chat is square and flush in every layout, one hairline
            // on its inner (right) edge; other panels square only beside Boxy
            // tiles.
            let corners = if id == zydra_agent_ui::side::SIDE_PANEL {
                CornerMask::boxy(Edges(Edges::RIGHT))
            } else if boxy {
                CornerMask::boxy(Edges::ROUNDED)
            } else {
                CornerMask::ALL
            };
            let what = ((px.width, px.height), canvas, timeline, corners.bits(), tinted, lines.clone(), tree.clone());
            let looks = self.keep_looks(held, what, SHEET_LOOKS, images, used, || overlay_glass(&mut glass, px.width, px.height, canvas, timeline, corners, tinted, &lines, tree.as_ref(), cell));
            self.glass = glass;
            let looks = looks?;
            place(frame, used, looks[0].key, rect, z::panel(index), layer::PANEL, id);
            self.tiling_sheets.insert(sheet, looks);
            let later: Vec<Rect> = drawn[index + 1..].iter().map(|(_, rect)| *rect).collect();
            // The branches' text substitute and the tip's row give way to
            // the glass's drawing and the tooltip.
            if let Some((at, _)) = &tree {
                blank(frame, Rect { left: rect.left + at.left, top: rect.top + at.top, ..*at }, |col, row| !inside_any(col, row, &later));
            }
            if let Some(text) = shown.and_then(timeline::sheet_tip) {
                blank(frame, Rect { height: 1, ..rect }, |col, row| !inside_any(col, row, &later));
                tip = Some(text);
            }
            // The rules' and dividers' glyphs give way to the hairlines.
            for decoration in decorations {
                let (area, glyph) = match *decoration {
                    Decoration::Rule { row, left, right, .. } => (Rect { left: i32::from(left), top: i32::from(row), width: right.saturating_sub(left), height: 1 }, "\u{2500}"),
                    Decoration::Divider { col, top, bottom, .. } => (Rect { left: i32::from(col), top: i32::from(top), width: 1, height: bottom.saturating_sub(top) }, "\u{2502}"),
                    _ => continue,
                };
                let area = Rect { left: rect.left + area.left, top: rect.top + area.top, ..area };
                for_cells(area, screen, |col, row| {
                    if let Some(cell) = frame.cell_mut(col as i32, row as i32)
                        && cell.text.as_str() == glyph
                    {
                        cell.text = CellText::default();
                    }
                });
            }
            let chosen = selection.map(|(chosen, _)| Rect { left: rect.left + chosen.left, top: rect.top + chosen.top, ..chosen });
            if let Some(panel_ground) = ground(frame, rect, |col, row| !inside_any(col, row, &later) && !chosen.is_some_and(|chosen| inside(col, row, &chosen))) {
                let selected_ground = chosen.and_then(|chosen| frame.cell(chosen.left, chosen.top).map(|cell| cell.bg));
                mark_where(frame, rect, |col, row, cell| {
                    !inside_any(col, row, &later) && (cell.bg == panel_ground || chosen.is_some_and(|chosen| inside(col, row, &chosen) && Some(cell.bg) == selected_ground))
                });
            }
        }
        self.tiling_sheets.retain(|sheet, _| sheets.contains(sheet));
        self.timeline_line(frame, scene, mirror, pointer, images, used)?;
        self.timeline_tip(frame, tip, pointer, images, used)?;
        self.name_outline(frame, scene, mirror, images, used)
    }

    /// While the workspace's name is edited (the status bar holds a caret),
    /// the dashed outline round its segment, up to its arrow, moving two
    /// pixels every [`OUTLINE_STEP`], as the guest draws it over SSH.
    fn name_outline(&mut self, frame: &mut Frame, scene: &SceneSnapshot, mirror: &Mirror, images: &mut ImageStore, used: &mut HashSet<ImageKey>) -> Result<(), String> {
        // The caret in the segment, before its arrow: the name is edited.
        // The Ask line's caret lies past the arrow, and draws none.
        let segment = scene.panels.iter().filter(|panel| panel.kind == PanelKind::STATUS_BAR).find_map(|bar| {
            let caret = bar.caret?;
            let detail = mirror.rich()?.details.iter().find(|detail| detail.panel == bar.id)?;
            let arrow = detail.graphics.iter().find(|graphic| matches!(graphic.graphic, Graphic::Arrow { .. }))?;
            (caret.col < arrow.col).then_some(Rect { left: bar.rect.left, top: bar.rect.top, width: arrow.col + arrow.cols, height: 1 })
        });
        let Some(segment) = segment else {
            self.outline.clear();
            (self.outline_since, self.outline_next) = (None, None);
            return Ok(());
        };
        let now = Instant::now();
        let since = *self.outline_since.get_or_insert(now);
        let steps = (now.duration_since(since).as_millis() / OUTLINE_STEP.as_millis()) as u32;
        let cell = cell_px(frame.screen);
        let size = (u32::from(segment.width) * cell.0, cell.1);
        let [r, g, b, a] = placeholder_color(&colors(&scene.theme));
        let outline = DashedOutline::new(size.0, size.1, 8, 1, [r, g, b, a]);
        // Its steps round the dashes' period, in whole pixels.
        let offset = (steps * 2) % outline.period().round().max(1.0) as u32;
        let held = std::mem::take(&mut self.outline);
        self.outline = self.keep_looks(held, (size, offset, [r, g, b, a]), OUTLINE_LOOKS, images, used, || {
            let mut canvas = Canvas::new(size.0, size.1)?;
            outline.paint(&mut canvas, 0, 0, f64::from(offset));
            Ok(canvas.into_frame())
        })?;
        place(frame, used, self.outline[0].key, segment, z::VEIL, layer::OUTLINE, 0);
        self.outline_next = Some(since + OUTLINE_STEP * (steps + 1));
        Ok(())
    }

    /// The empty workspace's border ring (`render::empty`), its dashes
    /// going round as the guest's Kitty animation runs them: each of its
    /// four strips at each of the [`ANIMATION_FRAMES`] steps is drawn once
    /// and kept while the slot shows, so a step only swaps placements.
    #[allow(clippy::too_many_arguments)]
    fn placeholder(&mut self, frame: &mut Frame, scene: &SceneSnapshot, mirror: &Mirror, slides: &Slides, area: AppSize, panels: &[Rect], images: &mut ImageStore, used: &mut HashSet<ImageKey>) -> Result<(), String> {
        let Some(slot) = empty::slot(mirror, slides) else {
            self.placeholder.clear();
            (self.placeholder_since, self.placeholder_next) = (None, None);
            return Ok(());
        };
        let now = Instant::now();
        let since = *self.placeholder_since.get_or_insert(now);
        let gap = Duration::from_millis(u64::from(FRAME_GAP_MS));
        let still = mirror.rich().is_some_and(|rich| rich.reduced_motion);
        let steps = (now.duration_since(since).as_millis() / gap.as_millis()) as u32;
        let step = if still { 0 } else { steps % ANIMATION_FRAMES };
        self.placeholder_next = (!still).then(|| since + gap * (steps + 1));
        let theme = colors(&scene.theme);
        let key = OutlineKey::new(WorkspacePlaceholder { rect: paint_rect(slot), color: placeholder_color(&theme) }, &theme, area);
        let (cell_width, cell_height) = key.cell;
        let size = (u32::from(slot.width) * cell_width, u32::from(slot.height) * cell_height);
        let offset = key.outline(size.0, size.1).period() * f64::from(step) / f64::from(ANIMATION_FRAMES);
        let (cols, rows) = (i32::from(frame.screen.cols), i32::from(frame.screen.rows.saturating_sub(1)));
        let mut held = std::mem::take(&mut self.placeholder);
        for (index, strip) in key.strips().into_iter().enumerate() {
            // The strip's cells on screen, above the status bar.
            let (left, top) = (slot.left + strip.left as i32, slot.top + strip.top as i32);
            let (right, bottom) = ((left + i32::from(strip.width)).min(cols), (top + i32::from(strip.height)).min(rows));
            let (shown_left, shown_top) = (left.max(0), top.max(0));
            if shown_left >= right || shown_top >= bottom {
                continue;
            }
            let cells = Rect { left: shown_left, top: shown_top, width: (right - shown_left) as u16, height: (bottom - shown_top) as u16 };
            let skip = ((shown_left - left) as u32, (shown_top - top) as u32);
            let what = RingKey { outline: key, strip: index, skip, cells: (cells.width, cells.height), step };
            let x = (strip.left as u32 + skip.0) * cell_width;
            let y = (strip.top as u32 + skip.1) * cell_height;
            held = self.keep_looks(held, what, RING_LOOKS, images, used, || {
                let mut canvas = Canvas::new(u32::from(cells.width) * cell_width, u32::from(cells.height) * cell_height)?;
                key.paint(&mut canvas, size, x, y, offset, true);
                Ok(canvas.into_frame())
            })?;
            place(frame, used, held[0].key, cells, z::PLACEHOLDER, layer::PLACEHOLDER, index as u32);
            // The ring's cells show it, but where a panel lies.
            blank(frame, cells, |col, row| !inside_any(col, row, panels));
        }
        self.placeholder = held;
        Ok(())
    }

    /// The panels' marks ([`Mark`]) where their panel is still on top: each
    /// drawn as the guest draws it (`desktop-paint`'s symbols, key chips and
    /// icons; the phone's code) in the colours its cells end up with, hover
    /// included, over what they show. Their cells are blanked to the
    /// default background, so the picture shows under whatever is drawn
    /// over them later. A mark partly off screen or under something else
    /// keeps its text substitute. `text` is the theme's text colour.
    #[allow(clippy::too_many_arguments)]
    fn marks(&mut self, frame: &mut Frame, mirror: &Mirror, local: Option<&LocalPanel>, text: Rgb, images: &mut ImageStore, used: &mut HashSet<ImageKey>) -> Result<(), String> {
        let cell = cell_px(frame.screen);
        let marks = std::mem::take(&mut frame.marks);
        let mut uses: HashMap<MarkKey, usize> = HashMap::new();
        let mut failed = None;
        for mark in &marks {
            let rect = mark.cells;
            let on_screen = rect.left >= 0 && rect.top >= 0 && rect.left + i32::from(rect.width) <= i32::from(frame.screen.cols) && rect.top + i32::from(rect.height) <= i32::from(frame.screen.rows);
            if rect.width == 0 || rect.height == 0 || !on_screen {
                continue;
            }
            let on_top = (rect.top..rect.top + i32::from(rect.height))
                .flat_map(|row| (rect.left..rect.left + i32::from(rect.width)).map(move |col| (col, row)))
                .all(|(col, row)| matches!(frame.hits.at(col as u16, row as u16).map(|at| at.hit), Some(Hit::Panel { panel, .. }) if panel == mark.panel));
            if !on_top {
                continue;
            }
            let Some(first) = frame.cell(rect.left, rect.top).cloned() else { continue };
            // The ink: a key chip's the theme's text colour, as the guest's
            // (`PanelColors::keycap`); a shape's its substitute's colour (the
            // first cell with text).
            let fg = match mark.shape {
                Shape::Keycap(_) => text,
                _ => (rect.left..rect.left + i32::from(rect.width)).filter_map(|col| frame.cell(col, rect.top)).find(|cell| !cell.text.is_empty() && cell.text.as_str() != " ").map_or(first.fg, |cell| cell.fg),
            };
            let (bg, clear) = (first.bg, first.shows_under());
            let icon = match &mark.shape {
                Shape::Image { image, .. } => {
                    let icon = match local.filter(|local| local.id == mark.panel) {
                        Some(local) => cached_icon(&mut self.local_icons, local.images, *image),
                        None => self.icon(mirror, *image),
                    };
                    match icon {
                        Some(icon) => Some(icon),
                        None => continue,
                    }
                }
                _ => None,
            };
            let pixels = icon.as_ref().map_or(0, |icon| {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                (icon.width, icon.height, &icon.rgba[..]).hash(&mut hasher);
                hasher.finish()
            });
            let what = MarkKey { shape: mark.shape.clone(), size: (rect.width, rect.height), cell, fg, bg, clear, pixels };
            let nth = uses.entry(what.clone()).or_default();
            let kept = self.marks.get(&what).and_then(|keys| keys.get(*nth)).copied().filter(|key| images.contains(*key));
            *nth += 1;
            let key = match kept {
                Some(key) => key,
                None => {
                    let drawn = match mark_picture(&what, icon.as_ref()) {
                        Ok(drawn) => drawn,
                        Err(error) => {
                            failed = Some(format!("a panel's {:?}: {error:#}", mark.shape));
                            continue;
                        }
                    };
                    let key = self.store(&drawn, images)?;
                    let keys = self.marks.entry(what).or_default();
                    keys.retain(|key| images.contains(*key));
                    keys.push(key);
                    key
                }
            };
            place(frame, used, key, rect, z::MARK, layer::MARK, mark.panel);
            blank(frame, rect, |_, _| true);
        }
        self.marks.retain(|_, keys| {
            keys.retain(|key| used.contains(key));
            !keys.is_empty()
        });
        frame.marks = marks;
        failed.map_or(Ok(()), Err)
    }
}

/// [`sheet_glass`] for `rect` of `wallpaper` from `full`, the screen's
/// Frosted glass (straight RGBA, [`Painter::screen_glass`]): its spec as
/// `sheet_glass` makes it, its base the crop. None when `rect` is not on
/// the screen whole.
fn cropped_sheet_glass(wallpaper: &PixelFrame, full: &[u8], rect: PixelRect, look: &Look, cell_height: u32) -> anyhow::Result<Option<(PanelSpec, Canvas)>> {
    let (width, height) = (wallpaper.width(), wallpaper.height());
    let inside = rect.width > 0 && rect.height > 0 && rect.x + rect.width <= width && rect.y + rect.height <= height;
    if !inside || full.len() != width as usize * height as usize * 4 {
        return Ok(None);
    }
    // The spec depends on the rect alone: a one-pixel sheet's blur is cheap.
    let (mut spec, _) = sheet_glass(wallpaper, PixelRect::new(rect.x, rect.y, 1, 1), look, cell_height)?;
    spec.rect = rect;
    let mut base = Vec::with_capacity(rect.width as usize * rect.height as usize * 4);
    for row in rect.y..rect.y + rect.height {
        let start = (row as usize * width as usize + rect.x as usize) * 4;
        base.extend_from_slice(&full[start..start + rect.width as usize * 4]);
    }
    Ok(Some((spec, Canvas::from_rgba(rect.width, rect.height, base)?)))
}

/// The guest compositor's overlay radius and blur (`compositor/mod.rs`).
const OVERLAY_RADIUS: u32 = 10;
const OVERLAY_BLUR_RADIUS: u32 = 24;
/// The guest's selection (`ui/panel.rs`): its radius and tints.
const SELECTION_RADIUS: u32 = 4;
const SELECT_ALPHA: u8 = 64;
const PRESSED_ALPHA: u8 = 110;
const SELECT_EDGE_ALPHA: u8 = 72;

/// The glass SSH draws under a Tiling panel (the guest's `glass_spec`):
/// rounded, tinted towards the canvas, a light border, over what lies
/// under it. Under a panel over terminals that is their ground, the
/// canvas, which is all a local desktop shows; the client has no pixels of
/// the text under the panel to blur. The timeline's sheet (`sheet`) has
/// its own glass, the guest's `sheet_spec`: square, no border (its top
/// hairline is a decoration), its ink-teal frost, and its branches
/// (`tree`: where they lie in the panel's cells, and the drawing).
/// `selection`: the accent selection's pixels, tint and edge; `lines`:
/// the hairlines' pixels and colours.
#[allow(clippy::too_many_arguments)]
fn overlay_glass(
    bases: &mut Vec<GlassBase>,
    width: u32,
    height: u32,
    canvas: [u8; 3],
    sheet: bool,
    corners: CornerMask,
    selection: Option<(PixelRect, [u8; 4], [u8; 4])>,
    lines: &[(PixelRect, [u8; 4])],
    tree: Option<&(Rect, Tree)>,
    cell: (u32, u32),
) -> anyhow::Result<PixelFrame> {
    let spec = if sheet {
        PanelSpec {
            rect: PixelRect::new(0, 0, width, height),
            corners: CornerMask { top_left: false, top_right: false, bottom_right: false, bottom_left: false, edges: Default::default() },
            radius: 0,
            blur_radius: OVERLAY_BLUR_RADIUS,
            damping: sheet_tint(canvas),
            border: [0; 4],
            ground: canvas,
        }
    } else {
        // Rounded, or square as Boxy tiles beside it and the side chat are.
        PanelSpec {
            rect: PixelRect::new(0, 0, width, height),
            corners,
            radius: if corners == CornerMask::ALL { OVERLAY_RADIUS } else { 0 },
            blur_radius: OVERLAY_BLUR_RADIUS,
            damping: glass_tint(canvas),
            border: light_border(canvas),
            ground: canvas,
        }
    };
    // The base is the same for every look of this size and colour: drawn
    // once, then each look starts from a copy of it. The backdrop is the
    // canvas alone, and a blur of one colour is that colour: the glass
    // settles and tints it unblurred (blurring it took 160 ms of the UI
    // thread on the first menu or launcher at 1920x1080).
    let what = (width, height, canvas, sheet, corners.bits());
    match bases.iter().position(|base| base.what == what) {
        Some(index) => {
            let base = bases.remove(index);
            bases.insert(0, base);
        }
        None => {
            let [r, g, b] = canvas;
            let pixels = (width as usize).saturating_mul(height as usize);
            let backdrop = PixelFrame::new(width, height, [r, g, b, u8::MAX].repeat(pixels).into())?;
            bases.insert(0, GlassBase { what, blurred: prepare_blurred_panel(&backdrop, &PanelSpec { blur_radius: 0, ..spec })?, backdrop });
            bases.truncate(GLASS_BASES);
        }
    }
    let base = &bases[0];
    finalize_blurred_panel(base.blurred.clone(), &spec, &base.backdrop, |canvas| {
        for (rect, color) in lines {
            canvas.blend_rect(*rect, *color);
        }
        if let Some((rect, fill, edge)) = selection {
            rounded_selection(canvas, rect, fill, edge, if corners == CornerMask::ALL { SELECTION_RADIUS } else { 0 });
        }
        if let Some((at, tree)) = tree {
            let bottom = (at.top + i32::from(at.height)) * cell.1 as i32;
            draw_branches(canvas, tree, *at, at.left * cell.0 as i32, bottom, cell);
        }
    })
}

/// A Tiling panel's glass blurred, before its edges and content: its size,
/// canvas colour and whether it is the timeline's sheet, the blurred
/// canvas, and the flat backdrop under it.
struct GlassBase {
    what: (u32, u32, [u8; 3], bool, u8),
    blurred: Canvas,
    backdrop: PixelFrame,
}

/// The guest's selection (`PanelBuilder::select`): `fill` inside a
/// rounded rect with a 1 px `edge` along it.
fn rounded_selection(canvas: &mut Canvas, rect: PixelRect, fill: [u8; 4], edge: [u8; 4], radius: u32) {
    let outer = SourceRect { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
    let inner = SourceRect { x: rect.x + 1, y: rect.y + 1, width: rect.width.saturating_sub(2), height: rect.height.saturating_sub(2) };
    let scaled = |[r, g, b, a]: [u8; 4], coverage: u8| [r, g, b, ((u16::from(a) * u16::from(coverage) + 127) / 255) as u8];
    for y in rect.y..(rect.y + rect.height).min(canvas.height()) {
        for x in rect.x..(rect.x + rect.width).min(canvas.width()) {
            let outer = rounded_coverage(outer, radius, CornerMask::ALL, x, y);
            let inner = rounded_coverage(inner, radius.saturating_sub(1), CornerMask::ALL, x, y);
            if inner != 0 {
                canvas.blend(x as i32, y as i32, scaled(fill, inner));
            }
            if outer > inner {
                canvas.blend(x as i32, y as i32, scaled(edge, outer - inner));
            }
        }
    }
}

/// Moves `window`'s picture (the renderer's placement) to `z`;
/// the cells it covers, `None` when the window has none.
/// Whether `a` and `b` share a cell.
fn overlaps(a: Rect, b: Rect) -> bool {
    a.left < b.left + i32::from(b.width) && b.left < a.left + i32::from(a.width) && a.top < b.top + i32::from(b.height) && b.top < a.top + i32::from(a.height)
}

fn restack(frame: &mut Frame, window: WindowKey, z: i8) -> Option<Rect> {
    let mut found = None;
    for placement in &mut frame.images {
        if placement.source.tile().is_some_and(|(placed, _)| placed == window) {
            placement.z = z;
            found = Some(placement.cells);
        }
    }
    found
}

fn place(frame: &mut Frame, used: &mut HashSet<ImageKey>, key: ImageKey, cells: Rect, z: i8, layer: u16, tile: u32) {
    if cells.width == 0 || cells.height == 0 {
        return;
    }
    used.insert(key);
    frame.images.push(Placement { key, cells, z, source: ImageSource::Paint { layer, tile }, rounded: None });
}

/// A mark's picture ([`MarkKey`]): `icon` is an image mark's picture.
fn mark_picture(what: &MarkKey, icon: Option<&IconFrame>) -> anyhow::Result<PixelFrame> {
    let (width, height) = (what.cell.0 * u32::from(what.size.0), what.cell.1 * u32::from(what.size.1));
    let (Rgb { r, g, b }, bg) = (what.fg, what.bg);
    let picture = match &what.shape {
        Shape::Symbol(number) => {
            let icon = symbols::icon(*number, [r, g, b]).ok_or_else(|| anyhow::anyhow!("symbol {number} has no drawing"))?;
            icon_picture(&icon, width, height, false)?
        }
        Shape::Image { round, .. } => icon_picture(icon.ok_or_else(|| anyhow::anyhow!("no picture"))?, width, height, *round)?,
        Shape::Keycap(legend) => {
            // The guest's chip colours (`PanelColors::keycap`) in the ink.
            let graphic = CellGraphic::Keycap { label: legend.as_str().into(), text: [r, g, b, 235], face: [r, g, b, 18], border: [r, g, b, 64] };
            GraphicCell::new(graphic, what.size.0, "", CellStyle::plain([r, g, b], [bg.r, bg.g, bg.b])).raster(what.cell)?
        }
        Shape::Arrow(fill) => GraphicCell::new(CellGraphic::Arrow { fill: *fill }, what.size.0, "", CellStyle::plain([r, g, b], [bg.r, bg.g, bg.b])).raster(what.cell)?,
        Shape::Qr(code) => {
            let ground = if what.clear { [0; 4] } else { [bg.r, bg.g, bg.b, 255] };
            PixelFrame::new(width, height, code.rgba(width, height, ground).into())?
        }
    };
    if what.clear { Ok(picture) } else { on_ground(&picture, bg) }
}

/// `picture` composed over `bg`: opaque.
fn on_ground(picture: &PixelFrame, bg: Rgb) -> anyhow::Result<PixelFrame> {
    let mut canvas = Canvas::new(picture.width(), picture.height())?;
    canvas.fill(PixelRect::new(0, 0, picture.width(), picture.height()), [bg.r, bg.g, bg.b, 255]);
    for (y, row) in picture.rgba().chunks_exact(picture.width() as usize * 4).enumerate() {
        canvas.blend_row(0, y as u32, row);
    }
    Ok(canvas.into_frame())
}

/// The theme as `desktop-paint` takes it: the terminal colours the guest
/// sent, its accents in the workspace accent slots.
pub fn colors(theme: &Theme) -> Colors {
    let mut colors = Colors::from_terminal(theme.foreground, theme.background, theme.palette);
    for (slot, accent) in colors.accents.iter_mut().zip(theme.accents.iter().cycle()) {
        *slot = *accent;
    }
    colors
}

fn glass(glass: wire::Glass) -> Glass {
    match glass {
        wire::Glass::Solid => Glass::Solid,
        wire::Glass::Clear => Glass::Clear,
        wire::Glass::Frosted => Glass::Frosted,
    }
}

/// The timeline's line as `desktop-paint` draws it on the dock.
fn timeline_strip(strip: &Strip) -> TimelineStrip {
    TimelineStrip { pieces: strip.pieces.clone(), played: strip.played, dots: strip.dots.clone(), head: strip.head, colors: strip_colors(strip.colors) }
}

fn strip_colors(colors: zydra_proto::scene::StripColors) -> StripColors {
    StripColors { line: colors.line, branch: colors.branch, played: colors.played, snapshot: colors.snapshot, playhead: colors.playhead, gap: colors.gap }
}

/// `strip` laid out again over `columns`: every position scaled from its
/// own columns, as the web stretches the line onto the sheet.
fn stretched(strip: &Strip, columns: u16) -> TimelineStrip {
    let (from, to) = (u32::from(strip.columns.max(1)) * 8, u32::from(columns) * 8);
    let at = |position: u16| ((u32::from(position) * to + from / 2) / from).min(to) as u16;
    TimelineStrip {
        pieces: strip.pieces.iter().map(|&(start, end)| (at(start), at(end))).collect(),
        played: at(strip.played),
        dots: strip.dots.iter().map(|&dot| at(dot)).collect(),
        head: strip.head.map(at),
        colors: strip_colors(strip.colors),
    }
}

/// The timeline's sheet up on glass with its branches (`Graphic::Tree`):
/// it holds the line, as the guest's `sheet_holds_line` has it over SSH.
fn sheet_timeline(scene: &SceneSnapshot, mirror: &Mirror) -> Option<SheetTimeline> {
    let panel = scene.panels.iter().find(|panel| panel.kind == PanelKind::TIMELINE_SHEET && panel.glass)?;
    let rich = mirror.rich()?;
    let detail = rich.details.iter().find(|detail| detail.panel == panel.id)?;
    let (graphic, tree) = detail.graphics.iter().find_map(|graphic| match &graphic.graphic {
        Graphic::Tree(tree) => Some((graphic, tree)),
        _ => None,
    })?;
    let tree_at = Rect { left: i32::from(graphic.col), top: i32::from(graphic.row), width: graphic.cols, height: graphic.rows };
    (tree_at.width != 0 && tree_at.height != 0).then(|| SheetTimeline {
        panel: panel.id,
        tree_at,
        tree: tree.clone(),
        strip: rich.strip.clone().filter(|strip| strip.columns != 0),
    })
}

/// The sheet's branches and, along their bottom edge, the line at its
/// tallest (the pointer is on the sheet or the dock), stretched over the
/// branches' columns, its bottom on that edge as the SSH compositor places
/// it; on `canvas`, the panel at `panel` (cells) whose pixels are `px`.
fn draw_sheet_timeline(canvas: &mut Canvas, timeline: &SheetTimeline, panel: Rect, px: PixelRect, cell: (u32, u32)) {
    let at = timeline.tree_at;
    let left = (panel.left + at.left) * cell.0 as i32 - px.x as i32;
    let bottom = (panel.top + at.top + i32::from(at.height)) * cell.1 as i32 - px.y as i32;
    let width = u32::from(at.width) * cell.0;
    let level = STRIP_LEVELS - 1;
    draw_branches(canvas, &timeline.tree, at, left, bottom, cell);
    if let Some(strip) = &timeline.strip {
        let line = level_height(level, cell.1).min(cell.1);
        let margin = sheet_knob_margin(cell.1, line);
        let Ok(mut drawn) = Canvas::new(width, line + 2 * margin) else { return };
        draw_sheet_line(&mut drawn, cell, margin, &stretched(strip, at.width));
        blit(canvas, &drawn, left, bottom - (line + margin) as i32);
    }
}

/// The timeline's branches (`Graphic::Tree`) covering `at` (cells: their
/// columns and rows) as `desktop-paint` draws them for the guest, with the
/// line at its tallest (the sheet is up); on `canvas` with their left edge
/// at pixel `left` and their bottom edge, where they join the line, at
/// pixel `bottom`.
fn draw_branches(canvas: &mut Canvas, tree: &Tree, at: Rect, left: i32, bottom: i32, cell: (u32, u32)) {
    let width = u32::from(at.width) * cell.0;
    let level = STRIP_LEVELS - 1;
    let limbs = tree
        .limbs
        .iter()
        .map(|limb| Limb {
            x: limb.x,
            from: limb.from,
            to: limb.to,
            bend: limb.bend,
            end: limb.end,
            pieces: limb.pieces.clone(),
            dots: limb.dots.clone(),
            played: limb.played,
            head: limb.head,
            lit: limb.lit,
        })
        .collect();
    let tree = TimelineTree { columns: at.width, rows: at.height, level: level as u8, limbs, colors: strip_colors(tree.colors) };
    for row in 0..at.height {
        let Ok(mut drawn) = Canvas::new(width, cell.1) else { return };
        draw_tree_row(&mut drawn, cell, &tree, row);
        blit(canvas, &drawn, left, bottom - (i32::from(row) + 1) * cell.1 as i32);
    }
}

/// `source` blended onto `canvas` with its top-left pixel at `x`, `y`.
fn blit(canvas: &mut Canvas, source: &Canvas, x: i32, y: i32) {
    let Ok(x) = u32::try_from(x) else { return };
    let pixels = source.to_straight();
    for (index, row) in pixels.chunks_exact(source.width() as usize * 4).enumerate() {
        if let Ok(y) = u32::try_from(y + index as i32) {
            canvas.blend_row(x, y, row);
        }
    }
}

fn dock_kind(kind: wire::DockKind) -> DockKind {
    match kind {
        wire::DockKind::WINDOW => DockKind::Window,
        wire::DockKind::LAUNCHER | wire::DockKind::WELCOME => DockKind::Launcher,
        wire::DockKind::GROUP => DockKind::Group,
        wire::DockKind::MAILBOX => DockKind::Mailbox,
        _ => DockKind::Pinned,
    }
}

fn rgb([r, g, b]: zydra_proto::Rgb) -> Rgb {
    Rgb { r, g, b }
}

/// One cell's size in pixels, the guest's 8x16 when the terminal said none.
pub fn cell_px(screen: Screen) -> (u32, u32) {
    match (screen.cell_width, screen.cell_height) {
        (0, _) | (_, 0) => FALLBACK_CELL,
        (width, height) => (u32::from(width), u32::from(height)),
    }
}

fn paint_rect(rect: Rect) -> zydra_desktop_paint::layout::Rect {
    zydra_desktop_paint::layout::Rect::new(rect.left as isize, rect.top as isize, rect.width, rect.height)
}

/// The cells a pixel rectangle on the grid covers.
fn cell_rect(rect: PixelRect, cell: (u32, u32)) -> Rect {
    Rect { left: (rect.x / cell.0) as i32, top: (rect.y / cell.1) as i32, width: (rect.width / cell.0) as u16, height: (rect.height / cell.1) as u16 }
}

/// `rect`'s part on the screen in pixels, None when none of it is.
fn pixel_rect(rect: Rect, screen: Screen, cell: (u32, u32)) -> Option<PixelRect> {
    let left = rect.left.max(0);
    let top = rect.top.max(0);
    let right = (rect.left + i32::from(rect.width)).min(i32::from(screen.cols));
    let bottom = (rect.top + i32::from(rect.height)).min(i32::from(screen.rows));
    (left < right && top < bottom).then(|| PixelRect::new(left as u32 * cell.0, top as u32 * cell.1, (right - left) as u32 * cell.0, (bottom - top) as u32 * cell.1))
}

fn inside(col: i32, row: i32, rect: &Rect) -> bool {
    (rect.left..rect.left + i32::from(rect.width)).contains(&col) && (rect.top..rect.top + i32::from(rect.height)).contains(&row)
}

fn inside_any(col: i32, row: i32, rects: &[Rect]) -> bool {
    rects.iter().any(|rect| inside(col, row, rect))
}

/// Calls `visit` with the column and row of each cell of `rect` on screen.
fn for_cells(rect: Rect, screen: Screen, mut visit: impl FnMut(usize, usize)) {
    let (left, top) = (rect.left.max(0), rect.top.max(0));
    let right = (rect.left + i32::from(rect.width)).min(i32::from(screen.cols));
    let bottom = (rect.top + i32::from(rect.height)).min(i32::from(screen.rows));
    for row in top..bottom {
        for col in left..right {
            visit(col as usize, row as usize);
        }
    }
}

/// Whether `frame` lies wholly inside the body of one of the windows
/// `above` it, below its title bar (which Clear and Frosted show through):
/// then it shows nothing and gets no image.
fn covered(frame: Rect, above: &[Rect]) -> bool {
    let title = i32::from(wire::metrics::TITLE_BAR_ROWS);
    above.iter().any(|body| {
        frame.left >= body.left
            && frame.top >= body.top + title
            && frame.left + i32::from(frame.width) <= body.left + i32::from(body.width)
            && frame.top + i32::from(frame.height) <= body.top + i32::from(body.height)
    })
}

/// Blanks the cells of `rect` where `keep` holds, to the default
/// background: an image draws what they showed.
fn blank(frame: &mut Frame, rect: Rect, keep: impl Fn(i32, i32) -> bool) {
    for_cells(rect, frame.screen, |col, row| {
        let (col, row) = (col as i32, row as i32);
        if keep(col, row)
            && let Some(cell) = frame.cell_mut(col, row)
        {
            *cell = Cell { text: CellText::default(), fg: cell.fg, bg: cell.bg, attrs: DEFAULT_BG, link: None };
        }
    });
}

/// Gives the cells of `rect` where `show` holds the default background.
fn mark_where(frame: &mut Frame, rect: Rect, show: impl Fn(i32, i32, &Cell) -> bool) {
    for_cells(rect, frame.screen, |col, row| {
        let (col, row) = (col as i32, row as i32);
        if let Some(cell) = frame.cell_mut(col, row)
            && show(col, row, cell)
        {
            cell.attrs |= DEFAULT_BG;
        }
    });
}

/// The background most of `rect`'s cells where `count` holds have.
fn ground(frame: &Frame, rect: Rect, count: impl Fn(i32, i32) -> bool) -> Option<Rgb> {
    let mut counts: HashMap<Rgb, usize> = HashMap::new();
    for_cells(rect, frame.screen, |col, row| {
        let (col, row) = (col as i32, row as i32);
        if count(col, row)
            && let Some(cell) = frame.cell(col, row)
        {
            *counts.entry(cell.bg).or_default() += 1;
        }
    });
    counts.into_iter().max_by_key(|(_, count)| *count).map(|(bg, _)| bg)
}

/// `frame` as a PNG, fast compression: Kitty decodes it.
pub fn encode_png(frame: &PixelFrame) -> Result<Vec<u8>, String> {
    encode_rgba(frame.rgba(), frame.width(), frame.height())
}

/// RGBA as a PNG for a terminal on this computer to decode: the `Up`
/// filter and fdeflate's fastest mode (`Compression::Fastest`). `Fast`
/// chose a filter per row by trying all five, which was 78% of the
/// client's CPU on an animated window (LocalPerf's profile, 2026-12-14).
pub fn encode_rgba(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::with_capacity(rgba.len() / 4);
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fastest);
    let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
    writer.write_image_data(rgba).map_err(|error| error.to_string())?;
    writer.finish().map_err(|error| error.to_string())?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Tiling glass skips the blur of its flat backdrop: it comes out
    /// as the blurred one does.
    #[test]
    fn a_flat_backdrops_glass_is_its_blurred_glass() {
        for canvas in [[0, 0, 0], [0x00, 0x2b, 0x36], [0xfd, 0xf6, 0xe3]] {
            let (width, height) = (300, 180);
            let spec = PanelSpec {
                rect: PixelRect::new(0, 0, width, height),
                corners: CornerMask::ALL,
                radius: OVERLAY_RADIUS,
                blur_radius: OVERLAY_BLUR_RADIUS,
                damping: glass_tint(canvas),
                border: light_border(canvas),
                ground: canvas,
            };
            let [r, g, b] = canvas;
            let backdrop = PixelFrame::new(width, height, [r, g, b, u8::MAX].repeat((width * height) as usize).into()).unwrap();
            let blurred = finalize_blurred_panel(prepare_blurred_panel(&backdrop, &spec).unwrap(), &spec, &backdrop, |_| {}).unwrap();
            let ours = overlay_glass(&mut Vec::new(), width, height, canvas, false, CornerMask::ALL, None, &[], None, (10, 20)).unwrap();
            let most = blurred.rgba().iter().zip(ours.rgba().iter()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(most <= 1, "{canvas:?}: off by {most}");
        }
    }

    /// The timeline's sheet under Tiling has the guest's `sheet_spec`
    /// glass (square, no border, its own tint), and its branches drawn on
    /// it, joining its bottom edge.
    #[test]
    fn the_timeline_sheet_is_square_frost_with_its_branches_on_it() {
        let canvas = [0, 0, 0];
        let (width, height) = (400, 120);
        let spec = PanelSpec {
            rect: PixelRect::new(0, 0, width, height),
            corners: CornerMask { top_left: false, top_right: false, bottom_right: false, bottom_left: false, edges: Default::default() },
            radius: 0,
            blur_radius: OVERLAY_BLUR_RADIUS,
            damping: sheet_tint(canvas),
            border: [0; 4],
            ground: canvas,
        };
        let backdrop = PixelFrame::new(width, height, [0, 0, 0, u8::MAX].repeat((width * height) as usize).into()).unwrap();
        let blurred = finalize_blurred_panel(prepare_blurred_panel(&backdrop, &spec).unwrap(), &spec, &backdrop, |_| {}).unwrap();
        let plain = overlay_glass(&mut Vec::new(), width, height, canvas, true, CornerMask::ALL, None, &[], None, (10, 20)).unwrap();
        let most = blurred.rgba().iter().zip(plain.rgba().iter()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(most <= 1, "off by {most}");
        // A corner pixel is the frost, not cut round as a menu's glass is.
        assert_eq!(plain.rgba()[3], blurred.rgba()[3]);
        assert_ne!(plain.rgba()[3], 0);
        // One branch from 2 columns in, up one lane, along to column 30.
        let colors = zydra_proto::scene::StripColors { line: [200; 3], branch: [200; 3], played: [80, 160, 255], snapshot: [255, 190, 60], playhead: [255; 3], gap: [120; 3] };
        let limb = zydra_proto::scene::Limb { x: 16, from: 0, to: 16, bend: 40, end: 240, pieces: vec![(16, 240)], dots: vec![], played: 16, head: None, lit: false };
        let tree = Tree { limbs: vec![limb], colors };
        let at = Rect { left: 0, top: 3, width: 40, height: 3 };
        let drawn = overlay_glass(&mut Vec::new(), width, height, canvas, true, CornerMask::ALL, None, &[], Some(&(at, tree)), (10, 20)).unwrap();
        let differs = |y: u32| (0..width).any(|x| {
            let index = ((y * width + x) * 4) as usize;
            drawn.rgba()[index..index + 4] != plain.rgba()[index..index + 4]
        });
        assert!((60..120).any(differs), "the branch is drawn in the tree's rows");
        assert!(!(0..60).any(differs), "nothing above them");
    }
}
