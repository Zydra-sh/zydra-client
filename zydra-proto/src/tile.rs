// SPDX-License-Identifier: AGPL-3.0-only
//! Family 3: pixel windows as lossless damage rects. Video is reserved as a
//! capability; protocol version 1 has no video messages.
//!
//! A window's surface changes in commits. A commit is one or more `Damage`
//! frames for the window with the same `commit` number, in order; the one
//! with `last` ends it. A client applies a commit's rects together when
//! `last` arrives, so a commit split over several frames never tears.
//!
//! - The server sends `Size` before the first commit of every pixel window
//!   (on attach and on resync too) and before any size change. A client
//!   drops damage for a window with no `Size` yet.
//! - Commit numbers rise by one per commit for each window. A keyframe is a
//!   commit whose rects together cover the whole surface; every one of its
//!   frames says so in `keyframe`, so it can span several frames.
//! - The first commit after a `Size` is a keyframe.
//! - Under credit pressure the server drops whole older commits, never part
//!   of one. After a drop, the next commit it sends for that window is a
//!   keyframe.
//! - A client that sees a gap in a window's commit numbers before a commit
//!   that is not a keyframe drops that commit and sends `Resync(Tile)` for
//!   the window, unless a keyframe arrives first.

use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::common::PixelRect;

pub const FAMILY: u8 = 3;
pub const VERSION: u8 = 1;

/// The largest rect, in pixels, the server sends as raw RGBA, and only to
/// clients that advertised `Capability::TILE_RGBA`.
pub const MAX_RGBA_PIXELS: u32 = 64 * 64;

/// A block of the block cache (`Capability::TILE_CACHE`): the surface cut
/// into squares of this many pixels from its top-left corner, smaller at
/// the right and bottom edges.
pub const BLOCK: u32 = 64;
/// Slots of one window's block cache: 1024 blocks, at most 16 MiB of RGBA.
pub const CACHE_SLOTS: u32 = 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Tile {
    /// The window's surface has a new size and its old pixels are gone. A
    /// keyframe commit follows.
    Size { window: u32, width: u32, height: u32 },
    Damage(Damage),
}

/// New pixels for a rect of a window's surface, part of a commit. A client
/// drops damage whose surface size differs from the last `Size` it saw for
/// the window: it is stale.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Damage {
    pub window: u32,
    /// The window's commit number.
    pub commit: u64,
    /// The commit's rects together cover the whole surface.
    pub keyframe: bool,
    /// The commit's final frame: the client shows the commit now.
    pub last: bool,
    /// The full surface size.
    pub width: u32,
    pub height: u32,
    /// Where the pixels go, inside the surface.
    pub rect: PixelRect,
    pub format: TileFormat,
    /// A PNG of the rect's size, `rect.width * rect.height * 4` bytes of
    /// RGBA rows top to bottom, a [`SharedRef`], a [`CopyFrom`] or
    /// [`CachedBlocks`].
    #[serde(with = "crate::common::bytes")]
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum TileFormat {
    #[default]
    Png,
    /// Uncompressed RGBA, at most [`MAX_RGBA_PIXELS`].
    Rgba,
    /// The rect's pixels are in a shared picture the client holds, named by
    /// the data ([`SharedRef`]): only to a client that took
    /// `Capability::TILE_SHM` (the local desktop on Linux). The picture is
    /// the commit's whole surface, so the rects only say what changed since
    /// the commit before; they have no size limit.
    Shared,
    /// The rect's pixels are already in the surface, at the place the data
    /// names ([`CopyFrom`]): a page or a list scrolled. Only to a client
    /// that took `Capability::TILE_COPY`, never in a keyframe. A commit's
    /// copies come before its other rects, and each reads the surface as
    /// the commit before left it.
    Copy,
    /// The window's block cache (`Capability::TILE_CACHE`): `rect` is a run
    /// of whole blocks ([`BLOCK`]) side by side in one row of the grid,
    /// and the data ([`CachedBlocks`]) names one cache slot per block,
    /// left to right. A fill draws each block from its slot, as the
    /// commits before left the slots; a store keeps each block's pixels in
    /// its slot once the commit is drawn, after all its other rects. The
    /// server picks the slots and remembers what each holds; the client
    /// never empties one on its own. A fill of a slot the client does not
    /// hold with a block of that size breaks the commit: the client asks
    /// `Resync::Tile`, and on any `Resync` of a window the server forgets
    /// what it stored there. Fills may be part of a keyframe.
    Cached,
    /// The rect's pixels, row by row, each byte less the same channel of
    /// the pixel to its left (PNG's Sub filter, the first pixel of a row
    /// as it is), then compressed as one zstd frame ([`ZstdRows`]). Only to
    /// a client that took `Capability::TILE_ZSTD`. About half a PNG's
    /// bytes for text and UI, faster to make and to read.
    Zstd,
}

/// [`TileFormat::Copy`]'s data: the top-left corner of the rect's source,
/// a rect of the same size inside the surface. Little-endian, x first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CopyFrom {
    pub x: u32,
    pub y: u32,
}

impl CopyFrom {
    pub const LEN: usize = 8;

    pub fn encode(self) -> Vec<u8> {
        let mut data = Vec::with_capacity(Self::LEN);
        data.extend_from_slice(&self.x.to_le_bytes());
        data.extend_from_slice(&self.y.to_le_bytes());
        data
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        let data: &[u8; Self::LEN] = data.try_into().ok()?;
        let word = |at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
        Some(Self { x: word(0), y: word(4) })
    }
}

/// [`TileFormat::Shared`]'s data: shared area `area` (one the server passed
/// the client), picture `slot` of it. Little-endian, area first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SharedRef {
    pub area: u32,
    pub slot: u32,
}

impl SharedRef {
    pub const LEN: usize = 8;

    pub fn encode(self) -> Vec<u8> {
        let mut data = Vec::with_capacity(Self::LEN);
        data.extend_from_slice(&self.area.to_le_bytes());
        data.extend_from_slice(&self.slot.to_le_bytes());
        data
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        let data: &[u8; Self::LEN] = data.try_into().ok()?;
        let word = |at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
        Some(Self { area: word(0), slot: word(4) })
    }
}

/// [`TileFormat::Zstd`]'s data: one byte, the channels a pixel has (3 for
/// RGB, every pixel opaque, or 4 for RGBA), then the zstd frame of the
/// filtered rows. The filter itself lives here so both sides share it.
pub struct ZstdRows;

impl ZstdRows {
    /// The channels byte, when it is one a client reads.
    pub fn channels(data: &[u8]) -> Option<usize> {
        data.first().map(|channels| usize::from(*channels)).filter(|channels| matches!(channels, 3 | 4)).filter(|_| data.len() > 1)
    }

    /// `rows` (`channels` bytes a pixel, `width` pixels a row) filtered in
    /// place, last byte first.
    pub fn filter(rows: &mut [u8], width: usize, channels: usize) {
        let stride = width * channels;
        for row in rows.chunks_exact_mut(stride.max(1)) {
            for at in (channels..row.len()).rev() {
                row[at] = row[at].wrapping_sub(row[at - channels]);
            }
        }
    }

    /// [`Self::filter`] undone in place.
    pub fn unfilter(rows: &mut [u8], width: usize, channels: usize) {
        let stride = width * channels;
        for row in rows.chunks_exact_mut(stride.max(1)) {
            for at in channels..row.len() {
                row[at] = row[at].wrapping_add(row[at - channels]);
            }
        }
    }
}

/// [`TileFormat::Cached`]'s data: one byte, 0 to fill the blocks or 1 to
/// store them, then a slot (below [`CACHE_SLOTS`]) per block,
/// little-endian u32.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedBlocks {
    pub store: bool,
    pub slots: Vec<u32>,
}

impl CachedBlocks {
    pub fn encode(&self) -> Vec<u8> {
        let mut data = Vec::with_capacity(1 + self.slots.len() * 4);
        data.push(u8::from(self.store));
        for slot in &self.slots {
            data.extend_from_slice(&slot.to_le_bytes());
        }
        data
    }

    /// None unless the op is known, the slots are whole and each is below
    /// [`CACHE_SLOTS`].
    pub fn decode(data: &[u8]) -> Option<Self> {
        let (&op, slots) = data.split_first()?;
        if op > 1 || slots.is_empty() || slots.len() % 4 != 0 {
            return None;
        }
        let slots: Vec<u32> = slots.chunks_exact(4).map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]])).collect();
        slots.iter().all(|slot| *slot < CACHE_SLOTS).then_some(Self { store: op == 1, slots })
    }

    /// The blocks of `rect`, a run of `count` blocks in a surface of
    /// `width` by `height`: one rect per block, left to right. None when
    /// `rect` is not `count` whole blocks of one grid row.
    pub fn blocks(rect: PixelRect, count: usize, width: u32, height: u32) -> Option<Vec<PixelRect>> {
        let PixelRect { x, y, width: run, height: rows } = rect;
        let count = u32::try_from(count).ok().filter(|count| *count != 0)?;
        let aligned = x % BLOCK == 0 && y % BLOCK == 0 && y < height && x < width;
        if !aligned {
            return None;
        }
        let right = x.checked_add(count.checked_mul(BLOCK)?)?.min(width);
        if rows != BLOCK.min(height - y) || x.checked_add(run) != Some(right) || run <= (count - 1) * BLOCK {
            return None;
        }
        Some((0..count).map(|index| x + index * BLOCK).map(|left| PixelRect { x: left, y, width: BLOCK.min(right - left), height: rows }).collect())
    }
}

impl Damage {
    /// Whether the rect lies inside the surface and raw data has the rect's
    /// size. Clients drop damage that fails this.
    pub fn is_consistent(&self) -> bool {
        let PixelRect { x, y, width, height } = self.rect;
        let inside = width != 0
            && height != 0
            && x.checked_add(width).is_some_and(|right| right <= self.width)
            && y.checked_add(height).is_some_and(|bottom| bottom <= self.height);
        inside
            && match self.format {
                TileFormat::Png => !self.data.is_empty(),
                TileFormat::Rgba => {
                    let pixels = u64::from(width) * u64::from(height);
                    pixels <= u64::from(MAX_RGBA_PIXELS) && self.data.len() as u64 == pixels * 4
                }
                TileFormat::Shared => self.data.len() == SharedRef::LEN,
                TileFormat::Cached => CachedBlocks::decode(&self.data).is_some_and(|blocks| CachedBlocks::blocks(self.rect, blocks.slots.len(), self.width, self.height).is_some()),
                TileFormat::Zstd => ZstdRows::channels(&self.data).is_some(),
                TileFormat::Copy => {
                    !self.keyframe
                        && CopyFrom::decode(&self.data).is_some_and(|from| {
                            from.x.checked_add(width).is_some_and(|right| right <= self.width)
                                && from.y.checked_add(height).is_some_and(|bottom| bottom <= self.height)
                        })
                }
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shared rect names its picture in eight bytes and may be any size
    /// inside the surface; anything else is dropped.
    #[test]
    fn shared_damage_names_a_picture_and_has_no_size_limit() {
        let reference = SharedRef { area: 7, slot: 2 };
        assert_eq!(SharedRef::decode(&reference.encode()), Some(reference));
        assert_eq!(SharedRef::decode(&[1, 2, 3]), None);
        let whole = Damage { window: 1, commit: 1, keyframe: true, last: true, width: 1807, height: 986, rect: PixelRect { x: 0, y: 0, width: 1807, height: 986 }, format: TileFormat::Shared, data: reference.encode() };
        assert!(whole.is_consistent(), "a whole window in one rect");
        assert!(!Damage { data: alloc::vec![0; 9], ..whole.clone() }.is_consistent());
        assert!(!Damage { rect: PixelRect { x: 1, y: 0, width: 1807, height: 986 }, ..whole }.is_consistent(), "outside the surface");
    }

    /// A copy names its source in eight bytes; the source lies inside the
    /// surface, and a keyframe holds none.
    #[test]
    fn a_copy_names_a_source_inside_the_surface_and_never_starts_a_keyframe() {
        let from = CopyFrom { x: 0, y: 57 };
        assert_eq!(CopyFrom::decode(&from.encode()), Some(from));
        let moved = Damage { window: 1, commit: 2, keyframe: false, last: false, width: 400, height: 300, rect: PixelRect { x: 0, y: 20, width: 390, height: 243 }, format: TileFormat::Copy, data: from.encode() };
        assert!(moved.is_consistent());
        assert!(!Damage { keyframe: true, ..moved.clone() }.is_consistent(), "a keyframe has no surface before it");
        assert!(!Damage { data: CopyFrom { x: 0, y: 58 }.encode(), ..moved.clone() }.is_consistent(), "the source runs past the bottom");
        assert!(!Damage { data: alloc::vec![0; 7], ..moved }.is_consistent());
    }

    /// A cached run is whole blocks of one grid row, the edge ones cut at
    /// the surface, one slot each below `CACHE_SLOTS`; anything else is
    /// dropped.
    #[test]
    fn a_cached_run_is_whole_blocks_of_one_grid_row_with_a_slot_each() {
        let fill = CachedBlocks { store: false, slots: alloc::vec![3, 1023, 0] };
        assert_eq!(CachedBlocks::decode(&fill.encode()), Some(fill.clone()));
        assert_eq!(CachedBlocks::decode(&CachedBlocks { store: true, ..fill.clone() }.encode()).map(|blocks| blocks.store), Some(true));
        assert_eq!(CachedBlocks::decode(&[0, 1, 2]), None, "a slot cut short");
        assert_eq!(CachedBlocks::decode(&[2, 0, 0, 0, 0]), None, "an op nobody knows");
        assert_eq!(CachedBlocks::decode(&[0]), None, "no slot");
        assert_eq!(CachedBlocks::decode(&CachedBlocks { store: false, slots: alloc::vec![CACHE_SLOTS] }.encode()), None);
        // 300x150: the last column of blocks is 44 wide, the last row 22 high.
        let (width, height) = (300, 150);
        let run = Damage { window: 1, commit: 2, keyframe: true, last: false, width, height, rect: PixelRect { x: 128, y: 128, width: 172, height: 22 }, format: TileFormat::Cached, data: fill.encode() };
        assert!(run.is_consistent(), "three blocks up to the corner, in a keyframe too");
        assert_eq!(
            CachedBlocks::blocks(run.rect, 3, width, height),
            Some(alloc::vec![PixelRect { x: 128, y: 128, width: 64, height: 22 }, PixelRect { x: 192, y: 128, width: 64, height: 22 }, PixelRect { x: 256, y: 128, width: 44, height: 22 }])
        );
        let rect = |x, y, width, height| Damage { rect: PixelRect { x, y, width, height }, ..run.clone() };
        assert!(!rect(130, 128, 170, 22).is_consistent(), "off the grid");
        assert!(!rect(128, 128, 172, 20).is_consistent(), "not the row's height");
        assert!(!rect(128, 128, 128, 22).is_consistent(), "two blocks for three slots");
        assert!(rect(0, 0, 192, 64).is_consistent());
        assert!(!rect(0, 0, 191, 64).is_consistent(), "a block cut inside the surface");
    }

    /// The Sub filter turns a flat row into zeros after its first pixel,
    /// and comes undone exactly; the data names 3 or 4 channels.
    #[test]
    fn zstd_rows_filter_comes_undone_and_name_their_channels() {
        let rows: Vec<u8> = (0..2 * 3 * 4).map(|at| (at * 37 % 251) as u8).collect();
        for channels in [3, 4] {
            let width = rows.len() / 2 / channels;
            let mut filtered = rows[..width * channels * 2].to_vec();
            ZstdRows::filter(&mut filtered, width, channels);
            ZstdRows::unfilter(&mut filtered, width, channels);
            assert_eq!(filtered, rows[..width * channels * 2]);
        }
        let mut flat = [9u8, 8, 7, 9, 8, 7, 9, 8, 7];
        ZstdRows::filter(&mut flat, 3, 3);
        assert_eq!(flat, [9, 8, 7, 0, 0, 0, 0, 0, 0]);
        assert_eq!(ZstdRows::channels(&[3, 0]), Some(3));
        assert_eq!(ZstdRows::channels(&[4, 0]), Some(4));
        assert_eq!(ZstdRows::channels(&[4]), None, "no frame");
        assert_eq!(ZstdRows::channels(&[2, 0]), None);
    }
}
