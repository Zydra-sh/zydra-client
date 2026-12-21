// SPDX-License-Identifier: AGPL-3.0-only
//! What a recording describes: layout, cells, stream configuration, markers.
//! Every type here has a body encoding that follows the record rule in
//! [`crate::wire`].

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::wire::{Cursor, put_bytes, put_i64, put_record, put_str, put_u64};
use crate::Error;

/// A window's stable identity: the workspace app UUID. Landing-page manifests
/// name panes by this id.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PaneId(pub [u8; 16]);

impl PaneId {
    /// Parses the hyphenated UUID text form.
    pub fn parse(text: &str) -> Option<Self> {
        let mut out = [0u8; 16];
        let mut nibbles = text.bytes().filter(|&byte| byte != b'-');
        for byte in &mut out {
            let high = (nibbles.next()? as char).to_digit(16)?;
            let low = (nibbles.next()? as char).to_digit(16)?;
            *byte = (high * 16 + low) as u8;
        }
        nibbles.next().is_none().then_some(Self(out))
    }
}

impl fmt::Display for PaneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if matches!(index, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

fn put_pane(out: &mut Vec<u8>, pane: &PaneId) {
    out.extend_from_slice(&pane.0);
}

fn take_pane(cursor: &mut Cursor<'_>) -> Result<PaneId, Error> {
    Ok(PaneId(cursor.take(16)?.try_into().unwrap()))
}

fn put_opt_pane(out: &mut Vec<u8>, pane: &Option<PaneId>) {
    match pane {
        None => out.push(0),
        Some(pane) => {
            out.push(1);
            put_pane(out, pane);
        }
    }
}

fn take_opt_pane(cursor: &mut Cursor<'_>) -> Result<Option<PaneId>, Error> {
    match cursor.u8()? {
        0 => Ok(None),
        1 => Ok(Some(take_pane(cursor)?)),
        _ => Err(Error::Malformed("bad optional pane tag")),
    }
}

/// The desktop's character grid and the pixel size of one cell.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Screen {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

/// A rectangle in screen cells. Left and top may be negative (scrolled rows).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: u16,
    pub height: u16,
}

/// A rectangle in pixels, relative to its window's content origin.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub mod window_flags {
    pub const TITLE_ONLY: u32 = 1;
    pub const CONTENT_HIDDEN: u32 = 2;
}

/// How the desktop framed a window, so a player can draw it with the
/// desktop's own compositor: the tile, its rounded corners, the separator
/// between stacked windows, and the accent of its title tag. Recorded from
/// format 1.1 on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WindowChrome {
    /// The tile in screen cells, border included. The window's `rect` is
    /// the content inside it.
    pub tile: Rect,
    /// Rounded corners, [`corner_bits`].
    pub corners: u8,
    /// A connected stack's separator on the top edge.
    pub separator: bool,
    /// The workspace accent slot of the title tag.
    pub accent: u8,
    /// Its floating place while the desktop was Cosmoja; None while it
    /// tiled and in recordings before format 1.2.
    pub float: Option<WindowFloat>,
}

/// A window's place under the Cosmoja layout (format 1.2): thousandths of
/// the work area, its state ([`float_state`]) and its stacking order,
/// higher in front. The tile is the frame it had on screen; this is what a
/// go-back restores.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WindowFloat {
    pub x: i16,
    pub y: i16,
    pub w: u16,
    pub h: u16,
    pub state: u8,
    pub z: u32,
}

pub mod float_state {
    pub const NORMAL: u8 = 0;
    pub const MAXIMISED: u8 = 1;
    pub const MINIMISED: u8 = 2;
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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Window {
    pub pane: PaneId,
    pub rect: Rect,
    pub title: String,
    /// App kind as the workspace names it, e.g. `terminal` or `browser`.
    pub app: String,
    pub flags: u32,
    /// Workspace row the window belongs to.
    pub row: u32,
    /// None in recordings before format 1.1.
    pub chrome: Option<WindowChrome>,
}

/// A transient desktop surface: menu, overview, notification toast, ...
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Overlay {
    pub id: u32,
    pub kind: String,
    pub rect: Rect,
    pub label: String,
}

/// What the desktop drew around its windows: the status bar's workspace
/// label, and the empty workspace's placeholder. Recorded from format 1.1
/// on; with it and every window's chrome a player redraws the desktop with
/// the desktop's compositor.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Scene {
    /// The active row's name, and its repository's tag after a space.
    pub label: String,
    /// Where the empty active row's placeholder was, in screen cells.
    pub placeholder: Option<Rect>,
    /// The Cosmoja layout's chrome while the desktop was Cosmoja (format
    /// 1.2); None while it tiled.
    pub cosmoja: Option<SceneCosmoja>,
}

/// What Cosmoja drew around the windows: the wallpaper's id and the glass
/// (`zydra_proto::cosmoja::Glass`'s number).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SceneCosmoja {
    pub wallpaper: String,
    pub glass: u8,
}

/// Everything needed to draw the desktop chrome at one instant. Windows are
/// in back-to-front order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Layout {
    pub screen: Screen,
    pub windows: Vec<Window>,
    pub overlays: Vec<Overlay>,
    pub focus: Option<PaneId>,
    /// False while no client is attached and the guest renders a virtual screen.
    pub attached: bool,
    /// None in recordings before format 1.1.
    pub scene: Option<Scene>,
}

impl Layout {
    /// Whether the desktop's compositor can draw this layout again: every
    /// window carries its chrome and the scene is known.
    pub fn recomposable(&self) -> bool {
        self.scene.is_some() && self.windows.iter().all(|window| window.chrome.is_some())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LayoutOp {
    Screen(Screen),
    /// Insert, or replace the window with the same pane id in place.
    Window(Window),
    RemoveWindow(PaneId),
    Focus(Option<PaneId>),
    Title(PaneId, String),
    /// Insert, or replace the overlay with the same id in place.
    Overlay(Overlay),
    RemoveOverlay(u32),
    Attached(bool),
    /// The scene around the windows (format 1.1).
    Scene(Scene),
    /// An op from a newer writer; applying it is a no-op.
    Unknown { tag: u64, body: Vec<u8> },
}

/// Limits on one layout. A desktop stays far below them; a crafted layout
/// key past them is malformed, and ops past them are ignored.
pub const MAX_WINDOWS: usize = 1 << 12;
pub const MAX_OVERLAYS: usize = 1 << 12;
/// Ops in one LayoutDelta chunk.
pub const MAX_LAYOUT_OPS: usize = 1 << 16;
/// Bytes of a window's title or app, an overlay's kind or label, or the
/// scene's label that a reader keeps. A layout lives as long as a replay
/// does and its ops replace strings at will, so each is cut here (on a
/// character boundary) rather than allowed to grow as long as a payload.
pub const MAX_LAYOUT_TEXT: usize = 1 << 10;

impl Layout {
    pub fn apply(&mut self, op: &LayoutOp) {
        match op {
            LayoutOp::Screen(screen) => self.screen = *screen,
            LayoutOp::Window(window) => {
                let room = self.windows.len() < MAX_WINDOWS;
                match self.windows.iter_mut().find(|existing| existing.pane == window.pane) {
                    Some(existing) => *existing = window.clone(),
                    None if room => self.windows.push(window.clone()),
                    None => {}
                }
            }
            LayoutOp::RemoveWindow(pane) => {
                self.windows.retain(|window| window.pane != *pane);
                if self.focus == Some(*pane) {
                    self.focus = None;
                }
            }
            LayoutOp::Focus(pane) => self.focus = *pane,
            LayoutOp::Title(pane, title) => {
                if let Some(window) = self.windows.iter_mut().find(|window| window.pane == *pane) {
                    window.title.clone_from(title);
                }
            }
            LayoutOp::Overlay(overlay) => {
                let room = self.overlays.len() < MAX_OVERLAYS;
                match self.overlays.iter_mut().find(|existing| existing.id == overlay.id) {
                    Some(existing) => *existing = overlay.clone(),
                    None if room => self.overlays.push(overlay.clone()),
                    None => {}
                }
            }
            LayoutOp::RemoveOverlay(id) => self.overlays.retain(|overlay| overlay.id != *id),
            LayoutOp::Attached(attached) => self.attached = *attached,
            LayoutOp::Scene(scene) => self.scene = Some(scene.clone()),
            LayoutOp::Unknown { .. } => {}
        }
    }

    pub fn window(&self, pane: PaneId) -> Option<&Window> {
        self.windows.iter().find(|window| window.pane == pane)
    }
}

fn put_screen(out: &mut Vec<u8>, screen: &Screen) {
    put_record(out, |out| {
        put_u64(out, screen.cols.into());
        put_u64(out, screen.rows.into());
        put_u64(out, screen.cell_width.into());
        put_u64(out, screen.cell_height.into());
    });
}

fn take_screen(cursor: &mut Cursor<'_>) -> Result<Screen, Error> {
    let mut body = cursor.record()?;
    Ok(Screen {
        cols: body.u16()?,
        rows: body.u16()?,
        cell_width: body.u16()?,
        cell_height: body.u16()?,
    })
}

fn put_rect(out: &mut Vec<u8>, rect: &Rect) {
    put_i64(out, rect.left.into());
    put_i64(out, rect.top.into());
    put_u64(out, rect.width.into());
    put_u64(out, rect.height.into());
}

fn take_rect(cursor: &mut Cursor<'_>) -> Result<Rect, Error> {
    Ok(Rect { left: cursor.i32()?, top: cursor.i32()?, width: cursor.u16()?, height: cursor.u16()? })
}

fn put_window(out: &mut Vec<u8>, window: &Window) {
    put_record(out, |out| {
        put_pane(out, &window.pane);
        put_rect(out, &window.rect);
        put_str(out, &window.title);
        put_str(out, &window.app);
        put_u64(out, window.flags.into());
        put_u64(out, window.row.into());
        // Format 1.1: a trailing record, skipped by older readers.
        if let Some(chrome) = &window.chrome {
            put_record(out, |out| {
                put_rect(out, &chrome.tile);
                put_u64(out, chrome.corners.into());
                out.push(u8::from(chrome.separator));
                put_u64(out, chrome.accent.into());
                // Format 1.2: the floating place, trailing again.
                if let Some(float) = &chrome.float {
                    put_record(out, |out| {
                        put_i64(out, float.x.into());
                        put_i64(out, float.y.into());
                        put_u64(out, float.w.into());
                        put_u64(out, float.h.into());
                        out.push(float.state);
                        put_u64(out, float.z.into());
                    });
                }
            });
        }
    });
}

fn take_window(cursor: &mut Cursor<'_>) -> Result<Window, Error> {
    let mut body = cursor.record()?;
    Ok(Window {
        pane: take_pane(&mut body)?,
        rect: take_rect(&mut body)?,
        title: body.text(MAX_LAYOUT_TEXT)?,
        app: body.text(MAX_LAYOUT_TEXT)?,
        flags: body.u32()?,
        row: body.u32()?,
        chrome: if body.is_empty() { None } else { Some(take_chrome(&mut body)?) },
    })
}

fn take_chrome(cursor: &mut Cursor<'_>) -> Result<WindowChrome, Error> {
    let mut body = cursor.record()?;
    let tile = take_rect(&mut body)?;
    let corners = u8::try_from(body.u64()?).map_err(|_| Error::Malformed("corner bits exceed u8"))?;
    let separator = body.u8()? != 0;
    let accent = u8::try_from(body.u64()?).map_err(|_| Error::Malformed("accent exceeds u8"))?;
    let float = if body.is_empty() { None } else { Some(take_float(&mut body)?) };
    Ok(WindowChrome { tile, corners, separator, accent, float })
}

fn take_float(cursor: &mut Cursor<'_>) -> Result<WindowFloat, Error> {
    let mut body = cursor.record()?;
    let milli = |value: i32| i16::try_from(value).map_err(|_| Error::Malformed("float place exceeds i16"));
    Ok(WindowFloat {
        x: milli(body.i32()?)?,
        y: milli(body.i32()?)?,
        w: body.u16()?,
        h: body.u16()?,
        state: body.u8()?,
        z: body.u32()?,
    })
}

fn put_scene(out: &mut Vec<u8>, scene: &Scene) {
    put_record(out, |out| {
        put_str(out, &scene.label);
        match &scene.placeholder {
            Some(rect) => {
                out.push(1);
                put_rect(out, rect);
            }
            None => out.push(0),
        }
        // Format 1.2: Cosmoja's chrome, a trailing record.
        if let Some(cosmoja) = &scene.cosmoja {
            put_record(out, |out| {
                put_str(out, &cosmoja.wallpaper);
                out.push(cosmoja.glass);
            });
        }
    });
}

fn take_scene(cursor: &mut Cursor<'_>) -> Result<Scene, Error> {
    let mut body = cursor.record()?;
    let label = body.text(MAX_LAYOUT_TEXT)?;
    let placeholder = if body.u8()? != 0 { Some(take_rect(&mut body)?) } else { None };
    let cosmoja = if body.is_empty() {
        None
    } else {
        let mut record = body.record()?;
        Some(SceneCosmoja { wallpaper: record.text(MAX_LAYOUT_TEXT)?, glass: record.u8()? })
    };
    Ok(Scene { label, placeholder, cosmoja })
}

fn put_overlay(out: &mut Vec<u8>, overlay: &Overlay) {
    put_record(out, |out| {
        put_u64(out, overlay.id.into());
        put_str(out, &overlay.kind);
        put_rect(out, &overlay.rect);
        put_str(out, &overlay.label);
    });
}

fn take_overlay(cursor: &mut Cursor<'_>) -> Result<Overlay, Error> {
    let mut body = cursor.record()?;
    Ok(Overlay {
        id: body.u32()?,
        kind: body.text(MAX_LAYOUT_TEXT)?,
        rect: take_rect(&mut body)?,
        label: body.text(MAX_LAYOUT_TEXT)?,
    })
}

impl Layout {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_screen(&mut out, &self.screen);
        put_u64(&mut out, self.windows.len() as u64);
        for window in &self.windows {
            put_window(&mut out, window);
        }
        put_u64(&mut out, self.overlays.len() as u64);
        for overlay in &self.overlays {
            put_overlay(&mut out, overlay);
        }
        put_opt_pane(&mut out, &self.focus);
        out.push(u8::from(self.attached));
        // Format 1.1: older readers stop after `attached`.
        if let Some(scene) = &self.scene {
            put_scene(&mut out, scene);
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut cursor = Cursor::new(bytes);
        let screen = take_screen(&mut cursor)?;
        let count = cursor.u64()?;
        if count > MAX_WINDOWS as u64 {
            return Err(Error::Malformed("more windows than MAX_WINDOWS"));
        }
        let mut windows = Vec::new();
        for _ in 0..count {
            windows.push(take_window(&mut cursor)?);
        }
        let count = cursor.u64()?;
        if count > MAX_OVERLAYS as u64 {
            return Err(Error::Malformed("more overlays than MAX_OVERLAYS"));
        }
        let mut overlays = Vec::new();
        for _ in 0..count {
            overlays.push(take_overlay(&mut cursor)?);
        }
        let focus = take_opt_pane(&mut cursor)?;
        let attached = cursor.u8()? != 0;
        let scene = if cursor.is_empty() { None } else { Some(take_scene(&mut cursor)?) };
        Ok(Self { screen, windows, overlays, focus, attached, scene })
    }
}

pub fn encode_layout_ops(ops: &[LayoutOp]) -> Vec<u8> {
    let mut out = Vec::new();
    for op in ops {
        let (tag, body) = match op {
            LayoutOp::Screen(screen) => (1, {
                let mut body = Vec::new();
                put_screen(&mut body, screen);
                body
            }),
            LayoutOp::Window(window) => (2, {
                let mut body = Vec::new();
                put_window(&mut body, window);
                body
            }),
            LayoutOp::RemoveWindow(pane) => (3, pane.0.to_vec()),
            LayoutOp::Focus(pane) => (4, {
                let mut body = Vec::new();
                put_opt_pane(&mut body, pane);
                body
            }),
            LayoutOp::Title(pane, title) => (5, {
                let mut body = pane.0.to_vec();
                put_str(&mut body, title);
                body
            }),
            LayoutOp::Overlay(overlay) => (6, {
                let mut body = Vec::new();
                put_overlay(&mut body, overlay);
                body
            }),
            LayoutOp::RemoveOverlay(id) => (7, {
                let mut body = Vec::new();
                put_u64(&mut body, (*id).into());
                body
            }),
            LayoutOp::Attached(attached) => (8, alloc::vec![u8::from(*attached)]),
            LayoutOp::Scene(scene) => (9, {
                let mut body = Vec::new();
                put_scene(&mut body, scene);
                body
            }),
            LayoutOp::Unknown { tag, body } => (*tag, body.clone()),
        };
        put_u64(&mut out, tag);
        put_bytes(&mut out, &body);
    }
    out
}

pub fn decode_layout_ops(bytes: &[u8]) -> Result<Vec<LayoutOp>, Error> {
    let mut cursor = Cursor::new(bytes);
    let mut ops = Vec::new();
    while !cursor.is_empty() {
        if ops.len() == MAX_LAYOUT_OPS {
            return Err(Error::Malformed("more layout ops than MAX_LAYOUT_OPS"));
        }
        let tag = cursor.u64()?;
        let raw = cursor.bytes()?;
        let mut body = Cursor::new(raw);
        ops.push(match tag {
            1 => LayoutOp::Screen(take_screen(&mut body)?),
            2 => LayoutOp::Window(take_window(&mut body)?),
            3 => LayoutOp::RemoveWindow(take_pane(&mut body)?),
            4 => LayoutOp::Focus(take_opt_pane(&mut body)?),
            5 => LayoutOp::Title(take_pane(&mut body)?, body.text(MAX_LAYOUT_TEXT)?),
            6 => LayoutOp::Overlay(take_overlay(&mut body)?),
            7 => LayoutOp::RemoveOverlay(body.u32()?),
            8 => LayoutOp::Attached(body.u8()? != 0),
            9 => LayoutOp::Scene(take_scene(&mut body)?),
            tag => LayoutOp::Unknown { tag, body: raw.to_vec() },
        });
    }
    Ok(ops)
}

/// Video stream setup, in WebCodecs terms (`VideoDecoderConfig`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VideoConfig {
    /// WebCodecs codec string, e.g. `vp09.00.40.08`.
    pub codec: String,
    pub coded_width: u32,
    pub coded_height: u32,
    /// The recorded part of the window: only what was on screen.
    pub region: PixelRect,
    /// Codec-specific setup bytes (avcC for H.264); empty for VP9. At most
    /// [`MAX_DESCRIPTION`] bytes.
    pub description: Vec<u8>,
}

pub const MAX_DESCRIPTION: usize = 1 << 16;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StreamKind {
    Layout,
    Cells,
    Video(VideoConfig),
    Unknown { tag: u64, body: Vec<u8> },
}

/// The body of a StreamStart chunk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamInfo {
    pub pane: Option<PaneId>,
    pub kind: StreamKind,
}

impl StreamInfo {
    /// Stands in for a StreamStart this reader cannot decode.
    pub fn opaque() -> Self {
        Self { pane: None, kind: StreamKind::Unknown { tag: 0, body: Vec::new() } }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_opt_pane(&mut out, &self.pane);
        let (tag, body) = match &self.kind {
            StreamKind::Layout => (1, Vec::new()),
            StreamKind::Cells => (2, Vec::new()),
            StreamKind::Video(config) => (3, {
                let mut body = Vec::new();
                put_str(&mut body, &config.codec);
                put_u64(&mut body, config.coded_width.into());
                put_u64(&mut body, config.coded_height.into());
                put_u64(&mut body, config.region.x.into());
                put_u64(&mut body, config.region.y.into());
                put_u64(&mut body, config.region.width.into());
                put_u64(&mut body, config.region.height.into());
                put_bytes(&mut body, &config.description);
                body
            }),
            StreamKind::Unknown { tag, body } => (*tag, body.clone()),
        };
        put_u64(&mut out, tag);
        put_bytes(&mut out, &body);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut cursor = Cursor::new(bytes);
        let pane = take_opt_pane(&mut cursor)?;
        let tag = cursor.u64()?;
        let raw = cursor.bytes()?;
        let mut body = Cursor::new(raw);
        let kind = match tag {
            1 => StreamKind::Layout,
            2 => StreamKind::Cells,
            3 => StreamKind::Video(VideoConfig {
                codec: body.string()?,
                coded_width: body.u32()?,
                coded_height: body.u32()?,
                region: PixelRect { x: body.u32()?, y: body.u32()?, width: body.u32()?, height: body.u32()? },
                description: match body.bytes()? {
                    description if description.len() <= MAX_DESCRIPTION => description.to_vec(),
                    _ => return Err(Error::Malformed("video description longer than MAX_DESCRIPTION")),
                },
            }),
            tag => StreamKind::Unknown { tag, body: raw.to_vec() },
        };
        Ok(Self { pane, kind })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb([u8; 3]),
}

pub mod attrs {
    pub const BOLD: u16 = 1;
    pub const ITALIC: u16 = 2;
    pub const UNDERLINE: u16 = 4;
    pub const REVERSE: u16 = 8;
    pub const DIM: u16 = 16;
    pub const STRIKE: u16 = 32;
}

/// One terminal cell. `text` is one grapheme, or empty for the right half of
/// a wide character.
#[derive(Debug, Eq, Hash, PartialEq)]
pub struct Cell {
    pub text: String,
    pub fg: Color,
    pub bg: Color,
    pub attrs: u16,
}

impl Default for Cell {
    fn default() -> Self {
        Self { text: String::from(" "), fg: Color::Default, bg: Color::Default, attrs: 0 }
    }
}

// `clone_from` reuses the text buffer: the writer keeps the previous screen
// of every terminal and refreshes it each frame.
impl Clone for Cell {
    fn clone(&self) -> Self {
        Self { text: self.text.clone(), fg: self.fg, bg: self.bg, attrs: self.attrs }
    }

    fn clone_from(&mut self, source: &Self) {
        self.text.clone_from(&source.text);
        self.fg = source.fg;
        self.bg = source.bg;
        self.attrs = source.attrs;
    }
}

/// The most cells a grid may hold (a 1024 x 1024 terminal). Readers reject
/// larger grids before allocating, so a crafted key cannot exhaust memory.
pub const MAX_GRID_CELLS: usize = 1 << 20;

/// Bytes of a cell's text a reader keeps, cut on a character boundary. A
/// grapheme is rarely longer (a family emoji with skin tones is 41 bytes
/// and keeps its first three people). Every cell of a replayed desktop holds
/// its own text, so this and the cell count bound the desktop's text.
pub const MAX_CELL_TEXT: usize = 32;

/// A terminal screen: `rows * cols` cells, row-major.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Grid {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<Cell>,
    /// (row, col)
    pub cursor: Option<(u16, u16)>,
}

impl Clone for Grid {
    fn clone(&self) -> Self {
        Self { cols: self.cols, rows: self.rows, cells: self.cells.clone(), cursor: self.cursor }
    }

    fn clone_from(&mut self, source: &Self) {
        self.cols = source.cols;
        self.rows = source.rows;
        self.cells.clone_from(&source.cells);
        self.cursor = source.cursor;
    }
}

impl Grid {
    pub fn blank(cols: u16, rows: u16) -> Self {
        Self { cols, rows, cells: alloc::vec![Cell::default(); usize::from(cols) * usize::from(rows)], cursor: None }
    }

    pub fn row(&self, row: u16) -> &[Cell] {
        let start = usize::from(row) * usize::from(self.cols);
        &self.cells[start..start + usize::from(self.cols)]
    }

    /// The visible text, rows joined by newlines; wide-character halves skipped.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for row in 0..self.rows {
            if row > 0 {
                out.push('\n');
            }
            for cell in self.row(row) {
                out.push_str(&cell.text);
            }
        }
        out
    }
}

fn put_color(out: &mut Vec<u8>, color: Color) {
    match color {
        Color::Default => out.push(0),
        Color::Indexed(index) => out.extend_from_slice(&[1, index]),
        Color::Rgb([r, g, b]) => out.extend_from_slice(&[2, r, g, b]),
    }
}

fn take_color(cursor: &mut Cursor<'_>) -> Result<Color, Error> {
    match cursor.u8()? {
        0 => Ok(Color::Default),
        1 => Ok(Color::Indexed(cursor.u8()?)),
        2 => Ok(Color::Rgb([cursor.u8()?, cursor.u8()?, cursor.u8()?])),
        _ => Err(Error::Malformed("bad color tag")),
    }
}

const TOKEN_EMPTY: u8 = 0x00;
const TOKEN_TEXT: u8 = 0x01;
const TOKEN_STYLE: u8 = 0x02;

/// Cell run encoding: a count, then per cell an optional style change
/// (`0x02 fg bg attrs`) and a text token. Printable ASCII is stored as itself,
/// so recorded terminal text stays greppable in uncompressed chunks.
pub(crate) fn put_cells(out: &mut Vec<u8>, cells: &[Cell]) {
    put_u64(out, cells.len() as u64);
    let mut style = (Color::Default, Color::Default, 0u16);
    for cell in cells {
        let cell_style = (cell.fg, cell.bg, cell.attrs);
        if cell_style != style {
            out.push(TOKEN_STYLE);
            put_color(out, cell.fg);
            put_color(out, cell.bg);
            put_u64(out, cell.attrs.into());
            style = cell_style;
        }
        match cell.text.as_bytes() {
            [] => out.push(TOKEN_EMPTY),
            [byte] if (0x20..0x7f).contains(byte) => out.push(*byte),
            bytes => {
                out.push(TOKEN_TEXT);
                put_bytes(out, bytes);
            }
        }
    }
}

/// Decodes a run of at most `limit` cells. The count is checked against
/// `limit` and against the bytes left (every cell takes at least one) before
/// anything is allocated.
pub(crate) fn take_cells(cursor: &mut Cursor<'_>, out: &mut Vec<Cell>, limit: usize) -> Result<(), Error> {
    let count = cursor.u64()?;
    if count > limit as u64 || count > cursor.remaining() as u64 {
        return Err(Error::Malformed("cell run longer than its grid or its bytes"));
    }
    out.reserve(count as usize);
    let mut style = (Color::Default, Color::Default, 0u16);
    for _ in 0..count {
        let mut token = cursor.u8()?;
        if token == TOKEN_STYLE {
            style = (take_color(cursor)?, take_color(cursor)?, cursor.u16()?);
            token = cursor.u8()?;
        }
        let text = match token {
            TOKEN_EMPTY => String::new(),
            TOKEN_TEXT => cursor.text(MAX_CELL_TEXT)?,
            0x20..0x7f => String::from(token as char),
            _ => return Err(Error::Malformed("bad cell token")),
        };
        out.push(Cell { text, fg: style.0, bg: style.1, attrs: style.2 });
    }
    Ok(())
}

pub(crate) fn put_cursor(out: &mut Vec<u8>, cursor: Option<(u16, u16)>) {
    match cursor {
        None => out.push(0),
        Some((row, col)) => {
            out.push(1);
            put_u64(out, row.into());
            put_u64(out, col.into());
        }
    }
}

pub(crate) fn take_cursor(cursor: &mut Cursor<'_>) -> Result<Option<(u16, u16)>, Error> {
    match cursor.u8()? {
        0 => Ok(None),
        1 => Ok(Some((cursor.u16()?, cursor.u16()?))),
        _ => Err(Error::Malformed("bad cursor tag")),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GitAction {
    Commit,
    Checkout,
    Push,
    Merge,
    /// Code 0: an action named by the hook.
    Other(String),
    /// A code (5 or above) from a newer writer; it carries no name and
    /// round-trips as is.
    Unknown(u64),
}

impl GitAction {
    /// The action's name, or `None` for an unknown code.
    pub fn name(&self) -> Option<&str> {
        match self {
            GitAction::Commit => Some("commit"),
            GitAction::Checkout => Some("checkout"),
            GitAction::Push => Some("push"),
            GitAction::Merge => Some("merge"),
            GitAction::Other(name) => Some(name),
            GitAction::Unknown(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GapReason {
    /// The pause key.
    Paused,
    /// The VM was parked.
    Parked,
    /// Another branch was live.
    Away,
    /// The user deleted the range.
    Deleted,
    /// The recorder stopped without sealing (crash or power loss).
    Interrupted,
    Unknown(u64),
}

impl GapReason {
    fn code(self) -> u64 {
        match self {
            GapReason::Paused => 1,
            GapReason::Parked => 2,
            GapReason::Away => 3,
            GapReason::Deleted => 4,
            GapReason::Interrupted => 5,
            GapReason::Unknown(code) => code,
        }
    }

    fn from_code(code: u64) -> Self {
        match code {
            1 => GapReason::Paused,
            2 => GapReason::Parked,
            3 => GapReason::Away,
            4 => GapReason::Deleted,
            5 => GapReason::Interrupted,
            code => GapReason::Unknown(code),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MarkerKind {
    /// OSC 133;C: the command line started running.
    CommandStart { command: String },
    /// OSC 133;D: the command finished. `command` repeats the text for search.
    CommandEnd { command: String, exit_code: i32 },
    Notification { app: String, summary: String, body: String },
    Git { repo: String, action: GitAction, reference: String, commit: String, summary: String },
    /// The pin key; a snapshot is taken at the same instant.
    Pin { label: String },
    /// A periodic snapshot was taken; `snapshot` is the snapshot store id.
    SnapshotTick { snapshot: String },
    /// A branch forks here. Derived from the tree log, not stored in segments.
    Fork { child: u64 },
    /// Nothing was recorded from `start` until this marker's time.
    Gap { start: u64, reason: GapReason },
    /// A marker from a newer writer: kept, searchable by time only.
    Unknown { tag: u64, body: Vec<u8> },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Marker {
    /// Microseconds since the UNIX epoch (the chunk time).
    pub time: u64,
    pub pane: Option<PaneId>,
    pub kind: MarkerKind,
}

impl Marker {
    /// Body without the time, which lives in the chunk header.
    pub fn encode_body(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_opt_pane(&mut out, &self.pane);
        let mut body = Vec::new();
        let tag = match &self.kind {
            MarkerKind::CommandStart { command } => {
                put_str(&mut body, command);
                1
            }
            MarkerKind::CommandEnd { command, exit_code } => {
                put_str(&mut body, command);
                put_i64(&mut body, (*exit_code).into());
                2
            }
            MarkerKind::Notification { app, summary, body: text } => {
                put_str(&mut body, app);
                put_str(&mut body, summary);
                put_str(&mut body, text);
                3
            }
            MarkerKind::Git { repo, action, reference, commit, summary } => {
                put_str(&mut body, repo);
                match action {
                    GitAction::Commit => put_u64(&mut body, 1),
                    GitAction::Checkout => put_u64(&mut body, 2),
                    GitAction::Push => put_u64(&mut body, 3),
                    GitAction::Merge => put_u64(&mut body, 4),
                    GitAction::Other(name) => {
                        put_u64(&mut body, 0);
                        put_str(&mut body, name);
                    }
                    GitAction::Unknown(code) => put_u64(&mut body, *code),
                }
                put_str(&mut body, reference);
                put_str(&mut body, commit);
                put_str(&mut body, summary);
                4
            }
            MarkerKind::Pin { label } => {
                put_str(&mut body, label);
                5
            }
            MarkerKind::SnapshotTick { snapshot } => {
                put_str(&mut body, snapshot);
                6
            }
            MarkerKind::Fork { child } => {
                put_u64(&mut body, *child);
                7
            }
            MarkerKind::Gap { start, reason } => {
                put_u64(&mut body, *start);
                put_u64(&mut body, reason.code());
                8
            }
            MarkerKind::Unknown { tag, body: raw } => {
                body.extend_from_slice(raw);
                *tag
            }
        };
        put_u64(&mut out, tag);
        put_bytes(&mut out, &body);
        out
    }

    pub fn decode_body(time: u64, bytes: &[u8]) -> Result<Self, Error> {
        let mut cursor = Cursor::new(bytes);
        let pane = take_opt_pane(&mut cursor)?;
        let tag = cursor.u64()?;
        let raw = cursor.bytes()?;
        let mut body = Cursor::new(raw);
        let kind = match tag {
            1 => MarkerKind::CommandStart { command: body.string()? },
            2 => MarkerKind::CommandEnd { command: body.string()?, exit_code: body.i32()? },
            3 => MarkerKind::Notification { app: body.string()?, summary: body.string()?, body: body.string()? },
            4 => {
                let repo = body.string()?;
                let action = match body.u64()? {
                    0 => GitAction::Other(body.string()?),
                    1 => GitAction::Commit,
                    2 => GitAction::Checkout,
                    3 => GitAction::Push,
                    4 => GitAction::Merge,
                    code => GitAction::Unknown(code),
                };
                MarkerKind::Git {
                    repo,
                    action,
                    reference: body.string()?,
                    commit: body.string()?,
                    summary: body.string()?,
                }
            }
            5 => MarkerKind::Pin { label: body.string()? },
            6 => MarkerKind::SnapshotTick { snapshot: body.string()? },
            7 => MarkerKind::Fork { child: body.u64()? },
            8 => MarkerKind::Gap { start: body.u64()?, reason: GapReason::from_code(body.u64_or(0)?) },
            tag => MarkerKind::Unknown { tag, body: raw.to_vec() },
        };
        Ok(Self { time, pane, kind })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_ids_round_trip_through_uuid_text() {
        let text = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let pane = PaneId::parse(text).unwrap();
        assert_eq!(alloc::format!("{pane}"), text);
        assert_eq!(PaneId::parse("0f8fad5b"), None);
    }

    #[test]
    fn unknown_layout_ops_survive_and_are_skipped() {
        let mut bytes = encode_layout_ops(&[LayoutOp::Attached(true)]);
        put_u64(&mut bytes, 99);
        put_bytes(&mut bytes, b"future");
        bytes.extend(encode_layout_ops(&[LayoutOp::Focus(None)]));
        let ops = decode_layout_ops(&bytes).unwrap();
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[1], LayoutOp::Unknown { tag: 99, body: b"future".to_vec() });
        let mut layout = Layout::default();
        ops.iter().for_each(|op| layout.apply(op));
        assert!(layout.attached);
    }

    #[test]
    fn records_from_a_newer_writer_with_extra_fields_still_decode() {
        let float = WindowFloat { x: -20, y: 0, w: 500, h: 1000, state: float_state::MAXIMISED, z: 3 };
        let chrome = WindowChrome { tile: Rect { left: -1, top: 0, width: 4, height: 3 }, corners: 9, separator: true, accent: 3, float: Some(float) };
        let window = Window { pane: PaneId([7; 16]), title: "t".into(), chrome: Some(chrome), ..Window::default() };
        let mut body = Vec::new();
        put_pane(&mut body, &window.pane);
        put_rect(&mut body, &window.rect);
        put_str(&mut body, &window.title);
        put_str(&mut body, &window.app);
        put_u64(&mut body, 0);
        put_u64(&mut body, 0);
        put_record(&mut body, |body| {
            put_rect(body, &chrome.tile);
            put_u64(body, chrome.corners.into());
            body.push(1);
            put_u64(body, chrome.accent.into());
            put_record(body, |body| {
                put_i64(body, float.x.into());
                put_i64(body, float.y.into());
                put_u64(body, float.w.into());
                put_u64(body, float.h.into());
                body.push(float.state);
                put_u64(body, float.z.into());
                put_str(body, "a float field added by format 1.3");
            });
            put_str(body, "a chrome field added by format 1.3");
        });
        put_str(&mut body, "a window field added by format 1.3");
        let mut op = Vec::new();
        put_bytes(&mut op, &body);
        let mut bytes = Vec::new();
        put_u64(&mut bytes, 2);
        put_bytes(&mut bytes, &op);
        assert_eq!(decode_layout_ops(&bytes).unwrap(), [LayoutOp::Window(window)]);
    }

    /// Format 1.2: a Cosmoja layout's floating places and chrome go round;
    /// a tiling one writes the 1.1 bytes, so 1.1 readers read either.
    #[test]
    fn cosmoja_places_and_chrome_round_trip_and_tiling_keeps_its_bytes() {
        let float = WindowFloat { x: 120, y: 40, w: 600, h: 700, state: float_state::MINIMISED, z: 7 };
        let chrome = WindowChrome { tile: Rect { left: 3, top: 2, width: 40, height: 20 }, corners: 15, separator: false, accent: 1, float: Some(float) };
        let scene = Scene { label: "main".into(), placeholder: None, cosmoja: Some(SceneCosmoja { wallpaper: "jacaranda".into(), glass: 1 }) };
        let layout = Layout {
            windows: alloc::vec![Window { pane: PaneId([1; 16]), title: "a".into(), chrome: Some(chrome), ..Window::default() }],
            scene: Some(scene.clone()),
            ..Layout::default()
        };
        let ops = [LayoutOp::Window(layout.windows[0].clone()), LayoutOp::Scene(scene)];
        assert_eq!(decode_layout_ops(&encode_layout_ops(&ops)).unwrap(), ops);
        let tiled = [
            LayoutOp::Window(Window { chrome: Some(WindowChrome { float: None, ..chrome }), ..layout.windows[0].clone() }),
            LayoutOp::Scene(Scene { label: "main".into(), placeholder: None, cosmoja: None }),
        ];
        let bytes = encode_layout_ops(&tiled);
        assert_eq!(decode_layout_ops(&bytes).unwrap(), tiled);
        assert!(encode_layout_ops(&ops).len() > bytes.len());
    }

    #[test]
    fn git_actions_from_a_newer_writer_keep_the_fields_after_them() {
        let mut body = Vec::new();
        put_str(&mut body, "~/src/app");
        put_u64(&mut body, 5);
        put_str(&mut body, "main");
        put_str(&mut body, "4be1c2a");
        put_str(&mut body, "rebased");
        let mut bytes = Vec::new();
        put_opt_pane(&mut bytes, &None);
        put_u64(&mut bytes, 4);
        put_bytes(&mut bytes, &body);
        let marker = Marker::decode_body(9, &bytes).unwrap();
        assert_eq!(
            marker.kind,
            MarkerKind::Git {
                repo: "~/src/app".into(),
                action: GitAction::Unknown(5),
                reference: "main".into(),
                commit: "4be1c2a".into(),
                summary: "rebased".into(),
            }
        );
        assert_eq!(marker.encode_body(), bytes);
    }
}
