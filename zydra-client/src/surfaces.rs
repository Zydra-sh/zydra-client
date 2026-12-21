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

use std::collections::HashMap;
use std::sync::Arc;

use zydra_proto::PixelRect;
use zydra_proto::client::CommitReady;
use zydra_proto::tile::{SharedRef, TileFormat};

use crate::frame::{ImageKey, ImageStore};
use crate::shared::{Stale, copy_rect, fits};

#[derive(Debug, Default)]
pub struct Surfaces {
    windows: HashMap<u32, Surface>,
}

/// What one [`Surfaces::apply`] did.
#[derive(Debug)]
pub struct Composed {
    commits: usize,
    rects: usize,
    /// The rects' bytes as they came (PNG or RGBA; shared ones count none).
    bytes: usize,
    /// Rects copied out of shared memory.
    shared: usize,
    /// Pictures the presenter still held with no spare free, so the
    /// surface was copied into a new one first.
    copies: usize,
    took: std::time::Duration,
}

impl std::fmt::Display for Composed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { commits, rects, bytes, shared, copies, took } = self;
        write!(f, "tiles: {commits} commits, {rects} rects, {bytes} bytes, {shared} shared, composed in {:.2} ms ({copies} pictures copied)", took.as_secs_f64() * 1000.0)
    }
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
}

impl Surface {
    /// A picture for the next commit, whose rects are `changed` (`keyframe`:
    /// they cover it), holding the stored picture outside them unless the
    /// rects come whole from shared memory (`from_shared`): the stored one
    /// itself when nobody else holds it, else the spare brought up to date,
    /// else a copy. Returns it with the rects still to copy from shared
    /// memory besides `changed`, and whether it was a copy.
    fn target(&mut self, changed: &[PixelRect], keyframe: bool, from_shared: bool) -> (Arc<[u8]>, Vec<PixelRect>, bool) {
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
                        for rect in stale.beyond(changed) {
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
    /// Draws finished commits into their windows' surfaces and stores
    /// each surface under its newest commit's key. The store lets go of a
    /// window's last picture first, so the surface takes the rects in place
    /// when nobody else holds it, else the spare does ([`Surface::target`]);
    /// PNG rects are decoded straight into it, shared ones copied from
    /// their picture. Returns what it did, for `--log`; None without
    /// commits.
    pub fn apply(&mut self, commits: &[CommitReady], images: &mut ImageStore) -> Option<Composed> {
        if commits.is_empty() {
            return None;
        }
        let started = std::time::Instant::now();
        let (mut rects, mut bytes, mut shared, mut copies) = (0usize, 0usize, 0usize, 0usize);
        for commit in commits {
            let surface = self.windows.entry(commit.window).or_default();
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
                };
            }
            if let Some(old) = surface.key.take() {
                images.remove(old);
            }
            let changed: Vec<PixelRect> = commit.rects.iter().map(|damage| damage.rect).filter(|rect| fits(*rect, commit.width, commit.height)).collect();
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
            let (mut picture, extra, copied) = surface.target(&changed, commit.keyframe, last.is_some());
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
                        let (stride, width) = (commit.width as usize * 4, rect.width as usize * 4);
                        for (index, row) in rows.chunks_exact(width.max(1)).enumerate() {
                            let start = (rect.y as usize + index) * stride + rect.x as usize * 4;
                            target[start..start + width].copy_from_slice(row);
                        }
                    }
                }
            }
            surface.rgba = picture;
            let key = ImageKey::tile(commit.window, commit.commit);
            surface.key = Some(key);
            let _ = images.insert_rgba(key, commit.width, commit.height, surface.rgba.clone());
        }
        Some(Composed { commits: commits.len(), rects, bytes, shared, copies, took: started.elapsed() })
    }

    /// Forgets the windows `keep` lets go, with their pictures.
    pub fn retain(&mut self, images: &mut ImageStore, mut keep: impl FnMut(u32) -> bool) {
        self.windows.retain(|window, surface| {
            let kept = keep(*window);
            if !kept && let Some(key) = surface.key {
                images.remove(key);
            }
            kept
        });
    }

    /// A new connection: every surface goes.
    pub fn clear(&mut self, images: &mut ImageStore) {
        self.retain(images, |_| false);
    }
}
#[cfg(test)]
mod tests {
    use zydra_proto::PixelRect;
    use zydra_proto::tile::Damage;

    use super::*;

    fn damage(rect: PixelRect, rgba: Vec<u8>) -> Damage {
        Damage { window: 3, commit: 1, keyframe: false, last: true, width: 2, height: 2, rect, format: TileFormat::Rgba, data: rgba }
    }

    #[test]
    fn commits_compose_into_one_picture_per_window() {
        let (mut surfaces, mut images) = (Surfaces::default(), ImageStore::default());
        let full = damage(PixelRect { x: 0, y: 0, width: 2, height: 2 }, vec![1; 16]);
        surfaces.apply(&[CommitReady { window: 3, commit: 1, keyframe: true, width: 2, height: 2, rects: vec![full] }], &mut images);
        let corner = damage(PixelRect { x: 1, y: 1, width: 1, height: 1 }, vec![9; 4]);
        surfaces.apply(&[CommitReady { window: 3, commit: 2, keyframe: false, width: 2, height: 2, rects: vec![corner] }], &mut images);
        assert_eq!(images.len(), 1);
        let rgba = images.rgba(ImageKey::tile(3, 2)).unwrap();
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
        surfaces.apply(&[CommitReady { window: 3, commit: 1, keyframe: true, width: 2, height: 2, rects: vec![full] }], &mut images);
        let held = images.rgba(ImageKey::tile(3, 1)).unwrap();
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.write_header().unwrap().write_image_data(&[9, 9, 9, 9]).unwrap();
        }
        let corner = Damage { format: TileFormat::Png, ..damage(PixelRect { x: 1, y: 1, width: 1, height: 1 }, png) };
        surfaces.apply(&[CommitReady { window: 3, commit: 2, keyframe: false, width: 2, height: 2, rects: vec![corner] }], &mut images);
        assert_eq!(&held[..], &[1; 16]);
        let rgba = images.rgba(ImageKey::tile(3, 2)).unwrap();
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
            surfaces.apply(std::slice::from_ref(&batch), &mut images);
            tiles.commits(&[batch], &mut images);
        }
        let (serial, edits) = tiles.lock().get(3).map(|surface| (surface.serial, surface.edits.len())).unwrap();
        assert_eq!(edits, 2, "12 bytes of a 16 byte picture");
        let batch = commit(3, false, PixelRect { x: 0, y: 1, width: 1, height: 1 }, vec![7; 4]);
        surfaces.apply(std::slice::from_ref(&batch), &mut images);
        tiles.commits(&[batch], &mut images);
        let log = tiles.lock();
        let surface = log.get(3).unwrap();
        assert_eq!(surface.serial, serial, "the same pictures at each commit");
        assert_eq!(surface.edits.len(), 1);
        let edit = &surface.edits[0];
        assert_eq!((edit.commit, edit.x, edit.y, edit.width, edit.height, edit.format), (3, 0, 0, 2, 2, TileFormat::Rgba));
        assert_eq!(&edit.data[..], [[1; 8].as_slice(), &[7; 4], &[9; 4]].concat());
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
            let composed = surfaces.apply(&[CommitReady { window: 3, commit, keyframe: commit == 1, width, height, rects: vec![damage] }], &mut images).unwrap();
            if commit >= 3 {
                assert_eq!(composed.copies, 0, "commit {commit} drawn into the spare, not a copy");
            }
            let now = images.rgba(ImageKey::tile(3, commit)).unwrap();
            assert_eq!(&now[..], &model[..], "commit {commit}");
            if let Some((old, pixels)) = &held {
                assert_eq!(&old[..], &pixels[..], "the held picture stays as it was");
            }
            held = Some((now, model.clone()));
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
            let composed = surfaces.apply(&[CommitReady { window: 3, commit, keyframe: commit == 1, width, height, rects }], &mut images).unwrap();
            assert!(composed.shared > 0);
            if commit >= 3 {
                assert_eq!(composed.copies, 0, "commit {commit}");
            }
            let stored = images.rgba(ImageKey::tile(3, commit)).unwrap();
            assert!(stored[..] == now[..], "commit {commit} is the picture written");
            held = Some(stored);
            // The client showed it: the desktop may write the older slots.
            ring.shown(commit);
        }
        assert!(held.is_some());
    }
}
