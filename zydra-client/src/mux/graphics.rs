// SPDX-License-Identifier: AGPL-3.0-only
//! Kitty graphics in a local pane: what a program sends with the Kitty
//! graphics protocol (`ESC _ G ... ESC \`, kitty's "Terminal graphics
//! protocol" spec), kept per window so image programs (`kitten icat`,
//! timg, yazi's previews, terminal-browser typed in a shell) draw in the
//! local desktop as they do in Kitty. The pane's emulator (alacritty) has
//! no image protocol; `osc::Scanner` hands each command here, with the
//! cursor where it is when the command ends.
//!
//! Images come in directly (`t=d`, chunked with `m=1`), from a file
//! (`t=f`, `t=t`) or from POSIX shared memory (`t=s`, the program and the
//! desktop are on one computer), as RGB, RGBA or PNG, zlib-compressed or
//! not. Placements stick to the text line they were placed on and scroll
//! with it; virtual placements (`U=1`) show where the program wrote
//! Unicode placeholders (U+10EEEE). Animation frames are not kept.
//!
//! [`Graphics::layers`] says what shows on the screen now: each picture's
//! pixels and where they go. `overlay` draws them as pixel windows over
//! the pane.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// Image bytes a pane keeps, RGBA; the oldest images go past it.
const MAX_BYTES: usize = 320 << 20;
/// The largest image taken, in pixels (8K).
const MAX_PIXELS: u64 = 7680 * 4320;
/// Placements a pane keeps; the oldest go past it.
const MAX_PLACEMENTS: usize = 4096;

/// One image's pixels, RGBA rows.
#[derive(Clone)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    /// Every pixel is opaque: rows copy as they are.
    pub opaque: bool,
}

impl Picture {
    pub fn new(width: u32, height: u32, rgba: Arc<[u8]>) -> Self {
        let opaque = rgba.chunks_exact(4).all(|pixel| pixel[3] == u8::MAX);
        Self { width, height, rgba, opaque }
    }
}

struct Image {
    picture: Picture,
    /// The number (`I=`) the program gave it, if any.
    number: Option<u32>,
    /// When it was last transmitted or placed, for eviction.
    used: u64,
}

/// A command's keys (`a=T,f=100,...`), as kitty reads them: one letter
/// each, a number or one character.
#[derive(Clone, Default)]
struct Control {
    keys: Vec<(u8, String)>,
}

impl Control {
    fn parse(text: &[u8]) -> Self {
        let keys = text
            .split(|byte| *byte == b',')
            .filter_map(|pair| {
                let (key, value) = pair.split_first()?;
                let value = value.strip_prefix(b"=")?;
                Some((*key, String::from_utf8_lossy(value).into_owned()))
            })
            .collect();
        Self { keys }
    }

    fn get(&self, key: u8) -> Option<&str> {
        self.keys.iter().rev().find(|(name, _)| *name == key).map(|(_, value)| value.as_str())
    }

    fn char(&self, key: u8, default: u8) -> u8 {
        self.get(key).and_then(|value| value.bytes().next()).unwrap_or(default)
    }

    fn number(&self, key: u8) -> u32 {
        self.get(key).and_then(|value| value.parse().ok()).unwrap_or(0)
    }

    fn signed(&self, key: u8) -> i32 {
        self.get(key).and_then(|value| value.parse().ok()).unwrap_or(0)
    }
}

/// A transmission split over several commands (`m=1`).
struct Loading {
    control: Control,
    /// The base64 payload so far.
    payload: Vec<u8>,
}

/// Where a placement sticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    /// The main screen: `line` is the text line's stable index (the
    /// emulator's `top` plus the row), so it scrolls into the history.
    Main,
    /// The alternate screen: `line` is the screen row.
    Alternate,
}

#[derive(Clone, Debug)]
struct Placement {
    image: u32,
    id: u32,
    screen: Screen,
    line: i64,
    col: i64,
    /// The cells it covers.
    cols: u32,
    rows: u32,
    /// `c` and `r` as the program gave them (0: from the picture's size).
    fixed: (u32, u32),
    /// The part of the image shown, pixels.
    source: (u32, u32, u32, u32),
    /// Pixels into its first cell (`X`, `Y`).
    offset: (u32, u32),
    z: i32,
    order: u64,
    /// `U=1`: shown only where the program writes placeholders.
    virtual_: bool,
}

/// Where the cursor and the screen are when a command ends.
#[derive(Clone, Copy, Debug)]
pub struct At {
    pub col: u16,
    pub row: u16,
    /// The stable index of screen row 0.
    pub top: u64,
    pub alternate: bool,
    pub cols: u16,
    pub rows: u16,
    /// A cell's size in pixels.
    pub cell: (u16, u16),
}

/// What a command asks of the pane besides the pictures.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The answer for the program (OK or an error), already framed.
    pub reply: Vec<u8>,
    /// Bytes for the emulator: the cursor's move past a placed picture.
    pub cursor: Vec<u8>,
}

/// One placeholder cell the emulator holds (`U+10EEEE`), as
/// [`Graphics::layers`] wants it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placeholder {
    pub row: u16,
    pub col: u16,
    pub image: u32,
    pub placement: u32,
    /// The cell's row and column in the picture's box; None when the
    /// program left them to follow the cell on its left.
    pub image_row: Option<u32>,
    pub image_col: Option<u32>,
}

/// A picture as it shows on the pane: `source` (image pixels) drawn into
/// `dest` (pane pixels, may reach past the pane), cut to `clip`.
#[derive(Clone)]
pub struct Layer {
    pub picture: Picture,
    pub source: (u32, u32, u32, u32),
    pub dest: (i64, i64, u32, u32),
    pub clip: (i64, i64, i64, i64),
    pub z: i32,
    pub order: u64,
}

impl Layer {
    /// The pane pixels it covers: dest cut to clip, as (left, top, right, bottom).
    pub fn covered(&self) -> Option<(i64, i64, i64, i64)> {
        let (x, y, w, h) = self.dest;
        let (left, top) = (x.max(self.clip.0), y.max(self.clip.1));
        let (right, bottom) = ((x + i64::from(w)).min(self.clip.2), (y + i64::from(h)).min(self.clip.3));
        (left < right && top < bottom).then_some((left, top, right, bottom))
    }
}

#[derive(Default)]
pub struct Graphics {
    images: HashMap<u32, Image>,
    placements: Vec<Placement>,
    loading: Option<Loading>,
    bytes: usize,
    clock: u64,
    /// Ids for images the program named only by number.
    next_id: u32,
    /// Something shown may have changed since the last [`Graphics::take_changed`].
    changed: bool,
}

impl Graphics {
    /// Whether any placement exists (else nothing needs drawing).
    pub fn is_empty(&self) -> bool {
        self.placements.is_empty()
    }

    /// Any virtual placement: the screen's placeholders need reading.
    pub fn has_virtual(&self) -> bool {
        self.placements.iter().any(|placement| placement.virtual_)
    }

    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// The main screen's history was cleared (`clear`, `CSI 3 J`), or the
    /// line count was lost: its pictures go, as Kitty clears them.
    pub fn lines_lost(&mut self) {
        let before = self.placements.len();
        self.placements.retain(|placement| placement.screen == Screen::Alternate);
        self.changed |= before != self.placements.len();
    }

    /// The screen was erased (`CSI 2 J`, `CSI 3 J`): its pictures go, as
    /// Kitty clears them (the alternate screen's, or the main screen's
    /// with the lines `clear` scrolled away).
    pub fn erased(&mut self, alternate: bool) {
        if alternate {
            self.alternate_left();
        } else {
            self.lines_lost();
        }
    }

    /// The program left the alternate screen: its pictures go, as Kitty
    /// clears that screen's.
    pub fn alternate_left(&mut self) {
        let before = self.placements.len();
        self.placements.retain(|placement| placement.screen == Screen::Main);
        self.changed |= before != self.placements.len();
    }

    /// Runs one command (its body after `G`).
    pub fn apply(&mut self, body: &[u8], at: At) -> Applied {
        let (control, payload) = match body.iter().position(|byte| *byte == b';') {
            Some(split) => (&body[..split], &body[split + 1..]),
            None => (body, &[][..]),
        };
        let control = Control::parse(control);
        // A chunk after the first carries `m` (and maybe `q`) only: it adds
        // to the transmission in progress.
        if let Some(mut loading) = self.loading.take() {
            loading.payload.extend_from_slice(payload);
            if control.number(b'm') == 1 {
                self.loading = Some(loading);
                return Applied::default();
            }
            return self.finish(loading.control, &loading.payload, at);
        }
        let action = control.char(b'a', b't');
        if matches!(action, b't' | b'T' | b'q') && control.number(b'm') == 1 {
            self.loading = Some(Loading { control, payload: payload.to_vec() });
            return Applied::default();
        }
        self.finish(control, payload, at)
    }

    fn finish(&mut self, control: Control, payload: &[u8], at: At) -> Applied {
        self.clock += 1;
        let action = control.char(b'a', b't');
        match action {
            b't' | b'T' | b'q' => {
                let id = control.number(b'i');
                let number = control.number(b'I');
                let picture = load(&control, payload);
                if action == b'q' {
                    return reply(&control, id, None, picture.err());
                }
                let picture = match picture {
                    Ok(picture) => picture,
                    Err(error) => return reply(&control, id, (number > 0).then_some(number), Some(error)),
                };
                let id = if id > 0 { id } else { self.new_id() };
                self.store(id, (number > 0).then_some(number), picture);
                let mut applied = if control.get(b'i').is_some() || number > 0 { reply(&control, id, (number > 0).then_some(number), None) } else { Applied::default() };
                if action == b'T' {
                    let placed = self.place(id, &control, at);
                    applied.cursor = placed;
                }
                applied
            }
            b'p' => {
                let Some(id) = self.image_named(&control) else { return reply(&control, control.number(b'i'), None, Some("ENOENT:no such image".into())) };
                let cursor = self.place(id, &control, at);
                let mut applied = reply(&control, id, None, None);
                applied.cursor = cursor;
                applied
            }
            b'd' => {
                self.delete(&control, at);
                Applied::default()
            }
            // Animation frames and composition: not kept.
            _ => Applied::default(),
        }
    }

    fn new_id(&mut self) -> u32 {
        loop {
            self.next_id = self.next_id.wrapping_add(1).max(1 << 31);
            if !self.images.contains_key(&self.next_id) {
                return self.next_id;
            }
        }
    }

    /// The image `i=` or `I=` names (the newest with that number).
    fn image_named(&self, control: &Control) -> Option<u32> {
        let id = control.number(b'i');
        if id > 0 {
            return self.images.contains_key(&id).then_some(id);
        }
        let number = control.number(b'I');
        (number > 0).then(|| self.images.iter().filter(|(_, image)| image.number == Some(number)).max_by_key(|(_, image)| image.used).map(|(id, _)| *id)).flatten()
    }

    fn store(&mut self, id: u32, number: Option<u32>, picture: Picture) {
        // A new picture under an id drops the old one's placements, as
        // Kitty replaces the image.
        if let Some(old) = self.images.remove(&id) {
            self.bytes -= old.picture.rgba.len();
            self.placements.retain(|placement| placement.image != id);
            self.changed = true;
        }
        self.bytes += picture.rgba.len();
        self.images.insert(id, Image { picture, number, used: self.clock });
        while self.bytes > MAX_BYTES && self.images.len() > 1 {
            let placed = |id: u32| self.placements.iter().any(|placement| placement.image == id);
            let oldest = self.images.iter().filter(|(other, _)| **other != id).min_by_key(|(other, image)| (placed(**other), image.used)).map(|(other, _)| *other);
            let Some(oldest) = oldest else { break };
            self.drop_image(oldest);
        }
    }

    fn drop_image(&mut self, id: u32) {
        if let Some(image) = self.images.remove(&id) {
            self.bytes -= image.picture.rgba.len();
        }
        let before = self.placements.len();
        self.placements.retain(|placement| placement.image != id);
        self.changed |= before != self.placements.len();
    }

    /// Places image `id` at the cursor; the cursor's move after it, for
    /// the emulator.
    fn place(&mut self, id: u32, control: &Control, at: At) -> Vec<u8> {
        let Some(image) = self.images.get_mut(&id) else { return Vec::new() };
        image.used = self.clock;
        let picture = &image.picture;
        let (cw, ch) = (u32::from(at.cell.0.max(1)), u32::from(at.cell.1.max(1)));
        let (x, y) = (control.number(b'x').min(picture.width), control.number(b'y').min(picture.height));
        let w = match control.number(b'w') {
            0 => picture.width - x,
            w => w.min(picture.width - x),
        };
        let h = match control.number(b'h') {
            0 => picture.height - y,
            h => h.min(picture.height - y),
        };
        let offset = (control.number(b'X').min(cw - 1), control.number(b'Y').min(ch - 1));
        let virtual_ = control.number(b'U') == 1;
        let fixed = (control.number(b'c'), control.number(b'r'));
        let (cols, rows) = match fixed {
            (0, 0) => ((w + offset.0).div_ceil(cw), (h + offset.1).div_ceil(ch)),
            // One given: the other keeps the picture's shape.
            (c, 0) => (c, ((u64::from(c) * u64::from(cw) * u64::from(h)) / u64::from(w.max(1))).div_ceil(u64::from(ch)) as u32),
            (0, r) => (((u64::from(r) * u64::from(ch) * u64::from(w)) / u64::from(h.max(1))).div_ceil(u64::from(cw)) as u32, r),
            both => both,
        };
        let placement_id = control.number(b'p');
        let screen = if at.alternate { Screen::Alternate } else { Screen::Main };
        let line = if at.alternate { i64::from(at.row) } else { at.top as i64 + i64::from(at.row) };
        let placement = Placement {
            image: id,
            id: placement_id,
            screen,
            line,
            col: i64::from(at.col),
            cols: cols.max(1),
            rows: rows.max(1),
            fixed,
            source: (x, y, w, h),
            offset,
            z: control.signed(b'z'),
            order: self.clock,
            virtual_,
        };
        // A placement id names one placement of the image: it moves.
        if placement_id > 0 {
            self.placements.retain(|other| !(other.image == id && other.id == placement_id));
        }
        self.placements.push(placement);
        if self.placements.len() > MAX_PLACEMENTS {
            self.placements.remove(0);
        }
        self.changed = true;
        if virtual_ || control.number(b'C') == 1 {
            return Vec::new();
        }
        // As Kitty moves it: down to the picture's last row (scrolling at
        // the bottom), then past its last column.
        let mut moves = Vec::new();
        for _ in 1..rows.max(1) {
            moves.extend_from_slice(b"\x1bD");
        }
        let right = u32::from(at.col) + cols.max(1);
        if right >= u32::from(at.cols) {
            moves.extend_from_slice(b"\x1bE");
        } else if cols > 0 {
            moves.extend_from_slice(format!("\x1b[{cols}C").as_bytes());
        }
        moves
    }

    fn delete(&mut self, control: &Control, at: At) {
        let what = control.char(b'd', b'a');
        let free = what.is_ascii_uppercase();
        let screen = if at.alternate { Screen::Alternate } else { Screen::Main };
        let row_of = |placement: &Placement| if placement.screen == Screen::Main { placement.line - at.top as i64 } else { placement.line };
        let covers = |placement: &Placement, col: i64, row: i64| {
            let top = row_of(placement);
            (placement.col..placement.col + i64::from(placement.cols)).contains(&col) && (top..top + i64::from(placement.rows)).contains(&row)
        };
        let before: Vec<u32> = self.placements.iter().map(|placement| placement.image).collect();
        let id = control.number(b'i');
        let placement_id = control.number(b'p');
        let (x, y) = (i64::from(control.number(b'x')) - 1, i64::from(control.number(b'y')) - 1);
        match what.to_ascii_lowercase() {
            b'a' => self.placements.retain(|placement| placement.screen != screen || placement.virtual_),
            b'i' => self.placements.retain(|placement| placement.image != id || (placement_id > 0 && placement.id != placement_id)),
            b'n' => {
                if let Some(id) = self.image_named(&Control { keys: vec![(b'I', control.number(b'I').to_string())] }) {
                    self.placements.retain(|placement| placement.image != id || (placement_id > 0 && placement.id != placement_id));
                }
            }
            b'c' => self.placements.retain(|placement| placement.screen != screen || !covers(placement, i64::from(at.col), i64::from(at.row))),
            b'p' => self.placements.retain(|placement| placement.screen != screen || !covers(placement, x, y)),
            b'q' => {
                let z = control.signed(b'z');
                self.placements.retain(|placement| placement.screen != screen || !covers(placement, x, y) || placement.z != z);
            }
            b'x' => self.placements.retain(|placement| placement.screen != screen || !(placement.col..placement.col + i64::from(placement.cols)).contains(&x)),
            b'y' => self.placements.retain(|placement| placement.screen != screen || !(row_of(placement)..row_of(placement) + i64::from(placement.rows)).contains(&y)),
            b'z' => {
                let z = control.signed(b'z');
                self.placements.retain(|placement| placement.screen != screen || placement.z != z);
            }
            b'r' => {
                let (low, high) = (control.number(b'x'), control.number(b'y'));
                self.placements.retain(|placement| !(low..=high).contains(&placement.image));
            }
            _ => {}
        }
        self.changed |= before.len() != self.placements.len();
        if free {
            // Images the deleted placements showed, and an `i`/`n` image
            // itself, go when nothing shows them any more.
            let mut gone: Vec<u32> = before.into_iter().filter(|image| !self.placements.iter().any(|placement| placement.image == *image)).collect();
            if matches!(what, b'I' | b'N') {
                gone.extend(if what == b'I' { Some(id) } else { self.image_named(&Control { keys: vec![(b'I', control.number(b'I').to_string())] }) });
            }
            for image in gone {
                if !self.placements.iter().any(|placement| placement.image == image) {
                    self.drop_image(image);
                }
            }
        }
    }

    /// What shows on the screen, bottom first: each placement on it (cut
    /// to the pane), and the virtual ones where `placeholders` are.
    pub fn layers(&self, at: At, placeholders: &[Placeholder]) -> Vec<Layer> {
        let (cw, ch) = (i64::from(at.cell.0.max(1)), i64::from(at.cell.1.max(1)));
        let pane = (0, 0, i64::from(at.cols) * cw, i64::from(at.rows) * ch);
        let screen = if at.alternate { Screen::Alternate } else { Screen::Main };
        let mut layers = Vec::new();
        for placement in self.placements.iter().filter(|placement| placement.screen == screen && !placement.virtual_) {
            let Some(image) = self.images.get(&placement.image) else { continue };
            let row = if screen == Screen::Main { placement.line - at.top as i64 } else { placement.line };
            if row + i64::from(placement.rows) <= 0 || row >= i64::from(at.rows) {
                continue;
            }
            let (w, h) = match placement.fixed {
                (0, 0) => (placement.source.2, placement.source.3),
                _ => ((placement.cols as i64 * cw - i64::from(placement.offset.0)).max(1) as u32, (placement.rows as i64 * ch - i64::from(placement.offset.1)).max(1) as u32),
            };
            let dest = (placement.col * cw + i64::from(placement.offset.0), row * ch + i64::from(placement.offset.1), w, h);
            layers.push(Layer { picture: image.picture.clone(), source: placement.source, dest, clip: pane, z: placement.z, order: placement.order });
        }
        // Placeholder cells: each run of cells of one picture's row shows
        // that part of its box. A cell without row or column diacritics
        // follows the cell on its left.
        let mut previous: Option<Placeholder> = None;
        let mut resolved = Vec::with_capacity(placeholders.len());
        for cell in placeholders {
            let mut cell = *cell;
            let follows = previous.filter(|left| left.row == cell.row && left.col + 1 == cell.col && left.image == cell.image && left.placement == cell.placement);
            if cell.image_row.is_none() {
                cell.image_row = Some(follows.and_then(|left| left.image_row).unwrap_or(0));
            }
            if cell.image_col.is_none() {
                cell.image_col = Some(follows.and_then(|left| left.image_col).map_or(0, |col| col + 1));
            }
            resolved.push(cell);
            previous = Some(cell);
        }
        let mut start = 0;
        while start < resolved.len() {
            let first = resolved[start];
            let mut end = start + 1;
            while end < resolved.len() {
                let (left, next) = (resolved[end - 1], resolved[end]);
                if next.row != left.row || next.col != left.col + 1 || next.image != first.image || next.placement != first.placement || next.image_row != first.image_row || next.image_col != left.image_col.map(|col| col + 1) {
                    break;
                }
                end += 1;
            }
            let run = end - start;
            start = end;
            let Some(placement) = self
                .placements
                .iter()
                .filter(|placement| placement.virtual_ && placement.image == first.image && (first.placement == 0 || placement.id == first.placement))
                .max_by_key(|placement| placement.order)
            else {
                continue;
            };
            let Some(image) = self.images.get(&first.image) else { continue };
            let (image_row, image_col) = (i64::from(first.image_row.unwrap_or(0)), i64::from(first.image_col.unwrap_or(0)));
            // The box: the placement's cells, the picture fit inside it,
            // centred, its shape kept.
            let (box_w, box_h) = (i64::from(placement.cols) * cw, i64::from(placement.rows) * ch);
            let (sw, sh) = (i64::from(placement.source.2.max(1)), i64::from(placement.source.3.max(1)));
            let (fit_w, fit_h) = if box_w * sh <= box_h * sw { (box_w, (box_w * sh / sw).max(1)) } else { ((box_h * sw / sh).max(1), box_h) };
            let origin = (i64::from(first.col) * cw - image_col * cw, i64::from(first.row) * ch - image_row * ch);
            let dest = (origin.0 + (box_w - fit_w) / 2, origin.1 + (box_h - fit_h) / 2, fit_w as u32, fit_h as u32);
            let clip = (i64::from(first.col) * cw, i64::from(first.row) * ch, (i64::from(first.col) + run as i64) * cw, (i64::from(first.row) + 1) * ch);
            layers.push(Layer { picture: image.picture.clone(), source: placement.source, dest, clip, z: placement.z, order: placement.order });
        }
        layers.sort_by_key(|layer| (layer.z, layer.order));
        layers
    }
}

/// The answer to a command: `OK` or the error, unless `q` quiets it.
fn reply(control: &Control, id: u32, number: Option<u32>, error: Option<String>) -> Applied {
    let quiet = control.number(b'q');
    let ok = error.is_none();
    if id == 0 && number.is_none() || (ok && quiet >= 1) || (!ok && quiet >= 2) {
        return Applied::default();
    }
    let mut keys = format!("i={id}");
    if let Some(number) = number {
        keys.push_str(&format!(",I={number}"));
    }
    if let Some(placement) = control.get(b'p').filter(|placement| *placement != "0") {
        keys.push_str(&format!(",p={placement}"));
    }
    let message = error.unwrap_or_else(|| "OK".into());
    Applied { reply: format!("\x1b_G{keys};{message}\x1b\\").into_bytes(), cursor: Vec::new() }
}

/// The picture a transmission carries.
fn load(control: &Control, payload: &[u8]) -> Result<Picture, String> {
    let medium = control.char(b't', b'd');
    let data = decode_base64(payload).ok_or("EINVAL:bad base64")?;
    let (size, offset) = (control.number(b'S') as usize, control.number(b'O') as usize);
    let mut bytes = match medium {
        b'd' => data,
        b'f' | b't' => {
            let path = String::from_utf8(data).map_err(|_| "EINVAL:bad file name")?;
            let read = read_file(Path::new(&path), offset, size);
            // A temporary file goes once read, if it is one (kitty's rule:
            // in a temporary directory, its name says so).
            if medium == b't' && path.contains("tty-graphics-protocol") && (path.starts_with("/tmp/") || path.starts_with("/dev/shm/") || std::env::temp_dir().to_str().is_some_and(|dir| path.starts_with(dir))) {
                let _ = std::fs::remove_file(&path);
            }
            read?
        }
        b's' => {
            let name = String::from_utf8(data).map_err(|_| "EINVAL:bad shared memory name")?;
            read_shared(&name, offset, size)?
        }
        _ => return Err("EINVAL:unknown transmission medium".into()),
    };
    if control.char(b'o', 0) == b'z' {
        bytes = inflate(&bytes)?;
    }
    let format = match control.number(b'f') {
        0 => 32,
        format => format,
    };
    let (width, height) = (control.number(b's'), control.number(b'v'));
    match format {
        100 => decode_png(&bytes),
        24 | 32 => {
            let channels = (format / 8) as usize;
            if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
                return Err("EINVAL:bad size".into());
            }
            let pixels = width as usize * height as usize;
            if bytes.len() < pixels * channels {
                return Err("ENODATA:too little data".into());
            }
            let rgba: Arc<[u8]> = if channels == 4 {
                bytes.truncate(pixels * 4);
                bytes.into()
            } else {
                let mut rgba = Vec::with_capacity(pixels * 4);
                for pixel in bytes[..pixels * 3].chunks_exact(3) {
                    rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], u8::MAX]);
                }
                rgba.into()
            };
            Ok(Picture::new(width, height, rgba))
        }
        _ => Err("EINVAL:unknown format".into()),
    }
}

fn read_file(path: &Path, offset: usize, size: usize) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).map_err(|_| "EBADF:cannot read the file")?;
    let metadata = file.metadata().map_err(|_| "EBADF:cannot read the file")?;
    if !metadata.is_file() {
        return Err("EBADF:not a file".into());
    }
    file.seek(SeekFrom::Start(offset as u64)).map_err(|_| "EBADF:bad offset")?;
    // `S` is the program's word: never past the largest picture.
    let most = MAX_PIXELS * 4 + 1;
    let limit = if size > 0 { (size as u64).min(most) } else { most };
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes).map_err(|_| "EBADF:cannot read the file")?;
    Ok(bytes)
}

/// A POSIX shared memory object's bytes; the object goes once read, as
/// kitty unlinks it.
fn read_shared(name: &str, offset: usize, size: usize) -> Result<Vec<u8>, String> {
    use std::ffi::CString;
    let name = if name.starts_with('/') { name.to_owned() } else { format!("/{name}") };
    let c_name = CString::new(name).map_err(|_| "EINVAL:bad shared memory name")?;
    // SAFETY: c_name is a valid C string; the fd is checked and closed.
    let fd = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0) };
    if fd < 0 {
        return Err("ENOENT:no such shared memory".into());
    }
    let result = (|| {
        // SAFETY: fd is open; stat is plain data.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut stat) } != 0 {
            return Err("EBADF:cannot read shared memory".to_owned());
        }
        let total = stat.st_size.max(0) as usize;
        // `S` past the object's end reads to its end, as Kitty does
        // (`kitten icat` names a size larger than its probe's pixel).
        let rest = total.saturating_sub(offset);
        let length = if size > 0 { size.min(rest) } else { rest };
        if length == 0 || length as u64 > MAX_PIXELS * 4 {
            return Err("ENODATA:shared memory too small".to_owned());
        }
        // SAFETY: a read-only private mapping of `total` bytes of fd,
        // checked, copied out and unmapped here.
        let map = unsafe { libc::mmap(std::ptr::null_mut(), total, libc::PROT_READ, libc::MAP_SHARED, fd, 0) };
        if map == libc::MAP_FAILED {
            return Err("EBADF:cannot map shared memory".to_owned());
        }
        let bytes = unsafe { std::slice::from_raw_parts((map as *const u8).add(offset), length) }.to_vec();
        unsafe { libc::munmap(map, total) };
        Ok(bytes)
    })();
    // SAFETY: fd is ours; c_name names the object the program made for us.
    unsafe {
        libc::close(fd);
        libc::shm_unlink(c_name.as_ptr());
    }
    result
}

/// zlib (RFC 1950) data inflated.
fn inflate(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let raw = bytes.get(2..).filter(|_| bytes[0] & 0x0f == 8).ok_or("EINVAL:not zlib data")?;
    let mut input = raw;
    let mut out = Vec::new();
    let mut decompressor = zydra_proto::deflate::Decompressor::new();
    loop {
        match decompressor.decompress(&mut input, &mut out, 1 << 20) {
            Ok(true) if out.len() as u64 <= MAX_PIXELS * 4 => continue,
            Ok(true) => return Err("EINVAL:too much data".into()),
            Ok(false) | Err(zydra_proto::deflate::DeflateError::Ended) => return Ok(out),
            Err(_) => return Err("EINVAL:bad zlib data".into()),
        }
    }
}

fn decode_png(bytes: &[u8]) -> Result<Picture, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(|_| "EINVAL:bad PNG")?;
    let info = reader.info();
    if u64::from(info.width) * u64::from(info.height) > MAX_PIXELS {
        return Err("EINVAL:image too large".into());
    }
    let mut buffer = vec![0; reader.output_buffer_size().ok_or("EINVAL:bad PNG")?];
    let frame = reader.next_frame(&mut buffer).map_err(|_| "EINVAL:bad PNG")?;
    let (width, height) = (frame.width, frame.height);
    let pixels = width as usize * height as usize;
    let rgba: Vec<u8> = match frame.color_type {
        png::ColorType::Rgba => buffer[..pixels * 4].to_vec(),
        png::ColorType::GrayscaleAlpha => buffer[..pixels * 2].chunks_exact(2).flat_map(|pixel| [pixel[0], pixel[0], pixel[0], pixel[1]]).collect(),
        png::ColorType::Rgb => buffer[..pixels * 3].chunks_exact(3).flat_map(|pixel| [pixel[0], pixel[1], pixel[2], u8::MAX]).collect(),
        png::ColorType::Grayscale => buffer[..pixels].iter().flat_map(|gray| [*gray, *gray, *gray, u8::MAX]).collect(),
        png::ColorType::Indexed => return Err("EINVAL:bad PNG".into()),
    };
    Ok(Picture::new(width, height, rgba.into()))
}

fn decode_base64(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &byte in text {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            // Padding may end each chunk of a split payload.
            b'=' => {
                (buffer, bits) = (0, 0);
                continue;
            }
            b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: At = At { col: 2, row: 3, top: 100, alternate: false, cols: 80, rows: 24, cell: (10, 20) };

    fn base64(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let value = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
            for index in 0..4 {
                out.push(if index <= chunk.len() { TABLE[(value >> (18 - 6 * index) & 63) as usize] as char } else { '=' });
            }
        }
        out
    }

    fn rgba(width: u32, height: u32) -> Vec<u8> {
        (0..width * height).flat_map(|index| [index as u8, 0, 0, 255]).collect()
    }

    /// A transmit-and-place in two chunks answers OK, moves the cursor
    /// past the picture and shows it on its cells; it scrolls with its line.
    #[test]
    fn a_chunked_picture_is_placed_at_the_cursor_and_scrolls_with_its_line() {
        let mut graphics = Graphics::default();
        let data = base64(&rgba(25, 30));
        let (first, rest) = data.split_at(40);
        assert_eq!(graphics.apply(format!("a=T,f=32,s=25,v=30,i=7,m=1;{first}").as_bytes(), AT), Applied::default());
        let applied = graphics.apply(format!("m=0;{rest}").as_bytes(), AT);
        assert_eq!(applied.reply, b"\x1b_Gi=7;OK\x1b\\");
        // Two rows: one line down; three columns right.
        assert_eq!(applied.cursor, b"\x1bD\x1b[3C");
        let layers = graphics.layers(AT, &[]);
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].dest, (20, 60, 25, 30));
        assert!(graphics.take_changed());
        let scrolled = At { top: 102, ..AT };
        assert_eq!(graphics.layers(scrolled, &[])[0].dest, (20, 20, 25, 30));
        let gone = At { top: 106, ..AT };
        assert!(graphics.layers(gone, &[]).is_empty(), "scrolled off the screen");
    }

    #[test]
    fn queries_deletes_and_quiet() {
        let mut graphics = Graphics::default();
        let ok = graphics.apply(format!("i=31,a=q,t=d,f=24,s=1,v=1;{}", base64(&[1, 2, 3])).as_bytes(), AT);
        assert_eq!(ok.reply, b"\x1b_Gi=31;OK\x1b\\");
        assert!(graphics.is_empty(), "a query keeps nothing");
        let bad = graphics.apply(b"i=32,a=q,t=s,f=32,s=1,v=1;L25vLXN1Y2g=", AT);
        assert!(String::from_utf8_lossy(&bad.reply).contains("ENOENT"), "{:?}", String::from_utf8_lossy(&bad.reply));
        let quiet = graphics.apply(format!("a=T,i=2,q=2,C=1,f=32,s=2,v=2;{}", base64(&rgba(2, 2))).as_bytes(), AT);
        assert_eq!(quiet, Applied::default(), "q=2 and C=1: no answer, no move");
        assert_eq!(graphics.layers(AT, &[]).len(), 1);
        graphics.apply(b"a=d,d=I,i=2,q=2", AT);
        assert!(graphics.is_empty() && graphics.images.is_empty());
    }

    /// `S` names how much of a file to read, never more than the largest
    /// picture: a program of a pane could have the desktop read any large
    /// file whole.
    #[test]
    fn a_file_is_read_no_further_than_the_largest_picture() {
        let most = (MAX_PIXELS * 4 + 1) as usize;
        let path = std::env::temp_dir().join(format!("zydra-graphics-large-{}", std::process::id()));
        std::fs::File::create(&path).unwrap().set_len(most as u64 + (64 << 20)).unwrap();
        let read = |size: usize| read_file(&path, 0, size).unwrap().len();
        assert_eq!((read(5), read(0), read(u32::MAX as usize)), (5, most, most));
        let _ = std::fs::remove_file(path);
    }

    /// A virtual placement shows where the placeholders are: each run of
    /// cells its part of the picture's box.
    #[test]
    fn placeholders_show_their_part_of_the_box() {
        let mut graphics = Graphics::default();
        graphics.apply(format!("a=T,U=1,i=5,c=2,r=1,q=2,f=32,s=20,v=20;{}", base64(&rgba(20, 20))).as_bytes(), AT);
        assert!(graphics.layers(AT, &[]).is_empty(), "nothing without placeholders");
        let cells = [
            Placeholder { row: 0, col: 4, image: 5, placement: 0, image_row: Some(0), image_col: Some(0) },
            Placeholder { row: 0, col: 5, image: 5, placement: 0, image_row: None, image_col: None },
        ];
        let layers = graphics.layers(AT, &cells);
        assert_eq!(layers.len(), 1, "one run");
        // A 20x20 picture fit in a 20x20 box at column 4.
        assert_eq!(layers[0].dest, (40, 0, 20, 20));
        assert_eq!(layers[0].covered(), Some((40, 0, 60, 20)));
    }
}
