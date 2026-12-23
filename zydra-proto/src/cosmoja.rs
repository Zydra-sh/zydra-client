// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja: the floating desktop layout, on the wire and in cells.
//!
//! A client that offered [`crate::Capability::COSMOJA`] (and
//! `RICH_SCENE`, which Cosmoja builds on) gets `Scene::CosmojaSnapshot` in
//! place of `Scene::RichSnapshot` and `SceneOp::Cosmoja` ops in deltas. It
//! sends `InputEvent::Cosmoja` only after the `Welcome` granted
//! [`crate::Capability::COSMOJA_INPUT`], which the host's relay grants
//! itself, as it grants `LAUNCHER_INPUT`.
//!
//! The geometry is the guest's. Every window's place is stored in
//! thousandths of the work area (the screen minus the top bar and the dock)
//! and each renderer quantises it with [`frame_rect`], so the SSH
//! compositor, the web app and the guest's hit tests agree to the cell.
//! [`metrics`] holds the chrome sizes all three use.
//!
//! The interaction rules are here too, so a client predicts what the guest
//! will decide: [`snap`] (snap zones, alignment, shared edges, where a new
//! window goes), [`drag`] (where a drag puts a window and what it drops
//! into) and the size rules [`clamp`], [`min_size`] and [`keep_size`].

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::common::Rect;
use crate::scene::{Rich, SceneSnapshot, Tone};

pub mod drag;
pub mod snap;

/// Chrome sizes in cells, shared by the guest's hit tests, the SSH
/// compositor and the web app.
pub mod metrics {
    /// The title bar above a window's content.
    pub const TITLE_BAR_ROWS: u16 = 1;
    /// The top bar across the top of the screen.
    pub const TOP_BAR_ROWS: u16 = 1;
    /// The Zydra menu at the top bar's left: its first this many columns
    /// open the menu.
    pub const TOP_BAR_MENU_COLS: u16 = 8;
    /// The dock along the bottom of the screen.
    pub const DOCK_ROWS: u16 = 2;
    /// The margin every window keeps from the screen's sides, the top bar,
    /// the dock and its neighbours ([`super::frame_halves`]): one column
    /// across and half a row down, about equal in pixels on a cell twice
    /// as tall as wide. Whole cells ([`super::frame_rect`]) round the half
    /// row up to a whole one, so frames never touch there either.
    pub const GAP_COLS: u16 = 1;
    pub const GAP_HALF_ROWS: u16 = 1;
    /// The title bar's buttons: close, minimise, maximise, from the left,
    /// one cell each with one cell between, the first at this column of
    /// the frame.
    pub const FIRST_BUTTON_COL: u16 = 1;
    pub const BUTTON_STRIDE: u16 = 2;
    /// The Ask button (`Capability::ASK_BUTTON`): one cell this many
    /// columns in from the frame's right edge, mirroring the close button.
    pub const ASK_FROM_RIGHT: u16 = 2;
    /// One dock item: an icon two rows tall and this many columns wide,
    /// with [`DOCK_ITEM_GAP`] columns between items. A separator between
    /// groups is drawn on the line between a gap's two columns, so it has
    /// one column on either side. The item's cells are its hover and click
    /// square; renderers inset the icon inside them.
    pub const DOCK_ITEM_COLS: u16 = 4;
    pub const DOCK_ITEM_GAP: u16 = 2;
    /// The dock's shelf reaches this many columns past its first and last
    /// item ([`super::dock_shelf_rect`]).
    pub const DOCK_SHELF_PAD: u16 = 1;
    /// A window edge within this many cells of a screen edge or of a
    /// neighbour's edge snaps to it while dragging.
    pub const SNAP_CELLS: u16 = 2;
    /// The smallest frame, title bar included.
    pub const MIN_FRAME_COLS: u16 = 12;
    pub const MIN_FRAME_ROWS: u16 = 4;
}

/// The thousandths the work area spans on each axis.
pub const SCALE: u16 = 1000;

/// Which layout the desktop uses. Unknown values read as `TILING`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct LayoutMode(pub u8);

impl LayoutMode {
    pub const TILING: Self = Self(0);
    pub const COSMOJA: Self = Self(1);
}

/// A window's place in thousandths of the work area: its frame, title bar
/// included. `x` and `y` may be negative or past [`SCALE`] for a window
/// dragged partly off screen; the guest keeps some of it on screen.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    pub x: i16,
    pub y: i16,
    pub w: u16,
    pub h: u16,
}

impl Geometry {
    pub const FULL: Self = Self { x: 0, y: 0, w: SCALE, h: SCALE };

    pub fn right(&self) -> i32 {
        i32::from(self.x) + i32::from(self.w)
    }

    pub fn bottom(&self) -> i32 {
        i32::from(self.y) + i32::from(self.h)
    }
}

/// A window's state. Unknown values read as `NORMAL`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct WindowState(pub u8);

impl WindowState {
    pub const NORMAL: Self = Self(0);
    pub const MAXIMISED: Self = Self(1);
    /// Not drawn; it lives in the dock.
    pub const MINIMISED: Self = Self(2);
}

/// Everything Cosmoja adds to a scene.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Cosmoja {
    pub layout: Layout,
    /// One per scene window while the layout is `COSMOJA`, none under
    /// `TILING`.
    pub windows: Vec<CosmojaWindow>,
    pub top_bar: TopBar,
    pub dock: Dock,
    /// The zone that lights up while a window is dragged.
    pub snap: Option<SnapPreview>,
}

/// A `COSMOJA` client's snapshot, in place of `Scene::RichSnapshot`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CosmojaSnapshot {
    pub scene: SceneSnapshot,
    pub rich: Rich,
    pub cosmoja: Cosmoja,
    /// The user's wallpaper picture, when the layout shows it.
    pub picture: Option<Picture>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub mode: LayoutMode,
    /// The screen minus the top bar and the dock, in screen cells. Under
    /// `TILING` it is the whole screen.
    pub work_area: Rect,
    pub wallpaper: Wallpaper,
    /// The account's Settings choice for the top bar, dock and title bars.
    pub glass: Glass,
    /// The built-in wallpapers Settings offers, in its order. `user` is not
    /// among them; Settings adds it while `picture` is set.
    pub wallpapers: Vec<WallpaperChoice>,
    /// The user's own picture as chosen in Settings, a path inside the
    /// home (`~/Pictures/beach.jpg`), or empty for none.
    pub picture: String,
    /// The layout the web app shows when it is the most recent client: its
    /// choice made with `CosmojaInput::Layout`, else its default. The guest
    /// always sends it; a client that gets None shows `COSMOJA`. `mode` is
    /// the one layout the desktop shows now, the choice of the client that
    /// attached or gave input most recently.
    pub client_mode: Option<LayoutMode>,
    /// Why the last `CosmojaInput::WallpaperPicture` was refused, one
    /// sentence for Settings to show under the path; empty otherwise. It
    /// clears when a picture is taken or another is asked for.
    pub picture_error: String,
}

/// A built-in wallpaper Settings offers.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct WallpaperChoice {
    /// What `Wallpaper.id` and `CosmojaInput::Wallpaper` name it by: the
    /// file stem the guest's wallpaper package installs (`jacaranda`).
    pub id: String,
    pub title: String,
}

/// How Cosmoja's chrome lies over the wallpaper: Settings' "Transparency"
/// off is `Solid`, on is `Clear`, on with "Frosted" is `Frosted` (the
/// wallpaper blurred under it). Records from before the choice read as
/// `Clear`. Both clients draw what it says.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Glass {
    Solid,
    #[default]
    Clear,
    Frosted,
}

/// The picture behind the windows.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Wallpaper {
    /// A built-in picture's name (`jacaranda`, the file stem the guest's
    /// wallpaper package installs), `user` for the picture the user chose
    /// in Settings, or empty for the theme's plain background.
    pub id: String,
    /// The dark variant, which the guest picks from the theme.
    pub dark: bool,
    /// For `user`: the id of the [`Picture`] the client holds of it (sent
    /// before the layout that names it); 0 while there is none (the
    /// picture failed to load) and for every built-in one.
    pub image: u32,
}

/// The user's wallpaper picture as a client that draws it gets it once:
/// an encoded image file (JPEG), its long side at most
/// [`PICTURE_LONG_SIDE`] pixels, at most [`MAX_PICTURE_DATA`] bytes. The
/// client decodes it itself and cover-fits it like a built-in one.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Picture {
    /// Nonzero, a hash of `data`: a client may keep the decoded picture
    /// by it across snapshots.
    pub id: u32,
    #[serde(with = "crate::common::bytes")]
    pub data: Vec<u8>,
}

/// The longest side of a [`Picture`] the guest sends.
pub const PICTURE_LONG_SIDE: u32 = 2560;
/// The most bytes of a [`Picture`]'s file.
pub const MAX_PICTURE_DATA: usize = 3 << 20;

/// A window's Cosmoja place. Its title and app are the scene window's.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CosmojaWindow {
    /// The scene window's handle.
    pub handle: u32,
    pub geometry: Geometry,
    /// The geometry quantised to screen cells ([`frame_rect`]), title bar
    /// included. The scene window's `Place.rect` is the content under the
    /// title bar.
    pub frame: Rect,
    /// Stacking order within its workspace row, 0 at the back.
    pub z: u32,
    pub state: WindowState,
    /// Windows with the same nonzero group share edges and resize
    /// together.
    pub group: u32,
    /// The app's icon, an image id of the rich scene, or 0 for none.
    pub icon: u32,
}

/// What the top bar shows, left to right.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TopBar {
    /// The focused app's name.
    pub app: String,
    /// The status items on the right, left to right.
    pub items: Vec<TopBarItem>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TopBarItem {
    pub kind: TopBarKind,
    pub text: String,
    pub tone: Tone,
    /// A click on it sends `CosmojaInput::TopBar` with this id; 0 is not
    /// clickable.
    pub action: u32,
}

/// Unknown kinds are drawn as their text.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct TopBarKind(pub u8);

impl TopBarKind {
    pub const TEXT: Self = Self(0);
    /// The agent status dot.
    pub const AGENT: Self = Self(1);
    pub const PORTS: Self = Self(2);
    pub const RECORDING: Self = Self(3);
    /// Round trip time and signal.
    pub const PING: Self = Self(4);
    pub const UPDATE: Self = Self(5);
    pub const CLOCK: Self = Self(6);
}

/// The top bar's Zydra menu at the left: `CosmojaInput::TopBar` with this
/// action opens it.
pub const TOP_BAR_MENU: u32 = 1;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Dock {
    /// Pinned apps, then running windows, then the launcher.
    pub items: Vec<DockItem>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DockItem {
    /// `CosmojaInput::Dock` names it.
    pub id: u32,
    pub kind: DockKind,
    /// The window it stands for, 0 for a pinned app that is not running
    /// and for the launcher.
    pub window: u32,
    pub title: String,
    /// An image id of the rich scene, or 0 for none.
    pub icon: u32,
    /// It has a window open (the dot under it).
    pub running: bool,
    pub focused: bool,
    pub minimised: bool,
}

/// Unknown kinds are drawn as `APP`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct DockKind(pub u8);

impl DockKind {
    /// A pinned app, running or not.
    pub const APP: Self = Self(0);
    /// A running window of an app that is not pinned.
    pub const WINDOW: Self = Self(1);
    pub const LAUNCHER: Self = Self(2);
    /// Several running windows in one entry (one app's, or "+n more"):
    /// a click while it is focused focuses its next window instead of
    /// minimising, so a viewer predicts no minimise for it.
    pub const GROUP: Self = Self(3);
    /// A demo's "Launch" button: the welcome card's grid of things to
    /// launch opens again. Older viewers draw an unknown kind as an app
    /// named by its title, whose click still opens the card.
    pub const WELCOME: Self = Self(4);
    /// The desktop's mailbox: `title` says how many mails are unread,
    /// `running` that some are; its click opens the mailbox. Older viewers
    /// draw it as an app named by its title, whose click still opens it.
    pub const MAILBOX: Self = Self(5);
}

/// Where a dragged window lands if it is dropped now.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SnapPreview {
    pub window: u32,
    pub zone: SnapZone,
    pub geometry: Geometry,
    /// The geometry quantised to screen cells.
    pub frame: Rect,
}

/// Unknown zones are drawn as `NEIGHBOUR`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct SnapZone(pub u8);

impl SnapZone {
    pub const LEFT: Self = Self(0);
    pub const RIGHT: Self = Self(1);
    pub const TOP_LEFT: Self = Self(2);
    pub const TOP_RIGHT: Self = Self(3);
    pub const BOTTOM_LEFT: Self = Self(4);
    pub const BOTTOM_RIGHT: Self = Self(5);
    pub const MAXIMISE: Self = Self(6);
    /// Beside a neighbour: an edge aligns to another window's edge.
    pub const NEIGHBOUR: Self = Self(7);
}

/// Cosmoja's scene changes, in a `SceneOp::Cosmoja`. A client holds them
/// only next to a scene that came as a `CosmojaSnapshot`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum CosmojaOp {
    Layout(Layout),
    /// Insert, or replace the one with the same handle. Ignored for a
    /// handle the scene does not hold; a window's removal from the scene
    /// removes it.
    Window(CosmojaWindow),
    /// Drop a window's Cosmoja place, as after a switch to `TILING`.
    RemoveWindow(u32),
    TopBar(TopBar),
    Dock(Dock),
    Snap(Option<SnapPreview>),
    /// The user's wallpaper picture, replacing the one held; it comes
    /// before the `Layout` whose `Wallpaper.image` names it.
    Picture(Picture),
}

/// Input for the chrome a client draws itself, in an
/// `InputEvent::Cosmoja`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum CosmojaInput {
    /// A title bar button or a click on a window.
    Window { window: u32, action: WindowAction },
    /// A title bar or edge drag, sent at most every 50 ms while dragging
    /// and once at the end.
    Drag(Drag),
    /// A click on a dock item, by id.
    Dock { item: u32 },
    /// A click on a top bar item, by action.
    TopBar { action: u32 },
    /// Settings' Layout row: sets the sending client kind's preference and
    /// switches the desktop to it.
    Layout(LayoutMode),
    /// Settings' Transparency and Frosted rows.
    Glass(Glass),
    /// Settings' Wallpaper row: a `Layout.wallpapers` id, `user` for the
    /// picture in `Layout.picture`, or empty for none. Unknown ids are
    /// dropped.
    Wallpaper { id: String },
    /// Settings' "Picture from the home": a path inside the home, absolute
    /// or relative to it. The guest takes it only for a JPEG, PNG or WebP
    /// file of at most [`MAX_PICTURE_BYTES`] and [`MAX_PICTURE_PIXELS`]
    /// pixels that stays inside the home
    /// with symlinks resolved, then shows it as the `user` wallpaper.
    WallpaperPicture { path: String },
    /// The pointer is on the dock or the timeline sheet above it (`true`),
    /// or left them (`false`, which a client sends 300 ms after leaving):
    /// the guest raises or lowers the timeline sheet over the dock.
    Timeline { open: bool },
}

/// The largest user picture file the guest reads for the wallpaper, and
/// the most pixels it decodes of one.
pub const MAX_PICTURE_BYTES: u64 = 40 << 20;
pub const MAX_PICTURE_PIXELS: u64 = 64_000_000;
/// The longest `WallpaperPicture` path and `Wallpaper` id, in bytes.
pub const MAX_PICTURE_PATH: usize = 4096;

/// What a click on a window's chrome asks. Unknown actions are dropped.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct WindowAction(pub u8);

impl WindowAction {
    pub const FOCUS: Self = Self(0);
    pub const CLOSE: Self = Self(1);
    pub const MINIMISE: Self = Self(2);
    pub const MAXIMISE: Self = Self(3);
    /// Back from maximised or minimised.
    pub const RESTORE: Self = Self(4);
    /// Maximise a normal window, restore a maximised one: a double click
    /// on the title bar.
    pub const TOGGLE_MAXIMISE: Self = Self(5);
    /// The window's menu: Fullscreen, Close, Kill app, Restart app, Move to
    /// another workspace (a right-click on the title bar). A desktop from
    /// before it ignores it.
    pub const MENU: Self = Self(6);
    /// The prompt box on this window (the title bar's Ask button, granted
    /// `Capability::ASK_BUTTON`). A desktop from before it ignores it.
    pub const ASK: Self = Self(7);
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Drag {
    pub window: u32,
    /// [`edges`] bits being resized, or 0 for a move by the title bar.
    pub edges: u8,
    /// Where the client shows the window now, in thousandths of the work
    /// area.
    pub geometry: Geometry,
    /// The pointer, in thousandths of the work area (it picks the snap
    /// zone).
    pub pointer: Point,
    pub phase: DragPhase,
}

/// A point in thousandths of the work area; off the work area is allowed.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: i16,
    pub y: i16,
}

/// Unknown phases are dropped.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct DragPhase(pub u8);

impl DragPhase {
    /// The pointer moved; the guest answers with a snap preview.
    pub const MOVING: Self = Self(0);
    /// The button came up: the guest snaps or places the window.
    pub const DONE: Self = Self(1);
    /// Escape: the window goes back to where the drag began.
    pub const CANCEL: Self = Self(2);
}

pub mod edges {
    pub const LEFT: u8 = 1;
    pub const TOP: u8 = 2;
    pub const RIGHT: u8 = 4;
    pub const BOTTOM: u8 = 8;
    pub const ALL: u8 = 15;
}

/// The work area of a screen: below the top bar, above the dock.
pub fn work_area(cols: u16, rows: u16) -> Rect {
    let top = metrics::TOP_BAR_ROWS.min(rows);
    let height = rows.saturating_sub(metrics::TOP_BAR_ROWS + metrics::DOCK_ROWS);
    Rect { left: 0, top: i32::from(top), width: cols, height }
}

/// A frame in half cells on both axes, absolute on the screen: columns
/// `left / 2 .. right / 2` and rows `top / 2 .. bottom / 2`. What a client
/// that draws in pixels places the frame at ([`frame_halves`]).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct HalfRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// One axis of [`frame_halves`], in half cells from the work area's start:
/// thousandths `from..to` of `len` cells, rounded half up to whole cells,
/// then the gap (`gap` half cells) taken off the far end, and off the near
/// end too where it rounds onto the work area's edge. At least one cell.
fn quantise(from: i32, to: i32, len: u16, gap: i32) -> (i32, i32) {
    let len = i32::from(len);
    let scale = i32::from(SCALE);
    let cell = |at: i32| (at * len + scale / 2).div_euclid(scale);
    // By the cell the start rounds to, not by the thousandth (a 4 px drag
    // once left y at 5 of 1000, still the edge's cell, and the frame
    // lost its gap there and grew under the top bar).
    let start = 2 * cell(from) + if cell(from) <= 0 { gap } else { 0 };
    let end = 2 * cell(to) - gap;
    (start, end.max(start + 2))
}

/// A geometry's frame, title bar included, in half cells inside
/// `work_area`: every frame keeps [`metrics::GAP_COLS`] across and
/// [`metrics::GAP_HALF_ROWS`] down from the work area's edges and from a
/// neighbour that shares its edge in thousandths.
pub fn frame_halves(geometry: Geometry, work_area: Rect) -> HalfRect {
    let across = 2 * i32::from(metrics::GAP_COLS);
    let down = i32::from(metrics::GAP_HALF_ROWS);
    let (left, right) = quantise(geometry.x.into(), geometry.right(), work_area.width, across);
    let (top, bottom) = quantise(geometry.y.into(), geometry.bottom(), work_area.height, down);
    let (x, y) = (2 * work_area.left, 2 * work_area.top);
    HalfRect { left: x + left, top: y + top, right: x + right, bottom: y + bottom }
}

/// [`frame_halves`] in whole screen cells: the cells wholly inside it, so a
/// half row of gap becomes a whole one. What the text tier draws and
/// every hit test uses; the wire's `frame`.
pub fn frame_rect(geometry: Geometry, work_area: Rect) -> Rect {
    let halves = frame_halves(geometry, work_area);
    let (left, top) = ((halves.left + 1).div_euclid(2), (halves.top + 1).div_euclid(2));
    let (right, bottom) = (halves.right.div_euclid(2), halves.bottom.div_euclid(2));
    let width = (right - left).clamp(1, i32::from(u16::MAX)) as u16;
    let height = (bottom - top).clamp(1, i32::from(u16::MAX)) as u16;
    Rect { left, top, width, height }
}

/// `moved`, a window moved from `from`, with its width and height changed
/// by the fewest thousandths that keep its whole-cell frame
/// ([`frame_rect`]) as many columns wide and rows tall as at `from`.
/// Where a frame starts changes how its far end rounds, and a frame at the
/// work area's edge loses its gap there, so a plain move came out a column
/// or a row larger or smaller and the window's terminal reflowed as if the
/// window had been resized. An axis no width reaches keeps `moved`'s.
pub fn keep_size(moved: Geometry, from: Geometry, work_area: Rect) -> Geometry {
    let want = frame_rect(from, work_area);
    let width = |w: u16| frame_rect(Geometry { w, ..moved }, work_area).width;
    let height = |h: u16| frame_rect(Geometry { h, ..moved }, work_area).height;
    Geometry { w: nearest_span(moved.w, want.width, width), h: nearest_span(moved.h, want.height, height), ..moved }
}

/// The span in `1..=SCALE` nearest `span` whose cells (`cells`, which never
/// shrink as the span grows) are `want`; `span` when none is.
fn nearest_span(span: u16, want: u16, cells: impl Fn(u16) -> u16) -> u16 {
    // The first span with at least `min` cells, or SCALE + 1.
    let first = |min: u16| {
        let (mut low, mut high) = (1, SCALE + 1);
        while low < high {
            let middle = low + (high - low) / 2;
            if cells(middle) >= min { high = middle } else { low = middle + 1 }
        }
        low
    };
    let low = first(want);
    if low > SCALE || cells(low) != want {
        return span;
    }
    let high = first(want.saturating_add(1)) - 1;
    span.clamp(low, high)
}

/// Keeps a geometry usable: at least `min_w` by `min_h` ([`min_size`]) and
/// at most the work area in size, a tenth of the work area's width of it
/// on screen, and its top between the work area's top and a twentieth
/// above its bottom, so the title bar stays in reach.
pub fn clamp(geometry: Geometry, min_w: u16, min_h: u16) -> Geometry {
    let w = geometry.w.clamp(min_w.min(SCALE), SCALE);
    let h = geometry.h.clamp(min_h.min(SCALE), SCALE);
    // A tenth of the window, or of the screen, stays reachable.
    let grip = i32::from(SCALE / 10);
    let x = i32::from(geometry.x).clamp(grip - i32::from(w), i32::from(SCALE) - grip);
    let y = i32::from(geometry.y).clamp(0, i32::from(SCALE) - i32::from(metrics::TITLE_BAR_ROWS).max(grip / 2));
    Geometry { x: x as i16, y: y as i16, w, h }
}

/// The smallest geometry, in thousandths, of a frame of
/// [`metrics::MIN_FRAME_COLS`] by [`metrics::MIN_FRAME_ROWS`] cells on a
/// work area of `cols` by `rows` cells: the least size of a resize and of
/// [`clamp`].
pub fn min_size(cols: u16, rows: u16) -> (u16, u16) {
    let part = |cells: u16, of: u16| {
        let of = u32::from(of.max(1));
        (u32::from(cells) * u32::from(SCALE)).div_ceil(of).min(u32::from(SCALE)) as u16
    };
    (part(metrics::MIN_FRAME_COLS, cols), part(metrics::MIN_FRAME_ROWS, rows))
}

/// A window's frame in whole cells: a maximised one fills the work area
/// with no gap, any other is [`frame_rect`] of its geometry.
pub fn window_frame(geometry: Geometry, state: WindowState, work_area: Rect) -> Rect {
    if state == WindowState::MAXIMISED { work_area } else { frame_rect(geometry, work_area) }
}

/// [`window_frame`] in half cells.
pub fn window_frame_halves(geometry: Geometry, state: WindowState, work_area: Rect) -> HalfRect {
    if state != WindowState::MAXIMISED {
        return frame_halves(geometry, work_area);
    }
    let (left, top) = (2 * work_area.left, 2 * work_area.top);
    HalfRect { left, top, right: left + 2 * i32::from(work_area.width), bottom: top + 2 * i32::from(work_area.height) }
}

/// A frame's content: below the title bar.
pub fn content_rect(frame: Rect) -> Rect {
    let bar = metrics::TITLE_BAR_ROWS.min(frame.height);
    Rect { top: frame.top + i32::from(bar), height: frame.height - bar, ..frame }
}

/// What a screen cell is on a window's frame.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FrameHit {
    Close,
    Minimise,
    Maximise,
    /// The Ask button ([`hit_frame_with`] with `ask`).
    Ask,
    /// The title bar outside the buttons: drag to move, double click to
    /// maximise.
    Title,
    Content,
    /// The gutter cell beside an edge or corner: drag to resize these
    /// [`edges`].
    Resize(u8),
}

/// Where the cell at `col`, `row` falls on a frame, the resize band (one
/// cell outside it) included; None off both. A maximised window has no
/// resize band.
pub fn hit_frame(frame: Rect, state: WindowState, col: i32, row: i32) -> Option<FrameHit> {
    hit_frame_with(frame, state, col, row, false)
}

/// The column of a frame's Ask button.
pub fn ask_col(frame: Rect) -> i32 {
    frame.left + i32::from(frame.width) - i32::from(metrics::ASK_FROM_RIGHT)
}

/// [`hit_frame`], with the Ask button where `ask` (the title bar is wide
/// enough to keep it clear of the other buttons).
pub fn hit_frame_with(frame: Rect, state: WindowState, col: i32, row: i32, ask: bool) -> Option<FrameHit> {
    let right = frame.left + i32::from(frame.width);
    let bottom = frame.top + i32::from(frame.height);
    let inside = (frame.left..right).contains(&col) && (frame.top..bottom).contains(&row);
    if inside {
        if row >= frame.top + i32::from(metrics::TITLE_BAR_ROWS) {
            return Some(FrameHit::Content);
        }
        let button = |index: u16| frame.left + i32::from(metrics::FIRST_BUTTON_COL + index * metrics::BUTTON_STRIDE);
        return Some(match col {
            c if c == button(0) => FrameHit::Close,
            c if c == button(1) => FrameHit::Minimise,
            c if c == button(2) => FrameHit::Maximise,
            c if ask && c == ask_col(frame) && c > button(2) + 1 => FrameHit::Ask,
            _ => FrameHit::Title,
        });
    }
    if state == WindowState::MAXIMISED {
        return None;
    }
    let mut bits = 0;
    if col == frame.left - 1 {
        bits |= edges::LEFT;
    } else if col == right {
        bits |= edges::RIGHT;
    } else if !(frame.left..right).contains(&col) {
        return None;
    }
    if row == frame.top - 1 {
        bits |= edges::TOP;
    } else if row == bottom {
        bits |= edges::BOTTOM;
    } else if !(frame.top..bottom).contains(&row) {
        return None;
    }
    Some(FrameHit::Resize(bits))
}

/// The dock's items' cells on a screen, centred along its bottom rows, in
/// item order.
pub fn dock_item_rects(cols: u16, rows: u16, count: usize) -> impl Iterator<Item = Rect> {
    let count = u16::try_from(count).unwrap_or(u16::MAX);
    let stride = metrics::DOCK_ITEM_COLS + metrics::DOCK_ITEM_GAP;
    let width = (count.saturating_mul(stride)).saturating_sub(metrics::DOCK_ITEM_GAP);
    let left = i32::from(cols.saturating_sub(width) / 2);
    let top = i32::from(rows.saturating_sub(metrics::DOCK_ROWS));
    (0..count).map(move |index| Rect {
        left: left + i32::from(index) * i32::from(stride),
        top,
        width: metrics::DOCK_ITEM_COLS,
        height: metrics::DOCK_ROWS,
    })
}

/// The dock's shelf on a screen: its bottom rows from
/// [`metrics::DOCK_SHELF_PAD`] columns before the first item to as many
/// after the last ([`dock_item_rects`]).
pub fn dock_shelf_rect(cols: u16, rows: u16, count: usize) -> Rect {
    let count = u16::try_from(count).unwrap_or(u16::MAX);
    let stride = metrics::DOCK_ITEM_COLS + metrics::DOCK_ITEM_GAP;
    let items = (count.saturating_mul(stride)).saturating_sub(metrics::DOCK_ITEM_GAP);
    let width = items.saturating_add(2 * metrics::DOCK_SHELF_PAD).min(cols);
    let left = i32::from(cols.saturating_sub(items) / 2) - i32::from(metrics::DOCK_SHELF_PAD);
    Rect { left: left.max(0), top: i32::from(rows.saturating_sub(metrics::DOCK_ROWS)), width, height: metrics::DOCK_ROWS }
}

/// Thousandths of the work area at screen cell `col`, `row`: what a client
/// sends as a drag's pointer.
pub fn point_at(work_area: Rect, col: i32, row: i32) -> Point {
    let scale = i32::from(SCALE);
    let along = |at: i32, start: i32, len: u16| {
        let len = i32::from(len.max(1));
        ((at - start) * scale / len).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
    };
    Point { x: along(col, work_area.left, work_area.width), y: along(row, work_area.top, work_area.height) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { left: 0, top: 1, width: 100, height: 40 };

    #[test]
    fn work_area_leaves_the_top_bar_and_the_dock() {
        assert_eq!(work_area(100, 43), AREA);
        assert_eq!(work_area(10, 2).height, 0);
    }

    #[test]
    fn every_frame_keeps_the_gap_from_the_edges_and_its_neighbours() {
        let left = Geometry { x: 0, y: 0, w: 500, h: 1000 };
        let right = Geometry { x: 500, y: 0, w: 500, h: 1000 };
        // A column across, half a row down; whole cells round the half row up.
        assert_eq!(frame_halves(left, AREA), HalfRect { left: 2, top: 3, right: 98, bottom: 81 });
        assert_eq!(frame_halves(right, AREA), HalfRect { left: 100, top: 3, right: 198, bottom: 81 });
        assert_eq!(frame_rect(left, AREA), Rect { left: 1, top: 2, width: 48, height: 38 });
        assert_eq!(frame_rect(right, AREA), Rect { left: 50, top: 2, width: 49, height: 38 });
        // Stacked: half a row between them, a whole one in cells.
        let upper = frame_halves(Geometry { x: 0, y: 0, w: 1000, h: 500 }, AREA);
        let lower = frame_halves(Geometry { x: 0, y: 500, w: 1000, h: 500 }, AREA);
        assert_eq!((upper.bottom, lower.top), (41, 42));
        assert_eq!(frame_rect(Geometry { x: 0, y: 0, w: 1000, h: 500 }, AREA).height, 18);
        assert_eq!(frame_rect(Geometry { x: 0, y: 500, w: 1000, h: 500 }, AREA), Rect { left: 1, top: 21, width: 98, height: 19 });
        // A normal window the size of the work area keeps its gap; a
        // maximised one fills the work area.
        assert_eq!(frame_rect(Geometry::FULL, AREA), Rect { left: 1, top: 2, width: 98, height: 38 });
        assert_eq!(window_frame(Geometry::FULL, WindowState::MAXIMISED, AREA), AREA);
        assert_eq!(window_frame_halves(left, WindowState::MAXIMISED, AREA), HalfRect { left: 0, top: 2, right: 200, bottom: 82 });
    }

    /// A 4 px drag once moved a window's top from the gap under the
    /// top bar onto it, and the frame grew by the gap. A start that still
    /// rounds to the edge's cell keeps the gap: such a nudge moves nothing.
    #[test]
    fn a_start_that_rounds_to_the_edge_keeps_the_gap() {
        let resting = Geometry { x: 0, y: 0, w: 320, h: 600 };
        let at_rest = frame_halves(resting, AREA);
        for (x, y) in [(3, 0), (0, 5), (4, 12), (-4, -6)] {
            let nudged = Geometry { x, y, ..resting };
            assert_eq!(frame_halves(nudged, AREA), at_rest, "{nudged:?}");
        }
    }

    /// A window that only moves keeps its columns and rows wherever it
    /// lands, at the work area's edges too (otherwise moving a terminal
    /// would make it reflow as if it had been resized); its size in
    /// thousandths changes by at most two cells (the edge's gap and the
    /// rounding).
    #[test]
    fn a_moved_window_keeps_its_columns_and_rows() {
        for area in [AREA, Rect { left: 0, top: 1, width: 137, height: 33 }, Rect { left: 0, top: 1, width: 211, height: 57 }] {
            for from in [Geometry { x: 0, y: 0, w: 500, h: 1000 }, Geometry { x: 123, y: 77, w: 333, h: 421 }, Geometry { x: 610, y: 400, w: 390, h: 600 }] {
                let want = frame_rect(from, area);
                for x in (-200..=800).step_by(7) {
                    for y in (-100..=700).step_by(11) {
                        let moved = Geometry { x, y, ..from };
                        let kept = keep_size(moved, from, area);
                        let got = frame_rect(kept, area);
                        assert_eq!((got.width, got.height), (want.width, want.height), "{from:?} moved to {moved:?} in {area:?}: {kept:?}");
                        assert_eq!((kept.x, kept.y), (x, y), "only the size changes");
                        let cell = |len: u16| u32::from(SCALE) / u32::from(len) + 1;
                        assert!(u32::from(kept.w.abs_diff(from.w)) <= 2 * cell(area.width), "{kept:?} from {from:?}");
                        assert!(u32::from(kept.h.abs_diff(from.h)) <= 2 * cell(area.height), "{kept:?} from {from:?}");
                    }
                }
            }
        }
        // Without it the same move changed the size: one column more off the edge.
        let from = Geometry { x: 0, y: 0, w: 500, h: 1000 };
        let moved = Geometry { x: 100, y: 0, ..from };
        assert_ne!(frame_rect(moved, AREA).width, frame_rect(from, AREA).width);
    }

    #[test]
    fn content_sits_under_the_title_bar() {
        let frame = Rect { left: 3, top: 5, width: 20, height: 10 };
        assert_eq!(content_rect(frame), Rect { left: 3, top: 6, width: 20, height: 9 });
    }

    #[test]
    fn hits_name_buttons_title_content_and_resize_bands() {
        let frame = Rect { left: 10, top: 5, width: 20, height: 10 };
        let normal = WindowState::NORMAL;
        assert_eq!(hit_frame(frame, normal, 11, 5), Some(FrameHit::Close));
        assert_eq!(hit_frame(frame, normal, 13, 5), Some(FrameHit::Minimise));
        assert_eq!(hit_frame(frame, normal, 15, 5), Some(FrameHit::Maximise));
        assert_eq!(hit_frame(frame, normal, 12, 5), Some(FrameHit::Title));
        assert_eq!(hit_frame(frame, normal, 20, 9), Some(FrameHit::Content));
        assert_eq!(hit_frame(frame, normal, 9, 9), Some(FrameHit::Resize(edges::LEFT)));
        assert_eq!(hit_frame(frame, normal, 30, 15), Some(FrameHit::Resize(edges::RIGHT | edges::BOTTOM)));
        assert_eq!(hit_frame(frame, normal, 9, 4), Some(FrameHit::Resize(edges::LEFT | edges::TOP)));
        assert_eq!(hit_frame(frame, normal, 31, 9), None);
        assert_eq!(hit_frame(frame, WindowState::MAXIMISED, 9, 9), None);
    }

    /// The Ask button sits two cells in from the right edge, only where
    /// the desktop granted it, and never over the other buttons on a
    /// narrow frame.
    #[test]
    fn the_ask_button_is_hit_only_where_granted_and_clear_of_the_others() {
        let frame = Rect { left: 10, top: 5, width: 20, height: 10 };
        let normal = WindowState::NORMAL;
        assert_eq!(ask_col(frame), 28);
        assert_eq!(hit_frame_with(frame, normal, 28, 5, true), Some(FrameHit::Ask));
        assert_eq!(hit_frame_with(frame, normal, 28, 5, false), Some(FrameHit::Title));
        assert_eq!(hit_frame(frame, normal, 28, 5), Some(FrameHit::Title));
        assert_eq!(hit_frame_with(frame, normal, 28, 6, true), Some(FrameHit::Content));
        assert_eq!(hit_frame_with(frame, normal, 11, 5, true), Some(FrameHit::Close));
        let narrow = Rect { left: 10, top: 5, width: 8, height: 4 };
        assert_eq!(hit_frame_with(narrow, normal, ask_col(narrow), 5, true), Some(FrameHit::Title));
    }

    #[test]
    fn dock_items_centre_on_the_bottom_rows() {
        let rects: Vec<Rect> = dock_item_rects(100, 43, 3).collect();
        // Four columns each, two between: 16 columns, centred.
        assert_eq!(rects[0], Rect { left: 42, top: 41, width: 4, height: 2 });
        assert_eq!(rects[2].left, 54);
        assert_eq!(dock_shelf_rect(100, 43, 3), Rect { left: 41, top: 41, width: 18, height: 2 });
    }

    #[test]
    fn points_are_thousandths_of_the_work_area() {
        assert_eq!(point_at(AREA, 50, 21), Point { x: 500, y: 500 });
        assert_eq!(point_at(AREA, -10, 0), Point { x: -100, y: -25 });
    }
}
