// SPDX-License-Identifier: AGPL-3.0-only
//! Pixel windows of the local desktop as the tile family carries them
//! (`zydra_proto::tile`), whatever draws them: a GUI app's capture
//! (`capture`) or a pixel app hosted in a pane (`embed`, terminal-browser
//! and tode). A picture becomes what changed since the last one, in
//! 64-pixel squares: each row's run of changed squares one PNG rect, or
//! each square raw to a client that takes raw rects; a [`Sink`] turns
//! those into commits for one window.

use std::time::Instant;

use zydra_proto::Message;
use zydra_proto::common::PixelRect;
use zydra_proto::tile::{Damage, Tile, TileFormat};

/// A commit of raw squares spans one frame each; past this many (a tile
/// over about 2600x1400 px changing whole) the picture goes as PNG rows
/// instead, under the mirror's 1024 frames a commit.
pub const MAX_RAW_SQUARES: usize = 900;

/// How a producer's pictures reach the client: PNG rects, raw squares
/// (`TILE_RGBA`), or in shared memory (`TILE_SHM`, Linux: the picture is
/// written into `crate::shared::Ring`'s free slot and only its rects go
/// through the socket; raw squares when no slot is free).
#[derive(Clone, Copy, Debug)]
pub enum Carry<'a> {
    Png,
    Raw,
    #[cfg(target_os = "linux")]
    Shared(&'a std::sync::Arc<crate::shared::Ring>),
    #[cfg(not(target_os = "linux"))]
    #[allow(dead_code)]
    Never(std::marker::PhantomData<&'a ()>),
}

impl Carry<'_> {
    /// Raw squares or PNG rects.
    pub fn raw(raw: bool) -> Self {
        if raw { Self::Raw } else { Self::Png }
    }
}

/// How a producer's next picture of `size` goes: in shared memory while
/// the client takes it (`shm`; `ring` is kept, and made again for a new
/// size), else raw squares (`raw`) or PNG rects.
pub fn carry(ring: &mut Option<std::sync::Arc<crate::shared::Ring>>, shm: bool, raw: bool, size: (u32, u32)) -> Carry<'_> {
    #[cfg(target_os = "linux")]
    {
        if !shm {
            *ring = None;
        } else if ring.as_ref().is_none_or(|ring| ring.size() != size) {
            *ring = crate::shared::Ring::new(size.0, size.1).ok();
        }
        if let Some(ring) = ring.as_ref() {
            return Carry::Shared(ring);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (ring, shm, size);
    Carry::raw(raw)
}

/// One picture as the tile family carries it: PNG rects, raw 64x64
/// squares ([`SQUARE`]) to a client that took `TILE_RGBA` (the local
/// client: its socket stays on the computer, and a PNG here would only be
/// decoded again before the Kitty presenter encodes the picture), or the
/// changed rects of a picture in shared memory to one that took
/// `TILE_SHM`.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// The rects cover the whole picture.
    pub keyframe: bool,
    pub rects: Vec<(PixelRect, TileFormat, Vec<u8>)>,
    /// When the picture was taken (grabbed, or handed over by the app),
    /// and when its rects were ready to send.
    pub grabbed: Instant,
    pub encoded: Instant,
    /// The shared memory slot the picture is in (`TileFormat::Shared`).
    #[cfg(target_os = "linux")]
    pub lease: Option<crate::shared::Lease>,
}

impl Frame {
    /// `now` (RGBA rows) against `before` (the last picture sent, same
    /// size, or None for all of it), carried as `carry` says (raw squares
    /// only when they are few enough): None when nothing changed.
    pub fn of(before: Option<&[u8]>, now: &[u8], width: u32, height: u32, grabbed: Instant, carry: Carry) -> Option<Self> {
        let changed = changed(before, now, width, height);
        Self::of_runs(now, width, height, changed, before.is_none(), grabbed, carry)
    }

    /// The squares of `picture` its source already knows changed (a
    /// capture's damage, [`SQUARE`]-aligned, at most a square a side, top
    /// to bottom and left to right), carried as `carry` says: no picture is
    /// compared or kept. `keyframe`: the squares cover the whole picture.
    /// None for no squares.
    pub fn of_squares(picture: &[u8], width: u32, height: u32, squares: Vec<PixelRect>, keyframe: bool, grabbed: Instant, carry: Carry) -> Option<Self> {
        Self::of_runs(picture, width, height, runs(&squares), keyframe, grabbed, carry)
    }

    /// `picture` whose rows of changed squares are `runs` (all of it when
    /// `keyframe`).
    fn of_runs(picture: &[u8], width: u32, height: u32, runs: Vec<PixelRect>, keyframe: bool, grabbed: Instant, carry: Carry) -> Option<Self> {
        if runs.is_empty() {
            return None;
        }
        #[cfg(target_os = "linux")]
        if let Carry::Shared(ring) = carry {
            if let Some(lease) = ring.write(picture, &runs, keyframe) {
                let reference = zydra_proto::tile::SharedRef { area: ring.id(), slot: lease.slot() }.encode();
                let rects = if keyframe { vec![PixelRect { x: 0, y: 0, width, height }] } else { runs };
                let rects = rects.into_iter().map(|rect| (rect, TileFormat::Shared, reference.clone())).collect();
                return Some(Self { width, height, keyframe, rects, grabbed, encoded: Instant::now(), lease: Some(lease) });
            }
        }
        let raw = !matches!(carry, Carry::Png);
        let squares = squares(&runs);
        let rects: Vec<_> = if raw && squares.len() <= MAX_RAW_SQUARES {
            squares.into_iter().map(|rect| (rect, TileFormat::Rgba, rows(picture, width, rect))).collect()
        } else {
            encode(picture, width, runs).into_iter().map(|(rect, png)| (rect, TileFormat::Png, png)).collect()
        };
        Some(Self {
            width,
            height,
            keyframe,
            rects,
            grabbed,
            encoded: Instant::now(),
            #[cfg(target_os = "linux")]
            lease: None,
        })
    }

    /// Bytes of the rects.
    pub fn bytes(&self) -> usize {
        self.rects.iter().map(|(_, _, data)| data.len()).sum()
    }

    /// Whether a client that takes raw rects (`raw`) and shared pictures
    /// (`shm`) or not can read it.
    pub fn readable(&self, raw: bool, shm: bool) -> bool {
        self.rects.iter().all(|(_, format, _)| match format {
            TileFormat::Png => true,
            TileFormat::Rgba => raw,
            TileFormat::Shared => shm,
            TileFormat::Copy | TileFormat::Cached | TileFormat::Zstd => false,
        })
    }

    /// The ring whose slot holds the picture, when it went there.
    pub fn ring(&self) -> Option<&std::sync::Arc<crate::shared::Ring>> {
        #[cfg(target_os = "linux")]
        return self.lease.as_ref().map(crate::shared::Lease::ring);
        #[cfg(not(target_os = "linux"))]
        None
    }
}

/// What the client holds of one pixel window.
#[derive(Debug, Default)]
pub struct Sink {
    /// The size of the last `Tile::Size` sent.
    pub size: Option<(u32, u32)>,
    pub commit: u64,
}

impl Sink {
    /// The messages that show `frame` as window `window`'s next commit,
    /// a `Size` first when the client holds another size. None when it
    /// cannot go (a new size needs a keyframe): the next must be whole.
    pub fn commit(&mut self, window: u32, frame: Frame) -> Option<Vec<Message>> {
        let fresh = self.size != Some((frame.width, frame.height));
        if fresh && !frame.keyframe {
            self.size = None;
            return None;
        }
        let mut messages = Vec::with_capacity(frame.rects.len() + 1);
        if fresh {
            self.size = Some((frame.width, frame.height));
            messages.push(Message::Tile(Tile::Size { window, width: frame.width, height: frame.height }));
        }
        self.commit += 1;
        // Its slot is the client's to read until it showed this commit;
        // after a `Size` the numbers the slots were sent under mean nothing.
        #[cfg(target_os = "linux")]
        if let Some(lease) = frame.lease {
            if fresh {
                lease.ring().forget_sent();
            }
            lease.sent(self.commit);
        }
        let count = frame.rects.len();
        for (index, (rect, format, data)) in frame.rects.into_iter().enumerate() {
            messages.push(Message::Tile(Tile::Damage(Damage {
                window,
                commit: self.commit,
                keyframe: frame.keyframe,
                last: index + 1 == count,
                width: frame.width,
                height: frame.height,
                rect,
                format,
                data,
            })));
        }
        Some(messages)
    }
}
/// The side of a square compared between two pictures, pixels.
pub const SQUARE: u32 = 64;

/// The rects of `now` that differ from `before` (same size, RGBA rows),
/// all of it when `before` is None. A big picture is compared on up to
/// four threads, a band of square rows each (a 1800x1000 frame took about
/// 3 ms on one).
pub fn changed(before: Option<&[u8]>, now: &[u8], width: u32, height: u32) -> Vec<PixelRect> {
    let bands = height.div_ceil(SQUARE);
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get()).min(4) as u32;
    if before.is_none() || threads < 2 || u64::from(width) * u64::from(height) < 512 * 512 {
        return changed_rows(before, now, width, height, 0, bands);
    }
    let per = bands.div_ceil(threads);
    std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..bands).step_by(per as usize).map(|first| scope.spawn(move || changed_rows(before, now, width, height, first, (first + per).min(bands)))).collect();
        jobs.into_iter().flat_map(|job| job.join().unwrap_or_default()).collect()
    })
}

/// [`changed`] for the rows of squares `first..end`.
fn changed_rows(before: Option<&[u8]>, now: &[u8], width: u32, height: u32, first: u32, end: u32) -> Vec<PixelRect> {
    let stride = width as usize * 4;
    let mut rects = Vec::new();
    for top in (first * SQUARE..(end * SQUARE).min(height)).step_by(SQUARE as usize) {
        let bottom = (top + SQUARE).min(height);
        let mut run: Option<u32> = None;
        for left in (0..width).step_by(SQUARE as usize) {
            let right = (left + SQUARE).min(width);
            let differs = before.is_none_or(|before| {
                (top..bottom).any(|row| {
                    let start = row as usize * stride + left as usize * 4;
                    let end = row as usize * stride + right as usize * 4;
                    before[start..end] != now[start..end]
                })
            });
            match (differs, run) {
                (true, None) => run = Some(left),
                (false, Some(start)) => {
                    rects.push(PixelRect { x: start, y: top, width: left - start, height: bottom - top });
                    run = None;
                }
                _ => {}
            }
        }
        if let Some(start) = run {
            rects.push(PixelRect { x: start, y: top, width: width - start, height: bottom - top });
        }
    }
    rects
}

/// The rows of `rect` of an RGBA picture `width` wide, top to bottom: a
/// raw rect as `TileFormat::Rgba` carries it.
pub fn rows(picture: &[u8], width: u32, rect: PixelRect) -> Vec<u8> {
    let stride = width as usize * 4;
    let mut rows = Vec::with_capacity(rect.width as usize * rect.height as usize * 4);
    for row in rect.y..rect.y + rect.height {
        let start = row as usize * stride + rect.x as usize * 4;
        rows.extend_from_slice(&picture[start..start + rect.width as usize * 4]);
    }
    rows
}

/// [`changed`]'s runs cut back into their squares, each at most
/// [`SQUARE`] a side: what a raw rect may hold
/// (`zydra_proto::tile::MAX_RGBA_PIXELS`).
pub fn squares(runs: &[PixelRect]) -> Vec<PixelRect> {
    runs.iter()
        .flat_map(|run| {
            (run.x..run.x + run.width).step_by(SQUARE as usize).map(move |left| PixelRect { x: left, y: run.y, width: SQUARE.min(run.x + run.width - left), height: run.height })
        })
        .collect()
}

/// Squares (in [`squares`]' order) joined back into runs: neighbours in the
/// same row of squares make one rect.
pub fn runs(squares: &[PixelRect]) -> Vec<PixelRect> {
    let mut runs: Vec<PixelRect> = Vec::new();
    for square in squares {
        match runs.last_mut() {
            Some(run) if run.y == square.y && run.height == square.height && run.x + run.width == square.x => run.width += square.width,
            _ => runs.push(*square),
        }
    }
    runs
}

/// `rect` of an RGBA picture `width` wide as a PNG, fastest compression:
/// the bytes stay on this computer, the client's decoding is what counts.
pub fn png(picture: &[u8], width: u32, rect: PixelRect) -> Vec<u8> {
    let rows = rows(picture, width, rect);
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, rect.width, rect.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fastest);
    if let Ok(mut writer) = encoder.write_header() {
        let _ = writer.write_image_data(&rows);
    }
    out
}

/// Each of `rects` of `picture` as a PNG ([`png`]), split over up to four
/// threads when there are several: a scrolled page changes nearly every
/// square, and one thread took 20 to 40 ms for a 1840x1012 tile.
pub fn encode(picture: &[u8], width: u32, rects: Vec<PixelRect>) -> Vec<(PixelRect, Vec<u8>)> {
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get()).min(4);
    if threads < 2 || rects.len() < 4 {
        return rects.into_iter().map(|rect| (rect, png(picture, width, rect))).collect();
    }
    let per = rects.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let jobs: Vec<_> = rects.chunks(per).map(|chunk| scope.spawn(move || chunk.iter().map(|rect| (*rect, png(picture, width, *rect))).collect::<Vec<_>>())).collect();
        jobs.into_iter().flat_map(|job| job.join().unwrap_or_default()).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changed_squares_go_and_neighbours_join_into_one_rect() {
        let (width, height) = (200, 130);
        let before = vec![0u8; (width * height * 4) as usize];
        assert_eq!(changed(Some(&before), &before, width, height), Vec::new());
        let all = changed(None, &before, width, height);
        assert_eq!(all, vec![
            PixelRect { x: 0, y: 0, width: 200, height: 64 },
            PixelRect { x: 0, y: 64, width: 200, height: 64 },
            PixelRect { x: 0, y: 128, width: 200, height: 2 },
        ]);
        let mut now = before.clone();
        // Pixels in squares (1, 0) and (2, 0), and in the last, narrow one.
        for (x, y) in [(70u32, 3u32), (130, 60), (199, 129)] {
            now[((y * width + x) * 4) as usize] = 255;
        }
        assert_eq!(changed(Some(&before), &now, width, height), vec![PixelRect { x: 64, y: 0, width: 128, height: 64 }, PixelRect { x: 192, y: 128, width: 8, height: 2 }]);
        let encoded = png(&now, width, PixelRect { x: 64, y: 0, width: 128, height: 64 });
        let big = vec![0u8; 300 * 300 * 4];
        let rows = changed(None, &big, 300, 300);
        assert_eq!(rows.len(), 5);
        // Raw: every run cut into its squares, each one 64x64 at most.
        let cut = squares(&rows);
        assert_eq!(cut.len(), 25);
        assert!(cut.iter().all(|rect| rect.width <= SQUARE && rect.height <= SQUARE));
        assert_eq!(cut[4], PixelRect { x: 256, y: 0, width: 44, height: 64 });
        assert_eq!(super::rows(&big, 300, cut[4]).len(), 44 * 64 * 4);
        assert_eq!(encode(&big, 300, rows.clone()).iter().map(|(rect, _)| *rect).collect::<Vec<_>>(), rows, "in order, from any thread");
        // A big picture, compared on several threads: the same rects, in order.
        let (width, height) = (1000u32, 700u32);
        let before = vec![0u8; (width * height * 4) as usize];
        let mut now = before.clone();
        for (x, y) in [(5u32, 5u32), (640, 300), (999, 699), (70, 640)] {
            now[((y * width + x) * 4 + 1) as usize] = 9;
        }
        let bands = height.div_ceil(SQUARE);
        assert_eq!(changed(Some(&before), &now, width, height), changed_rows(Some(&before), &now, width, height, 0, bands));
        assert_eq!(changed(Some(&before), &now, width, height).len(), 4);
        let decoder = png::Decoder::new(std::io::Cursor::new(encoded));
        let reader = decoder.read_info().unwrap();
        assert_eq!((reader.info().width, reader.info().height), (128, 64));
    }
}
