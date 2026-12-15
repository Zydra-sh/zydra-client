// SPDX-License-Identifier: AGPL-3.0-only
//! The camera: the offsets the desktop eases towards when focus moves, and
//! the edge bounce when it cannot. From the guest's `window_manager/desktop.rs`
//! (`horizontal_target`, `vertical_target`, `EdgeBounce`) and the tweens it
//! uses (`animation::{Tween, Pulse}`).
//!
//! The scene moves in whole cells and a client sees at most one frame per
//! [`FRAME_INTERVAL`], so motion is front-loaded: the curve leaves fast and
//! settles softly (ease-out), and the first frame after the input already
//! shows a step of the motion.

use std::time::{Duration, Instant};

use zydra_desktop_paint::cells::cell_pixels;

use crate::AppSize;
use crate::geometry::{Placed, Viewport, signed};
use crate::plane::Plane;

/// The desktop's frame pace (the guest's `ui::FRAME_INTERVAL`).
pub const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// How long a move between two positions takes.
pub const MOVE_DURATION: Duration = Duration::from_millis(150);

/// Cubic ease-out: leaves at three times the mean speed and stops softly.
pub fn ease_out(t: f64) -> f64 {
    let rest = 1.0 - t.clamp(0.0, 1.0);
    1.0 - rest * rest * rest
}

/// The `t` at which [`ease_out`] reaches `progress`.
pub fn ease_out_inverse(progress: f64) -> f64 {
    1.0 - (1.0 - progress.clamp(0.0, 1.0)).cbrt()
}

/// Smoothstep ease-in-out, for a return to rest that neither jerks away
/// nor lands hard. Its peak speed is 1.5 times the mean, so whole-cell
/// steps stay evenly spaced.
pub fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A position moving to a target along [`ease_out`] over [`MOVE_DURATION`].
/// Sampling is time based: a sparse tick lands where frequent ones would.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tween {
    pub position: f64,
    pub target: f64,
    start: f64,
    began: Option<Instant>,
}

impl Tween {
    pub const fn settled(position: f64) -> Self {
        Self { position, target: position, start: position, began: None }
    }

    pub fn snap(&mut self, target: f64) {
        *self = Self::settled(target);
    }

    /// Starts towards `target` from the presented position. The clock
    /// starts one frame early, so the frame drawn for the input already moves.
    pub fn retarget(&mut self, target: f64, now: Instant) {
        if target == self.target {
            return;
        }
        self.start = self.position;
        self.target = target;
        self.began = Some(now.checked_sub(FRAME_INTERVAL).unwrap_or(now));
    }

    pub fn tick(&mut self, now: Instant) {
        let Some(began) = self.began else {
            return;
        };
        let elapsed = now.saturating_duration_since(began);
        if elapsed >= MOVE_DURATION {
            self.snap(self.target);
            return;
        }
        let t = elapsed.as_secs_f64() / MOVE_DURATION.as_secs_f64();
        self.position = self.start + (self.target - self.start) * ease_out(t);
    }

    pub fn is_moving(self) -> bool {
        self.position != self.target
    }
}

/// A nudge out and back to rest: out along [`ease_out`] in `RISE`, back
/// along [`ease_in_out`] by `DURATION`. `offset` runs from -1 to 1 (the
/// side times the share of the peak); the user scales it to whole cells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pulse {
    direction: f64,
    began: Option<Instant>,
    pub offset: f64,
}

impl Pulse {
    pub const RISE: Duration = Duration::from_millis(60);
    pub const DURATION: Duration = Duration::from_millis(220);

    pub const fn rest() -> Self {
        Self { direction: 0.0, began: None, offset: 0.0 }
    }

    /// Starts a pulse towards `direction`'s sign. A repeated nudge the same
    /// way continues from the offset it reached instead of dropping to zero.
    /// Like [`Tween::retarget`], the frame drawn for the input already moves.
    pub fn start(&mut self, direction: f64, now: Instant) {
        let direction = direction.signum();
        let reached = if self.direction == direction { self.offset.abs().min(1.0) } else { 0.0 };
        let lead = Self::RISE.mul_f64(ease_out_inverse(reached)).max(FRAME_INTERVAL.min(Self::RISE));
        self.direction = direction;
        self.began = Some(now.checked_sub(lead).unwrap_or(now));
        self.tick(now);
    }

    pub fn tick(&mut self, now: Instant) {
        let Some(began) = self.began else {
            return;
        };
        let elapsed = now.saturating_duration_since(began);
        if elapsed >= Self::DURATION {
            *self = Self::rest();
            return;
        }
        self.offset = self.direction * Self::magnitude(elapsed);
    }

    /// The pulse's share of its peak `elapsed` after it started: out along
    /// [`ease_out`] in `RISE`, back to 0 along [`ease_in_out`] by `DURATION`.
    pub fn magnitude(elapsed: Duration) -> f64 {
        if elapsed >= Self::DURATION {
            0.0
        } else if elapsed < Self::RISE {
            ease_out(elapsed.as_secs_f64() / Self::RISE.as_secs_f64())
        } else {
            let t = (elapsed - Self::RISE).as_secs_f64() / (Self::DURATION - Self::RISE).as_secs_f64();
            1.0 - ease_in_out(t)
        }
    }

    pub fn is_moving(self) -> bool {
        self.began.is_some()
    }
}

/// Overscroll feedback towards an edge with no window: the view moves out
/// and springs back on its own ([`Pulse`]). The scene moves in whole cells,
/// so the peak is `PEAK_PIXELS` rounded to cells but never less than
/// `MIN_PEAK_CELLS`: one cell out and back is two frames, which reads as a
/// 10 fps jerk (measured in round 6).
#[derive(Clone, Copy, Debug, PartialEq)]
struct EdgeBounce(Pulse);

impl EdgeBounce {
    const PEAK_PIXELS: f64 = 28.0;
    const MIN_PEAK_CELLS: f64 = 2.0;

    const fn rest() -> Self {
        Self(Pulse::rest())
    }

    /// The offset in cells of `cell` pixels each.
    fn cells(self, cell: u32) -> f64 {
        let peak = (Self::PEAK_PIXELS / f64::from(cell.max(1))).round().max(Self::MIN_PEAK_CELLS);
        self.0.offset * peak
    }
}

/// The presented offsets and their motion: a tween per axis and an edge
/// bounce per axis, as the guest's `Desktop` keeps them.
#[derive(Clone, Debug, PartialEq)]
pub struct Camera {
    horizontal: Tween,
    vertical: Tween,
    bounce_x: EdgeBounce,
    bounce_y: EdgeBounce,
    reduced_motion: bool,
}

impl Default for Camera {
    fn default() -> Self {
        Self::settled(0.0, 0.0)
    }
}

impl Camera {
    /// At rest on these offsets.
    pub fn settled(horizontal: f64, vertical: f64) -> Self {
        Self {
            horizontal: Tween::settled(horizontal),
            vertical: Tween::settled(vertical),
            bounce_x: EdgeBounce::rest(),
            bounce_y: EdgeBounce::rest(),
            reduced_motion: false,
        }
    }

    /// Eases towards new targets from where it is now; with reduced motion
    /// it jumps there.
    pub fn aim(&mut self, horizontal: f64, vertical: f64, now: Instant) {
        if self.reduced_motion {
            return self.snap(horizontal, vertical);
        }
        self.horizontal.retarget(horizontal, now);
        self.vertical.retarget(vertical, now);
    }

    /// Jumps to these offsets and stops any bounce: a resize, a first
    /// layout, a fullscreen switch.
    pub fn snap(&mut self, horizontal: f64, vertical: f64) {
        self.horizontal.snap(horizontal);
        self.vertical.snap(vertical);
        self.bounce_x = EdgeBounce::rest();
        self.bounce_y = EdgeBounce::rest();
    }

    /// Holds the view `shift` further down without motion before a new aim:
    /// a row that opened above the first moved every row down a stride, and
    /// the view moves with them so only the new aim shows.
    pub fn shift_vertical(&mut self, shift: f64) {
        if shift != 0.0 {
            self.vertical.snap(self.vertical.position + shift);
        }
    }

    /// Puts the horizontal view at `offset` at once (the guest's
    /// `hold_scroll`): a gap drag scrolls so the windows' far edges stay
    /// where they are.
    pub fn hold_horizontal(&mut self, offset: f64) {
        self.horizontal.snap(offset);
    }

    /// The bump at an edge focus could not cross (`vertical` picks the
    /// axis, `direction` the side); it springs back on its own. Reduced
    /// motion: an edge with no window simply does not move.
    pub fn bounce(&mut self, vertical: bool, direction: i8, now: Instant) {
        if self.reduced_motion {
            return;
        }
        let bounce = if vertical { &mut self.bounce_y } else { &mut self.bounce_x };
        bounce.0.start(f64::from(direction), now);
    }

    /// Reduced motion stops every move and bounce in flight and makes later
    /// aims jump.
    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
        if reduced {
            self.snap(self.horizontal.target, self.vertical.target);
        }
    }

    /// Advances to `now`; true while it still moves (the caller sends a
    /// scene per frame until then).
    pub fn step(&mut self, now: Instant) -> bool {
        self.horizontal.tick(now);
        self.vertical.tick(now);
        self.bounce_x.0.tick(now);
        self.bounce_y.0.tick(now);
        self.is_moving()
    }

    pub fn is_moving(&self) -> bool {
        self.horizontal.is_moving() || self.vertical.is_moving() || self.bounce_x.0.is_moving() || self.bounce_y.0.is_moving()
    }

    /// Where the tweens are, without the bounce.
    pub fn position(&self) -> (f64, f64) {
        (self.horizontal.position, self.vertical.position)
    }

    /// Where the tweens are going.
    pub fn target(&self) -> (f64, f64) {
        (self.horizontal.target, self.vertical.target)
    }

    /// The whole-cell offsets to place the scene at on a screen of `size`,
    /// the bounce included (the guest's `presented_offset`; the bounce's
    /// peak is in pixels, so it needs the cell size).
    pub fn offset(&self, size: AppSize) -> (f64, f64) {
        let (cell_width, cell_height) = cell_pixels(size);
        (
            (self.horizontal.position + self.bounce_x.cells(cell_width)).round(),
            (self.vertical.position + self.bounce_y.cells(cell_height)).round(),
        )
    }
}

/// Where the camera should be sideways for the active window (the focused
/// one when it is in the active row), moving as little as it can from
/// `current`; 0 when there is none. `placed` is the plane's scene at offset
/// 0 ([`crate::geometry::place`]). Tiling only: Cosmoja does not scroll
/// sideways.
pub fn horizontal_target<W: Copy + Eq, M>(plane: &Plane<W, M>, placed: &[Placed<W>], current: f64, size: AppSize) -> f64 {
    let Some(focused_id) = plane.active() else {
        return 0.0;
    };
    let Some(focus) = placed.iter().find(|window| window.id == focused_id) else {
        return 0.0;
    };
    Viewport::for_rows(plane.rows.len(), size).horizontal_target(&plane.rows[plane.active_row], focus.rect, current)
}

/// Where the camera should be vertically: the active row's top (Tiling).
pub fn vertical_target<W, M>(plane: &Plane<W, M>, size: AppSize) -> f64 {
    isize::try_from(plane.active_row)
        .unwrap_or(isize::MAX)
        .saturating_mul(signed(Viewport::for_rows(plane.rows.len(), size).row_stride)) as f64
}
