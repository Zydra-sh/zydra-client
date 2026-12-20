// SPDX-License-Identifier: AGPL-3.0-only
//! Builders the moved guest tests share: the guest's `topology_*` and
//! `layout_*` helpers, with `u32` ids for its `Uuid::from_u128` ones.
#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, Ordering};

use zydra_layout::{AppSize, Column, Plane, Row, StackWindow};

/// A row's meta in these tests: an id (each new row a fresh one, as the
/// guest's `Uuid::new_v4`), the guest's name ("Untitled" for new rows) and
/// accent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub id: u32,
    pub name: String,
    pub accent: u8,
}

static NEXT_ROW: AtomicU32 = AtomicU32::new(1);

impl Default for Meta {
    fn default() -> Self {
        Self::named("Untitled")
    }
}

impl Meta {
    pub fn named(name: &str) -> Self {
        Self { id: NEXT_ROW.fetch_add(1, Ordering::Relaxed), name: name.into(), accent: 0 }
    }
}
pub type TestPlane = Plane<u32, Meta>;

pub fn column(virtual_x: i64, width_milli: u16, windows: &[(u32, u16)]) -> Column<u32> {
    Column {
        virtual_x,
        width_milli,
        windows: windows.iter().map(|&(app_id, height_milli)| StackWindow { app_id, height_milli }).collect(),
    }
}

pub fn row(name: &str, anchor_x: i64, columns: Vec<Column<u32>>) -> Row<u32, Meta> {
    Row { meta: Meta::named(name), established: true, remembered_focus: None, anchor_x, columns }
}

/// The guest's `topology_workspace`: the row holding `focused` is active and
/// remembers it, as a workspace made from a record does.
pub fn plane(rows: Vec<Row<u32, Meta>>, focused: u32) -> TestPlane {
    let active_row = rows.iter().position(|row| row.contains(focused)).expect("focused app is placed");
    let mut plane = Plane { rows, active_row, focused: Some(focused), boxy: false };
    plane.rows[active_row].remembered_focus = Some(focused);
    assert!(plane.is_valid());
    plane
}

pub fn placed_count(plane: &TestPlane, id: u32) -> usize {
    plane.windows().filter(|&window| window == id).count()
}

pub fn assert_placed_once(plane: &TestPlane, id: u32) {
    assert_eq!(placed_count(plane, id), 1);
}

/// 110x40 cells of 8x16 pixels.
pub fn resize_size() -> AppSize {
    AppSize { cols: 110, rows: 40, pixel_width: 880, pixel_height: 640 }
}

pub fn size(cols: u16, rows: u16) -> AppSize {
    AppSize { cols, rows, pixel_width: 0, pixel_height: 0 }
}

/// A plane and the guest's app list beside it, for the cases where the
/// guest's app order decides the focus (`remove_app`'s last resort).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desk {
    pub apps: Vec<u32>,
    pub plane: TestPlane,
}

impl Desk {
    pub fn new(apps: Vec<u32>, plane: TestPlane) -> Self {
        Self { apps, plane }
    }

    /// The guest's `insert_app_near_focus`: a nil (0) or known id is refused.
    pub fn insert(&mut self, id: u32) -> bool {
        if id == 0 || self.apps.contains(&id) || !self.plane.insert_near_focus(id) {
            return false;
        }
        self.apps.push(id);
        true
    }

    /// The guest's `remove_app`: the last resort for the focus is the app
    /// at the removed one's index in the app list.
    pub fn remove(&mut self, id: u32) -> bool {
        let Some(index) = self.apps.iter().position(|&app| app == id) else {
            return false;
        };
        let rest: Vec<u32> = self.apps.iter().copied().filter(|&app| app != id).collect();
        let fallback = rest.get(index.min(rest.len().saturating_sub(1))).copied();
        assert!(self.plane.remove_or(id, |_| fallback));
        self.apps = rest;
        true
    }
}
