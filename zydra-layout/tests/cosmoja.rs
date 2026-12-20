// SPDX-License-Identifier: AGPL-3.0-only
//! The Cosmoja tests moved from the guest's `window_manager/cosmoja.rs` and
//! `workspace_cosmoja.rs`, assertions unchanged. The
//! guest's workspace is a plane and its floats here; its `focus_app` is
//! [`Floats::focus`].

mod common;

use common::*;
use zydra_layout::cosmoja::{self, FloatState, FloatWindow, Floats, Geometry, LayoutMode, clamp, groups, metrics, min_size, share_edge};

/// One row of single-window columns, half the screen wide each, the first focused.
fn workspace(ids: &[u32]) -> (TestPlane, Floats<u32>) {
    let mut start = zydra_layout::Row::empty(Meta::named("main"), 0);
    start.columns = ids.iter().enumerate().map(|(index, &id)| column(index as i64, 500, &[(id, 1000)])).collect();
    start.remembered_focus = ids.first().copied();
    (zydra_layout::Plane { rows: vec![start], active_row: 0, focused: ids.first().copied(), boxy: false }, Floats::default())
}

fn g(x: i16, y: i16, w: u16, h: u16) -> Geometry {
    Geometry { x, y, w, h }
}

/// Switches to Cosmoja and places what came over, as the desktop does.
fn to_cosmoja(ws: &mut (TestPlane, Floats<u32>), cols: u16, rows: u16) {
    assert!(ws.1.set_layout_mode(&mut ws.0, LayoutMode::Cosmoja));
    ws.1.place_unplaced(&ws.0, cols, rows);
}

/// Each window's frame in cells on a work area of `cols` by `rows` from
/// (0, 0), as every client draws it, with its z.
fn frames(ws: &(TestPlane, Floats<u32>), cols: u16, rows: u16) -> Vec<(u32, u32, zydra_proto::common::Rect)> {
    let area = zydra_proto::common::Rect { left: 0, top: 0, width: cols, height: rows };
    ws.1.in_row(&ws.0, 0).iter().map(|window| (window.app_id, window.z, zydra_proto::cosmoja::frame_rect(window.geometry, area))).collect()
}

/// Every frame inside the work area, and every title bar's start (its
/// first cell) under no later window.
fn assert_inside_and_title_bars_show(ws: &(TestPlane, Floats<u32>), cols: u16, rows: u16) {
    let frames = frames(ws, cols, rows);
    for (id, z, frame) in &frames {
        let (right, bottom) = (frame.left + i32::from(frame.width), frame.top + i32::from(frame.height));
        assert!(
            frame.left >= 0 && frame.top >= 0 && right <= i32::from(cols) && bottom <= i32::from(rows),
            "{id} runs out of the work area: {frame:?} on {cols}x{rows}"
        );
        let covered = frames.iter().any(|(_, above_z, above)| {
            above_z > z
                && (above.left..above.left + i32::from(above.width)).contains(&frame.left)
                && (above.top..above.top + i32::from(above.height)).contains(&frame.top)
        });
        assert!(!covered, "{id}'s title bar start is covered on {cols}x{rows}: {frames:?}");
    }
}

#[test]
fn switching_to_cosmoja_places_what_came_over_and_back_restores_places() {
    let mut ws = workspace(&[1, 2]);
    to_cosmoja(&mut ws, 100, 40);
    assert!(!ws.1.set_layout_mode(&mut ws.0, LayoutMode::Cosmoja));
    assert!(!ws.1.place_unplaced(&ws.0, 100, 40), "everything has a place");
    assert_eq!(ws.1.window(2).unwrap().geometry, g(500, 0, 500, 1000));
    ws.1.set_float_geometry(2, g(100, 100, 300, 300), (10, 10));
    assert!(ws.1.set_layout_mode(&mut ws.0, LayoutMode::Tiling));
    assert!(ws.0.is_valid());
    // Back: the saved place.
    to_cosmoja(&mut ws, 100, 40);
    assert_eq!(ws.1.window(2).unwrap().geometry, g(100, 100, 300, 300));
}

/// A fresh web demo's spare starts in tiling, its tiles on screen with a
/// peek of each neighbour. Up to three come over side by side in equal
/// columns, in tiling order, the gap between, each frame inside the work
/// area, whichever one is focused.
#[test]
fn up_to_three_windows_come_over_from_tiling_side_by_side() {
    for (cols, rows) in [(160, 41), (192, 46), (80, 20)] {
        for count in 1..=3 {
            let ids: Vec<u32> = (1..=count).collect();
            let mut ws = workspace(&ids);
            ws.1.focus(&mut ws.0, count.div_ceil(2));
            to_cosmoja(&mut ws, cols, rows);
            assert!(!ws.1.settle(&ws.0, cols, rows), "no window splits another");
            let geometries: Vec<Geometry> = ids.iter().map(|&n| ws.1.window(n).unwrap().geometry).collect();
            assert_eq!(geometries, cosmoja::side_by_side(ids.len()), "{count} on {cols}x{rows}");
            assert_inside_and_title_bars_show(&ws, cols, rows);
            let mut frames = frames(&ws, cols, rows);
            frames.sort_by_key(|(_, _, frame)| frame.left);
            assert_eq!(frames.iter().map(|(id, _, _)| *id).collect::<Vec<_>>(), ids, "tiling order");
            for pair in frames.windows(2) {
                let (left, right) = (pair[0].2, pair[1].2);
                assert_eq!(left.left + i32::from(left.width) + i32::from(metrics::GAP_COLS), right.left, "the gap between, {cols}x{rows}");
                assert_eq!((left.top, left.height), (right.top, right.height), "one height");
            }
            let widths: Vec<u16> = frames.iter().map(|(_, _, frame)| frame.width).collect();
            assert!(widths.iter().max().unwrap() - widths.iter().min().unwrap() <= 2, "equal columns: {widths:?}");
        }
    }
}

/// More than three windows cascade, the focused one last and in front,
/// every frame inside the work area and every title bar's start showing.
#[test]
fn switching_with_many_windows_cascades_inside_with_every_title_bar_start_showing() {
    let ids: Vec<u32> = (1..=40).collect();
    for (cols, rows) in [(192, 46), (160, 41), (80, 20)] {
        for count in [4, 5, 12, 32] {
            let mut ws = workspace(&ids[..count]);
            ws.1.focus(&mut ws.0, 2);
            to_cosmoja(&mut ws, cols, rows);
            assert!(!ws.1.place_unplaced(&ws.0, cols, rows), "everything has a place");
            assert!(!ws.1.settle(&ws.0, cols, rows), "no window splits another");
            assert_inside_and_title_bars_show(&ws, cols, rows);
            let front = ws.1.in_row(&ws.0, 0).last().copied().unwrap();
            assert_eq!(front.app_id, 2, "the focused window in front");
            if (cols, rows) == (192, 46) {
                let (least_w, least_h) = if count == 32 { (400, 450) } else { (590, 690) };
                for window in ws.1.in_row(&ws.0, 0) {
                    let geometry = window.geometry;
                    assert!(geometry.w >= least_w && geometry.h >= least_h, "not a sliver: {geometry:?}");
                }
            }
        }
        // Past what the least steps fit, starts wrap, but every frame
        // stays inside.
        let mut ws = workspace(&ids);
        to_cosmoja(&mut ws, cols, rows);
        for (id, _, frame) in frames(&ws, cols, rows) {
            assert!(frame.left >= 0 && frame.left + i32::from(frame.width) <= i32::from(cols), "{id}: {frame:?}");
            assert!(frame.top >= 0 && frame.top + i32::from(frame.height) <= i32::from(rows), "{id}: {frame:?}");
        }
    }
}

/// Windows without a place in a row that has placed ones cascade under
/// those, inside the work area, the placed ones untouched.
#[test]
fn windows_without_a_place_cascade_under_the_placed_ones() {
    let (cols, rows) = (160, 41);
    let mut ws = workspace(&[1, 2]);
    to_cosmoja(&mut ws, cols, rows);
    let placed: Vec<FloatWindow<u32>> = ws.1.in_row(&ws.0, 0);
    let mut grown = workspace(&[1, 2, 3]);
    grown.1 = ws.1.clone();
    assert!(grown.1.place_unplaced(&grown.0, cols, rows));
    for window in &placed {
        let now = grown.1.window(window.app_id).unwrap();
        assert_eq!(now.geometry, window.geometry, "the placed ones stay");
        assert!(now.z > grown.1.window(3).unwrap().z, "under the placed ones");
    }
    let new = grown.1.window(3).unwrap().geometry;
    assert!(new.x >= 0 && new.y >= 0 && new.right() <= 1000 && new.bottom() <= 1000, "{new:?}");
}

#[test]
fn switching_to_tiling_orders_columns_by_x_and_stacks_quarters() {
    let mut ws = workspace(&[1, 2, 3]);
    to_cosmoja(&mut ws, 100, 40);
    ws.1.set_float_geometries(&[(1, g(500, 0, 500, 500)), (2, g(0, 0, 500, 1000)), (3, g(500, 500, 500, 500))]);
    ws.1.set_layout_mode(&mut ws.0, LayoutMode::Tiling);
    let columns = &ws.0.rows[0].columns;
    assert_eq!(columns.len(), 2);
    assert_eq!(columns[0].windows.iter().map(|w| w.app_id).collect::<Vec<_>>(), [2]);
    assert_eq!(columns[1].windows.iter().map(|w| (w.app_id, w.height_milli)).collect::<Vec<_>>(), [(1, 500), (3, 500)]);
    assert!(ws.0.is_valid());
}

#[test]
fn new_windows_split_down_to_quarters_then_open_on_their_own_and_gone_ones_lose_their_place() {
    let mut ws = workspace(&[1]);
    to_cosmoja(&mut ws, 100, 40);
    assert_eq!(ws.1.window(1).unwrap().geometry, Geometry::FULL);
    let mut grown = workspace(&[1, 2]);
    grown.1 = ws.1.clone();
    assert!(grown.1.settle(&grown.0, 100, 40));
    assert_eq!(grown.1.window(1).unwrap().geometry, g(0, 0, 500, 1000));
    assert_eq!(grown.1.window(2).unwrap().geometry, g(500, 0, 500, 1000));
    assert_eq!(grown.1.groups_by_window(&grown.0), [(1, 1), (2, 1)]);
    let mut many = workspace(&[1, 2, 3, 4, 5, 6]);
    many.1 = grown.1.clone();
    assert!(many.1.settle(&many.0, 100, 40));
    let place = |n: u32| many.1.window(n).unwrap().geometry;
    assert_eq!([place(1), place(2), place(3), place(4)], [g(0, 0, 500, 500), g(500, 0, 500, 500), g(500, 500, 500, 500), g(0, 500, 500, 500)]);
    // A fifth would make eighths: three fifths by seven tenths, one step
    // right of the front window, back at the top where it would run off.
    assert_eq!(place(5), g(30, 0, 600, 700));
    assert_eq!(place(6), g(60, 50, 600, 700));
    let mut shrunk = workspace(&[2]);
    shrunk.1 = grown.1.clone();
    assert!(shrunk.1.settle(&shrunk.0, 100, 40));
    assert!(shrunk.1.window(1).is_none());
}

/// Real Kitty's 191 by 46 cell work area: a half still counts as wide but
/// is too narrow to split across, so it splits down.
#[test]
fn new_windows_split_down_to_quarters_on_a_wide_kitty_work_area() {
    let (cols, rows) = (191, 46);
    let mut ws = workspace(&[1]);
    to_cosmoja(&mut ws, cols, rows);
    let mut many = workspace(&[1, 2, 3, 4, 5]);
    many.1 = ws.1.clone();
    assert!(many.1.settle(&many.0, cols, rows));
    let place = |n: u32| many.1.window(n).unwrap().geometry;
    assert_eq!([place(1), place(2), place(3), place(4)], [g(0, 0, 500, 500), g(500, 0, 500, 500), g(500, 500, 500, 500), g(0, 500, 500, 500)]);
    // The fifth opens at its own size: 114 by 32 cells, three cells right
    // of the front window, back at the top where it would run off.
    assert_eq!(place(5), g(16, 0, 597, 696));
}

#[test]
fn minimising_moves_focus_and_restoring_raises() {
    let mut ws = workspace(&[1, 2]);
    to_cosmoja(&mut ws, 100, 40);
    ws.1.focus(&mut ws.0, 2);
    ws.1.raise(2);
    assert!(ws.1.set_float_state(&mut ws.0, 2, FloatState::Minimised));
    assert_eq!(ws.0.focused, Some(1));
    assert_eq!(ws.1.floats_by_position(&ws.0), [1]);
    assert!(ws.1.set_float_state(&mut ws.0, 2, FloatState::Normal));
    assert_eq!(ws.0.focused, Some(2));
    assert_eq!(ws.1.in_row(&ws.0, 0).last().unwrap().app_id, 2);
}

#[test]
fn recency_is_the_order_windows_were_last_focused_in() {
    let mut ws = workspace(&[1, 2, 3]);
    to_cosmoja(&mut ws, 100, 40);
    for used in [3, 1, 2] {
        ws.1.focus(&mut ws.0, used);
    }
    assert_eq!(ws.1.floats_by_recency(&ws.0), [2, 1, 3]);
    assert_eq!(ws.1.floats_by_position(&ws.0), [1, 2, 3], "position order is its own");
    // A minimised window leaves the cycle.
    assert!(ws.1.set_float_state(&mut ws.0, 1, FloatState::Minimised));
    assert_eq!(ws.1.floats_by_recency(&ws.0), [2, 3]);
}

#[test]
fn cosmoja_survives_a_save_and_old_records_load_as_tiling() {
    let mut ws = workspace(&[1, 2]);
    to_cosmoja(&mut ws, 100, 40);
    ws.1.set_float_state(&mut ws.0, 2, FloatState::Maximised);
    let saved = serde_json::to_string(&ws.1).unwrap();
    let loaded: Floats<u32> = serde_json::from_str(&saved).unwrap();
    assert_eq!(loaded, ws.1);
    assert_eq!(loaded.float_state(2), Some(FloatState::Maximised));
    let loaded: Floats<u32> = serde_json::from_str("{}").unwrap();
    assert_eq!(loaded.mode, LayoutMode::Tiling);
    assert!(loaded.windows.is_empty());
}

fn window(id: u32, x: i16, y: i16, w: u16, h: u16) -> FloatWindow<u32> {
    FloatWindow { app_id: id, geometry: Geometry { x, y, w, h }, z: id, state: FloatState::Normal }
}

#[test]
fn old_records_read_as_tiling_and_modes_round_trip() {
    assert_eq!(LayoutMode::default(), LayoutMode::Tiling);
    assert_eq!(serde_json::to_string(&LayoutMode::Cosmoja).unwrap(), "\"cosmoja\"");
    let window: FloatWindow<u32> = serde_json::from_str(r#"{"app_id":1,"geometry":{"x":0,"y":0,"w":500,"h":1000},"z":1}"#).unwrap();
    assert_eq!(window.state, FloatState::Normal);
    assert_eq!(LayoutMode::from_wire(LayoutMode::Cosmoja.wire()), LayoutMode::Cosmoja);
    assert_eq!(LayoutMode::from_wire(zydra_proto::cosmoja::LayoutMode(9)), LayoutMode::Tiling);
}

#[test]
fn shared_edges_group_windows_transitively() {
    let windows = [window(1, 0, 0, 500, 1000), window(2, 500, 0, 500, 500), window(3, 500, 500, 500, 500), window(4, 100, 100, 200, 200)];
    assert_eq!(groups(&windows), [1, 1, 1, 0]);
    let mut apart = windows;
    apart[0].geometry.x = -20;
    assert_eq!(groups(&apart), [0, 1, 1, 0]);
    apart[1].state = FloatState::Minimised;
    assert_eq!(groups(&apart), [0, 0, 0, 0]);
}

#[test]
fn touching_corners_do_not_share_an_edge() {
    assert_eq!(share_edge(Geometry { x: 0, y: 0, w: 500, h: 500 }, Geometry { x: 500, y: 500, w: 500, h: 500 }), None);
}

#[test]
fn clamping_keeps_a_grip_on_screen_and_a_minimum_size() {
    let off = clamp(Geometry { x: -900, y: 990, w: 5, h: 2000 }, 120, 100);
    assert_eq!(off, Geometry { x: -20, y: 950, w: 120, h: 1000 });
    assert_eq!(min_size(100, 40), (120, 100));
}

#[test]
fn the_scene_draws_each_row_back_to_front_and_hides_minimised_and_unplaced_windows() {
    let size = zydra_layout::AppSize { cols: 100, rows: 42, pixel_width: 0, pixel_height: 0 };
    let area = cosmoja::work_area(size);
    let mut ws = workspace(&[1, 2, 3]);
    to_cosmoja(&mut ws, area.width, area.height);
    ws.1.focus(&mut ws.0, 1);
    assert!(ws.1.set_float_state(&mut ws.0, 3, FloatState::Minimised));
    assert!(ws.0.insert_near_focus(4));
    let mut out = Vec::new();
    cosmoja::place(&ws.0, &ws.1, size, 0.0, &mut out);
    let ids: Vec<u32> = out.iter().map(|placed| placed.id).collect();
    // The unplaced window first, then back to front: 2, 3 (minimised, out
    // of sight), then the focused 1 in front.
    assert_eq!(ids, [4, 2, 3, 1]);
    for hidden in [&out[0], &out[2]] {
        assert_eq!((hidden.rect.left, hidden.content_visible), (100, false), "past the right edge: {hidden:?}");
    }
    assert_eq!(out[3].rect, cosmoja::frame(ws.1.window(1).unwrap().geometry, FloatState::Normal, size));
    assert_eq!(cosmoja::vertical_target(&ws.0, size), 0.0);
}
