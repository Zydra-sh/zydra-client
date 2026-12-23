// SPDX-License-Identifier: AGPL-3.0-only
//! The Kitty graphics presenter: the frame's cells as text (the changed
//! span of each row, the default background where `paint.rs` says images
//! show through), and its images through the Kitty graphics protocol:
//! uploads, placements at their z, damage edits on a pixel window's image,
//! and deletes.
//!
//! - A paint layer is uploaded once per key (keys change with their
//!   pixels) as the PNG `paint.rs` stored, `f=100`, base64 in 4096 byte
//!   chunks; a key that leaves the frame is deleted with its data.
//! - A move or a z change places the image again (`a=p` with the same
//!   placement id replaces it) and sends no pixels. A placement partly off
//!   screen is cropped to its visible cells with a source rectangle.
//! - A pixel window is one image per window. With the commits' log
//!   ([`Tiles`]) on Kitty itself ([`Options::edits`]), the image is the
//!   keyframe's PNG as it came and each later commit's rects go as frame
//!   edits (`a=f,r=1,C=1`) onto it, those a later rect covers skipped: no
//!   decoding, no encoding, and only the newest pixels are sent. Otherwise
//!   (a terminal without frame edits, a log that starts after the picture
//!   on screen) each commit's picture from the store (`crate::surfaces`)
//!   replaces the image whole, as a PNG.
//! - With Unicode placeholders ([`Options::placeholders`]) a pixel window
//!   is a virtual placement, and its cells that nothing covers (the hit
//!   map's topmost area there is the window itself) are U+10EEEE with row
//!   and column diacritics and the image id in the foreground colour, so a
//!   menu's cells over it simply replace them. Such a picture never takes
//!   frame edits: Kitty 0.48 draws nothing through the placeholders of an
//!   image an `a=f` touched, so each commit's picture goes whole from the
//!   store.
//! - Images pause before text: the text and the placements of images
//!   already on the terminal go first, inside one synchronized update;
//!   uploads and edits follow, at most as many bytes as the terminal took
//!   in 16 ms ([`KittyPresenter::wrote`]), the frontmost first and the
//!   wallpaper last; deletes come last, once what replaces an image is
//!   there. What did not fit waits for the next frame
//!   ([`KittyPresenter::pending`]).
//! - A terminal that reads shared memory ([`Options::shm`]: Kitty on this
//!   computer) gets every picture as raw RGBA in a shared memory object,
//!   nothing encoded and a few bytes through its input. A tiled window's
//!   tiles keep their image ids: a changed tile is sent again under its
//!   id and placed again (Kitty drops an image's placements when its id
//!   is sent again), inside the frame's synchronized update, so the cells
//!   never change and nothing waits a frame or is deleted (the placement
//!   alone makes Kitty draw, 0.48.2 and 0.49.2). Kitty parses an upload
//!   in about 10 ms per
//!   1859x986 picture (2026-12-14, Kitty 0.49.2, Intel HD 630); sent
//!   faster than it parses, it never draws (0 frames/s at 120 pictures/s),
//!   so after a frame with pixels a query (`a=q`) is the fence: no pixels
//!   go until the terminal answered it ([`fence_reply`]), or
//!   [`FENCE_WAIT`] passed.
//!
//! Every command but the fence asks for no reply (`q=2`), so nothing else
//! lands in the input stream. Nothing the stream sends reaches the
//! terminal but as [`crate::frame::CellText`] and image bytes inside these
//! commands.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use unicode_width::UnicodeWidthStr;
use zydra_proto::pane::CursorShape;
use zydra_proto::tile::TileFormat;
use zydra_proto::{Screen, attrs};

use super::Presenter;
use crate::frame::{Cell, CellText, CursorPlace, DEFAULT_BG, Frame, Hit, ImageKey, ImageSource, ImageStore, Placement, Rgb, WindowKey, mask_coverage, masked, z};
use crate::local::links::LinkPen;
use crate::paint::{self, Edit, Surface, Tiles};

/// Kitty draws an image whose z is below this under every cell that sets
/// a background colour.
pub const UNDER_CELLS_Z: i32 = -1_073_741_824;

/// The terminal's z for a frame's z ([`crate::frame::z`]): at or below
/// [`z::UNDER_CELLS`] into the band under the cells' backgrounds, in the
/// same order; the rest as it is.
pub fn kitty_z(frame_z: i8) -> i32 {
    if frame_z <= z::UNDER_CELLS { UNDER_CELLS_Z - 1 - i32::from(z::UNDER_CELLS - frame_z) } else { i32::from(frame_z) }
}

/// The unicode placeholder (U+10EEEE) and Kitty's row and column
/// diacritics (`gen/rowcolumn-diacritics.txt`): the Nth entry encodes N.
pub(crate) const PLACEHOLDER: char = '\u{10EEEE}';
pub(crate) const DIACRITICS: [u32; 297] = [
    0x0305, 0x030D, 0x030E, 0x0310, 0x0312, 0x033D, 0x033E, 0x033F, 0x0346, 0x034A, 0x034B, 0x034C, 0x0350, 0x0351, 0x0352, 0x0357, 0x035B, 0x0363, 0x0364,
    0x0365, 0x0366, 0x0367, 0x0368, 0x0369, 0x036A, 0x036B, 0x036C, 0x036D, 0x036E, 0x036F, 0x0483, 0x0484, 0x0485, 0x0486, 0x0487, 0x0592, 0x0593, 0x0594,
    0x0595, 0x0597, 0x0598, 0x0599, 0x059C, 0x059D, 0x059E, 0x059F, 0x05A0, 0x05A1, 0x05A8, 0x05A9, 0x05AB, 0x05AC, 0x05AF, 0x05C4, 0x0610, 0x0611, 0x0612,
    0x0613, 0x0614, 0x0615, 0x0616, 0x0617, 0x0657, 0x0658, 0x0659, 0x065A, 0x065B, 0x065D, 0x065E, 0x06D6, 0x06D7, 0x06D8, 0x06D9, 0x06DA, 0x06DB, 0x06DC,
    0x06DF, 0x06E0, 0x06E1, 0x06E2, 0x06E4, 0x06E7, 0x06E8, 0x06EB, 0x06EC, 0x0730, 0x0732, 0x0733, 0x0735, 0x0736, 0x073A, 0x073D, 0x073F, 0x0740, 0x0741,
    0x0743, 0x0745, 0x0747, 0x0749, 0x074A, 0x07EB, 0x07EC, 0x07ED, 0x07EE, 0x07EF, 0x07F0, 0x07F1, 0x07F3, 0x0816, 0x0817, 0x0818, 0x0819, 0x081B, 0x081C,
    0x081D, 0x081E, 0x081F, 0x0820, 0x0821, 0x0822, 0x0823, 0x0825, 0x0826, 0x0827, 0x0829, 0x082A, 0x082B, 0x082C, 0x082D, 0x0951, 0x0953, 0x0954, 0x0F82,
    0x0F83, 0x0F86, 0x0F87, 0x135D, 0x135E, 0x135F, 0x17DD, 0x193A, 0x1A17, 0x1A75, 0x1A76, 0x1A77, 0x1A78, 0x1A79, 0x1A7A, 0x1A7B, 0x1A7C, 0x1B6B, 0x1B6D,
    0x1B6E, 0x1B6F, 0x1B70, 0x1B71, 0x1B72, 0x1B73, 0x1CD0, 0x1CD1, 0x1CD2, 0x1CDA, 0x1CDB, 0x1CE0, 0x1DC0, 0x1DC1, 0x1DC3, 0x1DC4, 0x1DC5, 0x1DC6, 0x1DC7,
    0x1DC8, 0x1DC9, 0x1DCB, 0x1DCC, 0x1DD1, 0x1DD2, 0x1DD3, 0x1DD4, 0x1DD5, 0x1DD6, 0x1DD7, 0x1DD8, 0x1DD9, 0x1DDA, 0x1DDB, 0x1DDC, 0x1DDD, 0x1DDE, 0x1DDF,
    0x1DE0, 0x1DE1, 0x1DE2, 0x1DE3, 0x1DE4, 0x1DE5, 0x1DE6, 0x1DFE, 0x20D0, 0x20D1, 0x20D4, 0x20D5, 0x20D6, 0x20D7, 0x20DB, 0x20DC, 0x20E1, 0x20E7, 0x20E9,
    0x20F0, 0x2CEF, 0x2CF0, 0x2CF1, 0x2DE0, 0x2DE1, 0x2DE2, 0x2DE3, 0x2DE4, 0x2DE5, 0x2DE6, 0x2DE7, 0x2DE8, 0x2DE9, 0x2DEA, 0x2DEB, 0x2DEC, 0x2DED, 0x2DEE,
    0x2DEF, 0x2DF0, 0x2DF1, 0x2DF2, 0x2DF3, 0x2DF4, 0x2DF5, 0x2DF6, 0x2DF7, 0x2DF8, 0x2DF9, 0x2DFA, 0x2DFB, 0x2DFC, 0x2DFD, 0x2DFE, 0x2DFF, 0xA66F, 0xA67C,
    0xA67D, 0xA6F0, 0xA6F1, 0xA8E0, 0xA8E1, 0xA8E2, 0xA8E3, 0xA8E4, 0xA8E5, 0xA8E6, 0xA8E7, 0xA8E8, 0xA8E9, 0xA8EA, 0xA8EB, 0xA8EC, 0xA8ED, 0xA8EE, 0xA8EF,
    0xA8F0, 0xA8F1, 0xAAB0, 0xAAB2, 0xAAB3, 0xAAB7, 0xAAB8, 0xAABE, 0xAABF, 0xAAC1, 0xFE20, 0xFE21, 0xFE22, 0xFE23, 0xFE24, 0xFE25, 0xFE26, 0x10A0F, 0x10A38,
    0x1D185, 0x1D186, 0x1D187, 0x1D188, 0x1D189, 0x1D1AA, 0x1D1AB, 0x1D1AC, 0x1D1AD, 0x1D242, 0x1D243, 0x1D244,
];

/// Image ids stay below 2^24, so a placeholder's foreground colour carries
/// the whole id.
const MAX_ID: u32 = 0xFF_FFFF;
/// Base64 bytes per transmission chunk (the protocol's limit).
const CHUNK: usize = 4096;

/// Image bytes a frame may send before the terminal's pace is known, and
/// the bounds once it is.
const FIRST_ROOM: usize = 8 << 20;
const MIN_ROOM: usize = 64 << 10;
const MAX_ROOM: usize = 16 << 20;
/// One frame of the client's pacing.
const FRAME: f64 = 0.016;
/// The one placement each image has.
const PLACEMENT: u32 = 1;
/// Fence query ids ([`fence_reply`]): above every image id, so a reply
/// names a fence and nothing else.
const FENCE_BASE: u32 = 0xF000_0000;
/// How long pixels wait for a fence's answer before they go anyway (a
/// terminal that does not answer queries).
pub const FENCE_WAIT: Duration = Duration::from_millis(250);
/// How long after a fence's answer the presenter makes Kitty draw again
/// (`KittyPresenter::touch`): Kitty 0.49.2 shows a picture it was just
/// sent at its next repaint but one, and a cell rewritten 20 ms after the
/// pictures made it draw them where one rewritten at once did not
/// (RcTiling's probe, 2026-12-20).
pub const REDRAW_AFTER: Duration = Duration::from_millis(40);
/// The newest fence the terminal answered, as the input parser saw it.
static FENCE_ANSWERED: AtomicU32 = AtomicU32::new(0);

/// A Kitty graphics reply the input parser read (an APC string's body,
/// `Gi=<id>;OK`): a fence's answer wakes the UI loop, whose frame waits
/// for it ([`KittyPresenter::pending`]). Other replies are ignored.
pub fn fence_reply(body: &[u8]) {
    let Some(header) = body.strip_prefix(b"G").and_then(|body| body.split(|byte| *byte == b';').next()) else { return };
    let id = header.split(|byte| *byte == b',').find_map(|field| std::str::from_utf8(field.strip_prefix(b"i=")?).ok()?.parse::<u32>().ok());
    if let Some(id) = id.filter(|id| *id >= FENCE_BASE) {
        FENCE_ANSWERED.store(id, Ordering::Release);
        crate::writer::WAKE.notify_one();
    }
}

/// How this terminal takes Kitty graphics (the probe's profile).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Options {
    /// Unicode placeholders for pixel windows (`Profile::placeholders`).
    pub placeholders: bool,
    /// DEC 2026 synchronized updates.
    pub sync: bool,
    /// Animation frame edits (`a=f`) work: Kitty itself.
    pub edits: bool,
    /// Pixel windows' pictures are encoded on a thread of their own
    /// ([`Encoder`]); without it in the frame that shows them.
    pub background: bool,
    /// A pixel window shown through placeholders goes as tiles of
    /// [`TILE_COLS`] x [`TILE_ROWS`] cells (bands across it by shared
    /// memory), each its own image, so a commit re-sends only the tiles
    /// whose pixels changed ([`Tiled`]).
    pub tiles: bool,
    /// The terminal reads pictures from shared memory (`t=s`, the probe's
    /// `Capabilities::shm`): it runs on this computer, so tiles go as raw
    /// RGBA in a shared memory object, not encoded and not through the
    /// terminal's input.
    pub shm: bool,
}

/// What an image on the terminal stands for: a paint layer by its key, a
/// pixel window by its source and handle.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Slot {
    Paint(ImageKey),
    Tile(WindowKey),
}

/// Where an image's pixels came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Origin {
    Paint,
    /// The log's surface `serial`, up to `commit`.
    Log { serial: u64, commit: u64 },
    /// The store's picture under this key.
    Store(ImageKey),
}

/// An image on the terminal.
#[derive(Debug)]
struct Uploaded {
    id: u32,
    size: (u32, u32),
    origin: Origin,
    /// The mask its pixels went with ([`Placement::rounded`]).
    rounded: Option<u8>,
    /// The cells of its virtual placement, with placeholders.
    virtual_cells: Option<(u16, u16)>,
}

/// Where a placement shows: its visible cells, the part of the image
/// there, and its z.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Shown {
    col: u16,
    row: u16,
    cols: u16,
    rows: u16,
    source: (u32, u32, u32, u32),
    whole: bool,
    z: i32,
}

pub struct KittyPresenter {
    options: Options,
    /// The tile commits as they came; without it every commit's picture
    /// comes from the store.
    tiles: Option<Tiles>,
    /// What the terminal shows, `None` before the first frame and after
    /// `invalidate`.
    cells: Option<(Screen, Vec<Cell>)>,
    cursor: Option<Option<CursorPlace>>,
    uploaded: HashMap<Slot, Uploaded>,
    placed: HashMap<Slot, Shown>,
    next_id: u32,
    /// Bytes per second the terminal took, as the app measured its writes.
    rate: Option<f64>,
    /// Something waits for room in a later frame.
    waiting: bool,
    /// The terminal may hold images of ours we no longer know.
    clear: bool,
    /// Images a new transmission replaced, deleted once it is placed.
    retired: Vec<u32>,
    encoder: Encoder,
    /// Pixel windows shown as tiles ([`Options::tiles`]).
    tiled: HashMap<Slot, Tiled>,
    /// The fence sent after the last frame with pixels, and when
    /// ([`Options::shm`]).
    fence: Option<(u32, Instant)>,
    next_fence: u32,
    /// This frame waits for the fence: pixels hold back.
    fenced: bool,
    /// This frame sent pixels: a fence follows it.
    sent_pixels: bool,
    /// Pixel window commits written to the terminal, not reported yet
    /// ([`Presenter::shown`]).
    ready: Vec<(WindowKey, u64)>,
    /// Writes a frame's tiles into shared memory side by side.
    writers: ShmWriters,
    /// Shared memory objects written since the terminal last answered a
    /// fence: the terminal unlinks each one it reads, so what is left when
    /// the presenter goes (the terminal closed or killed mid-frame) was
    /// never taken and goes with it. On macOS such objects stayed until a
    /// reboot, with no /dev/shm to find them in.
    unread: Vec<String>,
    /// When to make Kitty draw again after a frame's pictures were parsed
    /// (its fence answered): Kitty shows a picture it was just sent at its
    /// next repaint but one, so pictures sent with nothing after them (the
    /// desktop's first frame: they waited for the fence of the frame
    /// before) stayed unseen until something else changed. Then one cell
    /// goes again as it is ([`REDRAW_AFTER`]). Any frame written before
    /// then makes Kitty draw and drops it.
    touch: Option<Instant>,
}

/// [`KittyPresenter::unread`] past this many (a terminal that stopped
/// answering fences) forgets its oldest half: those were long since read.
const MAX_UNREAD: usize = 4096;

impl Drop for KittyPresenter {
    fn drop(&mut self) {
        for name in &self.unread {
            shm_unlink(name);
        }
    }
}

impl KittyPresenter {
    pub fn new(options: Options, tiles: Option<Tiles>) -> Self {
        if options.shm {
            sweep_dead();
        }
        // Ids start apart per process, so a terminal session's images in
        // between do not meet ours.
        let next_id = 1 + (std::process::id() % 0x7FFF) * 0x100;
        Self {
            options,
            tiles,
            cells: None,
            cursor: None,
            uploaded: HashMap::new(),
            placed: HashMap::new(),
            next_id,
            rate: None,
            waiting: false,
            clear: true,
            retired: Vec::new(),
            encoder: Encoder::default(),
            tiled: HashMap::new(),
            fence: None,
            next_fence: FENCE_BASE,
            fenced: false,
            sent_pixels: false,
            ready: Vec::new(),
            writers: ShmWriters::default(),
            unread: Vec::new(),
            touch: None,
        }
    }

    /// The app wrote `bytes` of this presenter's output in `took`: the
    /// terminal's pace, which bounds the image bytes of later frames.
    pub fn wrote(&mut self, bytes: usize, took: Duration) {
        if bytes < CHUNK {
            return;
        }
        let rate = bytes as f64 / took.as_secs_f64().max(1e-4);
        self.rate = Some(self.rate.map_or(rate, |old| old * 0.7 + rate * 0.3));
    }

    /// Images wait for room or the fence: present again in about 16 ms.
    pub fn pending(&self) -> bool {
        self.waiting
    }

    /// When Kitty is to draw once more ([`KittyPresenter::touch`]): the app
    /// presents again then. No pixels wait for it: a frame of new pixels
    /// goes at once and makes the touch unneeded.
    pub fn redraw_at(&self) -> Option<Instant> {
        self.touch
    }

    /// `placement`'s commit, if it is a pixel window's, as shown: its
    /// pixels are written (one entry per window, its newest). Reported as
    /// written, not once the fence is answered, so the desktop takes the
    /// next picture while the terminal parses this one: with the report
    /// after the answer each picture waited a whole round trip (the merged
    /// owner build drew terminal-browser at 17 to 20 frames/s).
    fn note_shown(&mut self, placement: &Placement) {
        if let Some((window, commit)) = placement.source.tile() {
            match self.ready.iter_mut().find(|(held, _)| *held == window) {
                Some(entry) => entry.1 = commit,
                None => self.ready.push((window, commit)),
            }
        }
    }

    /// Deletes every image of ours from the terminal (before giving it
    /// back), and forgets them.
    pub fn clear(&mut self, out: &mut Vec<u8>) {
        for uploaded in self.uploaded.values() {
            delete_image(out, uploaded.id);
        }
        for id in self.tiled.values().flat_map(Tiled::ids) {
            delete_image(out, id);
        }
        self.tiled.clear();
        for id in self.retired.drain(..) {
            delete_image(out, id);
        }
        self.uploaded.clear();
        self.placed.clear();
    }

    fn room(&self) -> usize {
        self.rate.map_or(FIRST_ROOM, |rate| ((rate * FRAME) as usize).clamp(MIN_ROOM, MAX_ROOM))
    }

    fn id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = if id >= MAX_ID { 1 } else { id + 1 };
        id
    }

    /// Puts `placement`'s image on the terminal (into `out`) when it is
    /// not there yet and fits `room` (the frame's `first` upload always
    /// fits), and brings a pixel window's image to its commit. False when
    /// it had to wait.
    #[allow(clippy::too_many_arguments)]
    fn send(&mut self, slot: Slot, placement: &Placement, screen: Screen, images: &mut ImageStore, room: &mut usize, first: &mut bool, out: &mut Vec<u8>) -> bool {
        let Some((window, commit)) = placement.source.tile() else {
            return self.uploaded.contains_key(&slot) || self.upload(slot, placement.key, Origin::Paint, None, images, room, first, out);
        };
        // A picture whose mask changed goes again whole.
        let rounded = placement.rounded;
        let current = self.uploaded.get(&slot).filter(|uploaded| uploaded.rounded == rounded).map(|uploaded| (uploaded.id, uploaded.origin));
        // Kitty 0.48 stops drawing an image through its placeholders once
        // a frame edit touched it (it shows the cells' background), so a
        // picture shown through placeholders goes whole from the store.
        let cells = (placement.cells.width, placement.cells.height);
        let logged = match (&self.tiles, self.options.edits) {
            (Some(tiles), true) => tiles
                .lock()
                .get(window)
                .filter(|surface| surface.commit() >= commit && !(self.options.placeholders && fills((surface.width, surface.height), cells, screen)))
                .cloned(),
            _ => None,
        };
        // With a mask the edits overwrite the masked edges, which go again
        // from the store's composed newest picture; without that picture
        // the store path below sends it whole.
        let composed = match (&logged, rounded) {
            (Some(_), None) => Some(None),
            (Some(surface), Some(_)) => {
                let key = ImageKey::tile(window.source, window.window, surface.commit());
                if images.size(key) == Some((surface.width, surface.height)) { images.rgba(key).map(Some) } else { None }
            }
            (None, _) => None,
        };
        let (Some(surface), Some(composed)) = (logged, composed) else {
            if current.is_some_and(|(_, origin)| origin == Origin::Store(placement.key)) {
                return true;
            }
            return self.upload(slot, placement.key, Origin::Store(placement.key), rounded, images, room, first, out);
        };
        // The log: the keyframe as it came, then frame edits.
        let newest = surface.commit();
        let done = match current {
            Some((_, Origin::Log { serial, commit })) if serial == surface.serial => commit,
            _ => 0,
        };
        if done >= newest {
            return true;
        }
        let Ok(mut bytes) = tile_commands(&surface, done) else { return false };
        if let (Some(corners), Some(rgba)) = (rounded, composed) {
            mask_commands(&mut bytes, &surface, done, &rgba, corners);
        }
        if !fits(bytes.len(), room, first) {
            return false;
        }
        let id = match current {
            Some((id, _)) if done > 0 => id,
            _ => self.id(),
        };
        out.extend_from_slice(&with_id(&bytes, id));
        let origin = Origin::Log { serial: surface.serial, commit: newest };
        self.replace(slot, Uploaded { id, size: (surface.width, surface.height), origin, rounded, virtual_cells: None });
        true
    }

    /// Uploads the store's image under `key` as a new image for `slot`,
    /// with the mask `rounded` names: raw by shared memory when the
    /// terminal reads it ([`Options::shm`]), else as a PNG.
    #[allow(clippy::too_many_arguments)]
    fn upload(&mut self, slot: Slot, key: ImageKey, origin: Origin, rounded: Option<u8>, images: &mut ImageStore, room: &mut usize, first: &mut bool, out: &mut Vec<u8>) -> bool {
        let Some(size) = images.size(key) else { return false };
        if self.options.shm {
            if self.fenced {
                return false;
            }
            let Some(rgba) = images.rgba(key) else { return false };
            let length = size.0 as usize * size.1 as usize * 4;
            let name = (rgba.len() == length).then(|| {
                shm_write_with(length, |mapped| {
                    mapped.copy_from_slice(&rgba);
                    if let Some(corners) = rounded {
                        let _ = zydra_desktop_paint::chrome::apply_inner_rounded_mask(mapped, size.0, size.1, crate::frame::corner_mask(corners));
                    }
                })
            });
            if let Some(name) = name.flatten() {
                self.unread.push(name.clone());
                let id = self.id();
                shm_command(out, id, size);
                out.extend_from_slice(&base64(name.as_bytes()));
                out.extend_from_slice(b"\x1b\\");
                self.sent_pixels = true;
                self.replace(slot, Uploaded { id, size, origin, rounded, virtual_cells: None });
                return true;
            }
        }
        let png = match (images.png(key).cloned(), rounded) {
            (Some(png), None) => png,
            // A composed or masked picture goes as a PNG: a fraction of its
            // RGBA's bytes through the terminal's parser.
            (_, rounded) if self.options.background => match self.encoder.png(Part { slot, index: WHOLE }, version(key, rounded), || Some((images.rgba(key)?, size, rounded))) {
                Ready::Png(png) => png,
                Ready::Stale(..) | Ready::Waiting | Ready::Failed => return false,
            },
            (_, rounded) => {
                let encoded = images.rgba(key).map(|rgba| match rounded {
                    Some(corners) => paint::encode_rgba(&masked(&rgba, size.0, size.1, corners), size.0, size.1),
                    None => paint::encode_rgba(&rgba, size.0, size.1),
                });
                match encoded {
                    Some(Ok(png)) => png.into(),
                    _ => return false,
                }
            }
        };
        let mut command = Vec::new();
        transmit(&mut command, "a=t,t=d,f=100,i={id}", &png);
        if !fits(command.len(), room, first) {
            return false;
        }
        let id = self.id();
        out.extend_from_slice(&with_id(&command, id));
        self.replace(slot, Uploaded { id, size, origin, rounded, virtual_cells: None });
        true
    }

    /// The picture's size when `placement` goes as tiles ([`Options::tiles`]):
    /// a pixel window through placeholders whose picture fills its cells.
    fn tiled_size(&self, placement: &Placement, images: &ImageStore, screen: Screen) -> Option<(u32, u32)> {
        if !(self.options.tiles && self.options.placeholders && matches!(placement.source, ImageSource::Tile { .. })) {
            return None;
        }
        // A commit the store does not hold yet keeps the tiles of the last
        // one: falling back to one image dropped every tile at once.
        let size = images.size(placement.key).or_else(|| self.tiled.get(&slot(placement)).map(|tiled| tiled.size))?;
        fills(size, (placement.cells.width, placement.cells.height), screen).then_some(size)
    }

    /// Brings `slot`'s tiles to `placement`'s picture: each tile whose
    /// pixels changed goes as a new image (encoded on the encoder thread)
    /// with its virtual placement, and the image it replaces is retired.
    /// False while a tile waits for its PNG or for room.
    #[allow(clippy::too_many_arguments)]
    fn send_tiles(&mut self, slot: Slot, placement: &Placement, size: (u32, u32), images: &mut ImageStore, room: &mut usize, first: &mut bool, out: &mut Vec<u8>) -> bool {
        let cells = (placement.cells.width, placement.cells.height);
        let rounded = placement.rounded;
        let mut tiled = match self.tiled.remove(&slot) {
            Some(tiled) if tiled.cells == cells && tiled.size == size && tiled.rounded == rounded => tiled,
            other => {
                let mut tiled = Tiled::new(cells, size, rounded, false);
                // A new mask (the lifted tile under the pointer) or size:
                // a tile in the same place keeps showing its image until
                // its new one is up, instead of leaving a hole while the
                // whole set uploads again (the hover flicker). Unchanged
                // pixels hash the same and send nothing.
                if let Some(mut old) = other {
                    for tile in &mut tiled.tiles {
                        if let Some(same) = old.tiles.iter_mut().find(|held| held.cells == tile.cells && held.pixels == tile.pixels) {
                            tile.shown = same.shown.take();
                            tile.pending = same.pending.take();
                        }
                    }
                    self.retired.extend(old.ids());
                }
                tiled
            }
        };
        if tiled.key != Some(placement.key) {
            let picture = images.rgba(placement.key).filter(|rgba| rgba.len() == size.0 as usize * size.1 as usize * 4);
            let Some(rgba) = picture else {
                self.tiled.insert(slot, tiled);
                return false;
            };
            // The mask goes on each tile as it is encoded; the hash of a
            // tile on the masked edge carries the mask.
            for tile in &mut tiled.tiles {
                tile.wanted = tile_hash(&rgba, size, tile.pixels, rounded);
            }
            tiled.key = Some(placement.key);
            tiled.picture = Some(rgba);
        }
        let mut done = true;
        let picture = tiled.picture.clone();
        // The frame's room goes to the tiles from where the last frame ran
        // out, so under constant change every tile has its turn.
        let count = tiled.tiles.len();
        let start = tiled.next % count.max(1);
        let mut ran_out = None;
        for step in 0..count {
            let index = (start + step) % count;
            let tile = &mut tiled.tiles[index];
            // Last frame's upload is on the terminal: the cells name it now and
            // the image it replaces goes after them.
            if let Some(pending) = tile.pending.take()
                && let Some((old, _)) = tile.shown.replace(pending)
            {
                self.retired.push(old);
            }
            if tile.shown.is_some_and(|(_, hash)| hash == tile.wanted) || tile.pixels.2 == 0 || tile.pixels.3 == 0 {
                continue;
            }
            let pixels = tile.pixels;
            let part = Part { slot, index: index as u32 };
            let ready = self.encoder.png(part, tile.wanted, || {
                let picture = picture.as_ref()?;
                Some((tile_pixels(picture, size, pixels, rounded).into(), (pixels.2, pixels.3), None))
            });
            // The newest PNG, else an older one not shown yet: a tile that
            // changes every frame would otherwise wait for ever.
            let (png, version) = match ready {
                Ready::Png(png) => (png, tile.wanted),
                Ready::Stale(png, version) if tile.shown.is_none_or(|(_, shown)| shown != version) => (png, version),
                Ready::Stale(..) | Ready::Waiting => {
                    done = false;
                    continue;
                }
                Ready::Failed => continue,
            };
            let mut command = Vec::new();
            transmit(&mut command, "a=t,t=d,f=100,i={id}", &png);
            if !fits(command.len(), room, first) {
                done = false;
                ran_out.get_or_insert(index);
                continue;
            }
            let id = self.id();
            out.extend_from_slice(&with_id(&command, id));
            place_virtual(out, id, (tile.cells.2, tile.cells.3));
            tile.pending = Some((id, version));
            done = false;
        }
        tiled.next = ran_out.unwrap_or(start);
        self.tiled.insert(slot, tiled);
        done
    }

    /// [`Options::shm`]: brings `slot`'s tiles to `placement`'s picture in
    /// place. Each tile keeps its image id; a tile whose pixels differ from
    /// the last picture's goes again by shared memory under that id and is
    /// placed again, into `out` (the frame's synchronized update). False
    /// while tiles wait for the fence or the store.
    fn send_tiles_shm(&mut self, slot: Slot, placement: &Placement, size: (u32, u32), images: &mut ImageStore, out: &mut Vec<u8>) -> bool {
        let cells = (placement.cells.width, placement.cells.height);
        let rounded = placement.rounded;
        let mut tiled = match self.tiled.remove(&slot) {
            Some(tiled) if tiled.cells == cells && tiled.size == size => tiled,
            other => {
                let mut tiled = Tiled::new(cells, size, rounded, true);
                // A tile in the same place keeps its id and goes again in
                // place; the others' images go.
                let mut old = other;
                for tile in &mut tiled.tiles {
                    let held = old.as_mut().and_then(|old| old.tiles.iter_mut().find(|held| held.cells == tile.cells && held.shown.is_some()));
                    tile.id = match held {
                        Some(held) => {
                            tile.shown = held.shown.take();
                            held.id
                        }
                        None => self.id(),
                    };
                }
                if let Some(old) = old {
                    self.retired.extend(old.ids());
                }
                tiled
            }
        };
        if tiled.rounded != rounded {
            // The lifted tile under the pointer: only the edge's tiles
            // change.
            for tile in &mut tiled.tiles {
                tile.dirty |= on_edge(tile.pixels, size);
            }
            tiled.rounded = rounded;
        }
        if tiled.key != Some(placement.key) {
            let picture = images.rgba(placement.key).filter(|rgba| rgba.len() == size.0 as usize * size.1 as usize * 4);
            let Some(rgba) = picture else {
                self.tiled.insert(slot, tiled);
                return false;
            };
            match tiled.picture.as_ref() {
                Some(old) if Arc::ptr_eq(old, &rgba) => {}
                Some(old) => {
                    for tile in tiled.tiles.iter_mut().filter(|tile| !tile.dirty) {
                        tile.dirty = region_differs(old, &rgba, size.0, tile.pixels);
                    }
                }
                None => tiled.tiles.iter_mut().for_each(|tile| tile.dirty = true),
            }
            tiled.key = Some(placement.key);
            tiled.picture = Some(rgba);
        }
        let mut done = true;
        let (written_at, mut written) = (Instant::now(), 0usize);
        if let Some(picture) = tiled.picture.clone() {
            let dirty: Vec<usize> = (0..tiled.tiles.len()).filter(|&index| tiled.tiles[index].dirty && tiled.tiles[index].pixels.2 > 0 && tiled.tiles[index].pixels.3 > 0).collect();
            let current = (placement.key, rounded);
            // Tiles written for another picture or mask go.
            if tiled.prepared.as_ref().is_some_and(|(prepared, _)| *prepared != current) {
                tiled.drop_prepared();
            }
            // Written already: the tiles prepared while the fence was out.
            let mut ready: HashMap<usize, String> = tiled.prepared.take().map(|(_, names)| names.into_iter().collect()).unwrap_or_default();
            let missing: Vec<usize> = dirty.iter().copied().filter(|index| !ready.contains_key(index)).collect();
            // The tiles go to shared memory at once, on the writers'
            // threads ([`ShmWriters`]); their commands go in order.
            let jobs = missing.iter().map(|&index| (picture.clone(), size, tiled.tiles[index].pixels, rounded)).collect();
            for (index, name) in missing.into_iter().zip(self.writers.write(jobs)) {
                if let Some(name) = name {
                    ready.insert(index, name);
                }
            }
            if self.fenced {
                // While the terminal parses the last picture this one's
                // tiles are written, so its answer sends only commands.
                done = dirty.is_empty();
                tiled.prepared = Some((current, ready.into_iter().collect()));
            } else {
                for index in dirty {
                    let Some(name) = ready.remove(&index) else {
                        done = false;
                        continue;
                    };
                    let tile = &mut tiled.tiles[index];
                    self.unread.push(name.clone());
                    shm_command(out, tile.id, (tile.pixels.2, tile.pixels.3));
                    out.extend_from_slice(&base64(name.as_bytes()));
                    out.extend_from_slice(b"\x1b\\");
                    place_virtual(out, tile.id, (tile.cells.2, tile.cells.3));
                    tile.dirty = false;
                    tile.shown = Some((tile.id, 0));
                    self.sent_pixels = true;
                    written += 1;
                }
                for (_, name) in ready {
                    shm_unlink(&name);
                }
            }
        }
        if written > 0 {
            crate::session::log(format_args!("tiles: {written} by shared memory in {:.2} ms", written_at.elapsed().as_secs_f64() * 1000.0));
        }
        self.tiled.insert(slot, tiled);
        done
    }

    /// Records `uploaded` for `slot`; an image it replaces goes once the
    /// new one is placed.
    fn replace(&mut self, slot: Slot, uploaded: Uploaded) {
        let id = uploaded.id;
        match self.uploaded.insert(slot, uploaded) {
            Some(old) if old.id != id => {
                self.retired.push(old.id);
                self.placed.remove(&slot);
            }
            Some(old) => self.uploaded.get_mut(&slot).expect("just recorded").virtual_cells = old.virtual_cells,
            None => {}
        }
    }
}

/// Whether `bytes` fit the frame's `room`; the frame's first upload always
/// does, so every frame makes progress.
fn fits(bytes: usize, room: &mut usize, first: &mut bool) -> bool {
    if bytes > *room && !*first {
        return false;
    }
    *first = false;
    *room = room.saturating_sub(bytes);
    true
}

/// The commands that bring `surface` from commit `done` (0: not on the
/// terminal) to its newest, with `{id}` for the image id: the keyframe as
/// an upload, then frame edits.
fn tile_commands(surface: &Surface, done: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    // The log never holds pictures in shared memory (`Tiles::commits`).
    if surface.edits.iter().any(|edit| matches!(edit.format, TileFormat::Shared | TileFormat::Copy | TileFormat::Cached | TileFormat::Zstd)) {
        return Err("shared pictures and copied rects are no frame edits".into());
    }
    let (width, height) = (surface.width, surface.height);
    let pending: Vec<&Edit> = match done {
        0 => {
            let first = surface.edits.first().ok_or("an empty surface")?;
            if (first.x, first.y, first.width, first.height) == (0, 0, width, height) {
                transmit_edit(&mut out, "a=t,t=d", first);
                surface.edits[1..].iter().collect()
            } else {
                let blank = paint::encode_rgba(&vec![0; width as usize * height as usize * 4], width, height)?;
                transmit(&mut out, "a=t,t=d,f=100,i={id}", &blank);
                surface.edits.iter().collect()
            }
        }
        done => surface.edits.iter().filter(|edit| edit.commit > done).collect(),
    };
    // A rect a later one covers whole never shows: skip it.
    let contains = |later: &Edit, edit: &Edit| {
        later.x <= edit.x && later.y <= edit.y && later.x + later.width >= edit.x + edit.width && later.y + later.height >= edit.y + edit.height
    };
    for (index, edit) in pending.iter().enumerate() {
        if !pending[index + 1..].iter().any(|later| contains(later, edit)) {
            transmit_edit(&mut out, &format!("a=f,r=1,x={},y={},C=1", edit.x, edit.y), edit);
        }
    }
    Ok(out)
}

/// After [`tile_commands`] from commit `done`: the picture's masked parts
/// (its 1 px edge and its corners, [`crate::frame::mask_coverage`]) that
/// those edits wrote, again from `rgba` (the newest picture, composed)
/// with the mask `corners` names, as frame edits. A keyframe gets them
/// all; later commits only where a rect touched them.
fn mask_commands(out: &mut Vec<u8>, surface: &Surface, done: u64, rgba: &[u8], corners: u8) {
    let (width, height) = (surface.width, surface.height);
    if width == 0 || height == 0 || rgba.len() != width as usize * height as usize * 4 {
        return;
    }
    let side = zydra_desktop_paint::chrome::ROUNDED_RADIUS.min(width).min(height);
    let (right, bottom) = (width - side, height - side);
    let parts = [
        (0, 0, width, 1),
        (0, height - 1, width, 1),
        (0, 0, 1, height),
        (width - 1, 0, 1, height),
        (0, 0, side, side),
        (right, 0, side, side),
        (0, bottom, side, side),
        (right, bottom, side, side),
    ];
    let touched = |(x, y, w, h): (u32, u32, u32, u32)| {
        done == 0 || surface.edits.iter().filter(|edit| edit.commit > done).any(|edit| x < edit.x + edit.width && edit.x < x + w && y < edit.y + edit.height && edit.y < y + h)
    };
    for (x, y, w, h) in parts.into_iter().filter(|part| touched(*part)) {
        let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
        for row in y..y + h {
            for col in x..x + w {
                let at = (row as usize * width as usize + col as usize) * 4;
                let alpha = (u32::from(rgba[at + 3]) * u32::from(mask_coverage(corners, width, height, col, row)) + 127) / 255;
                pixels.extend_from_slice(&[rgba[at], rgba[at + 1], rgba[at + 2], alpha as u8]);
            }
        }
        transmit(out, &format!("a=f,r=1,x={x},y={y},C=1,f=32,s={w},v={h},i={{id}}"), &pixels);
    }
}

/// One rect as a transmission: `control` plus its format keys.
fn transmit_edit(out: &mut Vec<u8>, control: &str, edit: &Edit) {
    let format = match edit.format {
        TileFormat::Png => "f=100".to_owned(),
        // `tile_commands` never sends a copied rect or cached blocks as an edit.
        TileFormat::Rgba | TileFormat::Shared | TileFormat::Copy | TileFormat::Cached | TileFormat::Zstd => format!("f=32,s={},v={}", edit.width, edit.height),
    };
    transmit(out, &format!("{control},{format},i={{id}}"), &edit.data);
}

/// `data` base64 in chunks: the first carries `control`, each says
/// whether more follow.
fn transmit(out: &mut Vec<u8>, control: &str, data: &[u8]) {
    let encoded = base64(data);
    let chunks: Vec<&[u8]> = if encoded.is_empty() { vec![&[][..]] } else { encoded.chunks(CHUNK).collect() };
    let count = chunks.len();
    for (index, chunk) in chunks.into_iter().enumerate() {
        let more = u8::from(index + 1 < count);
        if index == 0 {
            let _ = write!(out, "\x1b_G{control},q=2,m={more};");
        } else {
            let _ = write!(out, "\x1b_Gq=2,m={more};");
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
}

/// `commands` with every `{id}` replaced by `id`.
fn with_id(commands: &[u8], id: u32) -> Vec<u8> {
    let id = id.to_string();
    let mut out = Vec::with_capacity(commands.len());
    let mut rest = commands;
    while let Some(at) = rest.windows(4).position(|window| window == b"{id}") {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(id.as_bytes());
        rest = &rest[at + 4..];
    }
    out.extend_from_slice(rest);
    out
}

fn base64(data: &[u8]) -> Vec<u8> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let bytes = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let value = u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2]);
        out.push(TABLE[(value >> 18) as usize & 63]);
        out.push(TABLE[(value >> 12) as usize & 63]);
        out.push(if chunk.len() > 1 { TABLE[(value >> 6) as usize & 63] } else { b'=' });
        out.push(if chunk.len() > 2 { TABLE[value as usize & 63] } else { b'=' });
    }
    out
}

/// `bytes` in a new POSIX shared memory object, for the terminal to read
/// and unlink (`t=s`): its name, or None when none could be made.
pub fn shm_write(bytes: &[u8]) -> Option<String> {
    shm_write_with(bytes.len(), |mapped| mapped.copy_from_slice(bytes))
}

/// A new POSIX shared memory object of `len` bytes that `fill` writes
/// (every byte), for the terminal to read and unlink (`t=s`): its name,
/// or None when none could be made.
///
/// On Linux `fill` writes into a buffer this thread keeps and the object
/// takes it with `write`: the kernel copies into the object's pages
/// without clearing them first. Filled through a mapping, every page of a
/// fresh object faulted in cleared: a full-window picture (7 MB, about
/// 1800 faults) took 6 to 12 ms of the UI thread, the most of each frame
/// after the terminal's own parse (2026-12-19). Elsewhere (macOS shared
/// memory takes no `write`) `fill` writes through a mapping.
#[cfg(unix)]
pub fn shm_write_with(len: usize, fill: impl FnOnce(&mut [u8])) -> Option<String> {
    shm_object(len, |fd| shm_fill(fd, len, fill))
}

/// A new POSIX shared memory object of `len` bytes, which `write` fills
/// through its open descriptor (true when it did): its name, or None (the
/// object then goes).
#[cfg(unix)]
fn shm_object(len: usize, write: impl FnOnce(libc::c_int) -> bool) -> Option<String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if len == 0 {
        return None;
    }
    // Short: macOS takes names of at most 31 bytes.
    let name = format!("/zydra-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let c_name = std::ffi::CString::new(name.clone()).ok()?;
    // SAFETY: a fresh object of ours (O_EXCL), closed here; unlinked on
    // failure.
    let fd = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600) };
    if fd < 0 {
        return None;
    }
    let written = write(fd);
    // SAFETY: the descriptor opened above, closed once; the name is ours.
    unsafe {
        libc::close(fd);
        if !written {
            libc::shm_unlink(c_name.as_ptr());
            return None;
        }
    }
    Some(name)
}

/// One tile for [`ShmWriters`]: the picture, its size, the tile's pixels
/// in it and the mask (`fill_tile`).
type TileJob = (Arc<[u8]>, (u32, u32), (u32, u32, u32, u32), Option<u8>);

/// A tile job with its place in the frame and where its name goes.
type Queued = (usize, TileJob, std::sync::mpsc::Sender<(usize, Option<String>)>);

/// Threads that write a frame's tiles into shared memory objects
/// ([`shm_write_with`]) at the same time, each with its buffer kept
/// warm: the kernel gives a new object its pages as they are written,
/// and one thread took about 8 ms for a full-window picture (25 tiles,
/// 7 MB) while the terminal waited (2026-12-19). Started at the first
/// frame with more than one tile; the threads end with the presenter.
#[derive(Default)]
struct ShmWriters {
    jobs: Option<std::sync::mpsc::Sender<Queued>>,
}

impl ShmWriters {
    /// Up to this many threads.
    const THREADS: usize = 4;

    /// Each job's shared memory object, in the jobs' order (None where
    /// none could be made).
    fn write(&mut self, jobs: Vec<TileJob>) -> Vec<Option<String>> {
        let mut names: Vec<Option<String>> = vec![None; jobs.len()];
        let mut left: Vec<Option<TileJob>> = jobs.into_iter().map(Some).collect();
        if left.len() > 1
            && let Some(queue) = self.queue()
        {
            let (send, done) = std::sync::mpsc::channel();
            for index in 0..left.len() {
                let Some(taken) = left[index].take() else { continue };
                if let Err(std::sync::mpsc::SendError((_, job, _))) = queue.send((index, taken, send.clone())) {
                    left[index] = Some(job);
                    break;
                }
            }
            drop(send);
            for (index, name) in done {
                names[index] = name;
            }
        }
        // Without the threads (one tile, or none could start), here.
        for (index, job) in left.into_iter().enumerate() {
            if let Some(job) = job {
                names[index] = write_tile(&job);
            }
        }
        names
    }

    fn queue(&mut self) -> Option<&std::sync::mpsc::Sender<Queued>> {
        if self.jobs.is_none() {
            let (send, receive) = std::sync::mpsc::channel::<Queued>();
            let receive = Arc::new(Mutex::new(receive));
            let threads = std::thread::available_parallelism().map_or(1, |count| count.get()).min(Self::THREADS);
            let mut started = 0;
            for _ in 0..threads {
                let receive = receive.clone();
                let spawned = std::thread::Builder::new().name("zydra-shm".into()).spawn(move || {
                    loop {
                        let job = receive.lock().unwrap_or_else(PoisonError::into_inner).recv();
                        let Ok((index, job, done)) = job else { return };
                        let _ = done.send((index, write_tile(&job)));
                    }
                });
                started += usize::from(spawned.is_ok());
            }
            if started == 0 {
                return None;
            }
            self.jobs = Some(send);
        }
        self.jobs.as_ref()
    }
}

/// One tile's pixels in a new shared memory object: its name.
fn write_tile((picture, size, pixels, rounded): &TileJob) -> Option<String> {
    let length = pixels.2 as usize * pixels.3 as usize * 4;
    // Without a mask on it, the rows go from the picture as they are.
    #[cfg(target_os = "linux")]
    if !(rounded.is_some() && on_edge(*pixels, *size)) {
        return shm_object(length, |fd| write_rows(fd, picture, *size, *pixels));
    }
    shm_write_with(length, |mapped| fill_tile(mapped, picture, *size, *pixels, *rounded))
}

/// A tile's rows of `picture` into the open object `fd`, by `writev` from
/// where they lie (no copy into a buffer first): true when all went.
#[cfg(target_os = "linux")]
fn write_rows(fd: libc::c_int, picture: &[u8], size: (u32, u32), (x, y, width, height): (u32, u32, u32, u32)) -> bool {
    let row_bytes = width as usize * 4;
    let stride = size.0 as usize * 4;
    if (y as usize + height as usize) * stride > picture.len() || (x + width) > size.0 {
        return false;
    }
    let rows: Vec<libc::iovec> = (0..height as usize)
        .map(|row| libc::iovec { iov_base: picture[(y as usize + row) * stride + x as usize * 4..].as_ptr().cast_mut().cast(), iov_len: row_bytes })
        .collect();
    // Short writes resume where they stopped: whole rows done are skipped,
    // a part-written row goes on from its rest.
    let (mut first, mut skip) = (0usize, 0usize);
    while first < rows.len() {
        let mut batch: Vec<libc::iovec> = rows[first..rows.len().min(first + 1024)].to_vec();
        // SAFETY: `skip` is less than the first row's length.
        batch[0] = libc::iovec { iov_base: unsafe { batch[0].iov_base.cast::<u8>().add(skip) }.cast(), iov_len: batch[0].iov_len - skip };
        // SAFETY: every iovec points at bytes of `picture`, which outlives
        // the call.
        let written = unsafe { libc::writev(fd, batch.as_ptr(), batch.len() as libc::c_int) };
        if written <= 0 {
            if written < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        let mut left = written as usize + skip;
        while first < rows.len() && left >= rows[first].iov_len {
            left -= rows[first].iov_len;
            first += 1;
        }
        skip = left;
    }
    true
}

/// Removes the shared memory objects (`/dev/shm/zydra-PID-N`) of this
/// user's clients that are gone: a terminal killed before it read a
/// frame's tiles, or a client killed before it unlinked them, left about
/// 25 objects (7 MB) each (2026-12-19).
fn sweep_dead() {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(entries) = std::fs::read_dir("/dev/shm") else { return };
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|name| name.strip_prefix("zydra-")).and_then(|rest| rest.split_once('-')).and_then(|(pid, _)| pid.parse::<i32>().ok()) else { continue };
            if pid <= 0 || pid as u32 == std::process::id() || entry.metadata().map_or(true, |metadata| metadata.uid() != uid) {
                continue;
            }
            // SAFETY: signal 0 only checks whether the process exists.
            let gone = unsafe { libc::kill(pid, 0) } != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            if gone && let Some(name) = name.to_str() {
                shm_unlink(&format!("/{name}"));
            }
        }
    }
}

/// [`shm_write_with`]'s pixels into the open object `fd`: `fill` into the
/// thread's buffer, then written.
#[cfg(target_os = "linux")]
fn shm_fill(fd: libc::c_int, len: usize, fill: impl FnOnce(&mut [u8])) -> bool {
    thread_local! {
        static BUFFER: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    BUFFER.with_borrow_mut(|buffer| {
        if buffer.len() < len {
            buffer.resize(len, 0);
        }
        let bytes = &mut buffer[..len];
        fill(bytes);
        let mut done = 0;
        while done < len {
            // SAFETY: `len - done` bytes of the buffer from `done`.
            let count = unsafe { libc::write(fd, bytes[done..].as_ptr().cast(), len - done) };
            if count <= 0 {
                if count < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return false;
            }
            done += count as usize;
        }
        true
    })
}

/// [`shm_write_with`]'s pixels into the open object `fd`: sized, mapped,
/// handed to `fill`, unmapped.
#[cfg(all(unix, not(target_os = "linux")))]
fn shm_fill(fd: libc::c_int, len: usize, fill: impl FnOnce(&mut [u8])) -> bool {
    // SAFETY: `fd` is an open object of ours, sized to `len` before it is
    // mapped; the mapping is handed to `fill` as `len` bytes and unmapped.
    unsafe {
        if libc::ftruncate(fd, len as libc::off_t) != 0 {
            return false;
        }
        let map = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
        if map == libc::MAP_FAILED {
            return false;
        }
        fill(std::slice::from_raw_parts_mut(map.cast::<u8>(), len));
        libc::munmap(map, len);
    }
    true
}

#[cfg(not(unix))]
pub fn shm_write_with(_len: usize, _fill: impl FnOnce(&mut [u8])) -> Option<String> {
    None
}

/// One pixel in shared memory for the probe's `t=s` query: the terminal
/// unlinks it when it reads it, the guard when it goes (after the probe).
///
/// `ZYDRA_KITTY_SHM=0` skips it, and pictures go as PNG. In Kitty on the
/// GPU a full-window picture by shared memory costs Kitty 10 ms against
/// 14-15 ms as a PNG, and the client encodes nothing (2026-12-14; the
/// 2026-12-13 finding that shared memory slowed Kitty was measured on
/// llvmpipe under load 10-30).
pub struct ShmProbe(Option<String>);

impl ShmProbe {
    pub fn new() -> Self {
        let wanted = std::env::var_os("ZYDRA_KITTY_SHM").is_none_or(|value| value != "0");
        Self(if wanted { shm_write(&[0, 0, 0, u8::MAX]) } else { None })
    }

    pub fn name(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

impl Drop for ShmProbe {
    fn drop(&mut self) {
        if let Some(name) = &self.0 {
            shm_unlink(name);
        }
    }
}

/// Removes a shared memory object the terminal did not take.
#[cfg(unix)]
pub fn shm_unlink(name: &str) {
    if let Ok(c_name) = std::ffi::CString::new(name) {
        // SAFETY: a valid C string; a missing object is no error here.
        unsafe { libc::shm_unlink(c_name.as_ptr()) };
    }
}

#[cfg(not(unix))]
pub fn shm_unlink(_name: &str) {}

fn delete_image(out: &mut Vec<u8>, id: u32) {
    let _ = write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
}

fn delete_placement(out: &mut Vec<u8>, id: u32) {
    let _ = write!(out, "\x1b_Ga=d,d=i,i={id},p={PLACEMENT},q=2\x1b\\");
}

fn place(out: &mut Vec<u8>, id: u32, shown: &Shown) {
    let _ = write!(out, "\x1b[{};{}H\x1b_Ga=p,i={id},p={PLACEMENT},c={},r={},", shown.row + 1, shown.col + 1, shown.cols, shown.rows);
    if !shown.whole {
        let (x, y, width, height) = shown.source;
        let _ = write!(out, "x={x},y={y},w={width},h={height},");
    }
    let _ = write!(out, "z={},C=1,q=2\x1b\\", shown.z);
}

fn place_virtual(out: &mut Vec<u8>, id: u32, (cols, rows): (u16, u16)) {
    let _ = write!(out, "\x1b_Ga=p,U=1,i={id},p={PLACEMENT},c={cols},r={rows},q=2\x1b\\");
}

/// The start of a shared memory upload of a `size` RGBA picture as image
/// `id`; the object's name in base64 and `ESC \` follow.
fn shm_command(out: &mut Vec<u8>, id: u32, (width, height): (u32, u32)) {
    let _ = write!(out, "\x1b_Ga=t,t=s,f=32,s={width},v={height},i={id},q=2;");
}

/// The foreground colour placeholder cells name image `id` with.
fn id_colour(id: u32) -> Rgb {
    Rgb { r: (id >> 16) as u8, g: (id >> 8) as u8, b: id as u8 }
}

/// Whether an image of `size` pixels fills `cells` without bars: Kitty
/// keeps a placeholder image's aspect, so a picture of another shape goes
/// as a placement, which stretches it to the cells as the renderer means.
/// Also within the diacritics' reach; unknown cell sizes never fill.
fn fills((width, height): (u32, u32), (cols, rows): (u16, u16), screen: Screen) -> bool {
    let reach = |count: u16| (1..=DIACRITICS.len()).contains(&usize::from(count));
    if !reach(cols) || !reach(rows) || screen.cell_width == 0 || screen.cell_height == 0 {
        return false;
    }
    let image = u64::from(width) * u64::from(rows) * u64::from(screen.cell_height);
    let cells = u64::from(height) * u64::from(cols) * u64::from(screen.cell_width);
    image.abs_diff(cells) * 50 <= image.max(cells)
}

/// Where `placement` shows on `screen` for an image of `size` pixels: its
/// cells on screen and the image's part there. None off screen.
fn shown(placement: &Placement, screen: Screen, (width, height): (u32, u32)) -> Option<Shown> {
    let cells = placement.cells;
    let (left, top) = (i64::from(cells.left), i64::from(cells.top));
    let (cols, rows) = (i64::from(cells.width), i64::from(cells.height));
    let (from_col, from_row) = (left.max(0), top.max(0));
    let (to_col, to_row) = ((left + cols).min(i64::from(screen.cols)), (top + rows).min(i64::from(screen.rows)));
    if cols == 0 || rows == 0 || from_col >= to_col || from_row >= to_row || width == 0 || height == 0 {
        return None;
    }
    let scale = |at: i64, start: i64, cells: i64, pixels: u32| ((at - start) * i64::from(pixels) / cells) as u32;
    let x = scale(from_col, left, cols, width);
    let y = scale(from_row, top, rows, height);
    let source = (x, y, scale(to_col, left, cols, width).saturating_sub(x).max(1), scale(to_row, top, rows, height).saturating_sub(y).max(1));
    Some(Shown {
        col: from_col as u16,
        row: from_row as u16,
        cols: (to_col - from_col) as u16,
        rows: (to_row - from_row) as u16,
        source,
        whole: source == (0, 0, width, height),
        z: kitty_z(placement.z),
    })
}

/// One placeholder cell: row `row` and column `col` of image `id`'s
/// virtual placement.
fn placeholder(id: u32, row: u16, col: u16, bg: Rgb) -> Cell {
    let mut text = String::with_capacity(12);
    text.push(PLACEHOLDER);
    for value in [row, col] {
        text.push(char::from_u32(DIACRITICS[usize::from(value)]).expect("diacritics are scalar values"));
    }
    let fg = id_colour(id);
    Cell { text: CellText::new(&text), fg, bg, attrs: 0, link: None }
}

/// A cell that is the right half of the wide grapheme to its left.
fn right_half(row: &[Cell], col: usize) -> bool {
    col > 0 && row[col].text.is_empty() && UnicodeWidthStr::width(row[col - 1].text.as_str()) == 2
}

/// The pen the terminal draws with after an SGR.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Pen {
    fg: Rgb,
    bg: Option<Rgb>,
    attrs: u16,
}

fn sgr(pen: Pen, out: &mut Vec<u8>) {
    out.extend_from_slice(b"\x1b[0");
    for (bit, code) in [(attrs::BOLD, 1), (attrs::DIM, 2), (attrs::ITALIC, 3), (attrs::UNDERLINE, 4), (attrs::STRIKE, 9)] {
        if pen.attrs & bit != 0 {
            let _ = write!(out, ";{code}");
        }
    }
    let _ = write!(out, ";38;2;{};{};{}", pen.fg.r, pen.fg.g, pen.fg.b);
    match pen.bg {
        Some(bg) => {
            let _ = write!(out, ";48;2;{};{};{}", bg.r, bg.g, bg.b);
        }
        None => out.extend_from_slice(b";49"),
    }
    out.push(b'm');
}

fn slot(placement: &Placement) -> Slot {
    match placement.source {
        ImageSource::Tile { source, window, .. } => Slot::Tile(WindowKey { source, window }),
        ImageSource::Paint { .. } => Slot::Paint(placement.key),
    }
}

impl Presenter for KittyPresenter {
    fn present(&mut self, frame: &Frame, images: &mut ImageStore, out: &mut Vec<u8>) {
        let screen = frame.screen;
        let mut room = self.room();
        let mut first = true;
        // `front`: in one synchronized update, placements of images on the
        // terminal, text and cursor. `back`: uploads and edits, each
        // image's placement after its pixels. `tail`: deletes, once what
        // replaces an image is there. With shared memory ([`Options::shm`])
        // uploads are a few bytes each and everything is `front`: one
        // synchronized update, Kitty parses it whole before it draws.
        let (mut front, mut back, mut tail) = (Vec::new(), Vec::new(), Vec::new());
        self.waiting = false;
        self.sent_pixels = false;
        self.fenced = match self.fence {
            Some((id, at)) if FENCE_ANSWERED.load(Ordering::Acquire) != id && at.elapsed() < FENCE_WAIT => true,
            Some((id, at)) => {
                // With `--log`: how long the terminal took to parse the
                // last frame's pixels (or FENCE_WAIT, unanswered).
                crate::session::log(format_args!("fence answered after {:.2} ms", at.elapsed().as_secs_f64() * 1000.0));
                if FENCE_ANSWERED.load(Ordering::Acquire) == id {
                    // It read every object before the fence.
                    self.unread.clear();
                } else if self.unread.len() > MAX_UNREAD {
                    self.unread.drain(..MAX_UNREAD / 2);
                }
                self.fence = None;
                self.touch = Some(Instant::now() + REDRAW_AFTER);
                false
            }
            None => false,
        };
        if self.cells.as_ref().is_some_and(|(size, _)| *size != screen) {
            // A new size without `invalidate`: the erase below takes the
            // pictures on the terminal with it, so they all go again.
            Presenter::invalidate(self);
        }
        if std::mem::take(&mut self.clear) {
            front.extend_from_slice(b"\x1b_Ga=d,d=A,q=2\x1b\\");
        }
        if self.cells.is_none() {
            // The text goes whole, the screen erased first, ahead of every
            // picture: Kitty removes the placements an ED 2 covers and then
            // the images left without one, so pictures placed before it in
            // the same update (shared memory sends them all there) were
            // gone after a resize or a font size change.
            front.extend_from_slice(b"\x1b[0m\x1b[2J");
        }
        let wanted: HashSet<Slot> = frame.images.iter().map(slot).collect();
        let gone: Vec<Slot> = self.uploaded.keys().filter(|slot| !wanted.contains(slot)).copied().collect();
        for slot in gone {
            // A paint layer the painter keeps (a tile's chrome in its other
            // looks, focused and not): off the screen now, its pixels stay
            // on the terminal, so coming back places it and sends none.
            if let Slot::Paint(key) = slot
                && images.contains(key)
            {
                if self.placed.remove(&slot).is_some() {
                    delete_placement(&mut tail, self.uploaded[&slot].id);
                }
                continue;
            }
            let uploaded = self.uploaded.remove(&slot).expect("an uploaded slot");
            self.encoder.forget(slot);
            self.placed.remove(&slot);
            delete_image(&mut tail, uploaded.id);
        }
        let gone: Vec<Slot> = self.tiled.keys().filter(|slot| !wanted.contains(slot)).copied().collect();
        for slot in gone {
            let tiled = self.tiled.remove(&slot).expect("a tiled slot");
            self.encoder.forget(slot);
            for id in tiled.ids() {
                delete_image(&mut tail, id);
            }
        }
        // A log stays only for what `send` reads it for: frame edits, a
        // window not shown as tiles (whose picture comes from the store).
        if let Some(tiles) = &self.tiles {
            let edits = self.options.edits;
            tiles.retain(|window| edits && wanted.contains(&Slot::Tile(window)) && !self.tiled.contains_key(&Slot::Tile(window)));
        }

        // Pixels first for the frontmost images, the wallpaper last.
        let mut order: Vec<&Placement> = frame.images.iter().collect();
        order.sort_by_key(|placement| std::cmp::Reverse(placement.z));
        for placement in order {
            let slot = slot(placement);
            if let Some(size) = self.tiled_size(placement, images, screen) {
                // Tiles (`Tiled`): what showed as one image goes once they are up.
                if let Some(old) = self.uploaded.remove(&slot) {
                    self.placed.remove(&slot);
                    self.retired.push(old.id);
                }
                let sent = if self.options.shm {
                    self.send_tiles_shm(slot, placement, size, images, &mut front)
                } else {
                    self.send_tiles(slot, placement, size, images, &mut room, &mut first, &mut back)
                };
                if sent {
                    self.note_shown(placement);
                } else {
                    self.waiting = true;
                }
                continue;
            }
            if let Some(tiled) = self.tiled.remove(&slot) {
                self.retired.extend(tiled.ids());
            }
            let before = self.uploaded.get(&slot).map(|uploaded| uploaded.id);
            let mut sent = Vec::new();
            let done = self.send(slot, placement, screen, images, &mut room, &mut first, &mut sent);
            if done {
                self.note_shown(placement);
            } else {
                self.waiting = true;
            }
            let Some((id, size)) = self.uploaded.get(&slot).map(|uploaded| (uploaded.id, uploaded.size)) else { continue };
            let tile = matches!(placement.source, ImageSource::Tile { .. });
            let cells = (placement.cells.width, placement.cells.height);
            let named = tile && self.options.placeholders && fills(size, cells, screen);
            let target = if self.options.shm {
                &mut front
            } else if before != Some(id) || !sent.is_empty() {
                &mut back
            } else {
                &mut front
            };
            target.extend_from_slice(&sent);
            if named {
                // A virtual placement; its cells are placeholders below.
                if self.placed.remove(&slot).is_some() {
                    delete_placement(target, id);
                }
                let uploaded = self.uploaded.get_mut(&slot).expect("uploaded");
                if uploaded.virtual_cells != Some(cells) {
                    place_virtual(target, id, cells);
                    uploaded.virtual_cells = Some(cells);
                }
                continue;
            }
            if let Some(uploaded) = self.uploaded.get_mut(&slot)
                && uploaded.virtual_cells.take().is_some()
            {
                // The real placement below replaces the virtual one (the
                // same placement id); its placeholders leave the cells.
                self.placed.remove(&slot);
            }
            match shown(placement, screen, size) {
                Some(shown) if self.placed.get(&slot) != Some(&shown) => {
                    place(target, id, &shown);
                    self.placed.insert(slot, shown);
                }
                Some(_) => {}
                None => {
                    if self.placed.remove(&slot).is_some() {
                        delete_placement(target, id);
                    }
                }
            }
        }
        for id in self.retired.drain(..) {
            delete_image(&mut tail, id);
        }

        // The cells, placeholders where a pixel window shows.
        let mut cells = frame.cells.clone();
        if self.options.placeholders {
            for placement in &frame.images {
                let Some((window, _)) = placement.source.tile() else { continue };
                if let Some(tiled) = self.tiled.get(&Slot::Tile(window)) {
                    tile_placeholders(&mut cells, frame, placement, window, tiled);
                    continue;
                }
                let Some(uploaded) = self.uploaded.get(&Slot::Tile(window)) else { continue };
                let Some((width, height)) = uploaded.virtual_cells else { continue };
                for row in 0..height {
                    for col in 0..width {
                        let (x, y) = (placement.cells.left + i32::from(col), placement.cells.top + i32::from(row));
                        let (Ok(x), Ok(y)) = (u16::try_from(x), u16::try_from(y)) else { continue };
                        if x >= screen.cols || y >= screen.rows {
                            continue;
                        }
                        let mine = matches!(frame.hits.at(x, y).map(|at| at.hit), Some(Hit::Window { source, window: hit }) if WindowKey { source, window: hit } == window);
                        let index = usize::from(y) * usize::from(screen.cols) + usize::from(x);
                        if mine && cells[index].text.is_empty() {
                            cells[index] = placeholder(uploaded.id, row, col, cells[index].bg);
                        }
                    }
                }
            }
        }
        let placed = !front.is_empty();
        if self.touch.is_some_and(|at| at <= Instant::now()) {
            self.touch = None;
            // The top-left cell goes again as it is: Kitty draws, and the
            // pictures it parsed show.
            if let Some((_, shown)) = &mut self.cells
                && let Some(cell) = shown.first_mut()
            {
                cell.fg.r ^= 1;
            }
        }
        self.text(frame, &cells, &mut front);
        if self.options.shm {
            front.append(&mut tail);
        }
        if placed && let Some(cursor) = frame.cursor {
            // Placements moved the cursor.
            let _ = write!(front, "\x1b[{};{}H", cursor.row + 1, cursor.col + 1);
        }
        if !front.is_empty() {
            // Written after the fence's answer: Kitty draws the pictures it
            // parsed before this, so no touch is needed (an animation's
            // frames keep coming and must not wake the client in between).
            self.touch = None;
            if self.options.sync {
                out.extend_from_slice(b"\x1b[?2026h");
            }
            out.extend_from_slice(&front);
            if self.options.sync {
                out.extend_from_slice(b"\x1b[?2026l");
            }
        }
        if !back.is_empty() || !tail.is_empty() {
            out.extend_from_slice(&back);
            out.extend_from_slice(&tail);
            if let Some(cursor) = frame.cursor {
                let _ = write!(out, "\x1b[{};{}H", cursor.row + 1, cursor.col + 1);
            }
        }
        if self.sent_pixels {
            // The fence: the terminal answers once it parsed these pixels.
            let id = self.next_fence;
            self.next_fence = if id == u32::MAX { FENCE_BASE } else { id + 1 };
            let _ = write!(out, "\x1b_Ga=q,i={id},s=1,v=1,t=d,f=24;AAAA\x1b\\");
            self.fence = Some((id, Instant::now()));
        }
        self.cells = Some((screen, cells));
    }

    fn wrote(&mut self, bytes: usize, took: Duration) {
        KittyPresenter::wrote(self, bytes, took);
    }

    fn pending(&self) -> bool {
        KittyPresenter::pending(self)
    }

    fn redraw_at(&self) -> Option<Instant> {
        KittyPresenter::redraw_at(self)
    }

    fn shown(&mut self, _frame: &Frame) -> Vec<(WindowKey, u64)> {
        std::mem::take(&mut self.ready)
    }

    fn clear(&mut self, out: &mut Vec<u8>) {
        KittyPresenter::clear(self, out);
    }

    fn invalidate(&mut self) {
        self.cells = None;
        self.cursor = None;
        self.uploaded.clear();
        self.tiled.clear();
        self.placed.clear();
        self.retired.clear();
        self.clear = true;
    }
}

impl KittyPresenter {
    /// The changed span of each row and the cursor, as `text.rs` writes
    /// them, with the default background where the cell says so.
    fn text(&mut self, frame: &Frame, cells: &[Cell], out: &mut Vec<u8>) {
        let screen = frame.screen;
        let cols = usize::from(screen.cols);
        // `present` erased the screen when there is none.
        let shown = self.cells.take().map(|(_, cells)| cells);
        let mut pen = None;
        let mut link = LinkPen::default();
        let mut drew = false;
        for row in 0..usize::from(screen.rows) {
            let line = &cells[row * cols..][..cols];
            let changed = |col: &usize| shown.as_ref().is_none_or(|shown| shown[row * cols + col] != line[*col]);
            let Some(mut first) = (0..cols).find(changed) else { continue };
            let last = (0..cols).rfind(changed).unwrap_or(first);
            if right_half(line, first) || shown.as_ref().is_some_and(|shown| right_half(&shown[row * cols..][..cols], first)) {
                first -= 1;
            }
            let _ = write!(out, "\x1b[{};{}H", row + 1, first + 1);
            drew = true;
            for col in first..=last {
                let cell = &line[col];
                if right_half(line, col) {
                    continue;
                }
                let next = Pen { fg: cell.fg, bg: (cell.attrs & DEFAULT_BG == 0).then_some(cell.bg), attrs: cell.attrs & !DEFAULT_BG };
                if pen != Some(next) {
                    sgr(next, out);
                    pen = Some(next);
                }
                link.set(cell.link.as_ref(), out);
                match cell.text.as_str() {
                    "" => out.push(b' '),
                    text => out.extend_from_slice(text.as_bytes()),
                }
            }
        }
        link.finish(out);
        if pen.is_some() {
            out.extend_from_slice(b"\x1b[0m");
        }
        if drew || self.cursor != Some(frame.cursor) {
            match frame.cursor {
                Some(cursor) => {
                    let shape = match (cursor.shape, cursor.blink) {
                        (CursorShape::Default, _) => 0,
                        (CursorShape::Block, true) => 1,
                        (CursorShape::Block, false) => 2,
                        (CursorShape::Underline, true) => 3,
                        (CursorShape::Underline, false) => 4,
                        (CursorShape::Bar, true) => 5,
                        (CursorShape::Bar, false) => 6,
                    };
                    let _ = write!(out, "\x1b[{};{}H\x1b[{shape} q\x1b[?25h", cursor.row + 1, cursor.col + 1);
                }
                None => out.extend_from_slice(b"\x1b[?25l"),
            }
            self.cursor = Some(frame.cursor);
        }
    }
}

/// Pixel windows' pictures (or their tiles, [`Tiled`]) encoded as PNGs off
/// the UI thread: a page's picture takes tens of milliseconds, and the next
/// key's echo must not wait for it. Per part the newest picture wins: an
/// older one still waiting is replaced, keeping its place in the queue, so
/// the parts go in the order they first changed and none starves while
/// others change all the time (a HashMap's order starved some tiles of an
/// animated page for good). [`encoders`] threads share the queue.
#[derive(Default)]
struct Encoder {
    shared: Arc<(Mutex<EncoderState>, Condvar)>,
    started: bool,
}

/// Encoder threads: a few cores, never all of them.
fn encoders() -> usize {
    std::thread::available_parallelism().map_or(1, |cores| (cores.get() / 2).clamp(1, 4))
}

/// A window's whole picture, or one of its tiles.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Part {
    slot: Slot,
    /// [`WHOLE`] or the tile's index.
    index: u32,
}

const WHOLE: u32 = u32::MAX;

#[derive(Default)]
struct EncoderState {
    jobs: HashMap<Part, Job>,
    /// The parts with a job, oldest first.
    order: std::collections::VecDeque<Part>,
    running: std::collections::HashSet<(Part, u64)>,
    done: HashMap<Part, Encoded>,
    /// Jobs asked for so far: a finished job older than the part's done
    /// one (another thread was faster) does not replace it.
    asked: u64,
    quit: bool,
}

struct Job {
    version: u64,
    rgba: Arc<[u8]>,
    size: (u32, u32),
    rounded: Option<u8>,
    seq: u64,
}

struct Encoded {
    version: u64,
    /// None: it could not be encoded.
    png: Option<Arc<[u8]>>,
    seq: u64,
}

/// What [`Encoder::png`] has for a picture.
enum Ready {
    Png(Arc<[u8]>),
    /// The asked version is not encoded yet; this older one of the same
    /// part is, at its version. A picture that changes faster than the
    /// encoder keeps up (a GUI app's animation) still moves on screen.
    Stale(Arc<[u8]>, u64),
    Waiting,
    Failed,
}

/// The pixels to encode: RGBA, its size, the mask for its corners.
type Picture = (Arc<[u8]>, (u32, u32), Option<u8>);

impl Encoder {
    fn lock(shared: &(Mutex<EncoderState>, Condvar)) -> MutexGuard<'_, EncoderState> {
        shared.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The PNG of `part` at `version`: ready, or asked for now (`picture`
    /// gives its pixels), or still being encoded.
    fn png(&mut self, part: Part, version: u64, picture: impl FnOnce() -> Option<Picture>) -> Ready {
        let mut state = Self::lock(&self.shared);
        if let Some(done) = state.done.get(&part).filter(|done| done.version == version) {
            return done.png.clone().map_or(Ready::Failed, Ready::Png);
        }
        let stale = state.done.get(&part).and_then(|done| Some(Ready::Stale(done.png.clone()?, done.version)));
        if state.jobs.get(&part).is_some_and(|job| job.version == version) || state.running.contains(&(part, version)) {
            return stale.unwrap_or(Ready::Waiting);
        }
        let Some((rgba, size, rounded)) = picture() else { return Ready::Failed };
        state.asked += 1;
        let seq = state.asked;
        if state.jobs.insert(part, Job { version, rgba, size, rounded, seq }).is_none() {
            state.order.push_back(part);
        }
        drop(state);
        self.shared.1.notify_one();
        if !self.started {
            self.started = true;
            for index in 0..encoders() {
                let shared = self.shared.clone();
                let spawned = std::thread::Builder::new().name(format!("zydra-encoder-{index}")).spawn(move || encode_jobs(&shared));
                if spawned.is_err() && index == 0 {
                    self.started = false;
                    let mut state = Self::lock(&self.shared);
                    state.jobs.remove(&part);
                    state.order.retain(|queued| *queued != part);
                    return Ready::Failed;
                }
            }
        }
        stale.unwrap_or(Ready::Waiting)
    }

    /// `slot` left the screen: nothing of it is wanted any more.
    fn forget(&self, slot: Slot) {
        let mut state = Self::lock(&self.shared);
        state.jobs.retain(|part, _| part.slot != slot);
        state.order.retain(|part| part.slot != slot);
        state.done.retain(|part, _| part.slot != slot);
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        Self::lock(&self.shared).quit = true;
        self.shared.1.notify_all();
    }
}

/// An encoder thread: the oldest waiting part at a time until the
/// presenter goes.
fn encode_jobs(shared: &(Mutex<EncoderState>, Condvar)) {
    loop {
        let mut state = Encoder::lock(shared);
        let (part, job) = loop {
            if state.quit {
                return;
            }
            if let Some(part) = state.order.pop_front()
                && let Some(job) = state.jobs.remove(&part)
            {
                break (part, job);
            }
            if state.order.is_empty() {
                state = shared.1.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };
        state.running.insert((part, job.version));
        drop(state);
        let (width, height) = job.size;
        let encoded = match job.rounded {
            Some(corners) => paint::encode_rgba(&masked(&job.rgba, width, height, corners), width, height),
            None => paint::encode_rgba(&job.rgba, width, height),
        };
        let mut state = Encoder::lock(shared);
        state.running.remove(&(part, job.version));
        if state.done.get(&part).is_none_or(|done| done.seq < job.seq) {
            state.done.insert(part, Encoded { version: job.version, png: encoded.ok().map(Arc::from), seq: job.seq });
        }
        drop(state);
        crate::writer::WAKE.notify_one();
    }
}

/// What identifies the picture `key` with the mask `rounded` to the
/// encoder.
fn version(key: ImageKey, rounded: Option<u8>) -> u64 {
    key.0.rotate_left(8) ^ rounded.map_or(0, |corners| u64::from(corners) + 1)
}

/// Cells per tile of a pixel window shown through placeholders, as the SSH
/// compositor tiles a browser (`compositor::BROWSER_TILE_COLUMNS`, `_ROWS`).
const TILE_COLS: u16 = 32;
const TILE_ROWS: u16 = 8;

/// A pixel window shown through placeholders as tiles of `cols` x
/// [`TILE_ROWS`] cells ([`TILE_COLS`], or the window's width by shared
/// memory), each its own image (Kitty 0.48 takes no frame edits through
/// placeholders): a commit re-sends only the tiles whose pixels changed, a
/// blinking caret one tile instead of the whole page.
///
/// By shared memory a tile is a band across the whole window: Kitty's cost
/// per picture grows with its images, not only its bytes. With a picture
/// every frame and a fence after each, 25 tiles of a 1859x986 picture
/// showed 30.9 frames/s (fence answered after 18.5 ms p50) where 5 bands
/// showed 40.6 (12.6 ms) and one image 43.1 (11.6 ms), Kitty 0.49.2 with
/// its defaults, load about 45 (kfence.py, 2026-12-19).
struct Tiled {
    cells: (u16, u16),
    /// Cells across a tile.
    tile_cols: u16,
    size: (u32, u32),
    rounded: Option<u8>,
    /// The store's picture the tiles were last checked against, and its
    /// pixels (masked).
    key: Option<ImageKey>,
    picture: Option<Arc<[u8]>>,
    tiles: Vec<TileImage>,
    /// Where the next frame starts sending changed tiles (where the last
    /// one ran out of room).
    next: usize,
    /// [`Options::shm`]: changed tiles of this picture and mask written to
    /// shared memory while the fence was out, by tile, not sent yet.
    prepared: Option<((ImageKey, Option<u8>), Vec<(usize, String)>)>,
}

impl Drop for Tiled {
    fn drop(&mut self) {
        self.drop_prepared();
    }
}

struct TileImage {
    /// Cells inside the window: left, top, width, height.
    cells: (u16, u16, u16, u16),
    /// Pixels of the picture: x, y, width, height.
    pixels: (u32, u32, u32, u32),
    /// The pixels' hash as the picture has them now.
    wanted: u64,
    /// The image the cells name, on the terminal, and the hash of its pixels.
    shown: Option<(u32, u64)>,
    /// An image uploaded in an earlier frame, which the cells name from the
    /// next one: the cells never reach the terminal before their image
    /// (Kitty may draw between a frame's cells and its uploads).
    pending: Option<(u32, u64)>,
    /// [`Options::shm`]: the tile's image id for good, and whether its
    /// pixels changed since they were sent.
    id: u32,
    dirty: bool,
}

impl Tiled {
    fn new(cells: (u16, u16), size: (u32, u32), rounded: Option<u8>, bands: bool) -> Self {
        let (cols, rows) = cells;
        let (width, height) = size;
        // A band spans the window up to the columns the placeholders'
        // diacritics can name.
        let tile_cols = if bands { cols.clamp(1, DIACRITICS.len() as u16) } else { TILE_COLS };
        let at = |cell: u16, count: u16, pixels: u32| (u64::from(cell) * u64::from(pixels) / u64::from(count.max(1))) as u32;
        let mut tiles = Vec::new();
        for top in (0..rows).step_by(usize::from(TILE_ROWS)) {
            let bottom = (top + TILE_ROWS).min(rows);
            for left in (0..cols).step_by(usize::from(tile_cols)) {
                let right = (left + tile_cols).min(cols);
                let (x, y) = (at(left, cols, width), at(top, rows, height));
                let pixels = (x, y, at(right, cols, width) - x, at(bottom, rows, height) - y);
                tiles.push(TileImage { cells: (left, top, right - left, bottom - top), pixels, wanted: 0, shown: None, pending: None, id: 0, dirty: true });
            }
        }
        Self { cells, size, rounded, tile_cols, key: None, picture: None, tiles, next: 0, prepared: None }
    }

    /// Unlinks the tiles written ahead and not sent.
    fn drop_prepared(&mut self) {
        for (_, name) in self.prepared.take().map(|(_, names)| names).unwrap_or_default() {
            shm_unlink(&name);
        }
    }

    /// The tile that shows the window's cell `(col, row)`.
    fn at(&self, col: u16, row: u16) -> Option<&TileImage> {
        let across = usize::from(self.cells.0.div_ceil(self.tile_cols));
        self.tiles.get(usize::from(row / TILE_ROWS) * across + usize::from(col / self.tile_cols))
    }

    fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.tiles.iter().flat_map(|tile| tile.shown.into_iter().chain(tile.pending).map(|(id, _)| id))
    }
}

/// The tile `pixels` of `picture` (`size`), with the mask `rounded` names
/// applied where the tile meets the picture's masked edge.
fn tile_pixels(picture: &[u8], size: (u32, u32), pixels: (u32, u32, u32, u32), rounded: Option<u8>) -> Vec<u8> {
    let mut out = vec![0; pixels.2 as usize * pixels.3 as usize * 4];
    fill_tile(&mut out, picture, size, pixels, rounded);
    out
}

/// [`tile_pixels`] into `out` (its `width * height * 4` bytes), say a
/// shared memory object as it is mapped.
fn fill_tile(out: &mut [u8], picture: &[u8], size: (u32, u32), pixels: (u32, u32, u32, u32), rounded: Option<u8>) {
    let (x, y, width, height) = pixels;
    let row_bytes = width as usize * 4;
    for (row, line) in out.chunks_exact_mut(row_bytes).take(height as usize).enumerate() {
        let start = ((y as usize + row) * size.0 as usize + x as usize) * 4;
        line.copy_from_slice(&picture[start..start + row_bytes]);
    }
    if let Some(corners) = rounded
        && on_edge(pixels, size)
    {
        let patch = zydra_desktop_paint::chrome::SourceRect { x, y, width, height };
        // It fails only for a patch of the wrong length, which never comes.
        let _ = zydra_desktop_paint::chrome::apply_inner_rounded_mask_patch(out, size.0, size.1, patch, crate::frame::corner_mask(corners));
    }
}

/// Whether the tile `pixels` meets the band of a `size` picture that a
/// mask changes: its edge and rounded corners.
fn on_edge((x, y, width, height): (u32, u32, u32, u32), (picture_width, picture_height): (u32, u32)) -> bool {
    let band = zydra_desktop_paint::chrome::ROUNDED_RADIUS;
    x < band || y < band || x + width + band > picture_width || y + height + band > picture_height
}

/// What identifies a tile's pixels as sent: the hash of `pixels` in
/// `picture`, and for a tile on the masked edge the mask.
fn tile_hash(picture: &[u8], size: (u32, u32), pixels: (u32, u32, u32, u32), rounded: Option<u8>) -> u64 {
    let hash = region_hash(picture, size.0, pixels);
    match rounded {
        Some(corners) if on_edge(pixels, size) => (hash ^ (u64::from(corners) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)) | 1,
        _ => hash,
    }
}

/// Whether the pixels of `(x, y, width, height)` differ between two
/// pictures `stride` pixels wide.
fn region_differs(old: &[u8], new: &[u8], stride: u32, (x, y, width, height): (u32, u32, u32, u32)) -> bool {
    (y..y + height).any(|row| {
        let start = (row as usize * stride as usize + x as usize) * 4;
        let end = start + width as usize * 4;
        old[start..end] != new[start..end]
    })
}

/// A hash of the pixels of `(x, y, width, height)` (FNV-1a over 8-byte
/// words), never 0.
fn region_hash(rgba: &[u8], stride: u32, (x, y, width, height): (u32, u32, u32, u32)) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for row in y..y + height {
        let start = (row as usize * stride as usize + x as usize) * 4;
        let words = rgba[start..start + width as usize * 4].chunks_exact(8);
        let rest = words.remainder();
        for word in words {
            hash = (hash ^ u64::from_le_bytes(word.try_into().expect("8 bytes"))).wrapping_mul(0x0100_0000_01b3);
        }
        if !rest.is_empty() {
            let mut bytes = [0u8; 8];
            bytes[..rest.len()].copy_from_slice(rest);
            hash = (hash ^ u64::from_le_bytes(bytes)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash | 1
}

/// The placeholder cells of a tiled pixel window: each of its cells on
/// screen that the window itself shows (not a panel over it) names its
/// tile's image and its row and column in the tile.
fn tile_placeholders(cells: &mut [Cell], frame: &Frame, placement: &Placement, window: WindowKey, tiled: &Tiled) {
    let screen = frame.screen;
    for row in 0..placement.cells.height {
        for col in 0..placement.cells.width {
            let (x, y) = (placement.cells.left + i32::from(col), placement.cells.top + i32::from(row));
            let (Ok(x), Ok(y)) = (u16::try_from(x), u16::try_from(y)) else { continue };
            if x >= screen.cols || y >= screen.rows {
                continue;
            }
            let Some(tile) = tiled.at(col, row) else { continue };
            let Some((id, _)) = tile.shown else { continue };
            let mine = matches!(frame.hits.at(x, y).map(|at| at.hit), Some(Hit::Window { source, window: hit }) if WindowKey { source, window: hit } == window);
            let index = usize::from(y) * usize::from(screen.cols) + usize::from(x);
            if mine && cells[index].text.is_empty() {
                cells[index] = placeholder(id, row - tile.cells.1, col - tile.cells.0, cells[index].bg);
            }
        }
    }
}

// The tests read the objects back by name with shm_open, as Kitty, Ghostty
// and WezTerm do (macOS has no /dev/shm).
#[cfg(all(test, unix))]
mod shm_tests {
    use zydra_proto::Rect;

    use crate::frame::SourceId;

    use super::*;

    /// The fence answers are one global (`FENCE_ANSWERED`, the newest
    /// answered): tests that answer fences take turns, or one's answer
    /// makes another's fence look unanswered.
    static FENCES: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The Kitty graphics commands in `out`: their control data and payload.
    fn commands(out: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut found = Vec::new();
        let mut rest = out;
        while let Some(start) = rest.windows(3).position(|window| window == b"\x1b_G") {
            let body = &rest[start + 3..];
            let end = body.windows(2).position(|window| window == b"\x1b\\").expect("a terminated command");
            let (control, payload) = match body[..end].iter().position(|byte| *byte == b';') {
                Some(at) => (&body[..at], body[at + 1..end].to_vec()),
                None => (&body[..end], Vec::new()),
            };
            found.push((String::from_utf8_lossy(control).into_owned(), payload));
            rest = &body[end + 2..];
        }
        found
    }

    fn key<'a>(control: &'a str, name: &str) -> Option<&'a str> {
        control.split(',').find_map(|field| field.strip_prefix(name)?.strip_prefix('='))
    }

    fn unbase64(data: &[u8]) -> String {
        let value = |byte: u8| match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            _ => 63,
        };
        let mut out = Vec::new();
        for chunk in data.chunks(4) {
            let digits: Vec<u8> = chunk.iter().copied().filter(|byte| *byte != b'=').map(value).collect();
            let bits = digits.iter().fold(0_u32, |bits, digit| bits << 6 | u32::from(*digit)) << (6 * (4 - digits.len()));
            out.extend_from_slice(&bits.to_be_bytes()[1..digits.len()]);
        }
        String::from_utf8(out).expect("a name")
    }

    /// The first `len` bytes of the shared memory object a shared memory
    /// upload names, read and removed as the terminal would. The object
    /// holds at least `len` bytes (macOS rounds its size up to a page).
    fn taken(payload: &[u8], len: usize) -> Vec<u8> {
        let name = unbase64(payload);
        let c_name = std::ffi::CString::new(name.clone()).unwrap();
        // SAFETY: opens the object read-only, checks its size, maps and
        // copies `len` bytes, unmaps and closes.
        let pixels = unsafe {
            let fd = libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0);
            assert!(fd >= 0, "the shared memory object {name}: {}", std::io::Error::last_os_error());
            let mut stat: libc::stat = std::mem::zeroed();
            assert_eq!(libc::fstat(fd, &mut stat), 0);
            assert!(stat.st_size as u64 >= len as u64, "{name} holds {} bytes, not {len}", stat.st_size);
            let map = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, fd, 0);
            assert_ne!(map, libc::MAP_FAILED, "{name} maps");
            let pixels = std::slice::from_raw_parts(map.cast::<u8>(), len).to_vec();
            libc::munmap(map, len);
            libc::close(fd);
            pixels
        };
        shm_unlink(&name);
        pixels
    }

    /// The probe's one pixel is an object a terminal opens by its name
    /// (macOS takes names of at most 31 bytes and sizes an object once).
    #[test]
    fn the_probe_pixel_opens_by_name() {
        let probe = ShmProbe(shm_write(&[0, 0, 0, u8::MAX]));
        let name = probe.name().expect("an object");
        assert!(name.len() <= 31, "{name}");
        assert_eq!(taken(&base64(name.as_bytes()), 4), [0, 0, 0, u8::MAX]);
    }

    /// Whether shared memory object `name` is there to open.
    fn exists(name: &str) -> bool {
        let c_name = std::ffi::CString::new(name).unwrap();
        // SAFETY: opens read-only and closes at once.
        unsafe {
            let fd = libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0);
            if fd >= 0 {
                libc::close(fd);
            }
            fd >= 0
        }
    }

    /// Objects the terminal has not taken yet (its fence unanswered) go
    /// with the presenter: a terminal closed or killed in the middle of a
    /// frame leaves none behind. macOS keeps such objects until a reboot,
    /// with no /dev/shm to find them in.
    #[test]
    fn objects_the_terminal_did_not_take_go_with_the_presenter() {
        let options = Options { placeholders: true, sync: true, edits: true, background: true, tiles: true, shm: true };
        let mut presenter = KittyPresenter::new(options, None);
        let mut images = ImageStore::default();
        images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, 1), 500, 300, vec![90_u8; 500 * 300 * 4].into()).unwrap();
        let mut out = Vec::new();
        presenter.present(&frame(1), &mut images, &mut out);
        let names: Vec<String> = commands(&out).iter().filter(|(control, _)| key(control, "t") == Some("s")).map(|(_, payload)| unbase64(payload)).collect();
        assert_eq!(names.len(), 2, "a 50x15 window is 2 bands");
        assert!(names.iter().all(|name| exists(name)), "written for the terminal");
        drop(presenter);
        let left: Vec<&String> = names.iter().filter(|name| exists(name)).collect();
        for name in &left {
            shm_unlink(name);
        }
        assert!(left.is_empty(), "left behind: {left:?}");
    }

    const SCREEN: Screen = Screen { cols: 80, rows: 20, cell_width: 10, cell_height: 20 };
    const WINDOW: u32 = 7;
    /// A source other than the started one, so its bits are in the keys.
    const SOURCE: SourceId = SourceId(1);

    fn frame(commit: u64) -> Frame {
        let mut frame = Frame::new(SCREEN, &Cell::blank(Rgb { r: 200, g: 200, b: 200 }, Rgb::default()));
        let cells = Rect { left: 2, top: 2, width: 50, height: 15 };
        frame.images.push(Placement { key: ImageKey::tile(SOURCE, WINDOW, commit), cells, z: -1, source: ImageSource::Tile { source: SOURCE, window: WINDOW, commit }, rounded: None });
        frame.hits.push(cells, Hit::Window { source: SOURCE, window: WINDOW });
        frame
    }

    /// Kitty 0.49.2 shows a picture it was just sent at its next repaint
    /// but one: a frame of uploads and placements alone (the pictures that
    /// waited for the fence of the frame before) stayed invisible until
    /// something else made Kitty draw again, so the local desktop's first
    /// frame could show the status bar without its chevrons and keycaps and
    /// the tiles without their borders. Once such a frame's fence is
    /// answered and a moment passed, the presenter rewrites one cell as it
    /// is, which makes Kitty draw again; with nothing more to show it then
    /// sends nothing.
    #[test]
    fn pictures_sent_alone_get_a_later_repaint() {
        let _fences = FENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let options = Options { placeholders: true, sync: true, edits: true, background: true, tiles: true, shm: true };
        let mut presenter = KittyPresenter::new(options, None);
        // Fence ids of its own: the answers are one global, and the other
        // tests' presenters start at FENCE_BASE.
        presenter.next_fence = FENCE_BASE + 0x10_0000;
        let mut images = ImageStore::default();
        images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, 1), 500, 300, vec![90_u8; 500 * 300 * 4].into()).unwrap();
        let mut out = Vec::new();
        presenter.present(&frame(1), &mut images, &mut out);
        let sent = commands(&out);
        let fence = key(&sent.iter().find(|(control, _)| key(control, "a") == Some("q")).expect("a fence").0, "i").unwrap().to_owned();
        fence_reply(format!("Gi={fence};OK").as_bytes());
        out.clear();
        presenter.present(&frame(1), &mut images, &mut out);
        assert!(presenter.redraw_at().is_some(), "the pictures need Kitty to draw once more");
        std::thread::sleep(REDRAW_AFTER + Duration::from_millis(5));
        out.clear();
        presenter.present(&frame(1), &mut images, &mut out);
        assert!(out.windows(6).any(|window| window == b"\x1b[1;1H"), "one cell written again: {:?}", String::from_utf8_lossy(&out));
        assert!(commands(&out).is_empty(), "no picture sent again");
        assert!(presenter.redraw_at().is_none());
        out.clear();
        presenter.present(&frame(1), &mut images, &mut out);
        assert!(out.is_empty(), "then nothing: {:?}", String::from_utf8_lossy(&out));
    }

    /// A touch alone holds no pixels back. The app skips the draw for a
    /// batch of new pixels while the presenter is `pending` (it takes that
    /// as pixels waiting for the fence), so with the touch counted there
    /// every picture that came in the 40 ms after a fence's answer waited
    /// for the 16 ms timer: terminal-browser's scrolling showed frames 13
    /// or 39 ms apart instead of 17, 49 fps instead of 56.
    #[test]
    fn a_touch_alone_holds_no_pixels_back() {
        let _fences = FENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let options = Options { placeholders: true, sync: true, edits: true, background: true, tiles: true, shm: true };
        let mut presenter = KittyPresenter::new(options, None);
        presenter.next_fence = FENCE_BASE + 0x30_0000;
        let (width, height) = (500, 300);
        let mut images = ImageStore::default();
        images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, 1), width, height, vec![90_u8; (width * height * 4) as usize].into()).unwrap();
        let mut out = Vec::new();
        presenter.present(&frame(1), &mut images, &mut out);
        let take = |out: &[u8]| {
            for (control, payload) in commands(out).iter().filter(|(control, _)| key(control, "t") == Some("s")) {
                let (w, h): (usize, usize) = (key(control, "s").unwrap().parse().unwrap(), key(control, "v").unwrap().parse().unwrap());
                taken(payload, w * h * 4);
            }
        };
        take(&out);
        let sent = commands(&out);
        let fence = key(&sent.iter().find(|(control, _)| key(control, "a") == Some("q")).expect("a fence").0, "i").unwrap().to_owned();
        fence_reply(format!("Gi={fence};OK").as_bytes());
        out.clear();
        // The answer comes with nothing new to show: the touch waits.
        presenter.present(&frame(1), &mut images, &mut out);
        assert!(out.is_empty(), "nothing to write yet: {:?}", String::from_utf8_lossy(&out));
        assert!(presenter.redraw_at().is_some(), "the touch still waits");
        assert!(!presenter.pending(), "only the touch waits: the next pixels must not be held back");
        images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, 2), width, height, vec![120_u8; (width * height * 4) as usize].into()).unwrap();
        presenter.present(&frame(2), &mut images, &mut out);
        assert!(commands(&out).iter().any(|(control, _)| key(control, "t") == Some("s")), "commit 2's pixels go at once");
        take(&out);
    }

    /// An animation's frames come one after the other: the frame written
    /// once a fence is answered makes Kitty draw the pictures before it, so
    /// no touch waits between them. RC2's touch stayed pending through an
    /// animation and kept the client presenting every 16 ms between its
    /// frames: terminal-browser's animation fell from 55 to 48 fps.
    #[test]
    fn an_animations_steady_frames_leave_no_touch_waiting() {
        let _fences = FENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let options = Options { placeholders: true, sync: true, edits: true, background: true, tiles: true, shm: true };
        let mut presenter = KittyPresenter::new(options, None);
        presenter.next_fence = FENCE_BASE + 0x20_0000;
        let (width, height) = (500, 300);
        let mut images = ImageStore::default();
        images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, 1), width, height, vec![90_u8; (width * height * 4) as usize].into()).unwrap();
        let mut out = Vec::new();
        presenter.present(&frame(1), &mut images, &mut out);
        for commit in 2..=4_u64 {
            let sent = commands(&out);
            for (control, payload) in sent.iter().filter(|(control, _)| key(control, "t") == Some("s")) {
                let (w, h): (usize, usize) = (key(control, "s").unwrap().parse().unwrap(), key(control, "v").unwrap().parse().unwrap());
                taken(payload, w * h * 4);
            }
            let fence = key(&sent.iter().find(|(control, _)| key(control, "a") == Some("q")).expect("a fence").0, "i").unwrap().to_owned();
            fence_reply(format!("Gi={fence};OK").as_bytes());
            images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, commit), width, height, vec![90 + commit as u8 * 10; (width * height * 4) as usize].into()).unwrap();
            out.clear();
            presenter.present(&frame(commit), &mut images, &mut out);
            assert!(commands(&out).iter().any(|(control, _)| key(control, "t") == Some("s")), "commit {commit}'s pixels go");
            assert!(presenter.redraw_at().is_none(), "commit {commit}'s frame draws the pictures before it: no touch waits");
        }
        for (control, payload) in commands(&out).iter().filter(|(control, _)| key(control, "t") == Some("s")) {
            let (w, h): (usize, usize) = (key(control, "s").unwrap().parse().unwrap(), key(control, "v").unwrap().parse().unwrap());
            taken(payload, w * h * 4);
        }
    }

    /// By shared memory, a tiled picture's tiles go in the frame's
    /// synchronized update with a fence after it; nothing more goes until
    /// the fence is answered; then a change re-sends only its tile, under
    /// the same id and placed again, and no image is deleted.
    #[test]
    fn shared_memory_tiles_go_in_place_behind_a_fence() {
        let _fences = FENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let options = Options { placeholders: true, sync: true, edits: true, background: true, tiles: true, shm: true };
        let mut presenter = KittyPresenter::new(options, None);
        let mut images = ImageStore::default();
        let (width, height) = (500, 300);
        let mut picture = vec![90_u8; width * height * 4];
        images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, 1), width as u32, height as u32, picture.clone().into()).unwrap();
        let mut out = Vec::new();
        presenter.present(&frame(1), &mut images, &mut out);
        let sent = commands(&out);
        let uploads: Vec<&(String, Vec<u8>)> = sent.iter().filter(|(control, _)| key(control, "t") == Some("s")).collect();
        assert_eq!(uploads.len(), 2, "a 50x15 window is 2 bands across it");
        let ids: Vec<&str> = uploads.iter().map(|(control, _)| key(control, "i").unwrap()).collect();
        for (control, payload) in &uploads {
            let (w, h): (usize, usize) = (key(control, "s").unwrap().parse().unwrap(), key(control, "v").unwrap().parse().unwrap());
            assert_eq!(taken(payload, w * h * 4), vec![90; w * h * 4]);
            assert!(sent.iter().any(|(placed, _)| key(placed, "a") == Some("p") && key(placed, "U") == Some("1") && key(placed, "i") == key(control, "i")));
        }
        let sync_end = out.windows(8).position(|window| window == b"\x1b[?2026l").unwrap();
        let fence = out.windows(7).position(|window| window == b"\x1b_Ga=q,").expect("a fence");
        assert!(fence > sync_end, "the fence after the frame");
        assert!(out[..sync_end].windows(3).filter(|window| *window == b"\x1b_G").count() >= 4, "uploads inside the update");
        let fence_id = key(&sent.iter().find(|(control, _)| key(control, "a") == Some("q")).unwrap().0, "i").unwrap().to_owned();
        assert_eq!(presenter.shown(&frame(1)), [(WindowKey { source: SOURCE, window: WINDOW }, 1)], "commit 1 written");

        // A change in the first tile while the fence is out: nothing goes.
        for y in 10..20 {
            for x in 10..20 {
                picture[(y * width + x) * 4] = 200;
            }
        }
        images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, 2), width as u32, height as u32, picture.into()).unwrap();
        let mut out = Vec::new();
        // However slow this test ran, the fence is fresh.
        presenter.fence = presenter.fence.map(|(id, _)| (id, Instant::now()));
        presenter.present(&frame(2), &mut images, &mut out);
        assert!(commands(&out).iter().all(|(control, _)| key(control, "t") != Some("s")), "pixels wait for the fence");
        assert!(presenter.pending());
        assert!(presenter.shown(&frame(2)).is_empty(), "commit 2 waits for the fence");

        fence_reply(format!("Gi={fence_id};OK").as_bytes());
        let mut out = Vec::new();
        presenter.present(&frame(2), &mut images, &mut out);
        let sent = commands(&out);
        let uploads: Vec<&(String, Vec<u8>)> = sent.iter().filter(|(control, _)| key(control, "t") == Some("s")).collect();
        assert_eq!(uploads.len(), 1, "the changed tile alone");
        assert_eq!(key(&uploads[0].0, "i"), Some(ids[0]), "under its id");
        let (w, h): (usize, usize) = (key(&uploads[0].0, "s").unwrap().parse().unwrap(), key(&uploads[0].0, "v").unwrap().parse().unwrap());
        let pixels = taken(&uploads[0].1, w * h * 4);
        assert_eq!(pixels[(10 * w + 10) * 4], 200, "the new pixels");
        assert!(sent.iter().all(|(control, _)| key(control, "a") != Some("d")), "nothing deleted");
        assert!(
            sent.iter().any(|(control, _)| key(control, "a") == Some("p") && key(control, "U") == Some("1") && key(control, "i") == Some(ids[0])),
            "placed again"
        );
        assert_eq!(presenter.shown(&frame(2)), [(WindowKey { source: SOURCE, window: WINDOW }, 2)], "commit 2 written");
    }

    /// A frame's tiles go to shared memory on the writers' threads: each
    /// name holds its own tile's rows (masked on the rounded edge), in the
    /// jobs' order, and a lone tile goes on the caller's thread.
    #[test]
    fn tiles_written_side_by_side_keep_their_order() {
        let size = (100_u32, 60_u32);
        let picture: Arc<[u8]> = (0..size.0 * size.1 * 4).map(|byte| (byte % 251) as u8).collect::<Vec<u8>>().into();
        let tiles: Vec<(u32, u32, u32, u32)> = (0..8).map(|index| ((index % 4) * 25, (index / 4) * 30, 25, 30)).collect();
        let mut writers = ShmWriters::default();
        for masked in [None, Some(0b1111)] {
            let names = writers.write(tiles.iter().map(|&pixels| (picture.clone(), size, pixels, masked)).collect());
            assert_eq!(names.len(), tiles.len());
            for (&pixels, name) in tiles.iter().zip(names) {
                let mut expected = vec![0; pixels.2 as usize * pixels.3 as usize * 4];
                fill_tile(&mut expected, &picture, size, pixels, masked);
                assert_eq!(taken(&base64(name.expect("an object").as_bytes()), expected.len()), expected, "tile {pixels:?}");
            }
        }
        let lone = writers.write(vec![(picture.clone(), size, tiles[5], None)]);
        let mut expected = vec![0; 25 * 30 * 4];
        fill_tile(&mut expected, &picture, size, tiles[5], None);
        assert_eq!(taken(&base64(lone[0].as_ref().expect("an object").as_bytes()), expected.len()), expected);
    }

    /// A presenter made after an earlier one in the same process (the
    /// probe runs again when a terminal session ends) numbers its fences
    /// from the start again, below the earlier presenter's answered ones:
    /// those answers do not count as reads of its objects, which go with
    /// it when the terminal never read them.
    #[test]
    fn objects_the_terminal_did_not_read_go_with_the_presenter() {
        let _fences = FENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // The earlier presenter's last fence, answered.
        fence_reply(b"Gi=4294967040;OK");
        let options = Options { placeholders: true, sync: true, edits: true, background: true, tiles: true, shm: true };
        let mut presenter = KittyPresenter::new(options, None);
        // Fences of its own, apart from other tests' answers.
        presenter.next_fence = 0xFFF0_0000;
        let mut images = ImageStore::default();
        images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, 1), 500, 300, vec![5_u8; 500 * 300 * 4].into()).unwrap();
        let mut out = Vec::new();
        presenter.present(&frame(1), &mut images, &mut out);
        let names: Vec<String> = commands(&out).iter().filter(|(control, _)| key(control, "t") == Some("s")).map(|(_, payload)| unbase64(payload)).collect();
        assert_eq!(names.len(), 2);
        assert!(names.iter().all(|name| exists(name)));
        // The next frame, its fence still out.
        presenter.fence = presenter.fence.map(|(id, _)| (id, Instant::now()));
        presenter.present(&frame(1), &mut images, &mut Vec::new());
        drop(presenter);
        let left: Vec<&String> = names.iter().filter(|name| exists(name)).collect();
        for name in &left {
            shm_unlink(name);
        }
        assert!(left.is_empty(), "left behind: {left:?}");
    }

    /// A new presenter removes the objects of this user's clients that are
    /// gone, and only those.
    #[cfg(target_os = "linux")]
    #[test]
    fn objects_of_gone_clients_are_swept() {
        let gone = {
            let mut child = std::process::Command::new("true").spawn().unwrap();
            let pid = child.id();
            child.wait().unwrap();
            pid
        };
        let dead = format!("/dev/shm/zydra-{gone}-7");
        let own = format!("/dev/shm/zydra-{}-999999", std::process::id());
        std::fs::write(&dead, b"left").unwrap();
        std::fs::write(&own, b"ours").unwrap();
        let options = Options { placeholders: true, sync: true, edits: true, background: true, tiles: true, shm: true };
        drop(KittyPresenter::new(options, None));
        assert!(!std::path::Path::new(&dead).exists(), "a gone client's object is removed");
        assert!(std::path::Path::new(&own).exists(), "a live client's stays");
        std::fs::remove_file(&own).unwrap();
    }

    /// While the fence is out, the changed tiles of the next picture are
    /// written to shared memory already (no command goes); a newer picture
    /// replaces them (the old objects go); the answer sends the commands
    /// naming the objects written ahead.
    #[test]
    fn tiles_are_written_while_the_fence_is_out() {
        let _fences = FENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let options = Options { placeholders: true, sync: true, edits: true, background: true, tiles: true, shm: true };
        let mut presenter = KittyPresenter::new(options, None);
        presenter.next_fence = 0xFFE0_0000;
        let mut images = ImageStore::default();
        let (width, height) = (500, 300);
        let mut picture = vec![90_u8; width * height * 4];
        images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, 1), width as u32, height as u32, picture.clone().into()).unwrap();
        let mut out = Vec::new();
        presenter.present(&frame(1), &mut images, &mut out);
        let sent = commands(&out);
        for (control, payload) in sent.iter().filter(|(control, _)| key(control, "t") == Some("s")) {
            let (w, h): (usize, usize) = (key(control, "s").unwrap().parse().unwrap(), key(control, "v").unwrap().parse().unwrap());
            taken(payload, w * h * 4);
        }
        let fence_id = key(&sent.iter().find(|(control, _)| key(control, "a") == Some("q")).unwrap().0, "i").unwrap().to_owned();
        let prepared = |presenter: &KittyPresenter| presenter.tiled[&Slot::Tile(WindowKey { source: SOURCE, window: WINDOW })].prepared.as_ref().map(|(_, names)| names.clone()).unwrap_or_default();
        let mut names = Vec::new();
        for (commit, value) in [(2u64, 150u8), (3, 210)] {
            picture[(12 * width + 12) * 4] = value;
            images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, commit), width as u32, height as u32, picture.clone().into()).unwrap();
            presenter.fence = presenter.fence.map(|(id, _)| (id, Instant::now()));
            let mut out = Vec::new();
            presenter.present(&frame(commit), &mut images, &mut out);
            assert!(commands(&out).iter().all(|(control, _)| key(control, "t") != Some("s")), "no pixels before the answer");
            let ahead = prepared(&presenter);
            assert_eq!(ahead.len(), 1, "the changed tile written ahead");
            assert!(exists(&ahead[0].1));
            names.push(ahead[0].1.clone());
        }
        assert!(!exists(&names[0]), "commit 2's tile went when commit 3 came");
        fence_reply(format!("Gi={fence_id};OK").as_bytes());
        let mut out = Vec::new();
        presenter.present(&frame(3), &mut images, &mut out);
        let sent = commands(&out);
        let uploads: Vec<&(String, Vec<u8>)> = sent.iter().filter(|(control, _)| key(control, "t") == Some("s")).collect();
        assert_eq!(uploads.len(), 1);
        assert_eq!(unbase64(&uploads[0].1), names[1], "the object written ahead");
        let (w, h): (usize, usize) = (key(&uploads[0].0, "s").unwrap().parse().unwrap(), key(&uploads[0].0, "v").unwrap().parse().unwrap());
        assert_eq!(taken(&uploads[0].1, w * h * 4)[(12 * w + 12) * 4], 210);
        assert!(prepared(&presenter).is_empty());
    }

    /// A band spans the window up to the columns the placeholders'
    /// diacritics can name: a 600-column window is three bands across.
    #[test]
    fn bands_stay_within_the_placeholder_columns() {
        let tiled = Tiled::new((600, 10), (600 * 7, 10 * 15), None, true);
        assert!(tiled.tiles.iter().all(|tile| usize::from(tile.cells.2) <= DIACRITICS.len()));
        assert_eq!(tiled.tiles.iter().filter(|tile| tile.cells.1 == 0).count(), 3);
        let last = tiled.at(599, 9).expect("a tile");
        assert!(last.cells.0 <= 599 && 599 < last.cells.0 + last.cells.2 && last.cells.1 <= 9);
        let narrow = Tiled::new((50, 15), (500, 300), None, true);
        assert_eq!(narrow.tiles.len(), 2, "one band per 8 rows");
    }

    /// Two sources may each have a window with the same handle (each
    /// counts its own): in one frame both pictures go on the terminal as
    /// images of their own, neither replacing the other, and both commits
    /// are reported shown.
    #[test]
    fn two_sources_windows_of_one_handle_are_two_images() {
        let options = Options { placeholders: false, sync: false, edits: false, background: false, tiles: false, shm: false };
        let mut presenter = KittyPresenter::new(options, None);
        let mut images = ImageStore::default();
        let mut frame = Frame::new(SCREEN, &Cell::blank(Rgb { r: 200, g: 200, b: 200 }, Rgb::default()));
        for (source, left, shade) in [(SourceId(0), 2, 60), (SOURCE, 40, 160)] {
            let key = ImageKey::tile(source, WINDOW, 1);
            images.insert_rgba(key, 100, 40, vec![shade; 100 * 40 * 4].into()).unwrap();
            let cells = Rect { left, top: 2, width: 10, height: 2 };
            frame.images.push(Placement { key, cells, z: -1, source: ImageSource::Tile { source, window: WINDOW, commit: 1 }, rounded: None });
            frame.hits.push(cells, Hit::Window { source, window: WINDOW });
        }
        let mut out = Vec::new();
        presenter.present(&frame, &mut images, &mut out);
        let sent = commands(&out);
        let ids = |wanted: &dyn Fn(&str) -> bool| -> HashSet<String> { sent.iter().filter(|(control, _)| wanted(control)).filter_map(|(control, _)| key(control, "i")).map(str::to_owned).collect() };
        let placed = ids(&|control| key(control, "a") == Some("p"));
        let deleted = ids(&|control| key(control, "a") == Some("d") && key(control, "d") == Some("I"));
        assert_eq!(placed.difference(&deleted).count(), 2, "{sent:?}");
        let mut shown = presenter.shown(&frame);
        shown.sort();
        assert_eq!(shown, [(WindowKey { source: SourceId(0), window: WINDOW }, 1), (WindowKey { source: SOURCE, window: WINDOW }, 1)]);
    }

    /// What Kitty shows after reading `out`: the images it holds and their
    /// placements (true: virtual, the placeholders' kind). As Kitty 0.49.2
    /// runs them: `a=t` stores an image, `a=p` places a stored one (no
    /// image, no placement), `a=d` deletes, and ED 2 removes every placement
    /// on the screen but virtual ones, then every image left without one
    /// (screen.c `screen_erase_in_display`, graphics.c `grman_clear`).
    #[derive(Default)]
    struct Shows {
        images: HashSet<String>,
        placed: HashMap<String, bool>,
    }

    impl Shows {
        fn read(&mut self, out: &[u8]) {
            let mut rest = out;
            loop {
                let graphics = rest.windows(3).position(|window| window == b"\x1b_G");
                let erase = rest.windows(4).position(|window| window == b"\x1b[2J");
                match (graphics, erase) {
                    (_, Some(at)) if graphics.is_none_or(|graphics| at < graphics) => {
                        self.erase();
                        rest = &rest[at + 4..];
                    }
                    (Some(at), _) => {
                        let body = &rest[at + 3..];
                        let end = body.windows(2).position(|window| window == b"\x1b\\").expect("a terminated command");
                        let control = String::from_utf8_lossy(body[..end].split(|byte| *byte == b';').next().unwrap_or_default()).into_owned();
                        self.command(&control);
                        rest = &body[end + 2..];
                    }
                    _ => break,
                }
            }
        }

        /// Placements on the screen go, but virtual ones; then the images
        /// left without a placement.
        fn erase(&mut self) {
            self.placed.retain(|_, is_virtual| *is_virtual);
            let placed = &self.placed;
            self.images.retain(|id| placed.contains_key(id));
        }

        fn command(&mut self, control: &str) {
            let id = key(control, "i").map(str::to_owned);
            match (key(control, "a"), id) {
                (Some("t"), Some(id)) => {
                    self.images.insert(id);
                }
                (Some("p"), Some(id)) if self.images.contains(&id) => {
                    self.placed.insert(id, key(control, "U") == Some("1"));
                }
                (Some("d"), id) => match (key(control, "d"), id) {
                    (Some("A"), _) => self.erase(),
                    (Some("I"), Some(id)) => {
                        self.images.remove(&id);
                        self.placed.remove(&id);
                    }
                    (Some("i"), Some(id)) => {
                        self.placed.remove(&id);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    /// A terminal resize or a font size change makes the presenter start
    /// over (`invalidate`): the terminal's text is erased (ED 2) and every
    /// picture goes again. By shared memory the pictures and their
    /// placements went in the same update as the text, before its ED 2,
    /// and Kitty removes the placements an ED 2 covers and the images left
    /// without one: the status bar lost its chevrons and keycaps and the
    /// windows their frames until each picture changed.
    #[test]
    fn pictures_sent_again_after_a_resize_stay_on_the_terminal() {
        let _fences = FENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let options = Options { placeholders: true, sync: true, edits: true, background: true, tiles: true, shm: true };
        let mut presenter = KittyPresenter::new(options, None);
        presenter.next_fence = FENCE_BASE + 0x40_0000;
        let mut images = ImageStore::default();
        images.insert_rgba(ImageKey::tile(SOURCE, WINDOW, 1), 500, 300, vec![90_u8; 500 * 300 * 4].into()).unwrap();
        // The status bar's chrome: a painted picture under the bottom row.
        let bar = ImageKey(0x51);
        images.insert_rgba(bar, 800, 20, vec![200_u8; 800 * 20 * 4].into()).unwrap();
        let screen_frame = || {
            let mut frame = frame(1);
            let cells = Rect { left: 0, top: 19, width: 80, height: 1 };
            frame.images.push(Placement { key: bar, cells, z: 1, source: ImageSource::Paint { layer: 3, tile: 0 }, rounded: None });
            frame
        };
        let mut kitty = Shows::default();
        let answer = |out: &[u8]| {
            let sent = commands(out);
            for (control, payload) in sent.iter().filter(|(control, _)| key(control, "t") == Some("s")) {
                let (w, h): (usize, usize) = (key(control, "s").unwrap().parse().unwrap(), key(control, "v").unwrap().parse().unwrap());
                taken(payload, w * h * 4);
            }
            if let Some((control, _)) = sent.iter().find(|(control, _)| key(control, "a") == Some("q")) {
                fence_reply(format!("Gi={};OK", key(control, "i").unwrap()).as_bytes());
            }
        };
        let mut out = Vec::new();
        presenter.present(&screen_frame(), &mut images, &mut out);
        answer(&out);
        kitty.read(&out);
        let bar_id = presenter.uploaded[&Slot::Paint(bar)].id.to_string();
        assert_eq!(kitty.placed.get(&bar_id), Some(&false), "the bar shows");

        presenter.invalidate();
        out.clear();
        presenter.present(&screen_frame(), &mut images, &mut out);
        answer(&out);
        kitty.read(&out);
        let bar_id = presenter.uploaded[&Slot::Paint(bar)].id.to_string();
        assert!(kitty.images.contains(&bar_id), "the bar's picture stays on the terminal: {:?}", String::from_utf8_lossy(&out));
        assert_eq!(kitty.placed.get(&bar_id), Some(&false), "the bar is placed after the erase");
        assert!(kitty.placed.values().any(|is_virtual| *is_virtual), "the window's tiles stay placed");
    }
}
