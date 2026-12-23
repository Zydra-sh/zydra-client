// SPDX-License-Identifier: AGPL-3.0-only
//! The top-left hot corner (owner, 2026-12-21: "the acp side bar should
//! also pop up when u push ur cursor strongly to the top left, in a
//! gnome-like way"). GNOME puts a pressure barrier in the corner; a
//! terminal reports only where the pointer is, and nothing once the screen
//! edge stops it. So the push is read from the way in: the pointer reaches
//! the corner's cell having covered [`PUSH_COLS`] toward it in the last
//! [`WINDOW`]. A pointer that drifts in or rests there covers too little;
//! one fire per visit, until the pointer leaves the corner's neighbourhood.
//! A report with a button down (a press, a drag, a release) forgets the
//! way in, so a drag into the corner never fires and a click on what sits
//! there stays a click.

/// How far back the way in counts.
pub const WINDOW: core::time::Duration = core::time::Duration::from_millis(120);
/// The way in a push covers within [`WINDOW`], in columns; a row counts as
/// [`ROW_COLS`] columns (a cell is about twice as tall as wide). About
/// 700 px/s at a 10 px column: a flick, not a pointer slowing onto a
/// target.
pub const PUSH_COLS: f32 = 8.0;
/// Columns one row counts for.
pub const ROW_COLS: f32 = 2.0;
/// The corner: the first cell.
const ZONE: (f32, f32) = (1.0, 1.0);
/// The pointer must get this far out (columns or rows) before the next
/// push fires again.
const REARM: (f32, f32) = (3.0, 2.0);
/// Reports kept: more than a 1000 Hz mouse sends in [`WINDOW`] is never
/// needed, the oldest kept still bounds the way in.
const KEPT: usize = 32;

#[derive(Clone, Copy, Debug)]
struct Seen {
    at: core::time::Duration,
    col: f32,
    row: f32,
}

/// Reads pointer reports and says when one is a push into the top-left
/// corner. Positions are zero-based fractional cells (x = column).
#[derive(Clone, Debug)]
pub struct HotCorner {
    recent: alloc::collections::VecDeque<Seen>,
    /// The pointer left the corner since it last fired.
    armed: bool,
}

impl Default for HotCorner {
    fn default() -> Self {
        Self { recent: alloc::collections::VecDeque::new(), armed: true }
    }
}

impl HotCorner {
    /// A pointer report at `at` (any fixed origin, never going back), with
    /// `held` when a button is involved. True when it is the push.
    pub fn pointer(&mut self, at: core::time::Duration, col: f32, row: f32, held: bool) -> bool {
        if held {
            self.recent.clear();
            return false;
        }
        while self.recent.front().is_some_and(|seen| at.saturating_sub(seen.at) > WINDOW) || self.recent.len() >= KEPT {
            self.recent.pop_front();
        }
        self.recent.push_back(Seen { at, col, row });
        if col >= ZONE.0 || row >= ZONE.1 {
            if col >= REARM.0 || row >= REARM.1 {
                self.armed = true;
            }
            return false;
        }
        let Some(from) = self.recent.front().copied() else { return false };
        let covered = (from.col - col).max(0.0) + (from.row - row).max(0.0) * ROW_COLS;
        if !self.armed || covered < PUSH_COLS {
            return false;
        }
        self.armed = false;
        self.recent.clear();
        true
    }

    /// Forgets the way in, e.g. when another owner had the pointer.
    pub fn reset(&mut self) {
        self.recent.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;
    use core::time::Duration;

    /// Feeds a path of (ms, col, row) with no button; the reports that fired.
    fn run(corner: &mut HotCorner, path: &[(u64, f32, f32)]) -> Vec<u64> {
        path.iter().filter(|&&(ms, col, row)| corner.pointer(Duration::from_millis(ms), col, row, false)).map(|&(ms, _, _)| ms).collect()
    }

    /// A fling from (`col`, `row`) to the corner's cell starting at `start`
    /// ms, one report every 8 ms over `ms`.
    fn fling(start: u64, col: f32, row: f32, ms: u64) -> Vec<(u64, f32, f32)> {
        let steps = ms / 8;
        (0..=steps)
            .map(|step| {
                let left = 1.0 - step as f32 / steps as f32;
                (start + step * 8, 0.5 + (col - 0.5) * left, 0.5 + (row - 0.5) * left)
            })
            .collect()
    }

    #[test]
    fn a_fast_push_fires_once_on_reaching_the_corner() {
        let mut corner = HotCorner::default();
        let mut path = fling(0, 60.0, 20.0, 96);
        // It keeps pushing: the screen edge holds the pointer in the cell.
        path.extend([(110, 0.2, 0.3), (130, 0.0, 0.0), (150, 0.0, 0.0)]);
        assert_eq!(run(&mut corner, &path), [96]);
    }

    #[test]
    fn a_push_along_the_top_edge_fires() {
        let mut corner = HotCorner::default();
        let path: Vec<_> = (0..=10).map(|step| (step * 10, 30.5 - step as f32 * 3.0, 0.5)).collect();
        assert_eq!(run(&mut corner, &path), [100]);
    }

    #[test]
    fn a_slow_drift_into_the_corner_does_not_fire() {
        let mut corner = HotCorner::default();
        // 12 columns and 6 rows in two seconds.
        let path: Vec<_> = (0..=100).map(|step| (step * 20, 12.5 - step as f32 * 0.12, 6.5 - step as f32 * 0.06)).collect();
        assert_eq!(run(&mut corner, &path), [] as [u64; 0]);
    }

    #[test]
    fn a_pointer_slowing_onto_the_corner_does_not_fire() {
        let mut corner = HotCorner::default();
        // Fast from afar, then the last 300 ms ease the final cells in.
        let mut path = fling(0, 80.0, 30.0, 200);
        for point in &mut path {
            point.1 += 4.0;
            point.2 += 2.0;
        }
        path.extend((1..=10).map(|step| (200 + step * 30, 4.5 - step as f32 * 0.4, 2.5 - step as f32 * 0.2)));
        assert_eq!(run(&mut corner, &path), [] as [u64; 0]);
    }

    #[test]
    fn resting_in_the_corner_and_jittering_there_does_not_fire_again() {
        let mut corner = HotCorner::default();
        assert_eq!(run(&mut corner, &fling(0, 40.0, 12.0, 80)), [80]);
        // A second later, small moves inside the corner and just out of it.
        let jitter = [(1000, 0.5, 0.5), (1010, 1.5, 0.5), (1020, 0.5, 0.5), (1030, 2.5, 1.5), (1040, 0.5, 0.5)];
        assert_eq!(run(&mut corner, &jitter), [] as [u64; 0]);
        // Even a fast run back in from inside the neighbourhood.
        assert_eq!(run(&mut corner, &fling(1100, 2.5, 1.5, 16)), [] as [u64; 0]);
    }

    #[test]
    fn leaving_and_pushing_again_fires_again() {
        let mut corner = HotCorner::default();
        assert_eq!(run(&mut corner, &fling(0, 40.0, 12.0, 80)), [80]);
        let out = [(400, 10.5, 5.5), (500, 30.5, 10.5)];
        assert_eq!(run(&mut corner, &out), [] as [u64; 0]);
        assert_eq!(run(&mut corner, &fling(1000, 30.0, 10.0, 64)), [1064]);
    }

    #[test]
    fn a_held_button_never_fires() {
        let mut corner = HotCorner::default();
        // A drag into the corner.
        for &(ms, col, row) in &fling(0, 60.0, 20.0, 96) {
            assert!(!corner.pointer(Duration::from_millis(ms), col, row, true), "drag at {ms}");
        }
        // Its release, then the pointer moving on in the corner.
        assert!(!corner.pointer(Duration::from_millis(100), 0.5, 0.5, true));
        assert_eq!(run(&mut corner, &[(110, 0.3, 0.4), (120, 0.1, 0.1)]), [] as [u64; 0]);
        // A press partway in forgets the way in before it.
        let mut path = fling(1000, 60.0, 20.0, 96);
        path.insert(0, (900, 80.5, 30.5));
        let (first, rest) = path.split_at(path.len() - 1);
        run(&mut corner, first);
        assert!(!corner.pointer(Duration::from_millis(1090), 1.5, 1.5, true), "a click near the corner");
        assert_eq!(run(&mut corner, rest), [] as [u64; 0]);
    }

    #[test]
    fn a_jump_after_resting_counts_only_the_window() {
        let mut corner = HotCorner::default();
        // Rested at (5, 3) a second, then one report in the corner: the
        // way in is unknown, so no push.
        assert_eq!(run(&mut corner, &[(0, 5.5, 3.5), (1000, 0.5, 0.5)]), [] as [u64; 0]);
    }
}
