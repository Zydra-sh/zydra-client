// SPDX-License-Identifier: AGPL-3.0-only
//! Pixel windows' surfaces, composed from their tile commits as the
//! session hands them over, and kept in the [`ImageStore`] under
//! [`ImageKey::tile`] of the commit shown: the key the renderer places the
//! window's picture with.
//!
//! A commit's damage rects (PNG, RGBA rows, or a picture in shared memory,
//! `crate::shared`) are drawn into the window's RGBA surface; a size change
//! starts a fresh surface. The image under the last commit's key goes when
//! the next one is stored, so the store holds one picture per window.
//!
//! Each window keeps two pictures: the one stored, and the one before,
//! with where it lags behind ([`Stale`]). While the presenter still holds
//! the stored picture (it compares the next with it), a commit is drawn
//! into the one before, brought up to date first: a full-window animation
//! no longer copies the whole surface into a fresh allocation per commit.
//!
//! With `TILE_CACHE` each window also keeps the blocks the desktop had it
//! store (`TileFormat::Cached`), at most `CACHE_SLOTS` of them, across size
//! changes: a fill draws blocks from them, a store keeps blocks of the
//! composed commit once all its other rects are drawn. A fill of a slot
//! this client does not hold breaks the commit's picture there: the window
//! is reported ([`Composed::misses`]) for a `Resync::Tile`.

use std::collections::HashMap;
use std::sync::Arc;

use zydra_proto::PixelRect;
use zydra_proto::client::CommitReady;
use zydra_proto::tile::{CACHE_SLOTS, CachedBlocks, CopyFrom, Damage, SharedRef, TileFormat, ZstdRows};

use crate::frame::{ImageKey, ImageStore, SourceId, WindowKey};
use crate::shared::{Stale, copy_rect, fits};

#[derive(Debug, Default)]
pub struct Surfaces {
    /// By source and handle: a mixed view keeps several sources' windows.
    windows: HashMap<WindowKey, Surface>,
}

/// What one [`Surfaces::apply`] did.
#[derive(Debug)]
pub struct Composed {
    commits: usize,
    rects: usize,
    /// The rects' bytes as they came (PNG, RGBA or cached blocks' slots;
    /// shared ones count none).
    bytes: usize,
    /// Rects copied out of shared memory.
    shared: usize,
    /// Pictures the presenter still held with no spare free, so the
    /// surface was copied into a new one first.
    copies: usize,
    /// Blocks drawn from the block cache, and blocks kept in it.
    filled: usize,
    stored: usize,
    /// Windows of the source applied a commit of which filled a slot this
    /// client does not hold.
    misses: Vec<u32>,
    took: std::time::Duration,
}

impl Composed {
    /// Windows whose picture a cache fill could not draw: each wants a
    /// `Resync::Tile`.
    pub fn misses(&self) -> &[u32] {
        &self.misses
    }
}

impl std::fmt::Display for Composed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { commits, rects, bytes, shared, copies, filled, stored, misses, took } = self;
        write!(f, "tiles: {commits} commits, {rects} rects, {bytes} bytes, {shared} shared, composed in {:.2} ms ({copies} pictures copied)", took.as_secs_f64() * 1000.0)?;
        if filled + stored != 0 || !misses.is_empty() {
            write!(f, ", cache: {filled} blocks drawn, {stored} kept, missed in {misses:?}")?;
        }
        Ok(())
    }
}

/// A block the desktop had this client keep (`TileFormat::Cached`).
#[derive(Debug)]
struct Block {
    width: u32,
    height: u32,
    rgba: Box<[u8]>,
}

#[derive(Debug, Default)]
struct Surface {
    width: u32,
    height: u32,
    /// The composed picture, shared with the store under `key`.
    rgba: Arc<[u8]>,
    /// The key the composed picture is stored under.
    key: Option<ImageKey>,
    /// The picture before, and where it differs from `rgba`.
    spare: Option<(Arc<[u8]>, Stale)>,
    /// The shared pictures the window's commits name.
    #[cfg(target_os = "linux")]
    area: Option<crate::shared::Area>,
    /// The block cache's slots, kept across size changes.
    slots: Vec<Option<Block>>,
}

/// A cached run that stores its blocks: it draws nothing itself.
fn stores(damage: &Damage) -> bool {
    damage.format == TileFormat::Cached && damage.data.first() == Some(&1)
}

/// `rows` (RGBA, `rect`'s size) into `target`, a surface of `stride` bytes
/// a row.
fn put(target: &mut [u8], stride: usize, rect: PixelRect, rows: &[u8]) {
    let width = rect.width as usize * 4;
    for (index, row) in rows.chunks_exact(width.max(1)).enumerate() {
        let start = (rect.y as usize + index) * stride + rect.x as usize * 4;
        target[start..start + width].copy_from_slice(row);
    }
}

/// A `TileFormat::Zstd` rect of `width` by `height` as RGBA rows; None when
/// the frame does not hold exactly that many filtered rows.
pub(crate) fn decode_zstd(data: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let channels = ZstdRows::channels(data)?;
    let (width, height) = (width as usize, height as usize);
    let size = width.checked_mul(height)?.checked_mul(channels)?;
    let mut rows = zstd::bulk::decompress(&data[1..], size).ok().filter(|rows| rows.len() == size)?;
    ZstdRows::unfilter(&mut rows, width, channels);
    Some(match channels {
        4 => rows,
        _ => rows.chunks_exact(3).flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255]).collect(),
    })
}

impl Surface {
    /// A picture for the next commit, whose rects are `changed` (`keyframe`:
    /// they cover it), holding the stored picture outside them unless the
    /// rects come whole from shared memory (`from_shared`): the stored one
    /// itself when nobody else holds it, else the spare brought up to date,
    /// else a copy. Returns it with the rects still to copy from shared
    /// memory besides `changed`, and whether it was a copy. `whole`: the
    /// picture is brought up to date under `changed` too (a commit that
    /// copies rects reads what the commit before left there).
    fn target(&mut self, changed: &[PixelRect], keyframe: bool, from_shared: bool, whole: bool) -> (Arc<[u8]>, Vec<PixelRect>, bool) {
        let current = std::mem::take(&mut self.rgba);
        let mut current = current;
        if Arc::get_mut(&mut current).is_some() {
            if let Some((_, stale)) = self.spare.as_mut() {
                if keyframe { stale.set_whole() } else { stale.add(changed) }
            }
            return (current, Vec::new(), false);
        }
        let mut lagging = Stale::default();
        lagging.add(changed);
        if keyframe {
            lagging.set_whole();
        }
        let spare = self.spare.take().filter(|(spare, _)| Arc::strong_count(spare) == 1 && Arc::weak_count(spare) == 0);
        let (target, extra, copied) = match spare {
            Some((mut spare, stale)) => {
                let target = Arc::get_mut(&mut spare).expect("checked unique");
                let mut extra = Vec::new();
                if !keyframe {
                    if stale.is_whole() {
                        if from_shared {
                            extra.push(PixelRect { x: 0, y: 0, width: self.width, height: self.height });
                        } else {
                            target.copy_from_slice(&current);
                        }
                    } else if from_shared {
                        extra.extend(stale.beyond(changed));
                    } else {
                        for rect in stale.beyond(if whole { &[] } else { changed }) {
                            copy_rect(&current, target, self.width, rect);
                        }
                    }
                }
                (spare, extra, false)
            }
            None => (Arc::from(&current[..]), Vec::new(), true),
        };
        self.spare = Some((current, lagging));
        (target, extra, copied)
    }
}

impl Surfaces {
    /// Draws `source`'s finished commits into its windows' surfaces and stores
    /// each surface under its newest commit's key. The store lets go of a
    /// window's last picture first, so the surface takes the rects in place
    /// when nobody else holds it, else the spare does ([`Surface::target`]);
    /// PNG rects are decoded straight into it, shared ones copied from
    /// their picture, cached blocks drawn from their slots, and blocks to
    /// keep stored once the rest is drawn. Returns what it did, for `--log`
    /// and the windows to resync; None without commits.
    pub fn apply(&mut self, source: SourceId, commits: &[CommitReady], images: &mut ImageStore) -> Option<Composed> {
        if commits.is_empty() {
            return None;
        }
        let started = std::time::Instant::now();
        let (mut rects, mut bytes, mut shared, mut copies) = (0usize, 0usize, 0usize, 0usize);
        let (mut filled, mut stored, mut misses) = (0usize, 0usize, Vec::new());
        for commit in commits {
            let surface = self.windows.entry(WindowKey { source, window: commit.window }).or_default();
            let pixels = u64::from(commit.width) * u64::from(commit.height);
            if pixels > crate::frame::MAX_IMAGE_PIXELS || pixels == 0 {
                continue;
            }
            if (surface.width, surface.height) != (commit.width, commit.height) {
                *surface = Surface {
                    width: commit.width,
                    height: commit.height,
                    rgba: vec![0; pixels as usize * 4].into(),
                    key: surface.key,
                    spare: None,
                    #[cfg(target_os = "linux")]
                    area: surface.area.take(),
                    slots: std::mem::take(&mut surface.slots),
                };
            }
            if let Some(old) = surface.key.take() {
                images.remove(old);
            }
            let changed: Vec<PixelRect> = commit.rects.iter().filter(|damage| !stores(damage)).map(|damage| damage.rect).filter(|rect| fits(*rect, commit.width, commit.height)).collect();
            // The newest picture whole in shared memory: every rect, and
            // what the spare lags, comes from there.
            let last = commit.rects.last().filter(|damage| damage.format == TileFormat::Shared).and_then(|damage| SharedRef::decode(&damage.data));
            #[cfg(target_os = "linux")]
            for reference in commit.rects.iter().filter(|damage| damage.format == TileFormat::Shared).filter_map(|damage| SharedRef::decode(&damage.data)) {
                if surface.area.as_ref().is_none_or(|area| area.id() != reference.area || area.size() != (commit.width, commit.height)) {
                    surface.area = crate::shared::Area::claim(reference.area, commit.width, commit.height);
                    if surface.area.is_none() {
                        crate::session::log(format_args!("tiles: window {}'s shared pictures {} are missing", commit.window, reference.area));
                    }
                }
            }
            // Copied rects (`TILE_COPY`, a scroll) read the surface as the
            // commit before left it: their sources are taken first.
            let moves: Vec<(PixelRect, PixelRect)> = commit
                .rects
                .iter()
                .filter(|damage| damage.format == TileFormat::Copy && !commit.keyframe)
                .filter_map(|damage| {
                    let from = CopyFrom::decode(&damage.data)?;
                    let origin = PixelRect { x: from.x, y: from.y, ..damage.rect };
                    (fits(damage.rect, commit.width, commit.height) && fits(origin, commit.width, commit.height)).then_some((origin, damage.rect))
                })
                .collect();
            let (mut picture, extra, copied) = surface.target(&changed, commit.keyframe, last.is_some(), !moves.is_empty());
            copies += usize::from(copied);
            let target = Arc::get_mut(&mut picture).expect("a target has no other owner");
            match last {
                Some(reference) => {
                    #[cfg(target_os = "linux")]
                    if let Some(from) = surface.area.as_ref().filter(|area| area.id() == reference.area).and_then(|area| area.slot(reference.slot)) {
                        for rect in changed.iter().chain(&extra) {
                            copy_rect(from, target, commit.width, *rect);
                        }
                        rects += changed.len();
                        shared += changed.len() + extra.len();
                    }
                    #[cfg(not(target_os = "linux"))]
                    let _ = (reference, extra);
                }
                None => {
                    let stride = commit.width as usize * 4;
                    let sources: Vec<Vec<u8>> = moves
                        .iter()
                        .map(|(origin, _)| {
                            let width = origin.width as usize * 4;
                            (0..origin.height as usize).flat_map(|row| {
                                let start = (origin.y as usize + row) * stride + origin.x as usize * 4;
                                target[start..start + width].iter().copied()
                            }).collect()
                        })
                        .collect();
                    for ((_, rect), pixels) in moves.iter().zip(&sources) {
                        let width = rect.width as usize * 4;
                        for (index, row) in pixels.chunks_exact(width.max(1)).enumerate() {
                            let start = (rect.y as usize + index) * stride + rect.x as usize * 4;
                            target[start..start + width].copy_from_slice(row);
                        }
                        rects += 1;
                    }
                    let mut kept = Vec::new();
                    for damage in &commit.rects {
                        let rect = damage.rect;
                        let decoded;
                        let rows: &[u8] = match damage.format {
                            TileFormat::Rgba => &damage.data,
                            TileFormat::Png => match crate::frame::decode_rgba(&damage.data) {
                                Ok((width, height, rgba)) if (width, height) == (rect.width, rect.height) => {
                                    decoded = rgba;
                                    &decoded
                                }
                                _ => continue,
                            },
                            TileFormat::Zstd => match decode_zstd(&damage.data, rect.width, rect.height) {
                                Some(rgba) => {
                                    decoded = rgba;
                                    &decoded
                                }
                                None => continue,
                            },
                            TileFormat::Copy => continue,
                            TileFormat::Cached => {
                                let Some(blocks) = CachedBlocks::decode(&damage.data) else { continue };
                                let Some(places) = CachedBlocks::blocks(rect, blocks.slots.len(), commit.width, commit.height) else { continue };
                                bytes += damage.data.len();
                                if blocks.store {
                                    kept.extend(places.into_iter().zip(blocks.slots));
                                    continue;
                                }
                                rects += 1;
                                for (place, slot) in places.into_iter().zip(blocks.slots) {
                                    match surface.slots.get(slot as usize).and_then(Option::as_ref).filter(|block| (block.width, block.height) == (place.width, place.height)) {
                                        Some(block) => {
                                            put(target, stride, place, &block.rgba);
                                            filled += 1;
                                        }
                                        None if !misses.contains(&commit.window) => misses.push(commit.window),
                                        None => {}
                                    }
                                }
                                continue;
                            }
                            TileFormat::Shared => {
                                #[cfg(target_os = "linux")]
                                if let Some(reference) = SharedRef::decode(&damage.data)
                                    && fits(rect, commit.width, commit.height)
                                    && let Some(from) = surface.area.as_ref().filter(|area| area.id() == reference.area).and_then(|area| area.slot(reference.slot))
                                {
                                    copy_rect(from, target, commit.width, rect);
                                    rects += 1;
                                    shared += 1;
                                }
                                continue;
                            }
                        };
                        bytes += damage.data.len();
                        if !fits(rect, commit.width, commit.height) || rows.len() as u64 != u64::from(rect.width) * u64::from(rect.height) * 4 {
                            continue;
                        }
                        rects += 1;
                        put(target, stride, rect, rows);
                    }
                    // Stores keep the commit's own pixels: after all its rects.
                    for (place, slot) in kept {
                        let rgba: Box<[u8]> = (place.y..place.y + place.height).flat_map(|row| {
                            let start = row as usize * stride + place.x as usize * 4;
                            target[start..start + place.width as usize * 4].iter().copied()
                        }).collect();
                        if surface.slots.len() <= slot as usize {
                            surface.slots.resize_with((slot as usize + 1).min(CACHE_SLOTS as usize), || None);
                        }
                        surface.slots[slot as usize] = Some(Block { width: place.width, height: place.height, rgba });
                        stored += 1;
                    }
                }
            }
            surface.rgba = picture;
            let key = ImageKey::tile(source, commit.window, commit.commit);
            surface.key = Some(key);
            let _ = images.insert_rgba(key, commit.width, commit.height, surface.rgba.clone());
        }
        Some(Composed { commits: commits.len(), rects, bytes, shared, copies, filled, stored, misses, took: started.elapsed() })
    }

    /// Forgets the windows `keep` lets go, with their pictures; `keep`
    /// sees every source's.
    pub fn retain(&mut self, images: &mut ImageStore, mut keep: impl FnMut(WindowKey) -> bool) {
        self.windows.retain(|window, surface| {
            let kept = keep(*window);
            if !kept && let Some(key) = surface.key {
                images.remove(key);
            }
            kept
        });
    }

    /// A new connection to `source`: every surface of its goes.
    pub fn clear(&mut self, source: SourceId, images: &mut ImageStore) {
        self.retain(images, |window| window.source != source);
    }
}
#[cfg(test)]
mod tests {
    use zydra_proto::PixelRect;
    use zydra_proto::tile::Damage;

    use super::*;

    /// A source other than the started one, so its bits are in the keys.
    const SOURCE: SourceId = SourceId(1);
    const WINDOW: WindowKey = WindowKey { source: SOURCE, window: 3 };

    fn damage(rect: PixelRect, rgba: Vec<u8>) -> Damage {
        Damage { window: 3, commit: 1, keyframe: false, last: true, width: 2, height: 2, rect, format: TileFormat::Rgba, data: rgba }
    }

    #[test]
    fn commits_compose_into_one_picture_per_window() {
        let (mut surfaces, mut images) = (Surfaces::default(), ImageStore::default());
        let full = damage(PixelRect { x: 0, y: 0, width: 2, height: 2 }, vec![1; 16]);
        surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 1, keyframe: true, width: 2, height: 2, rects: vec![full] }], &mut images);
        let corner = damage(PixelRect { x: 1, y: 1, width: 1, height: 1 }, vec![9; 4]);
        surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 2, keyframe: false, width: 2, height: 2, rects: vec![corner] }], &mut images);
        assert_eq!(images.len(), 1);
        let rgba = images.rgba(ImageKey::tile(SOURCE, 3, 2)).unwrap();
        assert_eq!(&rgba[..12], &[1; 12]);
        assert_eq!(&rgba[12..], &[9; 4]);
        surfaces.retain(&mut images, |_| false);
        assert!(images.is_empty());
    }

    /// A picture the presenter still holds keeps its pixels: the next
    /// commit draws into a copy. PNG rects decode into the surface.
    #[test]
    fn a_held_picture_is_never_drawn_over() {
        let (mut surfaces, mut images) = (Surfaces::default(), ImageStore::default());
        let full = damage(PixelRect { x: 0, y: 0, width: 2, height: 2 }, vec![1; 16]);
        surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 1, keyframe: true, width: 2, height: 2, rects: vec![full] }], &mut images);
        let held = images.rgba(ImageKey::tile(SOURCE, 3, 1)).unwrap();
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.write_header().unwrap().write_image_data(&[9, 9, 9, 9]).unwrap();
        }
        let corner = Damage { format: TileFormat::Png, ..damage(PixelRect { x: 1, y: 1, width: 1, height: 1 }, png) };
        surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 2, keyframe: false, width: 2, height: 2, rects: vec![corner] }], &mut images);
        assert_eq!(&held[..], &[1; 16]);
        let rgba = images.rgba(ImageKey::tile(SOURCE, 3, 2)).unwrap();
        assert_eq!(&rgba[12..], &[9; 4]);
        assert_eq!(images.len(), 1);
    }

    /// Servers send keyframes only on a resize or a resync: an animated
    /// window's log starts again at its newest commit, as the composed
    /// picture, once its rects hold a raw picture's bytes.
    #[test]
    fn a_tile_log_starts_again_once_it_holds_a_raw_pictures_bytes() {
        let (mut surfaces, mut images, tiles) = (Surfaces::default(), ImageStore::default(), crate::paint::Tiles::default());
        let commit = |commit: u64, keyframe: bool, rect: PixelRect, rgba: Vec<u8>| CommitReady { window: 3, commit, keyframe, width: 2, height: 2, rects: vec![Damage { commit, ..damage(rect, rgba) }] };
        for batch in [
            commit(1, true, PixelRect { x: 0, y: 0, width: 2, height: 1 }, vec![1; 8]),
            commit(2, false, PixelRect { x: 1, y: 1, width: 1, height: 1 }, vec![9; 4]),
        ] {
            surfaces.apply(SOURCE, std::slice::from_ref(&batch), &mut images);
            tiles.commits(SOURCE, &[batch], &mut images);
        }
        let (serial, edits) = tiles.lock().get(WINDOW).map(|surface| (surface.serial, surface.edits.len())).unwrap();
        assert_eq!(edits, 2, "12 bytes of a 16 byte picture");
        let batch = commit(3, false, PixelRect { x: 0, y: 1, width: 1, height: 1 }, vec![7; 4]);
        surfaces.apply(SOURCE, std::slice::from_ref(&batch), &mut images);
        tiles.commits(SOURCE, &[batch], &mut images);
        let log = tiles.lock();
        let surface = log.get(WINDOW).unwrap();
        assert_eq!(surface.serial, serial, "the same pictures at each commit");
        assert_eq!(surface.edits.len(), 1);
        let edit = &surface.edits[0];
        assert_eq!((edit.commit, edit.x, edit.y, edit.width, edit.height, edit.format), (3, 0, 0, 2, 2, TileFormat::Rgba));
        assert_eq!(&edit.data[..], [[1; 8].as_slice(), &[7; 4], &[9; 4]].concat());
    }

    /// A `TILE_ZSTD` rect, RGB and RGBA: its filtered rows come back as the
    /// pixels the desktop had, and the Kitty log holds it as a raw frame
    /// edit of those pixels (Kitty reads no zstd). A frame that does not
    /// hold the rect's rows draws nothing.
    #[test]
    fn zstd_rects_draw_their_rows_and_log_as_raw_edits() {
        let (mut surfaces, mut images, tiles) = (Surfaces::default(), ImageStore::default(), crate::paint::Tiles::default());
        let (width, height) = (6u32, 4u32);
        let model: Vec<u8> = (0..width * height).flat_map(|at| [at as u8 * 9, 200 - at as u8, (at * at) as u8, 255]).collect();
        let zstd = |rgba: &[u8], rect: PixelRect, channels: usize| {
            let mut rows: Vec<u8> = rgba.chunks_exact(4).flat_map(|pixel| pixel[..channels].to_vec()).collect();
            ZstdRows::filter(&mut rows, rect.width as usize, channels);
            [vec![channels as u8], zstd::bulk::compress(&rows, 1).unwrap()].concat()
        };
        let whole = PixelRect { x: 0, y: 0, width, height };
        let key = Damage { window: 3, commit: 1, keyframe: true, last: true, width, height, rect: whole, format: TileFormat::Zstd, data: zstd(&model, whole, 3) };
        let batch = CommitReady { window: 3, commit: 1, keyframe: true, width, height, rects: vec![key] };
        surfaces.apply(SOURCE, std::slice::from_ref(&batch), &mut images);
        tiles.commits(SOURCE, &[batch], &mut images);
        assert_eq!(images.rgba(ImageKey::tile(SOURCE, 3, 1)).unwrap()[..], model[..]);
        // An RGBA corner with its own alpha.
        let corner = PixelRect { x: 4, y: 2, width: 2, height: 2 };
        let pixels = vec![[1u8, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12], [13, 14, 15, 16]].concat();
        let rect = Damage { window: 3, commit: 2, keyframe: false, last: true, width, height, rect: corner, format: TileFormat::Zstd, data: zstd(&pixels, corner, 4) };
        let batch = CommitReady { window: 3, commit: 2, keyframe: false, width, height, rects: vec![rect] };
        surfaces.apply(SOURCE, std::slice::from_ref(&batch), &mut images);
        tiles.commits(SOURCE, &[batch], &mut images);
        let mut expected = model.clone();
        for (index, pixel) in pixels.chunks_exact(4).enumerate() {
            let at = ((corner.y as usize + index / 2) * width as usize + corner.x as usize + index % 2) * 4;
            expected[at..at + 4].copy_from_slice(pixel);
        }
        assert_eq!(images.rgba(ImageKey::tile(SOURCE, 3, 2)).unwrap()[..], expected[..]);
        {
            let log = tiles.lock();
            let edits: Vec<_> = log.get(WINDOW).unwrap().edits.iter().map(|edit| (edit.commit, edit.format, edit.data.to_vec())).collect();
            assert_eq!(edits, [(1, TileFormat::Rgba, model.clone()), (2, TileFormat::Rgba, pixels.clone())]);
        }
        // A frame for another size draws nothing.
        let wrong = Damage { window: 3, commit: 3, keyframe: false, last: true, width, height, rect: PixelRect { x: 0, y: 0, width: 2, height: 1 }, format: TileFormat::Zstd, data: zstd(&pixels, corner, 4) };
        surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 3, keyframe: false, width, height, rects: vec![wrong] }], &mut images);
        assert_eq!(images.rgba(ImageKey::tile(SOURCE, 3, 3)).unwrap()[..], expected[..]);
    }

    /// A copied rect (a scroll) is no frame edit: the log starts again at
    /// that commit as its composed picture, and the small commits after it
    /// are frame edits again (they went as whole pictures until the next
    /// keyframe, which only a resize or a resync brings).
    #[test]
    fn after_a_copy_the_next_commits_are_frame_edits_again() {
        use zydra_proto::tile::CopyFrom;
        let (mut surfaces, mut images, tiles) = (Surfaces::default(), ImageStore::default(), crate::paint::Tiles::default());
        let rect = |x, y, width, height| PixelRect { x, y, width, height };
        let rgba = |commit: u64, keyframe: bool, at: PixelRect, value: u8| Damage { window: 3, commit, keyframe, last: true, width: 16, height: 16, rect: at, format: TileFormat::Rgba, data: vec![value; (at.width * at.height * 4) as usize] };
        let copy = Damage { window: 3, commit: 2, keyframe: false, last: false, width: 16, height: 16, rect: rect(0, 0, 16, 15), format: TileFormat::Copy, data: CopyFrom { x: 0, y: 1 }.encode() };
        for batch in [
            CommitReady { window: 3, commit: 1, keyframe: true, width: 16, height: 16, rects: vec![rgba(1, true, rect(0, 0, 16, 16), 1)] },
            CommitReady { window: 3, commit: 2, keyframe: false, width: 16, height: 16, rects: vec![copy, rgba(2, false, rect(0, 15, 16, 1), 2)] },
            CommitReady { window: 3, commit: 3, keyframe: false, width: 16, height: 16, rects: vec![rgba(3, false, rect(1, 1, 1, 1), 3)] },
        ] {
            surfaces.apply(SOURCE, std::slice::from_ref(&batch), &mut images);
            tiles.commits(SOURCE, &[batch], &mut images);
        }
        let log = tiles.lock();
        let surface = log.get(WINDOW).expect("a log after the copy");
        let edits: Vec<_> = surface.edits.iter().map(|edit| (edit.commit, edit.x, edit.y, edit.width, edit.height)).collect();
        assert_eq!(edits, [(2, 0, 0, 16, 16), (3, 1, 1, 1, 1)], "the composed picture at the copy, then an edit");
        assert_eq!(&surface.edits[0].data[..], [[1u8; 16 * 15 * 4].as_slice(), &[2; 64]].concat(), "rows moved up a row, the new bottom row");
    }

    /// The block cache (`TILE_CACHE`): a store keeps a commit's own blocks
    /// (after its other rects, also those it fills), a later fill draws
    /// them back, across a size change too; a store draws nothing (the
    /// picture under it stays the commit's, also while the presenter holds
    /// the picture and the spare is drawn into); a fill of a slot never
    /// stored is reported for a resync.
    #[test]
    fn cached_blocks_are_kept_and_drawn_back() {
        use zydra_proto::tile::CachedBlocks;
        for hold in [false, true] {
            let (mut surfaces, mut images) = (Surfaces::default(), ImageStore::default());
            let mut held = Vec::new();
            // 100x70: blocks of 64x64, 36x64, 64x6 and 36x6.
            let (width, height) = (100u32, 70u32);
            let picture = |seed: u8| -> Vec<u8> { (0..width * height).flat_map(|at| [seed, (at % 251) as u8, (at / 251) as u8, 255]).collect() };
            let cached = |commit: u64, keyframe: bool, store: bool, at: PixelRect, slots: Vec<u32>| Damage { window: 3, commit, keyframe, last: false, width, height, rect: at, format: TileFormat::Cached, data: CachedBlocks { store, slots }.encode() };
            let whole = PixelRect { x: 0, y: 0, width, height };
            let first = picture(1);
            // Commit 1: the picture, its top row of blocks kept in slots 5 and 9.
            let rects = vec![Damage { window: 3, commit: 1, keyframe: true, last: false, width, height, rect: whole, format: TileFormat::Rgba, data: first.clone() }, cached(1, true, true, PixelRect { x: 0, y: 0, width: 100, height: 64 }, vec![5, 9])];
            let composed = surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 1, keyframe: true, width, height, rects }], &mut images).unwrap();
            assert_eq!((composed.stored, composed.filled), (2, 0));
            assert_eq!(images.rgba(ImageKey::tile(SOURCE, 3, 1)).unwrap()[..], first[..], "a store draws nothing");
            if hold {
                held.push(images.rgba(ImageKey::tile(SOURCE, 3, 1)).unwrap());
            }
            // Commit 2: everything else changes; the top row comes back from the cache.
            let second = picture(2);
            let rows = |pixels: &[u8], y0: u32, y1: u32| pixels[(y0 * width * 4) as usize..(y1 * width * 4) as usize].to_vec();
            let rects = vec![
                Damage { window: 3, commit: 2, keyframe: false, last: false, width, height, rect: PixelRect { x: 0, y: 64, width, height: 6 }, format: TileFormat::Rgba, data: rows(&second, 64, 70) },
                cached(2, false, false, PixelRect { x: 0, y: 0, width: 100, height: 64 }, vec![5, 9]),
            ];
            let composed = surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 2, keyframe: false, width, height, rects }], &mut images).unwrap();
            assert_eq!((composed.filled, composed.misses()), (2, &[][..]));
            let mut expected = rows(&first, 0, 64);
            expected.extend(rows(&second, 64, 70));
            assert_eq!(images.rgba(ImageKey::tile(SOURCE, 3, 2)).unwrap()[..], expected[..], "hold {hold}");
            if hold {
                held.push(images.rgba(ImageKey::tile(SOURCE, 3, 2)).unwrap());
            }
            // A size change keeps the slots: 64 wide, its first block from slot 5.
            let narrow = PixelRect { x: 0, y: 0, width: 64, height: 64 };
            let rects = vec![cached(3, true, false, narrow, vec![5]), Damage { window: 3, commit: 3, keyframe: true, last: false, width: 64, height: 70, rect: PixelRect { x: 0, y: 64, width: 64, height: 6 }, format: TileFormat::Rgba, data: vec![7; 64 * 6 * 4] }];
            let rects = rects.into_iter().map(|damage| Damage { width: 64, height: 70, ..damage }).collect();
            let composed = surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 3, keyframe: true, width: 64, height: 70, rects }], &mut images).unwrap();
            assert_eq!(composed.filled, 1);
            let narrowed = images.rgba(ImageKey::tile(SOURCE, 3, 3)).unwrap();
            for row in 0..64usize {
                assert_eq!(narrowed[row * 256..row * 256 + 256], first[row * 400..row * 400 + 256], "row {row}");
            }
            // Slot 9 holds a 36 wide block: not the 64 wide one asked for; slot 2 was never stored.
            let rects = vec![cached(4, false, false, narrow, vec![9])].into_iter().map(|damage| Damage { width: 64, height: 70, ..damage }).collect();
            let composed = surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 4, keyframe: false, width: 64, height: 70, rects }], &mut images).unwrap();
            assert_eq!(composed.misses(), &[3]);
            let rects = vec![cached(5, false, false, narrow, vec![2])].into_iter().map(|damage| Damage { width: 64, height: 70, ..damage }).collect();
            assert_eq!(surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 5, keyframe: false, width: 64, height: 70, rects }], &mut images).unwrap().misses(), &[3]);
        }
    }

    /// While the presenter holds the stored picture (as its tiles compare
    /// the next with it), a commit is drawn into the picture before it,
    /// brought up to date where it lags: no copy of the whole surface per
    /// commit, and the held picture never changes.
    #[test]
    fn a_held_picture_is_drawn_into_the_spare() {
        let (mut surfaces, mut images) = (Surfaces::default(), ImageStore::default());
        let (width, height) = (4u32, 4u32);
        let mut model = vec![0u8; 64];
        let mut held: Option<(Arc<[u8]>, Vec<u8>)> = None;
        for commit in 1..=8u64 {
            let rect = if commit == 1 { PixelRect { x: 0, y: 0, width, height } } else { PixelRect { x: (commit % 3) as u32, y: (commit % 4) as u32, width: 1, height: 1 } };
            let data = vec![commit as u8 * 10; (rect.width * rect.height * 4) as usize];
            for row in rect.y..rect.y + rect.height {
                let start = ((row * width + rect.x) * 4) as usize;
                model[start..start + (rect.width * 4) as usize].fill(commit as u8 * 10);
            }
            let damage = Damage { window: 3, commit, keyframe: commit == 1, last: true, width, height, rect, format: TileFormat::Rgba, data };
            let composed = surfaces.apply(SOURCE, &[CommitReady { window: 3, commit, keyframe: commit == 1, width, height, rects: vec![damage] }], &mut images).unwrap();
            if commit >= 3 {
                assert_eq!(composed.copies, 0, "commit {commit} drawn into the spare, not a copy");
            }
            let now = images.rgba(ImageKey::tile(SOURCE, 3, commit)).unwrap();
            assert_eq!(&now[..], &model[..], "commit {commit}");
            if let Some((old, pixels)) = &held {
                assert_eq!(&old[..], &pixels[..], "the held picture stays as it was");
            }
            held = Some((now, model.clone()));
        }
    }

    /// A scroll (`TILE_COPY`): the copy reads the surface as the commit
    /// before left it, then the strip the page brought in is drawn. Kept
    /// right while the presenter holds each picture (the spare, brought up
    /// to date under the copy too) and while it does not.
    #[test]
    fn a_copied_rect_moves_what_the_commit_before_showed() {
        use zydra_proto::tile::CopyFrom;
        for hold in [true, false] {
            let (mut surfaces, mut images) = (Surfaces::default(), ImageStore::default());
            let (width, height) = (4u32, 8u32);
            let stride = (width * 4) as usize;
            let mut model: Vec<u8> = (0..height).flat_map(|row| vec![row as u8 + 1; stride]).collect();
            let mut held = Vec::new();
            let first = Damage { window: 3, commit: 1, keyframe: true, last: true, width, height, rect: PixelRect { x: 0, y: 0, width, height }, format: TileFormat::Rgba, data: model.clone() };
            surfaces.apply(SOURCE, &[CommitReady { window: 3, commit: 1, keyframe: true, width, height, rects: vec![first] }], &mut images);
            held.push(images.rgba(ImageKey::tile(SOURCE, 3, 1)).unwrap());
            for commit in 2..=7u64 {
                let mut rects = Vec::new();
                if commit % 2 == 0 {
                    // Up by two rows; two new rows at the bottom.
                    let copy = Damage { window: 3, commit, keyframe: false, last: false, width, height, rect: PixelRect { x: 0, y: 0, width, height: 6 }, format: TileFormat::Copy, data: CopyFrom { x: 0, y: 2 }.encode() };
                    let strip = vec![commit as u8 * 20; stride * 2];
                    rects.push(copy);
                    rects.push(Damage { window: 3, commit, keyframe: false, last: true, width, height, rect: PixelRect { x: 0, y: 6, width, height: 2 }, format: TileFormat::Rgba, data: strip.clone() });
                    model.copy_within(2 * stride.., 0);
                    model[6 * stride..].copy_from_slice(&strip);
                } else {
                    // A small change, so the spare lags somewhere.
                    let at = (commit as u32 % 4, commit as u32 % 8);
                    rects.push(Damage { window: 3, commit, keyframe: false, last: true, width, height, rect: PixelRect { x: at.0, y: at.1, width: 1, height: 1 }, format: TileFormat::Rgba, data: vec![200; 4] });
                    let start = at.1 as usize * stride + at.0 as usize * 4;
                    model[start..start + 4].fill(200);
                }
                surfaces.apply(SOURCE, &[CommitReady { window: 3, commit, keyframe: false, width, height, rects }], &mut images);
                let now = images.rgba(ImageKey::tile(SOURCE, 3, commit)).unwrap();
                assert_eq!(&now[..], &model[..], "commit {commit}, held {hold}");
                if hold {
                    held.push(now);
                }
            }
        }
    }

    /// Commits whose pictures are in shared memory (`TILE_SHM`) compose
    /// from their slots, the spare's lag included, also when one batch
    /// holds two commits from two slots.
    #[cfg(target_os = "linux")]
    #[test]
    fn shared_commits_compose_from_their_slots() {
        use crate::shared::{Ring, clear_inbox, receive, tests};
        let _serial = tests::INBOX_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        clear_inbox();
        let (mut surfaces, mut images) = (Surfaces::default(), ImageStore::default());
        let (width, height) = (130u32, 70u32);
        let ring = Ring::new(width, height).unwrap();
        receive(ring.fd().unwrap());
        let mut now = tests::picture(width, height, 9);
        let mut held: Option<Arc<[u8]>> = None;
        let mut pending: Vec<Damage> = Vec::new();
        for commit in 1..=9u64 {
            let rect = if commit == 1 { PixelRect { x: 0, y: 0, width, height } } else { PixelRect { x: (commit as u32 * 17) % 100, y: (commit as u32 * 11) % 50, width: 30, height: 20 } };
            for row in rect.y..rect.y + rect.height {
                let start = ((row * width + rect.x) * 4) as usize;
                now[start..start + (rect.width * 4) as usize].fill(commit as u8);
            }
            let lease = ring.write(&now, &[rect], commit == 1).expect("a free slot");
            let data = SharedRef { area: ring.id(), slot: lease.slot() }.encode();
            lease.sent(commit);
            pending.push(Damage { window: 3, commit, keyframe: commit == 1, last: true, width, height, rect, format: TileFormat::Shared, data });
            // Commit 4 arrives in the same batch as commit 5.
            if commit == 4 {
                continue;
            }
            let rects = std::mem::take(&mut pending);
            let composed = surfaces.apply(SOURCE, &[CommitReady { window: 3, commit, keyframe: commit == 1, width, height, rects }], &mut images).unwrap();
            assert!(composed.shared > 0);
            if commit >= 3 {
                assert_eq!(composed.copies, 0, "commit {commit}");
            }
            let stored = images.rgba(ImageKey::tile(SOURCE, 3, commit)).unwrap();
            assert!(stored[..] == now[..], "commit {commit} is the picture written");
            held = Some(stored);
            // The client showed it: the desktop may write the older slots.
            ring.shown(commit);
        }
        assert!(held.is_some());
    }

    /// Two sources may each have a window with the same handle (each
    /// counts its own): in the one store a mixed view draws from, their
    /// pictures stay apart, and one source letting its window go keeps the
    /// other's.
    #[test]
    fn two_sources_windows_of_one_handle_keep_their_own_pictures() {
        let (mut surfaces, mut images) = (Surfaces::default(), ImageStore::default());
        let (local, cloud) = (SourceId(0), SOURCE);
        let whole = PixelRect { x: 0, y: 0, width: 2, height: 2 };
        let keyframe = |shade: u8| CommitReady { window: 3, commit: 1, keyframe: true, width: 2, height: 2, rects: vec![damage(whole, vec![shade; 16])] };
        surfaces.apply(local, &[keyframe(1)], &mut images);
        surfaces.apply(cloud, &[keyframe(2)], &mut images);
        assert_eq!(images.len(), 2, "one picture per source");
        assert_eq!(&images.rgba(ImageKey::tile(local, 3, 1)).unwrap()[..], &[1; 16]);
        assert_eq!(&images.rgba(ImageKey::tile(cloud, 3, 1)).unwrap()[..], &[2; 16]);
        surfaces.retain(&mut images, |key| key.source != local);
        assert_eq!(images.len(), 1);
        assert_eq!(&images.rgba(ImageKey::tile(cloud, 3, 1)).unwrap()[..], &[2; 16]);
    }

    /// The Kitty presenter's log of the same two windows: one per source,
    /// the second source's keyframe leaves the first's log as it was.
    #[test]
    fn two_sources_windows_of_one_handle_keep_their_own_logs() {
        let (mut images, tiles) = (ImageStore::default(), crate::paint::Tiles::default());
        let (local, cloud) = (SourceId(0), SOURCE);
        let whole = PixelRect { x: 0, y: 0, width: 2, height: 2 };
        let keyframe = |shade: u8| CommitReady { window: 3, commit: 1, keyframe: true, width: 2, height: 2, rects: vec![damage(whole, vec![shade; 16])] };
        tiles.commits(local, &[keyframe(1)], &mut images);
        tiles.commits(cloud, &[keyframe(2)], &mut images);
        {
            let log = tiles.lock();
            assert_eq!(&log.get(WindowKey { source: local, window: 3 }).unwrap().edits[0].data[..], &[1; 16], "the first source's log");
            assert_eq!(&log.get(WINDOW).unwrap().edits[0].data[..], &[2; 16]);
        }
        tiles.retain(|key| key.source != local);
        let log = tiles.lock();
        assert!(log.get(WindowKey { source: local, window: 3 }).is_none());
        assert!(log.get(WINDOW).is_some());
    }
}
