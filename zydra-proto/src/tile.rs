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
    /// RGBA rows top to bottom, or a [`SharedRef`].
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
}
