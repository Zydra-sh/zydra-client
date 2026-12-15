// SPDX-License-Identifier: AGPL-3.0-only
//! The camera tests moved from the guest's `animation.rs` (the tweens) and
//! `window_manager/desktop.rs` (the edge bounce), assertions unchanged.

use std::time::{Duration, Instant};

use zydra_layout::camera::{MOVE_DURATION, Pulse, Tween, ease_in_out, ease_out, ease_out_inverse};
use zydra_layout::{AppSize, Camera};

#[test]
fn curves_run_from_zero_to_one_and_ease_out_is_front_loaded() {
    for curve in [ease_out, ease_in_out] {
        assert_eq!(curve(0.0), 0.0);
        assert_eq!(curve(1.0), 1.0);
        let mut previous = 0.0;
        for step in 1..=100 {
            let value = curve(f64::from(step) / 100.0);
            assert!(value > previous, "rising at {step}");
            previous = value;
        }
    }
    // More than half the way after a fifth of the time.
    assert!(ease_out(0.2) > 0.48);
    assert!((ease_out(ease_out_inverse(0.37)) - 0.37).abs() < 1e-9);
}

#[test]
fn a_move_shows_progress_on_its_first_frame_and_lands_in_time() {
    let start = Instant::now();
    let mut motion = Tween::settled(0.0);
    motion.retarget(100.0, start);
    motion.tick(start);
    assert!(motion.position > 25.0, "the first frame moved {}", motion.position);
    let mut frequent = motion;
    let mut sparse = motion;
    for elapsed in [10, 30, 60, 90] {
        frequent.tick(start + Duration::from_millis(elapsed));
    }
    sparse.tick(start + Duration::from_millis(90));
    assert_eq!(frequent.position, sparse.position);
    let presented = sparse.position;
    sparse.retarget(-50.0, start + Duration::from_millis(90));
    assert_eq!(sparse.position, presented, "a retarget starts where the view is");
    sparse.tick(start + Duration::from_millis(90) + MOVE_DURATION);
    assert_eq!(sparse.position, -50.0);
    assert!(!sparse.is_moving());
}

#[test]
fn a_pulse_rises_returns_and_rests() {
    let start = Instant::now();
    for direction in [1.0, -1.0] {
        let mut pulse = Pulse::rest();
        pulse.start(direction, start);
        assert!(pulse.is_moving());
        assert!(pulse.offset * direction > 0.5, "the first frame is already out");
        let mut previous = pulse.offset * direction;
        for elapsed in [10, 25, 44] {
            pulse.tick(start + Duration::from_millis(elapsed));
            let magnitude = pulse.offset * direction;
            assert!(magnitude > previous, "rising at {elapsed} ms");
            previous = magnitude;
        }
        for elapsed in [60, 100, 150, 200, 219] {
            pulse.tick(start + Duration::from_millis(elapsed));
            let magnitude = pulse.offset * direction;
            assert!((0.0..=previous).contains(&magnitude), "returning at {elapsed} ms");
            previous = magnitude;
        }
        pulse.tick(start + Pulse::DURATION);
        assert_eq!(pulse.offset, 0.0);
        assert!(!pulse.is_moving());
    }
    // A repeated nudge continues from the offset it reached.
    let mut repeated = Pulse::rest();
    repeated.start(1.0, start);
    repeated.tick(start + Duration::from_millis(120));
    let reached = repeated.offset;
    repeated.start(1.0, start + Duration::from_millis(120));
    assert!(repeated.offset >= reached - 1e-3);
    repeated.tick(start + Duration::from_millis(120) + Pulse::DURATION);
    assert_eq!(repeated.offset, 0.0);
}

/// What a 60 Hz client sees of an edge bounce: the presented offset at
/// every frame from the nudge until rest, consecutive repeats dropped
/// (an unchanged scene sends no frame).
fn bounce_frames(camera: &mut Camera, size: AppSize, vertical: bool, direction: i8) -> Vec<(isize, isize)> {
    let presented = |camera: &Camera| {
        let (x, y) = camera.offset(size);
        (x as isize, y as isize)
    };
    let start = Instant::now();
    camera.bounce(vertical, direction, start);
    let mut frames = vec![presented(camera)];
    let mut frame = 0;
    while camera.is_moving() {
        frame += 1;
        assert!(frame < 60, "the bounce never rested");
        camera.step(start + Duration::from_secs_f64(f64::from(frame) / 60.0));
        if frames.last() != Some(&presented(camera)) {
            frames.push(presented(camera));
        }
    }
    frames
}

#[test]
fn edge_bounce_shows_several_frames_out_and_back_in_whole_cells() {
    // 9x20 px cells, the harness's Kitty; and the fallback 8x16.
    for (pixel_width, pixel_height, peak) in [(720, 480, (3, 2)), (0, 0, (4, 2))] {
        let size = AppSize { cols: 80, rows: 24, pixel_width, pixel_height };
        let mut camera = Camera::settled(0.0, 0.0);
        let sideways = bounce_frames(&mut camera, size, false, 1);
        let down = bounce_frames(&mut camera, size, true, -1);
        for (frames, axis, peak) in [(&sideways, 0, peak.0), (&down, 1, -peak.1)] {
            let offsets: Vec<isize> = frames.iter().map(|frame| if axis == 0 { frame.0 } else { frame.1 }).collect();
            assert_ne!(offsets[0], 0, "the first frame already moved: {offsets:?}");
            assert!(offsets.contains(&peak), "peaks at {peak}: {offsets:?}");
            assert_eq!(offsets.last(), Some(&0), "rests: {offsets:?}");
            // Out and back through the cells between: one cell out and
            // back (two frames) read as a 10 fps jerk.
            assert!(offsets.len() >= peak.unsigned_abs() + 2, "{pixel_width}x{pixel_height}: {offsets:?}");
        }
    }
}

#[test]
fn aiming_eases_from_where_the_view_is_and_reduced_motion_jumps() {
    let size = AppSize { cols: 80, rows: 24, pixel_width: 0, pixel_height: 0 };
    let start = Instant::now();
    let mut camera = Camera::settled(0.0, 0.0);
    camera.aim(40.0, 20.0, start);
    assert!(camera.step(start));
    let (x, y) = camera.offset(size);
    assert!(x > 10.0 && x < 40.0 && y > 5.0 && y < 20.0, "the first frame is on its way: {x}, {y}");
    assert!(!camera.step(start + MOVE_DURATION));
    assert_eq!(camera.offset(size), (40.0, 20.0));
    // A row opened above: the view holds still while the rows move down.
    camera.shift_vertical(10.0);
    assert_eq!(camera.position(), (40.0, 30.0));
    camera.set_reduced_motion(true);
    camera.aim(0.0, 0.0, start + MOVE_DURATION);
    assert!(!camera.is_moving());
    assert_eq!(camera.offset(size), (0.0, 0.0));
    camera.bounce(false, 1, start);
    assert!(!camera.is_moving(), "an edge simply does not move with reduced motion");
}
