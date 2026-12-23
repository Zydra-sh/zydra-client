// SPDX-License-Identifier: AGPL-3.0-only
//! Motion for a `RICH_SCENE` desktop under Tiling. The scene holds where
//! windows come to rest; on a change that animates (`Motion::Animate`: a
//! focus move that pans the strip, a window opening, closing or moving, a
//! row change) every window whose place moved eases from where it was
//! drawn to its new place, as the SSH compositor eases its camera:
//! `zydra-layout`'s [`Tween`], cubic ease-out over 150 ms, sampled each
//! frame (16 ms). A snapshot, a resize or reduced motion lands at once.
//!
//! The overview opening or closing zooms ([`Zoom`]): every window goes
//! between its tile on the desktop and its card in the grid along the same
//! curve over the web app's `--zoom`, 180 ms. The SSH compositor shows the
//! grid at once; reduced motion or a snapshot does here too.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use zydra_layout::camera::{FRAME_INTERVAL, Pulse, Tween, ease_out};
use zydra_proto::Rect;
use zydra_proto::client::SceneChange;
use zydra_proto::cosmoja::LayoutMode;
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{Edge, Motion, Overview, Place, Window};

#[derive(Debug, Default)]
pub struct Slides {
    /// Each moving window's drawn offset from its place, in cells, easing
    /// to zero.
    moving: HashMap<u32, (Tween, Tween)>,
    /// Each window's place origin when the scene last changed.
    places: HashMap<u32, (i32, i32)>,
    /// When the next step is due, while anything moves.
    next: Option<Instant>,
    /// The edge bounce: the nudge, whether it is vertical, and its peak in
    /// cells.
    bounce: Option<(Pulse, bool, f64)>,
    /// The overview's zoom while it runs.
    zoom: Option<Zoom>,
    /// The overview as the last change left it: open (with its selection)
    /// or not.
    overview: Option<Overview>,
}

/// How long the overview's zoom takes (the web app's `--zoom`).
pub const ZOOM_DURATION: Duration = Duration::from_millis(180);

/// The overview's zoom: the windows between their tiles on the desktop and
/// their cards in the grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    /// Into the grid (the overview opened), or back to the desktop.
    pub opening: bool,
    /// The overview whose grid the cards are in: the open one, or the one
    /// that closed.
    pub overview: Overview,
    began: Instant,
    /// How far the windows are from their tiles to their cards, 0 to 1.
    progress: f64,
}

impl Zoom {
    /// How far the windows are from their tiles on the desktop (0) to
    /// their cards (1).
    pub fn progress(&self) -> f64 {
        self.progress
    }

    fn step(&mut self, now: Instant) {
        let eased = ease_out(now.saturating_duration_since(self.began).as_secs_f64() / ZOOM_DURATION.as_secs_f64());
        self.progress = if self.opening { eased } else { 1.0 - eased };
    }

    fn done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.began) >= ZOOM_DURATION
    }
}

/// The edge bounce's peak, as the guest's `EdgeBounce`: 28 px, at least two
/// cells.
const BOUNCE_PEAK_PIXELS: f64 = 28.0;
const BOUNCE_MIN_CELLS: f64 = 2.0;

impl Slides {
    /// The scene changed (`change`): windows that moved start easing from
    /// where they were drawn, unless the change lands at once.
    pub fn change(&mut self, change: &SceneChange, mirror: &Mirror, now: Instant) {
        let Some(scene) = mirror.scene() else { return };
        let overview = mirror.rich().and_then(|rich| rich.overview);
        let zooms = !change.snapshot && mirror.rich().is_some_and(|rich| !rich.reduced_motion);
        match (self.overview, overview) {
            (None, Some(open)) if zooms => self.zoom = Some(Zoom { opening: true, overview: open, began: now, progress: 0.0 }),
            (Some(was), None) if zooms => self.zoom = Some(Zoom { opening: false, overview: was, began: now, progress: 1.0 }),
            (Some(_), Some(open)) => {
                // The selection moved while the grid zooms in: the grid pans with it.
                if let Some(zoom) = self.zoom.as_mut().filter(|zoom| zoom.opening) {
                    zoom.overview = open;
                }
            }
            (None, None) => {}
            _ => self.zoom = None,
        }
        self.overview = overview;
        if let Some(zoom) = &mut self.zoom {
            zoom.step(now);
        }
        // Back from the overview, the zoom takes every window to its place.
        let still = change.motion == Motion::Snap
            || self.zoom.is_some()
            || mirror.rich().is_none_or(|rich| rich.reduced_motion || rich.overview.is_some())
            || mirror.cosmoja().is_some_and(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA);
        let places: HashMap<u32, (i32, i32)> = scene.windows.iter().map(|window| (window.handle, (window.place.rect.left, window.place.rect.top))).collect();
        if still {
            self.moving.clear();
        } else {
            for (handle, &(left, top)) in &places {
                let Some(&(was_left, was_top)) = self.places.get(handle) else { continue };
                if (was_left, was_top) == (left, top) {
                    continue;
                }
                // From where it shows now: its old place plus what was left
                // of a slide still under way.
                let (x, y) = self.moving.get(handle).map_or((0.0, 0.0), |(x, y)| (x.position, y.position));
                let mut slide = (Tween::settled(x + f64::from(was_left - left)), Tween::settled(y + f64::from(was_top - top)));
                slide.0.retarget(0.0, now);
                slide.1.retarget(0.0, now);
                slide.0.tick(now);
                slide.1.tick(now);
                self.moving.insert(*handle, slide);
            }
            self.moving.retain(|handle, _| places.contains_key(handle));
        }
        self.places = places;
        // A move towards an edge with nothing there: the view nudges that
        // way and springs back, as the SSH desktop's camera does.
        if let Some(edge) = change.bounce.filter(|_| mirror.rich().is_some_and(|rich| !rich.reduced_motion)) {
            let (vertical, direction) = match edge {
                Edge::Left => (false, -1.0),
                Edge::Right => (false, 1.0),
                Edge::Top => (true, -1.0),
                Edge::Bottom => (true, 1.0),
            };
            let cell = if vertical { scene.screen.cell_height } else { scene.screen.cell_width };
            let cell = if cell == 0 { if vertical { 20.0 } else { 10.0 } } else { f64::from(cell) };
            let peak = (BOUNCE_PEAK_PIXELS / cell).round().max(BOUNCE_MIN_CELLS);
            let mut pulse = match self.bounce {
                Some((pulse, held, _)) if held == vertical => pulse,
                _ => Pulse::rest(),
            };
            pulse.start(direction, now);
            self.bounce = Some((pulse, vertical, peak));
        }
        self.next = self.moves().then(|| now + FRAME_INTERVAL);
    }

    fn moves(&self) -> bool {
        !self.moving.is_empty() || self.bounce.is_some() || self.zoom.is_some()
    }

    /// One step of every slide.
    pub fn tick(&mut self, now: Instant) {
        for (x, y) in self.moving.values_mut() {
            x.tick(now);
            y.tick(now);
        }
        self.moving.retain(|_, (x, y)| x.is_moving() || y.is_moving());
        if let Some((pulse, _, _)) = &mut self.bounce {
            pulse.tick(now);
            if pulse.offset == 0.0 {
                self.bounce = None;
            }
        }
        if let Some(zoom) = &mut self.zoom {
            zoom.step(now);
        }
        self.zoom = self.zoom.filter(|zoom| !zoom.done(now));
        self.next = self.moves().then(|| now + FRAME_INTERVAL);
    }

    /// The overview's zoom, while it runs.
    pub fn zoom(&self) -> Option<Zoom> {
        self.zoom
    }

    /// When the next step is due.
    pub fn deadline(&self) -> Option<Instant> {
        self.next
    }

    /// Window `handle`'s drawn offset from its place, in whole cells.
    pub fn offset(&self, handle: u32) -> (i32, i32) {
        let (x, y) = self.moving.get(&handle).map_or((0.0, 0.0), |(x, y)| (x.position, y.position));
        // The camera nudges towards the edge, so the windows go the other way.
        let (bx, by) = match self.bounce {
            Some((pulse, false, peak)) => (-pulse.offset * peak, 0.0),
            Some((pulse, true, peak)) => (0.0, -pulse.offset * peak),
            None => (0.0, 0.0),
        };
        ((x + bx).round() as i32, (y + by).round() as i32)
    }

    /// `window` where it is drawn now: its place moved by its offset.
    pub fn shown(&self, window: &Window) -> Option<Window> {
        let (dx, dy) = self.offset(window.handle);
        if (dx, dy) == (0, 0) {
            return None;
        }
        let mut shown = window.clone();
        shift(&mut shown.place, dx, dy);
        Some(shown)
    }
}

fn shift(place: &mut Place, dx: i32, dy: i32) {
    let moved = |rect: Rect| Rect { left: rect.left + dx, top: rect.top + dy, ..rect };
    place.rect = moved(place.rect);
    if let Some(chrome) = &mut place.chrome {
        chrome.tile = moved(chrome.tile);
    }
}
