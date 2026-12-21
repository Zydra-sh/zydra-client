// SPDX-License-Identifier: AGPL-3.0-only
//! A pane's Kitty pictures (`graphics`) as pixel windows over the pane.
//! Pictures that touch go together: each group of them is one window the
//! size of the cells it covers, its pixels the pictures drawn in their
//! order over the pane's background. The scene lists each such window
//! right after its pane with `window_flags::OVERLAY`, so the client draws
//! it over the pane's text, Tiling or Cosmoja, and moves it with the pane.
//!
//! A worker thread draws the groups and encodes what changed since the
//! last picture of each (`pixels::Frame`); only the newest job waits while
//! the server sends one, as `embed` does.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Instant;

use super::graphics::Layer;
use super::pixels::{Frame, Sink};
use super::server::Event;

/// Cells, relative to the pane's content: left, top, width, height.
pub type Cells = (u16, u16, u16, u16);

/// One group of pictures for the worker to draw.
pub struct Group {
    pub handle: u32,
    pub rect: Cells,
    pub layers: Vec<Layer>,
}

struct Job {
    groups: Vec<Group>,
    cell: (u16, u16),
    background: [u8; 3],
}

/// What the worker drew: every group of the job, with its new pixels
/// (None: the same as the last picture the client holds).
pub struct Drawn {
    pub groups: Vec<(u32, Cells, Option<Frame>)>,
}

struct Shared {
    job: Mutex<Option<Job>>,
    wake: Condvar,
    /// The server sent the last pictures: the worker may draw the next.
    consumed: AtomicBool,
    /// The next pictures go whole.
    keyframe: AtomicBool,
    /// The client takes raw squares (`TILE_RGBA`).
    raw: AtomicBool,
    stop: AtomicBool,
}

/// An overlay the scene shows: its window handle, its cells and what the
/// client holds of its pixels.
pub struct Shown {
    pub handle: u32,
    pub rect: Cells,
    pub sink: Sink,
}

/// One pane's overlays.
pub struct Overlays {
    shared: Arc<Shared>,
    pub shown: Vec<Shown>,
    /// The state the last job drew (see `Window::overlay_state`).
    pub drawn_state: Option<u64>,
}

impl Overlays {
    /// Starts the worker for window `window`; `raw`: the client takes raw
    /// squares.
    pub fn new(window: u32, events: &Sender<Event>, raw: bool) -> Self {
        let shared = Arc::new(Shared { job: Mutex::new(None), wake: Condvar::new(), consumed: AtomicBool::new(true), keyframe: AtomicBool::new(true), raw: AtomicBool::new(raw), stop: AtomicBool::new(false) });
        {
            let (shared, events) = (shared.clone(), events.clone());
            thread::spawn(move || work(window, &shared, &events));
        }
        Self { shared, shown: Vec::new(), drawn_state: None }
    }

    /// Hands the worker the groups to draw; an older job not started goes.
    pub fn draw(&self, groups: Vec<Group>, cell: (u16, u16), background: [u8; 3]) {
        *self.shared.job.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(Job { groups, cell, background });
        self.shared.wake.notify_all();
    }

    /// Whether the client takes raw squares (`TILE_RGBA`).
    pub fn set_raw(&self, raw: bool) {
        self.shared.raw.store(raw, Ordering::Relaxed);
    }

    /// The server sent the worker's pictures: it may draw the next.
    pub fn consumed(&self) {
        self.shared.consumed.store(true, Ordering::Release);
        self.shared.wake.notify_all();
    }

    /// The client holds nothing (a new client, a resync): every picture
    /// goes whole again.
    pub fn resend(&mut self) {
        for shown in &mut self.shown {
            shown.sink = Sink::default();
        }
        self.drawn_state = None;
        self.shared.keyframe.store(true, Ordering::Relaxed);
    }

    /// The handle the overlay over `rect` keeps: the shown one it overlaps
    /// most and no other group took, else none.
    pub fn match_handle(&self, rect: Cells, taken: &[u32]) -> Option<u32> {
        let area = |a: Cells, b: Cells| {
            let width = (a.0 + a.2).min(b.0 + b.2).saturating_sub(a.0.max(b.0));
            let height = (a.1 + a.3).min(b.1 + b.3).saturating_sub(a.1.max(b.1));
            u32::from(width) * u32::from(height)
        };
        self.shown.iter().filter(|shown| !taken.contains(&shown.handle)).map(|shown| (area(shown.rect, rect), shown.handle)).filter(|(area, _)| *area > 0).max().map(|(_, handle)| handle)
    }
}

impl Drop for Overlays {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }
}

/// The groups `layers` make: pictures whose cells overlap are one group;
/// each group's cells (cut to `size`, the pane's cells) and its pictures.
pub fn groups(layers: Vec<Layer>, cell: (u16, u16), size: (u16, u16)) -> Vec<(Cells, Vec<Layer>)> {
    let (cw, ch) = (i64::from(cell.0.max(1)), i64::from(cell.1.max(1)));
    let mut groups: Vec<((i64, i64, i64, i64), Vec<Layer>)> = Vec::new();
    for layer in layers {
        let Some((left, top, right, bottom)) = layer.covered() else { continue };
        let mut cells = (left.div_euclid(cw), top.div_euclid(ch), (right + cw - 1).div_euclid(cw), (bottom + ch - 1).div_euclid(ch));
        cells = (cells.0.max(0), cells.1.max(0), cells.2.min(i64::from(size.0)), cells.3.min(i64::from(size.1)));
        if cells.0 >= cells.2 || cells.1 >= cells.3 {
            continue;
        }
        let mut members = vec![layer];
        // Join every group it overlaps, until none is left to join.
        loop {
            let Some(at) = groups.iter().position(|(other, _)| other.0 < cells.2 && cells.0 < other.2 && other.1 < cells.3 && cells.1 < other.3) else { break };
            let (other, layers) = groups.remove(at);
            cells = (cells.0.min(other.0), cells.1.min(other.1), cells.2.max(other.2), cells.3.max(other.3));
            let mut joined = layers;
            joined.append(&mut members);
            members = joined;
        }
        groups.push((cells, members));
    }
    groups
        .into_iter()
        .map(|((left, top, right, bottom), mut layers)| {
            layers.sort_by_key(|layer| (layer.z, layer.order));
            ((left as u16, top as u16, (right - left) as u16, (bottom - top) as u16), layers)
        })
        .collect()
}

/// Draws `layers` into a picture of `rect`'s cells over `background`.
pub fn compose(rect: Cells, layers: &[Layer], cell: (u16, u16), background: [u8; 3]) -> (u32, u32, Vec<u8>) {
    let (cw, ch) = (u32::from(cell.0.max(1)), u32::from(cell.1.max(1)));
    let (width, height) = (u32::from(rect.2) * cw, u32::from(rect.3) * ch);
    let origin = (i64::from(rect.0) * i64::from(cw), i64::from(rect.1) * i64::from(ch));
    let mut canvas = [background[0], background[1], background[2], u8::MAX].repeat(width as usize * height as usize);
    let stride = width as usize * 4;
    for layer in layers {
        let Some((left, top, right, bottom)) = layer.covered() else { continue };
        let (left, top) = ((left - origin.0).max(0), (top - origin.1).max(0));
        let (right, bottom) = ((right - origin.0).min(i64::from(width)), (bottom - origin.1).min(i64::from(height)));
        if left >= right || top >= bottom {
            continue;
        }
        let picture = &layer.picture;
        let (sx, sy, sw, sh) = layer.source;
        let (dx, dy, dw, dh) = (layer.dest.0 - origin.0, layer.dest.1 - origin.1, i64::from(layer.dest.2.max(1)), i64::from(layer.dest.3.max(1)));
        let exact = i64::from(sw) == dw && i64::from(sh) == dh;
        let source_stride = picture.width as usize * 4;
        // One to one and opaque: rows copy as they are.
        if exact && picture.opaque && sx as i64 + (left - dx) >= 0 && sy as i64 + (top - dy) >= 0 && sx as i64 + (right - dx) <= i64::from(picture.width) && sy as i64 + (bottom - dy) <= i64::from(picture.height) {
            let span = (right - left) as usize * 4;
            for y in top..bottom {
                let from = (sy as i64 + y - dy) as usize * source_stride + (sx as i64 + left - dx) as usize * 4;
                let to = y as usize * stride + left as usize * 4;
                canvas[to..to + span].copy_from_slice(&picture.rgba[from..from + span]);
            }
            continue;
        }
        for y in top..bottom {
            let source_y = sy as i64 + if exact { y - dy } else { (y - dy) * i64::from(sh) / dh };
            let source_row = source_y.clamp(0, i64::from(picture.height) - 1) as usize * source_stride;
            let row = y as usize * stride;
            for x in left..right {
                let source_x = sx as i64 + if exact { x - dx } else { (x - dx) * i64::from(sw) / dw };
                let at = source_row + source_x.clamp(0, i64::from(picture.width) - 1) as usize * 4;
                let Some(pixel) = picture.rgba.get(at..at + 4) else { continue };
                let out = &mut canvas[row + x as usize * 4..row + x as usize * 4 + 4];
                match pixel[3] {
                    u8::MAX => out.copy_from_slice(pixel),
                    0 => {}
                    alpha => {
                        let (a, keep) = (u32::from(alpha), 255 - u32::from(alpha));
                        for channel in 0..3 {
                            out[channel] = ((u32::from(pixel[channel]) * a + u32::from(out[channel]) * keep + 127) / 255) as u8;
                        }
                    }
                }
            }
        }
    }
    (width, height, canvas)
}

fn work(window: u32, shared: &Shared, events: &Sender<Event>) {
    let mut last: HashMap<u32, (u32, u32, Vec<u8>)> = HashMap::new();
    loop {
        let job = {
            let mut slot = shared.job.lock().unwrap_or_else(|poison| poison.into_inner());
            loop {
                if shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                if shared.consumed.load(Ordering::Acquire)
                    && let Some(job) = slot.take()
                {
                    break job;
                }
                slot = shared.wake.wait(slot).unwrap_or_else(|poison| poison.into_inner());
            }
        };
        shared.consumed.store(false, Ordering::Release);
        if shared.keyframe.swap(false, Ordering::Relaxed) {
            last.clear();
        }
        let grabbed = Instant::now();
        let mut drawn = Vec::with_capacity(job.groups.len());
        let mut kept = HashMap::new();
        for group in job.groups {
            let (width, height, canvas) = compose(group.rect, &group.layers, job.cell, job.background);
            let before = last.remove(&group.handle).filter(|(w, h, _)| (*w, *h) == (width, height));
            let frame = Frame::of(before.as_ref().map(|(_, _, pixels)| pixels.as_slice()), &canvas, width, height, grabbed, super::pixels::Carry::raw(shared.raw.load(Ordering::Relaxed)));
            kept.insert(group.handle, (width, height, canvas));
            drawn.push((group.handle, group.rect, frame));
        }
        last = kept;
        if events.send(Event::Overlay(window, Drawn { groups: drawn })).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::graphics::Picture;

    fn layer(dest: (i64, i64, u32, u32), color: u8, order: u64) -> Layer {
        let picture = Picture::new(dest.2, dest.3, [color, color, color, 255].repeat(dest.2 as usize * dest.3 as usize).into());
        Layer { picture, source: (0, 0, dest.2, dest.3), dest, clip: (0, 0, 800, 480), z: 0, order }
    }

    /// Pictures that overlap are one window; one apart is another; a
    /// later picture draws over an earlier one.
    #[test]
    fn overlapping_pictures_share_a_window() {
        let layers = vec![layer((0, 0, 30, 40), 10, 1), layer((15, 20, 30, 40), 20, 2), layer((200, 200, 10, 20), 30, 3)];
        let mut found = groups(layers, (10, 20), (80, 24));
        found.sort_by_key(|(rect, _)| *rect);
        assert_eq!(found.iter().map(|(rect, layers)| (*rect, layers.len())).collect::<Vec<_>>(), [((0, 0, 5, 3), 2), ((20, 10, 1, 1), 1)]);
        let (width, height, canvas) = compose(found[0].0, &found[0].1, (10, 20), [1, 2, 3]);
        assert_eq!((width, height), (50, 60));
        let at = |x: usize, y: usize| canvas[(y * width as usize + x) * 4];
        assert_eq!((at(0, 0), at(20, 30), at(49, 0)), (10, 20, 1), "the later picture on top, the background where none");
    }
}
