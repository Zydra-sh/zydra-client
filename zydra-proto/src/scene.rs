// SPDX-License-Identifier: AGPL-3.0-only
//! Family 1: the desktop around the windows' content. A snapshot on attach
//! and on resync, deltas after it. Every message carries the scene revision
//! it brings the client to; input names the revision it was aimed at.

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::common::{CellPoint, Rect, Rgb, Rgba, Row, Screen};
use crate::cosmoja::{CosmojaOp, CosmojaSnapshot};

pub const FAMILY: u8 = 1;
pub const VERSION: u8 = 1;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Scene {
    Snapshot(SceneSnapshot),
    Delta(SceneDelta),
    /// Only to a client that advertised `Capability::RICH_SCENE`, in place
    /// of `Snapshot`: the same scene and what the desktop paints over it.
    RichSnapshot(RichSnapshot),
    /// Only to a client that advertised `Capability::COSMOJA` and
    /// `RICH_SCENE`, in place of `RichSnapshot`: the rich scene and the
    /// Cosmoja layout ([`crate::cosmoja`]).
    CosmojaSnapshot(CosmojaSnapshot),
}

impl Scene {
    pub fn revision(&self) -> u64 {
        match self {
            Self::Snapshot(snapshot) => snapshot.revision,
            Self::Delta(delta) => delta.revision,
            Self::RichSnapshot(snapshot) => snapshot.scene.revision,
            Self::CosmojaSnapshot(snapshot) => snapshot.scene.revision,
        }
    }
}

/// The whole scene for this viewer. It replaces everything the client held.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SceneSnapshot {
    pub revision: u64,
    /// The desktop's size for this viewer.
    pub screen: Screen,
    pub theme: Theme,
    /// Workspace rows, top to bottom; windows name them by index.
    pub workspaces: Vec<Workspace>,
    pub active_workspace: u32,
    /// Back to front.
    pub windows: Vec<Window>,
    /// This viewer's focused window.
    pub focus: Option<u32>,
    /// Back to front, all above the windows.
    pub panels: Vec<Panel>,
    pub pointer: PointerShape,
    pub notifications: Vec<Notification>,
}

/// Changes applied in order on top of the previous revision.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SceneDelta {
    pub revision: u64,
    pub ops: Vec<SceneOp>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SceneOp {
    Screen(Screen),
    Theme(Theme),
    Workspaces { workspaces: Vec<Workspace>, active: u32 },
    /// Insert, or replace the window with the same handle in place. A new
    /// window goes to the front.
    Window(Window),
    RemoveWindow(u32),
    Title { window: u32, title: String },
    /// The window moved or resized.
    Place { window: u32, place: Place },
    /// Every window handle, back to front.
    ZOrder(Vec<u32>),
    Focus(Option<u32>),
    /// Insert, or replace the panel with the same id in place. A new panel
    /// goes to the front.
    Panel(Panel),
    RemovePanel(u32),
    /// Replace some of a panel's rows, from row `first`.
    PanelRows { panel: u32, first: u16, rows: Vec<Row> },
    /// The highlighted target of a panel changed.
    PanelSelect { panel: u32, selected: Option<u32> },
    Pointer(PointerShape),
    Notify(Notification),
    Dismiss(u64),
    // The ops below go only to a client that advertised
    // `Capability::RICH_SCENE`.
    /// Set, or replace, what panel `detail.panel` paints besides its rows.
    /// A `Panel` op that replaces a panel drops its detail, so the server
    /// sends the detail again after it; `RemovePanel` drops it too.
    PanelDetail(PanelDetail),
    /// Add an image, or replace the one with the same id. Images stay until
    /// the next snapshot.
    Image(Image),
    Camera(Camera),
    Strip(Option<Strip>),
    Overview(Option<Overview>),
    ReducedMotion(bool),
    /// How this delta's changes to window places and the camera come on
    /// screen. It is the delta's first op; a delta without it animates.
    Motion(Motion),
    /// The camera was asked to move past this edge of the workspace: the
    /// client shows its edge bounce. An event, not state.
    Bounce(Edge),
    Mode(Mode),
    /// The windows a phone viewer shows now, replacing the list held.
    PhoneWindows(Vec<u32>),
    /// Only to a client that advertised `Capability::COSMOJA`: a change to
    /// the Cosmoja layout ([`crate::cosmoja`]).
    Cosmoja(CosmojaOp),
    /// Only to a client granted `Capability::PANEL_MODEL`: what panel
    /// `model.panel` shows, as items instead of cells, so the client draws
    /// its own menu or dialog. The server sends it right after the `Panel`
    /// op that adds or replaces the panel (a replacement drops the held
    /// model, as it drops the detail) and, after a snapshot, in the next
    /// delta. `RemovePanel` drops it; one for a panel the scene does not
    /// hold is ignored. The panel's rows stay the text fallback.
    Model(PanelModel),
}

/// One workspace row.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub name: String,
    /// Index into the theme's accents.
    pub accent: u8,
}

/// Where a window sits: on screen and in the workspace's tiling.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Place {
    /// The content area in screen cells.
    pub rect: Rect,
    /// Workspace row index.
    pub workspace: u32,
    pub column: u32,
    /// Position in the column's stack, top to bottom.
    pub stack: u32,
    /// None draws no frame.
    pub chrome: Option<Chrome>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// Assigned by the server; panes, tiles and input refer to it.
    pub handle: u32,
    /// Stable across connections and restarts (the pane's UUID).
    pub id: String,
    /// App kind as the workspace names it, e.g. `terminal` or `browser`.
    pub app: String,
    pub title: String,
    pub place: Place,
    /// [`window_flags`] bits.
    pub flags: u32,
    pub content: Content,
}

pub mod window_flags {
    /// Only the title bar shows (a collapsed window).
    pub const TITLE_ONLY: u32 = 1;
    /// The content is not shown, for example while it loads.
    pub const CONTENT_HIDDEN: u32 = 2;
    /// Pictures a program drew over another window's text (Kitty graphics
    /// in a local pane): a pixel window inside window `place.column`'s
    /// content, drawn right after it and moved with it; no chrome of its
    /// own. A client that does not know the flag draws it as a window.
    pub const OVERLAY: u32 = 4;
}

/// How a window draws its frame, so a client matches the desktop.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Chrome {
    /// The tile in screen cells, border included.
    pub tile: Rect,
    /// [`corner_bits`] of rounded corners.
    pub corners: u8,
    /// A connected stack's separator on the top edge.
    pub separator: bool,
    /// The title tag's accent, an index into the theme's accents.
    pub accent: u8,
}

pub mod corner_bits {
    pub const TOP_LEFT: u8 = 1;
    pub const TOP_RIGHT: u8 = 2;
    pub const BOTTOM_RIGHT: u8 = 4;
    pub const BOTTOM_LEFT: u8 = 8;
    /// Boxy (the Tiling setting): a tile with any of these bits is square,
    /// whatever the bits above say, has no gap to its neighbours and draws
    /// a 1 px line on these edges only. A neighbour draws the line the two
    /// share on its other edges, so it is one line, not two; the focused
    /// tile draws all four. Its title tag hangs inside its top edge. A
    /// client that does not know them reads a square tile.
    pub const DRAW_LEFT: u8 = 16;
    pub const DRAW_TOP: u8 = 32;
    pub const DRAW_RIGHT: u8 = 64;
    pub const DRAW_BOTTOM: u8 = 128;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Content {
    /// Nothing to draw yet.
    #[default]
    Empty,
    /// A terminal grid: the pane family carries it under this handle.
    Cells { pane: u32 },
    /// Pixels: the tile family carries them under the window's handle.
    Pixels,
}

/// Colours the client draws with: default text and background, the 16
/// ANSI colours (indexed colours 16 to 255 are the standard xterm cube and
/// grey ramp) and the workspace accents.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Theme {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub selection: Rgb,
    pub palette: [Rgb; 16],
    pub accents: Vec<Rgb>,
}

/// A menu, the launcher, a dialog, the status bar, a toast: rows of styled
/// cells over the desktop, with areas the user can click.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Panel {
    /// Unique among the scene's panels.
    pub id: u32,
    pub kind: PanelKind,
    /// Where the panel sits, in screen cells. Its rows fill it from the top.
    pub rect: Rect,
    pub rows: Vec<Row>,
    /// Clickable areas, later ones on top.
    pub targets: Vec<HitTarget>,
    /// The highlighted target's action, for keyboard navigation.
    pub selected: Option<u32>,
    /// A text caret, in panel cells (the workspace name editor).
    pub caret: Option<CellPoint>,
    /// Drawn over frosted glass rather than opaque cells.
    pub glass: bool,
}

/// Unknown kinds are drawn as plain panels.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct PanelKind(pub u16);

impl PanelKind {
    pub const OTHER: Self = Self(0);
    pub const STATUS_BAR: Self = Self(1);
    pub const MENU: Self = Self(2);
    pub const LAUNCHER: Self = Self(3);
    pub const DIALOG: Self = Self(4);
    pub const TOAST: Self = Self(5);
    pub const OVERVIEW: Self = Self(6);
    // The kinds below go only to a client that advertised
    // `Capability::RICH_SCENE`; others get `OTHER` or `DIALOG` for them.
    /// The key list.
    pub const KEYS: Self = Self(7);
    pub const PORTS: Self = Self(8);
    pub const SETTINGS: Self = Self(9);
    /// "Ways in": the pairing code, the web address, the SSH line.
    pub const WAYS_IN: Self = Self(10);
    pub const TIMELINE_SHEET: Self = Self(11);
    /// A notice card.
    pub const NOTICE: Self = Self(12);
    pub const UPLOAD: Self = Self(13);
    pub const PAIRING: Self = Self(14);
    /// The desktop's mailbox: its list at the screen's right edge, or the
    /// open mail centred over it (both from the same overlay).
    pub const MAILBOX: Self = Self(15);
}

/// A clickable area of a panel. Clicking it sends a `PanelAction` input
/// with the panel's id and this action.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct HitTarget {
    /// In panel cells.
    pub rect: Rect,
    /// Assigned by the server, unique within the panel.
    pub action: u32,
}

/// The pointer shape the desktop asks for. Unknown values draw the default.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct PointerShape(pub u8);

impl PointerShape {
    pub const DEFAULT: Self = Self(0);
    pub const TEXT: Self = Self(1);
    pub const HAND: Self = Self(2);
    pub const GRAB: Self = Self(3);
    pub const GRABBING: Self = Self(4);
    pub const RESIZE_COLUMN: Self = Self(5);
    pub const RESIZE_ROW: Self = Self(6);
    pub const CROSSHAIR: Self = Self(7);
    pub const WAIT: Self = Self(8);
    pub const NOT_ALLOWED: Self = Self(9);
    pub const HIDDEN: Self = Self(10);
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    pub id: u64,
    /// The window that raised it, if it is still open.
    pub window: Option<u32>,
    pub app: String,
    pub title: String,
    pub body: String,
}

/// A `RICH_SCENE` client's snapshot. It replaces everything the client
/// held and is drawn at once, without motion.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RichSnapshot {
    pub scene: SceneSnapshot,
    pub rich: Rich,
}

/// What the desktop paints over its cell text, as data: the shapes Kitty
/// gets as pixels. A `RICH_SCENE` client draws them natively and moves the
/// desktop itself.
///
/// For such a client the scene's geometry is final: `Place.rect` and
/// `Chrome.tile` say where a window comes to rest, never a step of an
/// animation, and the windows of every workspace row are in the scene,
/// those of other rows above or below the screen. The client moves from
/// the picture it shows to the new one itself ([`Motion`]).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Rich {
    /// At most one per panel, by panel id. A panel without one draws its
    /// rows only.
    pub details: Vec<PanelDetail>,
    pub images: Vec<Image>,
    pub camera: Camera,
    /// The timeline's line on the status bar's top edge.
    pub strip: Option<Strip>,
    /// Set while the overview is open.
    pub overview: Option<Overview>,
    /// The account asked for no animations.
    pub reduced_motion: bool,
    /// Whether this viewer is at the live desktop or watches the recording.
    pub mode: Mode,
    /// The handles of the windows a phone viewer of this desktop shows
    /// right now. The desktop marks such a tile with an accent border and
    /// a phone glyph in its title tag; the client does the same. A handle
    /// the scene does not hold is ignored.
    pub phone_windows: Vec<u32>,
}

/// Where the screen is on the plane of windows: the plane cell at the
/// screen's top-left corner. A window's place on the plane is its screen
/// rect plus the camera, so a pan changes the camera and every window's
/// screen rect by the same amount and leaves the plane as it was.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Motion {
    /// A focus change, a pan, a window opening, closing or moving, a row
    /// change: the client eases from what it shows.
    #[default]
    Animate,
    /// A resize or a first layout: the client shows the result at once.
    Snap,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

/// The open overview: the client zooms out over the plane of windows. The
/// windows' places stay those of the desktop.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Overview {
    /// The window the keyboard is on.
    pub selected: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Live,
    /// This viewer watches the recording. The client shows the recorded
    /// picture and a playback badge and takes no app input; the windows in
    /// the scene stay the live ones.
    Past(Past),
}

/// Where a viewer is in the recording.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Past {
    /// The timeline branch.
    pub branch: u32,
    /// The instant in the recording, in microseconds since the Unix epoch:
    /// the timeline tree's clock.
    pub time: u64,
    /// The playhead advances.
    pub playing: bool,
}

/// The six colours of the timeline's line and branches, opaque.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct StripColors {
    /// Recorded time on the line's path.
    pub line: Rgb,
    /// Branches off the path.
    pub branch: Rgb,
    /// The watched stretch.
    pub played: Rgb,
    pub snapshot: Rgb,
    pub playhead: Rgb,
    /// The hatch of a gap: the VM off, parked or not recording.
    pub gap: Rgb,
}

/// The timeline's line. Positions are in eighths of a column from the
/// line's left end, `0..=columns * 8`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Strip {
    /// The screen columns the line spans: its first column and its width.
    pub left: u16,
    pub columns: u16,
    /// Recorded stretches, sorted and disjoint. The space between two is a
    /// collapsed gap.
    pub pieces: Vec<(u16, u16)>,
    /// The line left of this is the watched stretch: all of it while live.
    pub played: u16,
    /// Restorable snapshots, sorted.
    pub dots: Vec<u16>,
    /// The playhead while it is on the line.
    pub head: Option<u16>,
    /// The desktop is live, not watching the past.
    pub live: bool,
    pub colors: StripColors,
}

/// The timeline's branches as they grow out of the line, drawn over the
/// rows of a [`PanelGraphic`] whose bottom edge is the line. Across,
/// positions are in eighths of a column; up, in sixteenths of a row above
/// the bottom edge.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Tree {
    pub limbs: Vec<Limb>,
    pub colors: StripColors,
}

/// One branch: a curve up from its parent at `x`, then a seek bar of its
/// own from `bend` to `end`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Limb {
    /// Where it leaves its parent.
    pub x: u16,
    /// Its parent's height and its own (the line is at 0).
    pub from: u16,
    pub to: u16,
    /// Where its curve reaches its own height, and where it ends.
    pub bend: u16,
    pub end: u16,
    /// Its recorded stretches from `x` to `end`, sorted.
    pub pieces: Vec<(u16, u16)>,
    pub dots: Vec<u16>,
    /// Watched up to here; `x` when nothing on it is watched.
    pub played: u16,
    /// The playhead, when it is on this branch.
    pub head: Option<u16>,
    /// The pointer is on it.
    pub lit: bool,
}

/// A picture a panel shows: an app's icon, an avatar, a picture in the
/// agent chat. Raw RGBA, `width * height * 4` bytes, at most
/// [`MAX_IMAGE_SIDE`] pixels a side, or [`MAX_PICTURE_SIDE`] for a client
/// that granted `Capability::PICTURES`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Image {
    /// Assigned by the server, unique among the scene's images.
    pub id: u32,
    pub width: u16,
    pub height: u16,
    #[serde(with = "crate::common::bytes")]
    pub rgba: Vec<u8>,
}

pub const MAX_IMAGE_SIDE: u16 = 128;
/// A picture's side at most: the agent chat's pictures and video frames,
/// which a server sends only to a client that granted
/// [`crate::control::Capability::PICTURES`]. Icons stay within
/// [`MAX_IMAGE_SIDE`].
pub const MAX_PICTURE_SIDE: u16 = 1024;
/// The bytes of a scene's images together, at most.
pub const MAX_IMAGE_BYTES: usize = 48 << 20;
/// Images a scene holds. A server that needs more sends a fresh snapshot
/// with only those in use.
pub const MAX_IMAGES: usize = 256;

/// What a panel paints besides its rows of cell text.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct PanelDetail {
    pub panel: u32,
    /// Shapes in place of cells. The row keeps a text substitute of the
    /// same width under each: the client draws the shape instead.
    pub graphics: Vec<PanelGraphic>,
    /// Painted under the cells, in order. With a detail the client paints
    /// no cell backgrounds for the panel: these are its fills.
    pub decorations: Vec<Decoration>,
    /// What the panel's hit targets are. A target without a role is a
    /// plain click area.
    pub roles: Vec<TargetRole>,
    /// The colour under the panel's cells as the desktop paints it: a glass
    /// panel's tint with its alpha, an opaque panel's base with alpha 255.
    /// The client tints its glass with it and paints no cell background
    /// equal to it.
    pub base: Rgba,
}

/// A shape covering `cols` by `rows` cells of a panel from `row`, `col`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PanelGraphic {
    pub row: u16,
    pub col: u16,
    pub cols: u16,
    pub rows: u16,
    pub graphic: Graphic,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Graphic {
    /// One key chip. A chord is several chips side by side.
    Keycap { legend: String },
    /// A symbol the client draws itself.
    Icon { symbol: Symbol },
    /// One of the scene's images, scaled to fit; `round` clips it to a
    /// circle.
    Image { image: u32, round: bool },
    /// A checkbox.
    Check { checked: bool },
    /// A progress bar, `percent` of it filled; None sweeps a block, at
    /// `phase` of [`PROGRESS_PHASES`] now.
    Progress { percent: Option<u8>, phase: u8, fill: Rgba, track: Rgba },
    /// Signal strength: `of` rising bars, the first `bars` lit.
    Signal { bars: u8, of: u8, fill: Rgba, track: Rgba },
    /// A powerline arrow pointing right, filling its cell.
    Arrow { fill: Rgba },
    /// A phone seen from the front.
    Phone { color: Rgba },
    /// The mark beside "Branch from here": a line with a limb bending up
    /// off it.
    BranchMark { color: Rgb },
    /// The timeline's branches.
    Tree(Tree),
}

pub const PROGRESS_PHASES: u8 = 16;

/// A symbol by number. A client draws the row's text substitute for one it
/// does not know.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Symbol(pub u16);

impl Symbol {
    pub const APPS: Self = Self(1);
    pub const ACCOUNT: Self = Self(2);
    pub const DOWNLOAD: Self = Self(3);
    pub const GEAR: Self = Self(4);
    pub const POWER: Self = Self(5);
    pub const EXIT: Self = Self(6);
    pub const SEARCH: Self = Self(7);
    pub const PHONE: Self = Self(8);
    pub const LOCK: Self = Self(9);
    pub const FOLDER: Self = Self(10);
    pub const FILE: Self = Self(11);
    pub const GLOBE: Self = Self(12);
    /// The timeline's transport and its past pill (text substitutes
    /// `▶ `, `‖ `, `‹ `, `› `, `⑂ `, `↩ `, `◷ `).
    pub const PLAY: Self = Self(13);
    pub const PAUSE: Self = Self(14);
    pub const PREVIOUS: Self = Self(15);
    pub const NEXT: Self = Self(16);
    pub const BRANCH: Self = Self(17);
    pub const BACK: Self = Self(18);
    pub const HISTORY: Self = Self(19);
    /// An envelope: the desktop's mailbox (text substitute `✉ `).
    pub const MAIL: Self = Self(20);
}

/// Pixels a panel paints under its cells. Rects, rows and columns are in
/// panel cells; lines are one pixel thick.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Decoration {
    /// A translucent fill; `radius` rounds its corners, in pixels.
    Fill { rect: Rect, color: Rgba, radius: u8 },
    /// A line just inside the edge of `rect`.
    Outline { rect: Rect, color: Rgba, radius: u8 },
    /// A line along the top edge of `row`, from column `left` to `right`.
    Edge { row: u16, left: u16, right: u16, color: Rgba },
    /// A line through the middle of `row`.
    Rule { row: u16, left: u16, right: u16, color: Rgba },
    /// A vertical line through the middle of column `col`, from row `top`
    /// to `bottom`.
    Divider { col: u16, top: u16, bottom: u16, color: Rgba },
    /// A vertical line along the left edge of column `col`.
    Seam { col: u16, top: u16, bottom: u16, color: Rgba },
    /// A text caret at the left edge of a cell.
    Caret { row: u16, col: u16, color: Rgba },
    /// Round colour swatches, half a row tall, ending at the left edge of
    /// column `right`, each ringed with `edge`.
    Dots { row: u16, right: u16, colors: Vec<Rgb>, edge: Rgba },
    /// A QR code, black on white, centred in `rect`: `span` modules a side
    /// with its quiet zone, row by row, one bit each from the high bit of
    /// each byte, a set bit dark. With `span` 0 and no modules it is room
    /// for the code of the client's own address, which the client makes
    /// itself: the desktop does not know where a web page is served. It
    /// holds no secret (the phone signs in after it).
    Qr {
        rect: Rect,
        span: u16,
        #[serde(with = "crate::common::bytes")]
        modules: Vec<u8>,
    },
    /// The highlighted row or action: where the keyboard is. At most one
    /// per panel; the client moves it between rows itself.
    Selection { rect: Rect, tone: Tone, pressed: bool },
}

/// The colour a highlight takes. Unknown values read as `PLAIN`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Tone(pub u8);

impl Tone {
    pub const PLAIN: Self = Self(0);
    pub const ACCENT: Self = Self(1);
    pub const DANGER: Self = Self(2);
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TargetRole {
    /// The hit target's action.
    pub action: u32,
    pub role: Role,
}

/// What a hit target is. Unknown values read as `PLAIN`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Role(pub u8);

impl Role {
    /// A bare click area, such as a status bar item.
    pub const PLAIN: Self = Self(0);
    pub const BUTTON: Self = Self(1);
    /// The button Enter presses.
    pub const DEFAULT: Self = Self(2);
    /// The button Esc presses.
    pub const CANCEL: Self = Self(3);
    /// A button that destroys something.
    pub const DANGER: Self = Self(4);
    /// A checkbox or a switch with its label.
    pub const TOGGLE: Self = Self(5);
    pub const LINK: Self = Self(6);
    /// One row of a list: a menu item, a launcher result.
    pub const ROW: Self = Self(7);
    /// Opens the client's own file picker for an upload into the home
    /// (the Zydra menu's Upload Files & Configs, to a web page as wide as
    /// a desktop). A browser opens a picker only during the person's
    /// click, so the client opens it on the click itself, then sends the
    /// `PanelAction` as for any target; the desktop closes the menu. A
    /// client from before it reads it as `PLAIN`, and its click only
    /// closes the menu.
    pub const UPLOAD: Self = Self(8);
    /// Opens the client's own Account sheet (its ways to sign in, GitHub
    /// among them, and the signed-in browsers), then sends the
    /// `PanelAction`. Only to a client granted `Capability::PAGE_SHEETS`.
    pub const OPEN_ACCOUNT: Self = Self(9);
    /// Opens the client's own Subscription: the plan and a refund.
    pub const OPEN_PLAN: Self = Self(10);
    /// Opens the client's own Launch sheet.
    pub const OPEN_LAUNCH: Self = Self(11);
    /// Opens a web port in a new tab of the client's own browser, during the
    /// click (`Capability::PORT_TABS`), then sends the `PanelAction`. The
    /// address is `https://` and the model entry's note. An entry whose note
    /// is not yet an address is a port the action publishes privately: the
    /// client opens a blank tab and sends it to the address once the entry
    /// carries one.
    pub const OPEN_TAB: Self = Self(12);
}

/// A panel's content as items ([`SceneOp::Model`]): a menu page's rows or
/// a dialog's text and buttons. Clicks and keys go back as for the panel:
/// a click on an entry or button sends `InputEvent::PanelAction` with the
/// panel's id and its `action`, keys go as keys, and `PanelSelect` names
/// the highlighted entry's action.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct PanelModel {
    pub panel: u32,
    pub kind: ModelKind,
    /// The page's or the dialog's title; empty for none.
    pub title: String,
    /// A dialog's paragraphs, plain text; a menu has none.
    pub body: Vec<String>,
    /// Top to bottom.
    pub entries: Vec<ModelEntry>,
    /// A dialog's buttons, in reading order.
    pub buttons: Vec<ModelButton>,
}

/// Unknown kinds are drawn as `MENU`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct ModelKind(pub u8);

impl ModelKind {
    pub const MENU: Self = Self(0);
    pub const DIALOG: Self = Self(1);
    /// A small Launch screen (a demo's welcome card): `title` is its
    /// welcome line; `body[0]` what is typed in its search field (empty for
    /// nothing), `body[1]` the field's placeholder, any later lines muted
    /// status ("Nothing matches"); `entries` the grid's shown cells in
    /// reading order (`label` the name, `note` one line about it, `value` a
    /// muted tag), each cell's icon the `Image` graphic inside its hit
    /// target; `buttons` as a dialog's. Keys go to the desktop, which
    /// filters and scrolls. A client that does not know it draws a menu.
    pub const GRID: Self = Self(2);
}

/// One row of a [`PanelModel`].
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelEntry {
    pub kind: EntryKind,
    /// The panel hit target's action a click sends; 0 for a separator or a
    /// heading.
    pub action: u32,
    pub label: String,
    /// Muted words after the label ("keeps files").
    pub note: String,
    /// Muted, right-aligned before the shortcut: a setting's value
    /// ("Tiling").
    pub value: String,
    /// Key chips, one per key of the chord.
    pub shortcut: Vec<String>,
    /// `Symbol(0)` for none.
    pub icon: Symbol,
    /// One of the scene's images (an avatar), 0 for none.
    pub image: u32,
    /// A `HEADING` in `DANGER` is a notice nobody should miss (the Ports
    /// sheet's publishing limit): the label says it, the note what to do.
    /// A client from before draws it as a heading, its label alone.
    pub tone: Tone,
    pub enabled: bool,
    pub check: Check,
    /// Opens a page of its own: the client draws a chevron.
    pub submenu: bool,
}

/// Unknown kinds are skipped.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct EntryKind(pub u8);

impl EntryKind {
    pub const ITEM: Self = Self(0);
    pub const SEPARATOR: Self = Self(1);
    pub const HEADING: Self = Self(2);
}

/// A switch on an entry, or the mark of a choice. Unknown values read as
/// `NONE`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct Check(pub u8);

impl Check {
    pub const NONE: Self = Self(0);
    pub const OFF: Self = Self(1);
    pub const ON: Self = Self(2);
    /// The chosen one of a group of options (a radio choice, the Theme's
    /// Detected, Dark and Light): a check mark, no box. The group's other
    /// entries are `NONE`; a click on one chooses it.
    pub const CHOSEN: Self = Self(3);
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelButton {
    pub action: u32,
    pub label: String,
    pub role: Role,
}
