// SPDX-License-Identifier: AGPL-3.0-only
//! Pixel windows' surfaces, composed from their tile commits as the
//! session hands them over, and kept in the [`ImageStore`] under
//! [`ImageKey::tile`] of the commit shown: the key the renderer places the
//! window's picture with.
//!
//! A commit's damage rects (PNG, or RGBA rows) are drawn into the window's
//! RGBA surface; a size change starts a fresh surface. The image under the
//! last commit's key goes when the next one is stored, so the store holds
//! one picture per window.

use std::collections::HashMap;
use std::sync::Arc;

use zydra_proto::client::CommitReady;
use zydra_proto::tile::TileFormat;

use crate::frame::{ImageKey, ImageStore};

#[derive(Debug, Default)]
pub struct Surfaces {
    windows: HashMap<u32, Surface>,
}

#[derive(Debug, Default)]
struct Surface {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    /// The key the composed picture is stored under.
    key: Option<ImageKey>,
}

impl Surfaces {
    /// Draws finished commits into their windows' surfaces and stores
    /// each surface under its newest commit's key.
    pub fn apply(&mut self, commits: &[CommitReady], images: &mut ImageStore) {
        let mut decoded = ImageStore::default();
        for commit in commits {
            let surface = self.windows.entry(commit.window).or_default();
            let pixels = u64::from(commit.width) * u64::from(commit.height);
            if pixels > crate::frame::MAX_IMAGE_PIXELS || pixels == 0 {
                continue;
            }
            if (surface.width, surface.height) != (commit.width, commit.height) {
                *surface = Surface { width: commit.width, height: commit.height, rgba: vec![0; pixels as usize * 4], key: surface.key };
            }
            for damage in &commit.rects {
                let rect = damage.rect;
                let rows: Arc<[u8]> = match damage.format {
                    TileFormat::Rgba => Arc::from(&damage.data[..]),
                    TileFormat::Png => {
                        if decoded.insert_png(ImageKey(0), Arc::from(&damage.data[..])).is_err() || decoded.size(ImageKey(0)) != Some((rect.width, rect.height)) {
                            continue;
                        }
                        match decoded.rgba(ImageKey(0)) {
                            Some(rgba) => rgba,
                            None => continue,
                        }
                    }
                };
                let inside = u64::from(rect.x) + u64::from(rect.width) <= u64::from(commit.width) && u64::from(rect.y) + u64::from(rect.height) <= u64::from(commit.height);
                if !inside || rows.len() as u64 != u64::from(rect.width) * u64::from(rect.height) * 4 {
                    continue;
                }
                let (stride, width) = (commit.width as usize * 4, rect.width as usize * 4);
                for (index, row) in rows.chunks_exact(width.max(1)).enumerate() {
                    let start = (rect.y as usize + index) * stride + rect.x as usize * 4;
                    surface.rgba[start..start + width].copy_from_slice(row);
                }
            }
            let key = ImageKey::tile(commit.window, commit.commit);
            if let Some(old) = surface.key.replace(key)
                && old != key
            {
                images.remove(old);
            }
            let _ = images.insert_rgba(key, commit.width, commit.height, Arc::from(&surface.rgba[..]));
        }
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
}
