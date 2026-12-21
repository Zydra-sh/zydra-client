// SPDX-License-Identifier: AGPL-3.0-only
//! The guest's Tiling and Cosmoja scenes (`zydra-client/tests/fixtures/
//! guest-scenes/`, written by the guest's `window_manager::guest_scenes`
//! test) replayed here: the same operations leave the same plane, floating
//! places, camera and window places. This is also how a desktop on this
//! crate runs them: after every operation Cosmoja's places settle on the
//! work area, focus raises under Cosmoja, and Alt+Shift+C places what came
//! over.

use std::path::PathBuf;

use serde_json::{Value, json};
use zydra_layout::camera::{horizontal_target, vertical_target};
use zydra_layout::cosmoja::{self, FloatState, Floats, LayoutMode};
use zydra_layout::{AppSize, Placed, Plane, Rect, fullscreen_rect, place};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct NoMeta;

type ScenePlane = Plane<u32, NoMeta>;

fn number(value: &Value) -> i64 {
    value.as_i64().unwrap_or_else(|| panic!("not a number: {value}"))
}

fn apply(plane: &mut ScenePlane, floats: &mut Floats<u32>, op: &Value, size: AppSize) -> bool {
    let id = || number(&op["id"]) as u32;
    let direction = || number(&op["direction"]) as i8;
    match op["op"].as_str().unwrap() {
        "open" => plane.insert_near_focus(id()),
        "focus" => floats.focus(plane, id()),
        "stack" => plane.stack_focused(direction()),
        "stack_focus" => plane.focus_stack_member(direction()),
        "extract" => plane.extract_focused(direction()),
        "create_row" => plane.create_row(direction(), op["carry"].as_bool().unwrap()),
        "focus_row" => plane.focus_row(direction()),
        "width" => plane.set_column_width(id(), number(&op["width"]) as u16, size),
        "layout" => {
            let mode: LayoutMode = serde_json::from_value(op["mode"].clone()).unwrap();
            let area = cosmoja::work_area(size);
            let changed = floats.set_layout_mode(plane, mode);
            floats.place_unplaced(plane, area.width, area.height);
            changed
        }
        "float_state" => {
            let state: FloatState = serde_json::from_value(op["state"].clone()).unwrap();
            floats.set_float_state(plane, id(), state)
        }
        other => panic!("unknown operation {other}"),
    }
}

fn rect(rect: Rect) -> Value {
    json!({ "left": rect.left, "top": rect.top, "width": rect.width, "height": rect.height })
}

fn placed(window: &Placed<u32>) -> Value {
    let corners = window.corners;
    json!({
        "id": window.id,
        "row": window.row,
        "rect": rect(window.rect),
        "corners": {
            "top_left": corners.top_left,
            "top_right": corners.top_right,
            "bottom_right": corners.bottom_right,
            "bottom_left": corners.bottom_left,
        },
        "separator_top": window.separator_top,
        "content_visible": window.content_visible,
        "title_only": window.title_only,
    })
}

fn plane_json(plane: &ScenePlane) -> Value {
    let rows: Vec<Value> = plane
        .rows
        .iter()
        .map(|row| {
            json!({
                "established": row.established,
                "remembered_focus": row.remembered_focus,
                "anchor_x": row.anchor_x,
                "columns": row.columns.iter().map(|column| json!({
                    "virtual_x": column.virtual_x,
                    "width_milli": column.width_milli,
                    "windows": column.windows.iter().map(|window| json!({
                        "app_id": window.app_id,
                        "height_milli": window.height_milli,
                    })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "rows": rows, "active_row": plane.active_row, "focused": plane.focused })
}

fn floats_json(floats: &Floats<u32>) -> Value {
    let windows: Vec<Value> = floats
        .windows
        .iter()
        .map(|window| json!({ "app_id": window.app_id, "geometry": window.geometry, "z": window.z, "state": window.state }))
        .collect();
    json!({ "mode": floats.mode, "windows": windows })
}

#[test]
fn the_guests_scenes_replay_to_the_same_places_and_camera() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../zydra-client/tests/fixtures/guest-scenes");
    if !directory.is_dir() {
        eprintln!("no client tree at {}: no guest scenes to replay", directory.display());
        return;
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| (name.starts_with("tiling-") || name.starts_with("cosmoja-")) && name.ends_with(".json"))
        })
        .collect();
    files.sort();
    let count = |prefix: &str| files.iter().filter(|path| path.file_name().unwrap().to_str().unwrap().starts_with(prefix)).count();
    assert!(count("tiling-") >= 6 && count("cosmoja-") >= 2, "the guest's scenes are missing from {}", directory.display());
    for path in files {
        let fixture: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let name = fixture["name"].as_str().unwrap();
        let size = AppSize {
            cols: number(&fixture["size"]["cols"]) as u16,
            rows: number(&fixture["size"]["rows"]) as u16,
            pixel_width: number(&fixture["size"]["pixel_width"]) as u16,
            pixel_height: number(&fixture["size"]["pixel_height"]) as u16,
        };
        let area = cosmoja::work_area(size);
        let mut plane = ScenePlane::new();
        let mut floats = Floats::default();
        let (mut horizontal, mut vertical) = (0.0, 0.0);
        let mut base = Vec::new();
        for op in fixture["ops"].as_array().unwrap() {
            assert!(apply(&mut plane, &mut floats, op, size), "{name}: {op} did nothing");
            floats.settle(&plane, area.width, area.height);
            if floats.is_cosmoja() {
                horizontal = 0.0;
                vertical = cosmoja::vertical_target(&plane, size);
            } else {
                place(&plane, size, 0.0, 0.0, &mut base);
                horizontal = horizontal_target(&plane, &base, horizontal, size);
                vertical = vertical_target(&plane, size);
            }
        }
        assert_eq!(plane_json(&plane), fixture["plane"], "{name}: the plane");
        assert_eq!(floats_json(&floats), fixture["floats"], "{name}: the floating places");
        assert_eq!(json!({ "horizontal": horizontal, "vertical": vertical }), fixture["camera"], "{name}: the camera");
        let mut windows = Vec::new();
        if floats.is_cosmoja() {
            cosmoja::place(&plane, &floats, size, vertical, &mut windows);
        } else {
            place(&plane, size, horizontal, vertical, &mut windows);
        }
        assert_eq!(Value::from(windows.iter().map(placed).collect::<Vec<_>>()), fixture["placed"], "{name}: the places");
        if let Some(fullscreen) = fixture["fullscreen"].as_object() {
            assert_eq!(Some(number(&fullscreen["id"]) as u32), plane.active(), "{name}: the fullscreen window");
            assert_eq!(rect(fullscreen_rect(size)), fullscreen["rect"], "{name}: the fullscreen rectangle");
        }
    }
}
