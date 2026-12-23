// SPDX-License-Identifier: AGPL-3.0-only
//! The frame model between the renderer and the presenters. Owner: Main.
//!
//! The stream is data: every server string the client writes to the
//! terminal (rows, titles, panel text, notifications) reaches a presenter
//! as [`CellText`], which cannot hold a control character. So nothing in
//! the stream can make the client write an escape sequence of the server's
//! choosing, whichever presenter draws it.
//!
//! The renderer turns the mirror and the client's own state into a
//! [`Frame`]: the whole screen as cells, the images placed over or under
//! them, the cursor, the pointer shape, what each cell would hit, and the
//! revisions it drew (input is stamped with those). A presenter takes
//! `&Frame` and the [`ImageStore`], keeps its own record of what the
//! terminal shows and writes the difference.

use std::collections::HashMap;
use std::sync::Arc;

use smol_str::SmolStr;
use zydra_proto::pane::CursorShape;
pub use zydra_proto::scene::PointerShape;
use zydra_proto::{Rect, Screen};

pub use crate::local::links::Link;

/// Text the client may write to the terminal: it never holds a C0 control
/// (ESC and BEL included), DEL or a C1 control, because [`CellText::new`],
/// the only constructor, drops them. A cell holds one grapheme of it, or
/// nothing for a wide grapheme's right half; titles, notification text, link
/// targets and refusal hints reach the terminal as `CellText` too.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct CellText(SmolStr);

impl CellText {
    pub fn new(text: &str) -> Self {
        if text.chars().any(is_control) {
            Self(text.chars().filter(|char| !is_control(*char)).collect())
        } else {
            Self(SmolStr::new(text))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// C0 (U+0000 to U+001F), DEL and C1 (U+0080 to U+009F): a terminal may act
/// on any of them, C1 even when it arrives as UTF-8.
fn is_control(char: char) -> bool {
    matches!(u32::from(char), 0x00..=0x1f | 0x7f..=0x9f)
}

/// A colour resolved through the theme.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// One terminal cell as the presenters draw it: colours resolved, the
/// selection already applied.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Cell {
    pub text: CellText,
    pub fg: Rgb,
    pub bg: Rgb,
    pub attrs: u16,
    /// The hyperlink the cell belongs to: a target past the scheme gate
    /// (http, https, mailto), written by presenters through
    /// `local::links::LinkPen` as OSC 8. Cells compare by target.
    pub link: Option<Link>,
}

impl Cell {
    /// A blank cell in these colours.
    pub fn blank(fg: Rgb, bg: Rgb) -> Self {
        Self { text: CellText::default(), fg, bg, attrs: 0, link: None }
    }

    /// Whether images in the [`z::UNDER_CELLS`] band show in this cell.
    pub fn shows_under(&self) -> bool {
        self.attrs & DEFAULT_BG != 0
    }
}

/// A [`Cell::attrs`] bit beside `zydra_proto::attrs` (bits 0 to 5): the
/// cell shows the terminal's default background, so the images in the
/// [`z::UNDER_CELLS`] band show through it. Every other cell hides them:
/// that is how a panel, a menu, a toast or a window drawn over a pixel
/// window hides the picture beneath it, in every tier. Presenters that
/// draw no images draw `bg` as usual.
pub const DEFAULT_BG: u16 = 1 << 15;

/// The z order of [`Placement::z`], one scheme for the renderer, the
/// painter and every presenter (Kitty's own bands, which the image tiers
/// compose the same way):
///
/// - At or below [`z::UNDER_CELLS`]: under the cells. The image shows only
///   in cells with [`DEFAULT_BG`]; any other cell hides it. Kitty draws
///   these below `INT32_MIN / 2`, under every cell that sets a background.
/// - From `UNDER_CELLS + 1` to [`z::UNDER_TEXT`]: over the cells'
///   backgrounds, under their text. The image shows in every cell without
///   a glyph.
/// - From 0: over the text, in every cell it covers.
///
/// Within a band, a higher z is in front; equal z keeps the frame's order.
pub mod z {
    /// The highest z under the cells.
    pub const UNDER_CELLS: i8 = -65;
    /// The highest z under the text.
    pub const UNDER_TEXT: i8 = -1;
    /// A pixel window's picture as the renderer places it: under the
    /// cells, so whatever is drawn over the window hides it. The Kitty
    /// tier's painter moves it to its window's place in the stack.
    pub const PICTURE: i8 = UNDER_CELLS;

    /// Which band `z` lies in.
    pub fn band(z: i8) -> Band {
        if z <= UNDER_CELLS {
            Band::UnderCells
        } else if z <= UNDER_TEXT {
            Band::UnderText
        } else {
            Band::OverText
        }
    }

    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub enum Band {
        UnderCells,
        UnderText,
        OverText,
    }
}

/// One screenful for the presenters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    /// The terminal's size; `cells` has `cols * rows` entries.
    pub screen: Screen,
    /// Row by row, left to right. A wide grapheme's right half is a cell
    /// with empty text and the left half's colours.
    pub cells: Vec<Cell>,
    /// Back to front.
    pub images: Vec<Placement>,
    /// Shapes panels draw in place of cells, in drawing order; their
    /// cells hold the text substitute ([`Mark`]).
    pub marks: Vec<Mark>,
    /// Where each panel was drawn, back to front: its id and its cells
    /// (under Cosmoja the Zydra menu's drop-down, not the panel's own
    /// rect).
    pub panels: Vec<(u32, Rect)>,
    /// Where the terminal's own cursor shows (the focused pane's cursor,
    /// a caret), so the terminal draws its IME preedit there; `None`
    /// hides it.
    pub cursor: Option<CursorPlace>,
    pub pointer: PointerShape,
    pub hits: HitMap,
    pub drawn: Revisions,
}

impl Frame {
    /// A frame of blank cells in `fill`'s colours.
    pub fn new(screen: Screen, fill: &Cell) -> Self {
        let count = usize::from(screen.cols) * usize::from(screen.rows);
        Self { screen, cells: vec![fill.clone(); count], ..Self::default() }
    }

    fn index(&self, col: i32, row: i32) -> Option<usize> {
        let (col, row) = (u16::try_from(col).ok()?, u16::try_from(row).ok()?);
        (col < self.screen.cols && row < self.screen.rows).then(|| usize::from(row) * usize::from(self.screen.cols) + usize::from(col))
    }

    /// The cell at `col`, `row`, `None` off screen.
    pub fn cell(&self, col: i32, row: i32) -> Option<&Cell> {
        self.index(col, row).map(|index| &self.cells[index])
    }

    pub fn cell_mut(&mut self, col: i32, row: i32) -> Option<&mut Cell> {
        self.index(col, row).map(|index| &mut self.cells[index])
    }

    /// One row of cells, `None` off screen.
    pub fn row(&self, row: u16) -> Option<&[Cell]> {
        let cols = usize::from(self.screen.cols);
        (row < self.screen.rows).then(|| &self.cells[usize::from(row) * cols..][..cols])
    }

    /// Sets every cell of `rect` (clipped to the screen) to `fill`.
    pub fn fill(&mut self, rect: Rect, fill: &Cell) {
        for row in rect.top..rect.top.saturating_add(i32::from(rect.height)) {
            for col in rect.left..rect.left.saturating_add(i32::from(rect.width)) {
                if let Some(cell) = self.cell_mut(col, row) {
                    cell.clone_from(fill);
                }
            }
        }
    }
}

/// A shape a panel draws in place of cells: an icon, a key's chip, the
/// phone's code. Its cells hold the text substitute every tier shows; the
/// Kitty tier's painter draws the shape over them in the colours the cells
/// end up with (hover included), where panel `panel` is still on top.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mark {
    pub cells: Rect,
    pub panel: u32,
    pub shape: Shape,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Shape {
    /// A symbol by its number (`zydra_proto::scene::Symbol`), stroked in
    /// the cells' text colour.
    Symbol(u16),
    /// A key's chip with its legend.
    Keycap(String),
    /// One of the scene's images (an avatar), a circle when `round`.
    Image { image: u32, round: bool },
    /// A QR code, black on its white square.
    Qr(Arc<crate::qr::Code>),
    /// A powerline arrow pointing right, `fill` over the cell's ground (the
    /// status bar's workspace segment ends in one).
    Arrow([u8; 4]),
}

/// The terminal cursor's place and look.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CursorPlace {
    pub col: u16,
    pub row: u16,
    pub shape: CursorShape,
    pub blink: bool,
}

/// An image placed over cells: a pixel window's commit or a paint layer's
/// tile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Placement {
    /// The image in the [`ImageStore`].
    pub key: ImageKey,
    /// The cells it covers; it may lie partly off screen.
    pub cells: Rect,
    /// Its band and order ([`z`]).
    pub z: i8,
    pub source: ImageSource,
    /// A pixel window's picture shows inside its frame as the SSH
    /// compositor masks it: its 1 px edge clear and these
    /// [`zydra_proto::scene::corner_bits`] corners rounded, at the size it
    /// is drawn ([`mask_coverage`]). `None`: shown whole.
    pub rounded: Option<u8>,
}

/// How much of the pixel at `x`, `y` of a picture drawn `width` x
/// `height` pixels shows under the mask [`Placement::rounded`] names, 0 to
/// 255 (`desktop-paint`'s, which the guest applies).
pub fn mask_coverage(corners: u8, width: u32, height: u32, x: u32, y: u32) -> u8 {
    zydra_desktop_paint::chrome::inner_rounded_coverage(width, height, corner_mask(corners), x, y)
}

/// `corner_bits` as `desktop-paint` takes them.
pub fn corner_mask(bits: u8) -> zydra_desktop_paint::layout::CornerMask {
    zydra_desktop_paint::layout::CornerMask::from_bits(bits)
}

/// `rgba`, a `width` x `height` picture, with the mask `corners` names
/// applied (the Kitty tier uploads it so).
pub fn masked(rgba: &[u8], width: u32, height: u32, corners: u8) -> Vec<u8> {
    let mut out = rgba.to_vec();
    // It fails only for bytes that are not `width * height * 4`, which the
    // store never holds; such pixels go unmasked.
    let _ = zydra_desktop_paint::chrome::apply_inner_rounded_mask(&mut out, width, height, corner_mask(corners));
    out
}

/// A source of windows (`crate::sources`) by its place in the client's
/// list, the started desktop 0. Each source numbers its own windows and
/// panes, so two sources may give different windows the same handle:
/// every key that names a window or a pane carries its source too
/// ([`WindowKey`], [`PaneKey`], [`ImageKey::tile`], [`ImageSource`],
/// [`Hit`]).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SourceId(pub u8);

impl SourceId {
    /// The most sources [`ImageKey::tile`] tells apart.
    pub const COUNT: usize = 16;

    /// Source `index` of the client's list (`crate::sources`, which holds
    /// at most [`SourceId::COUNT`]).
    pub fn of(index: usize) -> Self {
        Self(u8::try_from(index).expect("a source's index fits a byte"))
    }
}

/// A window by its source and its handle there.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WindowKey {
    pub source: SourceId,
    pub window: u32,
}

/// A terminal pane by its source and its handle there.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PaneKey {
    pub source: SourceId,
    pub pane: u32,
}

/// Names an image in the [`ImageStore`]: the same key, the same pixels.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ImageKey(pub u64);

impl ImageKey {
    /// The bit of the client's own screens' images (`crate::side`): bit 62,
    /// below the tiles' bit 63, so the painter keeps both apart from its
    /// own.
    pub const SIDE: u64 = 1 << 62;

    /// A pixel window's picture as of `commit` ([`crate::surfaces`]
    /// stores it, the renderer places it). Tile keys have the top bit
    /// set, then 23 bits of the window's handle, 4 of its source
    /// ([`SourceId::COUNT`]) and 36 of the commit; other images keep the
    /// top bit clear.
    pub const fn tile(source: SourceId, window: u32, commit: u64) -> Self {
        Self(1 << 63 | (window as u64 & 0x7f_ffff) << 40 | (source.0 as u64 & 0xf) << 36 | commit & 0xf_ffff_ffff)
    }
}

/// Where an image's pixels came from.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ImageSource {
    /// A pixel window's surface as of `commit` (the tile family).
    Tile { source: SourceId, window: u32, commit: u64 },
    /// A tile of a layer `paint.rs` draws with `desktop-paint` (backdrop,
    /// chrome, glass); the layer numbers are the painter's.
    Paint { layer: u16, tile: u32 },
}

impl ImageSource {
    /// The pixel window it shows and the commit, for a tile.
    pub fn tile(self) -> Option<(WindowKey, u64)> {
        match self {
            Self::Tile { source, window, commit } => Some((WindowKey { source, window }, commit)),
            Self::Paint { .. } => None,
        }
    }
}

/// What a cell hits, as input sees it. What names a window or a pane
/// names its source too ([`Hit::source`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hit {
    /// A window outside its content: its frame, a pixel window.
    Window { source: SourceId, window: u32 },
    /// A cell of a terminal pane.
    Pane { source: SourceId, window: u32, pane: u32 },
    /// A panel; `action` is the hit target under the cell, `None` for the
    /// panel's body, which still keeps clicks from the windows below.
    Panel { panel: u32, action: Option<u32> },
    /// Cosmoja chrome the client draws: a title bar, its buttons, the
    /// resize band around a frame.
    Chrome { source: SourceId, window: u32, part: zydra_proto::cosmoja::FrameHit },
    /// A Cosmoja dock item, by id.
    Dock { item: u32 },
    /// The Cosmoja top bar; `action` 0 is not clickable.
    TopBar { action: u32 },
    /// A window's card in the overview.
    Overview { source: SourceId, window: u32 },
    /// A notification's toast, by notification id.
    Toast { id: u64 },
    /// A scrolled pane's "Jump to live".
    Live { source: SourceId, pane: u32 },
    /// The past's badge's "Back to live" (`render::past`).
    BackToLive,
}

impl Hit {
    /// The source of the window or pane it names; `None` when it names
    /// neither.
    pub fn source(self) -> Option<SourceId> {
        match self {
            Self::Window { source, .. } | Self::Pane { source, .. } | Self::Chrome { source, .. } | Self::Overview { source, .. } | Self::Live { source, .. } => Some(source),
            Self::Panel { .. } | Self::Dock { .. } | Self::TopBar { .. } | Self::Toast { .. } | Self::BackToLive => None,
        }
    }
}

/// A hit and the cell inside its area, from the area's top-left corner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HitAt {
    pub hit: Hit,
    pub col: u16,
    pub row: u16,
}

/// Maps a cell to what it hits: areas in drawing order, later ones on top.
/// Input turns a click into `PanelAction`, `Focus` or `Pointer` with it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HitMap {
    areas: Vec<(Rect, Hit)>,
}

impl HitMap {
    /// Adds an area above the ones added before.
    pub fn push(&mut self, rect: Rect, hit: Hit) {
        if rect.width > 0 && rect.height > 0 {
            self.areas.push((rect, hit));
        }
    }

    /// Whether some area hits `hit`.
    pub fn has(&self, hit: Hit) -> bool {
        self.areas.iter().any(|(_, area)| *area == hit)
    }

    /// The topmost area under `col`, `row`.
    pub fn at(&self, col: u16, row: u16) -> Option<HitAt> {
        let (rect, hit) = self.area(col, row)?;
        Some(HitAt { hit, col: (i64::from(col) - i64::from(rect.left)) as u16, row: (i64::from(row) - i64::from(rect.top)) as u16 })
    }

    /// The topmost area under `col`, `row` and what it hits.
    pub fn area(&self, col: u16, row: u16) -> Option<(Rect, Hit)> {
        let (col, row) = (i64::from(col), i64::from(row));
        self.areas.iter().rev().copied().find(|(rect, _)| {
            let (left, top) = (i64::from(rect.left), i64::from(rect.top));
            (left..left + i64::from(rect.width)).contains(&col) && (top..top + i64::from(rect.height)).contains(&row)
        })
    }
}

/// The revisions a frame drew: input names them, so the server applies
/// it to what the user saw.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Revisions {
    pub scene: u64,
    /// Each drawn pane's revision.
    pub panes: Vec<(PaneKey, u64)>,
}

impl Revisions {
    /// The drawn revision of `pane`, 0 when the frame did not draw it.
    pub fn pane(&self, pane: PaneKey) -> u64 {
        self.panes.iter().find(|(drawn, _)| *drawn == pane).map_or(0, |(_, revision)| *revision)
    }
}

/// Pixels by key: the original PNG (Kitty and iTerm2 send it as it came)
/// and the decoded RGBA (Sixel, half blocks and composing), decoded once
/// on first use.
#[derive(Debug, Default)]
pub struct ImageStore {
    images: HashMap<ImageKey, StoredImage>,
}

#[derive(Debug)]
struct StoredImage {
    width: u32,
    height: u32,
    png: Option<Arc<[u8]>>,
    rgba: Option<Arc<[u8]>>,
}

/// Why an image was not stored.
#[derive(Debug)]
pub enum ImageError {
    /// Not a PNG the decoder takes.
    Png(png::DecodingError),
    /// More pixels than [`MAX_IMAGE_PIXELS`], or a zero side.
    Size { width: u32, height: u32 },
    /// RGBA bytes that are not `width * height * 4`.
    Length,
    /// A PNG colour type the decoder did not expand to RGBA.
    Format,
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Png(error) => write!(f, "PNG: {error}"),
            Self::Size { width, height } => write!(f, "an image of {width}x{height} pixels"),
            Self::Length => f.write_str("RGBA bytes of the wrong length"),
            Self::Format => f.write_str("a PNG colour type that did not expand"),
        }
    }
}

impl std::error::Error for ImageError {}

/// The largest image the store takes: the mirror's limit for a pixel
/// window's surface (`zydra_proto::mirror`).
pub const MAX_IMAGE_PIXELS: u64 = 16 << 20;

fn check_size(width: u32, height: u32) -> Result<(), ImageError> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels > MAX_IMAGE_PIXELS { Err(ImageError::Size { width, height }) } else { Ok(()) }
}

impl ImageStore {
    /// Stores a PNG under `key`, replacing what was there. Only the
    /// header is read now; the pixels are decoded on the first `rgba`.
    pub fn insert_png(&mut self, key: ImageKey, png: Arc<[u8]>) -> Result<(), ImageError> {
        let reader = png::Decoder::new(std::io::Cursor::new(&png[..])).read_info().map_err(ImageError::Png)?;
        let (width, height) = (reader.info().width, reader.info().height);
        check_size(width, height)?;
        self.images.insert(key, StoredImage { width, height, png: Some(png), rgba: None });
        Ok(())
    }

    /// Stores RGBA pixels under `key`, replacing what was there.
    pub fn insert_rgba(&mut self, key: ImageKey, width: u32, height: u32, rgba: Arc<[u8]>) -> Result<(), ImageError> {
        check_size(width, height)?;
        if rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            return Err(ImageError::Length);
        }
        self.images.insert(key, StoredImage { width, height, png: None, rgba: Some(rgba) });
        Ok(())
    }

    pub fn contains(&self, key: ImageKey) -> bool {
        self.images.contains_key(&key)
    }

    /// Width and height in pixels.
    pub fn size(&self, key: ImageKey) -> Option<(u32, u32)> {
        self.images.get(&key).map(|image| (image.width, image.height))
    }

    /// The PNG as it was stored, `None` for an image stored as RGBA.
    pub fn png(&self, key: ImageKey) -> Option<&Arc<[u8]>> {
        self.images.get(&key)?.png.as_ref()
    }

    /// The pixels as RGBA rows, top to bottom, decoding a PNG once. A PNG
    /// that fails to decode is dropped from the store.
    pub fn rgba(&mut self, key: ImageKey) -> Option<Arc<[u8]>> {
        let image = self.images.get_mut(&key)?;
        if image.rgba.is_none() {
            let decoded = image.png.as_deref().map(decode_rgba);
            match decoded {
                Some(Ok((_, _, rgba))) => image.rgba = Some(rgba.into()),
                _ => {
                    self.images.remove(&key);
                    return None;
                }
            }
        }
        image.rgba.clone()
    }

    pub fn remove(&mut self, key: ImageKey) {
        self.images.remove(&key);
    }

    /// Keeps only the images `keep` holds to.
    pub fn retain(&mut self, mut keep: impl FnMut(ImageKey) -> bool) {
        self.images.retain(|key, _| keep(*key));
    }

    pub fn len(&self) -> usize {
        self.images.len()
    }

    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }
}

/// A PNG's pixels as 8-bit RGBA.
/// A PNG's width, height and RGBA rows.
pub(crate) fn decode_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(ImageError::Png)?;
    let (width, height) = (reader.info().width, reader.info().height);
    check_size(width, height)?;
    let mut buffer = vec![0; reader.output_buffer_size().ok_or(ImageError::Size { width, height })?];
    let info = reader.next_frame(&mut buffer).map_err(ImageError::Png)?;
    buffer.truncate(info.buffer_size());
    let pixels = width as usize * height as usize;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buffer,
        png::ColorType::Rgb => buffer.chunks_exact(3).take(pixels).flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buffer.chunks_exact(2).take(pixels).flat_map(|pair| [pair[0], pair[0], pair[0], pair[1]]).collect(),
        png::ColorType::Grayscale => buffer.iter().take(pixels).flat_map(|grey| [*grey, *grey, *grey, 255]).collect(),
        // normalize_to_color8 expands a palette; never here.
        png::ColorType::Indexed => return Err(ImageError::Format),
    };
    Ok((width, height, rgba))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zydra_proto::Rect;

    use super::{CellText, Hit, HitAt, HitMap, ImageKey, ImageStore, PaneKey, Revisions, SourceId};

    fn is_control(char: char) -> bool {
        matches!(u32::from(char), 0x00..=0x1f | 0x7f..=0x9f)
    }

    #[test]
    fn cell_text_never_holds_a_control_character() {
        for code in 0..=0x10ffff_u32 {
            let Some(char) = char::from_u32(code) else { continue };
            let mut buffer = [0; 4];
            let text = CellText::new(char.encode_utf8(&mut buffer));
            assert_eq!(text.is_empty(), is_control(char), "U+{code:04X}");
        }
        // A title that tries to set the clipboard and then ring the bell,
        // in 7-bit and 8-bit (C1, as UTF-8) forms.
        let text = CellText::new("a\u{1b}]52;c;cGF3bmVk\u{7}b\u{9d}0;x\u{9c}\u{9b}2Jc\u{7f}");
        assert_eq!(text.as_str(), "a]52;c;cGF3bmVkb0;x2Jc");
        // Wide and combined graphemes pass whole.
        assert_eq!(CellText::new("\u{1f469}\u{200d}\u{1f4bb}").as_str(), "\u{1f469}\u{200d}\u{1f4bb}");
        assert_eq!(CellText::new("e\u{301}").as_str(), "e\u{301}");
    }

    #[test]
    fn the_topmost_area_hits_with_its_own_cell() {
        let mut hits = HitMap::default();
        hits.push(Rect { left: 0, top: 0, width: 10, height: 5 }, Hit::Pane { source: SourceId(0), window: 1, pane: 7 });
        hits.push(Rect { left: 4, top: 2, width: 6, height: 2 }, Hit::Panel { panel: 3, action: None });
        hits.push(Rect { left: 5, top: 3, width: 2, height: 1 }, Hit::Panel { panel: 3, action: Some(9) });
        hits.push(Rect { left: -2, top: 0, width: 0, height: 9 }, Hit::Window { source: SourceId(0), window: 2 });
        assert_eq!(hits.at(1, 1), Some(HitAt { hit: Hit::Pane { source: SourceId(0), window: 1, pane: 7 }, col: 1, row: 1 }));
        assert_eq!(hits.at(4, 2), Some(HitAt { hit: Hit::Panel { panel: 3, action: None }, col: 0, row: 0 }));
        assert_eq!(hits.at(6, 3), Some(HitAt { hit: Hit::Panel { panel: 3, action: Some(9) }, col: 1, row: 0 }));
        assert_eq!(hits.at(10, 0), None);
    }

    /// Each source's panes by their own handles: the same handle of two
    /// sources is two panes.
    #[test]
    fn revisions_name_what_was_drawn() {
        let pane = |source: u8, pane: u32| PaneKey { source: SourceId(source), pane };
        let drawn = Revisions { scene: 4, panes: vec![(pane(0, 1), 10), (pane(0, 2), 20), (pane(1, 2), 30)] };
        assert_eq!((drawn.pane(pane(0, 2)), drawn.pane(pane(1, 2)), drawn.pane(pane(0, 3)), drawn.pane(pane(1, 1))), (20, 30, 0, 0));
    }

    /// Two sources' windows with the same handle and commit are two
    /// pictures: their tile keys differ, each in the tile family (top bit)
    /// and apart from the client's own screens' images.
    #[test]
    fn two_sources_tiles_of_one_handle_have_their_own_keys() {
        let keys: Vec<ImageKey> = (0..SourceId::COUNT).map(|source| ImageKey::tile(SourceId::of(source), 7, 1)).collect();
        for (index, key) in keys.iter().enumerate() {
            assert!(keys[index + 1..].iter().all(|other| other != key), "{index}");
            assert_eq!(key.0 & (1 << 63 | ImageKey::SIDE), 1 << 63);
        }
        assert_ne!(ImageKey::tile(SourceId(0), 7, 1), ImageKey::tile(SourceId(0), 7, 2));
        assert_ne!(ImageKey::tile(SourceId(0), 7, 1), ImageKey::tile(SourceId(0), 8, 1));
    }

    #[test]
    fn the_store_keeps_a_png_and_decodes_it_once() {
        let mut encoded = Vec::new();
        let mut encoder = png::Encoder::new(&mut encoded, 2, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.write_header().unwrap().write_image_data(&[255, 0, 0, 0, 0, 255]).unwrap();
        let png: Arc<[u8]> = encoded.into();
        let mut store = ImageStore::default();
        store.insert_png(ImageKey(1), png.clone()).unwrap();
        assert_eq!(store.size(ImageKey(1)), Some((2, 1)));
        assert_eq!(store.png(ImageKey(1)), Some(&png));
        assert_eq!(&store.rgba(ImageKey(1)).unwrap()[..], [255, 0, 0, 255, 0, 0, 255, 255]);
        assert!(store.insert_png(ImageKey(2), Arc::from(&b"not a png"[..])).is_err());
        assert!(store.insert_rgba(ImageKey(3), 2, 2, Arc::from(&[0u8; 15][..])).is_err());
        assert!(store.insert_rgba(ImageKey(3), 0, 2, Arc::from(&[][..])).is_err());
        store.insert_rgba(ImageKey(3), 1, 1, Arc::from(&[1u8, 2, 3, 4][..])).unwrap();
        store.retain(|key| key == ImageKey(3));
        assert_eq!((store.len(), store.contains(ImageKey(1))), (1, false));
    }
}
