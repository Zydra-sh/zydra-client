// SPDX-License-Identifier: AGPL-3.0-only
//! The windows' places: a `zydra_layout::Plane<u32, RowMeta>` (Tiling's
//! rows, columns and stacks) and `cosmoja::Floats<u32>` (Cosmoja's
//! floating places, kept under Tiling too), focus, fullscreen, stack mode
//! and the camera, and the scene's windows built from them as the guest's
//! `ui/client.rs` `client_windows` builds them: `Place` with the content
//! rectangle, `Chrome` with the tile, corner bits, the stack separator and
//! the accent (none under Cosmoja, whose frames the client draws), and the
//! window flags. Rows are named as the guest names them: the first "main",
//! a new one "Untitled" with the next accent.
//!
//! After every change the floats settle on the work area, as the guest's
//! desktop does: a window that left drops its place, and under Cosmoja a
//! new one splits the largest window of its row (`split_for_new`).

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use zydra_layout::camera::{horizontal_target, vertical_target};
use zydra_layout::cosmoja::{self, FloatState, Floats, LayoutMode};
use zydra_layout::{AppSize, CornerMask, Inset, Placed, Plane, RowStep, fullscreen_rect, place};
use zydra_proto::common::GridSize;
use zydra_proto::cosmoja::CosmojaWindow;
use zydra_proto::scene::{self, Chrome, Content, Place, window_flags};
use zydra_proto::{Rect, Screen};
use zydra_term_input::chord::{ALT_MODIFIER, ChordKey, KeyChord, SHIFT_MODIFIER};
use zydra_term_input::keymap::Command;

use super::ui::{RowView, WindowView};

/// What the local desktop keeps beside each row of the plane.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowMeta {
    pub name: String,
    pub accent: u8,
}

/// The accent slots windows and rows cycle through: the theme's
/// `accents` (`Colors::accents`, the guest's `AccentSlot::COUNT`).
pub const ACCENT_SLOTS: usize = 7;

/// Stack mode without a key release to end it (the guest's
/// `LEGACY_CHORD_TIMEOUT`): a key without Alt after this long is no longer
/// stack mode's.
pub const STACK_MODE_IDLE: Duration = Duration::from_secs(1);

pub struct Desktop {
    pub plane: Plane<u32, RowMeta>,
    /// Cosmoja's mode and every window's floating place.
    pub floats: Floats<u32>,
    /// The window shown over the whole desktop area (Alt+F).
    pub fullscreen: Option<u32>,
    /// Alt+S, held: h/l stack the focused window onto a neighbour, j/k move
    /// in the stack, Shift+H/L take it out; releasing Alt, Escape, Enter or
    /// Alt+S leave (see [`Desktop::stack_key`]). The time of the last key.
    pub stack_mode: Option<Instant>,
    /// The window focus came from into the active row by Alt+J/K: going
    /// back returns to it (the guest's return target).
    origin: Option<u32>,
    screen: Screen,
    /// The settled offsets (horizontal, vertical) in cells.
    camera: (f64, f64),
    placed: Vec<Placed<u32>>,
    /// Pixel windows (GUI apps by capture): their content fills the tile,
    /// edge to edge, as the guest's browser windows do.
    pixels: BTreeSet<u32>,
}

fn proto_rect(rect: zydra_layout::Rect) -> Rect {
    let clamp = |value: isize| i32::try_from(value).unwrap_or(if value < 0 { i32::MIN } else { i32::MAX });
    Rect { left: clamp(rect.left), top: clamp(rect.top), width: rect.width, height: rect.height }
}

impl Desktop {
    pub fn new(screen: Screen) -> Self {
        let mut plane = Plane::new();
        plane.rows[0].meta = RowMeta { name: "main".into(), accent: 0 };
        Self {
            plane,
            floats: Floats::default(),
            fullscreen: None,
            stack_mode: None,
            origin: None,
            screen,
            camera: (0.0, 0.0),
            placed: Vec::new(),
            pixels: BTreeSet::new(),
        }
    }

    pub fn screen(&self) -> Screen {
        self.screen
    }

    pub fn size(&self) -> AppSize {
        AppSize {
            cols: self.screen.cols,
            rows: self.screen.rows,
            pixel_width: self.screen.cols.saturating_mul(self.screen.cell_width),
            pixel_height: self.screen.rows.saturating_mul(self.screen.cell_height),
        }
    }

    /// The viewer's size; true when it changed.
    pub fn set_screen(&mut self, screen: Screen) -> bool {
        if screen.cols == 0 || screen.rows == 0 || screen == self.screen {
            return false;
        }
        self.screen = screen;
        self.relayout();
        true
    }

    /// A saved plane and floats (`persist` checked the plane); the server
    /// takes out the windows that do not reopen.
    pub fn restore(&mut self, plane: Plane<u32, RowMeta>, mut floats: Floats<u32>) {
        floats.repair(|id| plane.contains(id));
        let boxy = self.plane.boxy;
        self.plane = plane;
        self.plane.boxy = boxy;
        self.floats = floats;
        self.relayout();
    }

    /// Turns Boxy on or off (Settings), placing the windows again when it
    /// changed.
    pub fn set_boxy(&mut self, boxy: bool) -> bool {
        if self.plane.boxy == boxy {
            return false;
        }
        self.plane.boxy = boxy;
        self.relayout();
        true
    }

    pub fn is_cosmoja(&self) -> bool {
        self.floats.is_cosmoja()
    }

    pub fn layout_mode(&self) -> LayoutMode {
        self.floats.mode
    }

    /// Cosmoja's work area: below the top bar, above the dock.
    pub fn work_area(&self) -> zydra_proto::common::Rect {
        cosmoja::work_area(self.size())
    }

    /// Alt+Shift+C both ways, as the guest's `switch_layout`: to Cosmoja
    /// the windows without a saved place come over side by side, or
    /// cascade past three; to Tiling each row's windows become columns by
    /// their floating places. True when the mode changed.
    pub fn set_layout(&mut self, mode: LayoutMode) -> bool {
        if !self.floats.set_layout_mode(&mut self.plane, mode) {
            return false;
        }
        let area = self.work_area();
        self.floats.place_unplaced(&self.plane, area.width, area.height);
        self.stack_mode = None;
        self.relayout();
        true
    }

    pub fn focused(&self) -> Option<u32> {
        self.plane.focused
    }

    /// The focused window when it is in the active row: the one keys go
    /// to.
    pub fn active(&self) -> Option<u32> {
        self.plane.active()
    }

    /// A new window in a new column right of the focused one, focused.
    pub fn insert(&mut self, handle: u32) {
        self.fullscreen = None;
        self.plane.insert_near_focus(handle);
        self.relayout();
    }

    /// `opened`, just inserted right of `from` (`insert` with `from`
    /// focused), goes into `from`'s column right below it, or above it:
    /// the terminal API's split down and up, a stack as Tiling's stack
    /// mode makes. The stack's windows share its height evenly.
    pub fn stack_beside(&mut self, from: u32, opened: u32, below: bool) -> bool {
        if self.is_cosmoja() || !self.plane.stack_focused(-1) {
            return false;
        }
        let Some((row, column, at)) = self.plane.locate(opened) else { return false };
        let windows = &mut self.plane.rows[row].columns[column].windows;
        let window = windows.remove(at);
        let Some(anchor) = windows.iter().position(|window| window.app_id == from) else {
            windows.insert(at, window);
            return false;
        };
        windows.insert(if below { anchor + 1 } else { anchor }, window);
        self.relayout();
        true
    }

    /// Takes a window out. A row it leaves empty goes, unless it is the
    /// only one.
    pub fn remove(&mut self, handle: u32) -> bool {
        self.pixels.remove(&handle);
        if self.fullscreen == Some(handle) {
            self.fullscreen = None;
        }
        if self.origin == Some(handle) {
            self.origin = None;
        }
        let row = self.plane.locate(handle).map(|(row, ..)| row);
        let removed = self.plane.remove(handle);
        if let Some(row) = row
            && self.plane.rows.get(row).is_some_and(|row| row.columns.is_empty())
        {
            self.plane.remove_row(row);
        }
        self.relayout();
        removed
    }

    /// Focuses a window; under Cosmoja it also comes to the front.
    pub fn focus(&mut self, handle: u32) -> bool {
        let settled = self.plane.focused == Some(handle) && self.plane.active() == Some(handle);
        if settled && (!self.is_cosmoja() || self.in_front(handle)) {
            return false;
        }
        if !self.floats.focus(&mut self.plane, handle) {
            return false;
        }
        if self.fullscreen.is_some_and(|full| full != handle) {
            self.fullscreen = None;
        }
        self.relayout();
        true
    }

    /// Whether the window is in front of every other floating window.
    fn in_front(&self, handle: u32) -> bool {
        let Some(window) = self.floats.window(handle) else { return true };
        self.floats.windows.iter().all(|other| other.app_id == handle || other.z < window.z)
    }

    /// Focus left or right under Cosmoja (the guest's `cosmoja_cycle`):
    /// the next visible window of the row by position, left to right then
    /// top to bottom, round again past the ends.
    fn cycle(&mut self, right: bool) -> bool {
        let order = self.floats.floats_by_position(&self.plane);
        if order.is_empty() {
            return false;
        }
        let at = self.plane.active().and_then(|id| order.iter().position(|other| *other == id));
        let next = match (at, right) {
            (None, _) => 0,
            (Some(at), true) => (at + 1) % order.len(),
            (Some(at), false) => (at + order.len() - 1) % order.len(),
        };
        self.floats.focus(&mut self.plane, order[next])
    }

    /// Alt+J/K (`carry` false) and Alt+Shift+J/K (`carry` true).
    fn step_row(&mut self, direction: i8, carry: bool) -> bool {
        let before = self.plane.active();
        match self.plane.step_row(direction, carry, if carry { None } else { self.origin }) {
            RowStep::Moved | RowStep::Created { .. } => {
                self.origin = if carry { None } else { before };
                true
            }
            RowStep::Edge => false,
        }
    }

    /// Alt+J/K under Tiling: the window below or above in the focused
    /// window's stack first, past the stack's end the workspace below or
    /// above ([`Self::step_row`]). Cosmoja has no stacks.
    fn stack_or_row(&mut self, direction: i8) -> bool {
        (!self.is_cosmoja() && self.plane.focus_stack_member(direction)) || self.step_row(direction, false)
    }

    /// Runs one of Tiling's commands; true when the layout changed.
    pub fn tiling(&mut self, command: Command) -> bool {
        let size = self.size();
        let changed = match command {
            Command::FocusLeft if self.is_cosmoja() => self.cycle(false),
            Command::FocusRight if self.is_cosmoja() => self.cycle(true),
            Command::FocusLeft => self.plane.focus_column(-1, size),
            Command::FocusRight => self.plane.focus_column(1, size),
            Command::MoveLeft => self.plane.move_column(-1),
            Command::MoveRight => self.plane.move_column(1),
            Command::WorkspaceUp => self.stack_or_row(-1),
            Command::WorkspaceDown => self.stack_or_row(1),
            Command::MoveUp => self.step_row(-1, true),
            Command::MoveDown => self.step_row(1, true),
            Command::EvenPair => self.plane.active().is_some_and(|left| self.plane.even_column_pair(left, size)),
            Command::Fullscreen => {
                self.fullscreen = match self.fullscreen {
                    Some(_) => None,
                    None => self.plane.active(),
                };
                true
            }
            Command::LeaveFullscreen => self.fullscreen.take().is_some(),
            Command::StackMode => {
                self.stack_mode = match self.stack_mode {
                    Some(_) => None,
                    None => Some(Instant::now()),
                };
                true
            }
            _ => false,
        };
        if changed {
            if self.fullscreen.is_some_and(|full| self.plane.active() != Some(full)) {
                self.fullscreen = None;
            }
            self.relayout();
        }
        changed
    }

    /// A key pressed while stack mode is on (`now` is when). None: not stack
    /// mode's, so it goes on as usual; Some(changed) otherwise.
    ///
    /// As in the guest, the mode lasts while Alt is held: the server ends it
    /// when Alt is released, and Alt+H/J/K/L act like h/j/k/l. A terminal
    /// that reports no releases (tmux, the text tier) gets the guest's
    /// legacy rule instead: a key without Alt more than
    /// [`STACK_MODE_IDLE`] after the last one ends the mode and goes on as
    /// usual, so the mode never keeps eating what is typed.
    pub fn stack_key(&mut self, chord: KeyChord, now: Instant) -> Option<bool> {
        let last = self.stack_mode?;
        let alt = chord.modifiers & ALT_MODIFIER != 0;
        if chord.modifiers & !(SHIFT_MODIFIER | ALT_MODIFIER) != 0 || (!alt && now.saturating_duration_since(last) > STACK_MODE_IDLE) {
            self.stack_mode = None;
            return None;
        }
        self.stack_mode = Some(now);
        let shift = chord.modifiers & SHIFT_MODIFIER != 0;
        let plane = &mut self.plane;
        let changed = match (chord.key, shift) {
            (ChordKey::Char('h') | ChordKey::Left, false) => plane.stack_focused(-1),
            (ChordKey::Char('l') | ChordKey::Right, false) => plane.stack_focused(1),
            (ChordKey::Char('j') | ChordKey::Down, false) => plane.focus_stack_member(1),
            (ChordKey::Char('k') | ChordKey::Up, false) => plane.focus_stack_member(-1),
            (ChordKey::Char('h') | ChordKey::Left, true) => plane.extract_focused(-1),
            (ChordKey::Char('l') | ChordKey::Right, true) => plane.extract_focused(1),
            (ChordKey::Escape | ChordKey::Enter, _) => {
                self.stack_mode = None;
                true
            }
            (ChordKey::Char('s'), false) if alt => {
                self.stack_mode = None;
                true
            }
            // Stack mode takes every other key while it is on.
            _ => false,
        };
        if changed {
            self.relayout();
        }
        Some(changed)
    }

    /// Names the rows `create_row` made (the guest's "Untitled" with the
    /// accent after the last row's).
    fn name_new_rows(&mut self) {
        let count = self.plane.rows.len();
        for row in &mut self.plane.rows {
            if row.meta.name.is_empty() {
                row.meta = RowMeta { name: "Untitled".into(), accent: ((count - 1) % ACCENT_SLOTS) as u8 };
            }
        }
    }

    /// Settles the floating places, then places every window: under
    /// Tiling at the camera that shows the active one, under Cosmoja at
    /// its frame on the active row's space.
    pub fn relayout(&mut self) {
        self.name_new_rows();
        let size = self.size();
        let area = self.work_area();
        self.floats.settle(&self.plane, area.width, area.height);
        if self.is_cosmoja() {
            let vertical = cosmoja::vertical_target(&self.plane, size);
            self.camera = (0.0, vertical);
            cosmoja::place(&self.plane, &self.floats, size, vertical, &mut self.placed);
        } else {
            place(&self.plane, size, 0.0, 0.0, &mut self.placed);
            let horizontal = horizontal_target(&self.plane, &self.placed, self.camera.0, size);
            let vertical = vertical_target(&self.plane, size);
            self.camera = (horizontal, vertical);
            place(&self.plane, size, horizontal, vertical, &mut self.placed);
        }
        if let Some(full) = self.fullscreen
            && let Some(entry) = self.placed.iter_mut().find(|entry| entry.id == full)
        {
            entry.rect = fullscreen_rect(size);
            entry.corners = CornerMask { top_left: false, top_right: false, bottom_right: false, bottom_left: false, edges: Default::default() };
            entry.separator_top = false;
            entry.content_visible = true;
            entry.title_only = false;
        }
    }

    /// How a window's content sits in its tile or frame: below the title
    /// bar under Cosmoja, except over the whole desktop area.
    fn inset(&self, handle: u32) -> Inset {
        let kind = if self.pixels.contains(&handle) { Inset::Pixels } else { Inset::Cells };
        if self.is_cosmoja() && self.fullscreen != Some(handle) { kind.cosmoja() } else { kind }
    }

    /// Marks `handle` a pixel window before it is placed (`insert`).
    pub fn set_pixels(&mut self, handle: u32) {
        self.pixels.insert(handle);
    }

    /// A placed window becomes a pixel window (a hosted app joined) or a
    /// cell window again (it left); `after_layout` gives it the new size.
    pub fn mark_pixels(&mut self, handle: u32, pixels: bool) {
        if pixels {
            self.pixels.insert(handle);
        } else {
            self.pixels.remove(&handle);
        }
    }

    fn entry(&self, handle: u32) -> Option<&Placed<u32>> {
        self.placed.iter().find(|entry| entry.id == handle)
    }

    /// Every window's place at the settled camera.
    pub fn placed(&self) -> &[Placed<u32>] {
        &self.placed
    }

    /// The settled horizontal offset in cells.
    pub fn horizontal(&self) -> f64 {
        self.camera.0
    }

    /// Lays out again from the horizontal offset `hint` (the guest's
    /// `hold_scroll`): a gap drag keeps the view where it put the gap.
    pub fn hold_horizontal(&mut self, hint: f64) {
        self.camera.0 = hint;
        self.relayout();
    }

    /// The window's content size in cells. A minimised window keeps the
    /// size of its normal frame, so its program does not reflow.
    pub fn content_size(&self, handle: u32) -> Option<GridSize> {
        let mut tile = self.entry(handle)?.rect;
        if self.is_cosmoja()
            && self.fullscreen != Some(handle)
            && let Some(float) = self.floats.window(handle).filter(|float| !float.visible())
        {
            tile = cosmoja::frame(float.geometry, FloatState::Normal, self.size());
        }
        let content = self.inset(handle).apply(tile);
        Some(GridSize { cols: content.width.max(2), rows: content.height.max(2) })
    }

    /// The cell of the window's content under a screen cell, 0-based; with
    /// `clamp` a cell outside the content gives the nearest one inside (a
    /// drag that left the window).
    pub fn content_cell(&self, handle: u32, col: u16, row: u16, clamp: bool) -> Option<(u32, u32)> {
        let content = self.inset(handle).apply(self.entry(handle)?.rect);
        let col = col as isize - content.left;
        let row = row as isize - content.top;
        let (width, height) = (content.width as isize, content.height as isize);
        if width == 0 || height == 0 {
            return None;
        }
        if clamp {
            return Some((col.clamp(0, width - 1) as u32, row.clamp(0, height - 1) as u32));
        }
        ((0..width).contains(&col) && (0..height).contains(&row)).then_some((col as u32, row as u32))
    }

    /// Whether any of the window's tile shows on the desktop area.
    pub fn on_screen(&self, handle: u32) -> bool {
        let Some(entry) = self.entry(handle) else { return false };
        if self.fullscreen.is_some_and(|full| full != handle) {
            return false;
        }
        let area = fullscreen_rect(self.size());
        let rect = entry.rect;
        rect.left < area.left + area.width as isize
            && rect.left + rect.width as isize > area.left
            && rect.top < area.top + area.height as isize
            && rect.top + rect.height as isize > area.top
    }

    /// The window whose tile is under a screen cell, topmost first.
    pub fn hit(&self, col: u16, row: u16) -> Option<u32> {
        let (col, row) = (col as isize, row as isize);
        let inside = |rect: zydra_layout::Rect| {
            col >= rect.left && col < rect.left + rect.width as isize && row >= rect.top && row < rect.top + rect.height as isize
        };
        if let Some(full) = self.fullscreen.and_then(|full| self.entry(full)) {
            return inside(full.rect).then_some(full.id);
        }
        self.placed.iter().rev().find(|entry| inside(entry.rect)).map(|entry| entry.id)
    }

    /// The camera a rich client eases to.
    pub fn camera(&self) -> scene::Camera {
        scene::Camera { x: self.camera.0.round() as i32, y: self.camera.1.round() as i32 }
    }

    pub fn workspaces(&self) -> Vec<scene::Workspace> {
        self.plane.rows.iter().map(|row| scene::Workspace { name: row.meta.name.clone(), accent: row.meta.accent }).collect()
    }

    /// The scene's windows, back to front (a fullscreen one last), with
    /// each one's title, program kind and accent from `describe`. Under
    /// Cosmoja they go row by row in their stacking order, with no chrome:
    /// their frames are the client's to draw (`cosmoja_windows`).
    pub fn windows<'a>(&self, describe: impl Fn(u32) -> Option<(&'a str, u8)>) -> Vec<scene::Window> {
        let cosmoja = self.is_cosmoja();
        let mut windows: Vec<scene::Window> = self
            .placed
            .iter()
            .filter_map(|entry| {
                let (title, accent) = describe(entry.id)?;
                let (_, column, stack) = self.plane.locate(entry.id).unwrap_or((entry.row, 0, 0));
                let mut flags = 0;
                if entry.title_only {
                    flags |= window_flags::TITLE_ONLY;
                }
                if !entry.content_visible {
                    flags |= window_flags::CONTENT_HIDDEN;
                }
                let corners = entry.corners.bits();
                let chrome = (!cosmoja).then(|| Chrome { tile: proto_rect(entry.rect), corners, separator: entry.separator_top, accent });
                Some(scene::Window {
                    handle: entry.id,
                    id: format!("local-{}", entry.id),
                    app: "terminal".into(),
                    title: title.to_owned(),
                    place: Place {
                        rect: proto_rect(self.inset(entry.id).apply(entry.rect)),
                        workspace: entry.row as u32,
                        column: column as u32,
                        stack: stack as u32,
                        chrome,
                    },
                    flags,
                    content: Content::Cells { pane: entry.id },
                })
            })
            .collect();
        if cosmoja {
            let z = |handle: u32| self.floats.window(handle).map_or(0, |window| window.z);
            windows.sort_by_key(|window| (window.place.workspace, z(window.handle)));
        }
        if let Some(full) = self.fullscreen
            && let Some(index) = windows.iter().position(|window| window.handle == full)
        {
            let window = windows.remove(index);
            windows.push(window);
        }
        windows
    }

    /// Each floating window's Cosmoja place for the scene, under Cosmoja
    /// (none under Tiling): its geometry, its frame in screen cells (off
    /// screen while minimised), stacking order, state and edge group.
    pub fn cosmoja_windows(&self) -> Vec<CosmojaWindow> {
        if !self.is_cosmoja() {
            return Vec::new();
        }
        let groups = self.floats.groups_by_window(&self.plane);
        self.placed
            .iter()
            .filter_map(|entry| {
                let float = self.floats.window(entry.id)?;
                Some(CosmojaWindow {
                    handle: entry.id,
                    geometry: float.geometry,
                    frame: proto_rect(entry.rect),
                    z: float.z,
                    state: float.state.wire(),
                    group: groups.iter().find(|(id, _)| *id == entry.id).map_or(0, |(_, group)| *group),
                    icon: super::ui::SHELL_ICON,
                })
            })
            .collect()
    }

    /// The rows as the bars and menus show them (`ui::View`).
    pub fn rows_view<'a>(&self, describe: impl Fn(u32) -> Option<(&'a str, &'a str, u8)>) -> Vec<RowView> {
        self.plane
            .rows
            .iter()
            .map(|row| RowView {
                name: row.meta.name.clone(),
                accent: row.meta.accent,
                windows: row
                    .windows()
                    .filter_map(|handle| {
                        let (title, program, accent) = describe(handle)?;
                        Some(WindowView {
                            handle,
                            title: title.to_owned(),
                            program: program.to_owned(),
                            accent,
                            on_screen: self.on_screen(handle),
                            focused: self.plane.focused == Some(handle),
                            minimised: self.is_cosmoja() && self.floats.float_state(handle) == Some(FloatState::Minimised),
                        })
                    })
                    .collect(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop() -> Desktop {
        Desktop::new(Screen { cols: 120, rows: 40, cell_width: 10, cell_height: 20 })
    }

    /// The looks test: each scene the guest wrote
    /// (`tests/fixtures/guest-scenes/{tiling,cosmoja}-*.json`, the guest's
    /// writer) replayed through this desktop gives the guest's floating
    /// places, camera, window places and fullscreen rectangle. The Cosmoja
    /// scenes switch with Alt+Shift+C's `set_layout` both ways.
    #[test]
    fn the_guests_tiling_and_cosmoja_scenes_look_the_same_here() {
        use serde_json::{Value, json};
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/guest-scenes");
        let Ok(entries) = std::fs::read_dir(&directory) else {
            eprintln!("no guest scenes at {}", directory.display());
            return;
        };
        let mut files: Vec<_> = entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| (name.starts_with("tiling-") || name.starts_with("cosmoja-")) && name.ends_with(".json"))
            })
            .collect();
        files.sort();
        let count = |prefix: &str| files.iter().filter(|path| path.file_name().unwrap().to_str().unwrap().starts_with(prefix)).count();
        assert!(count("tiling-") >= 6 && count("cosmoja-") >= 4, "the guest's scenes are missing from {}", directory.display());
        let number = |value: &Value| value.as_i64().unwrap_or_else(|| panic!("not a number: {value}"));
        let rect = |rect: zydra_layout::Rect| json!({ "left": rect.left, "top": rect.top, "width": rect.width, "height": rect.height });
        for path in files {
            let fixture: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let name = fixture["name"].as_str().unwrap();
            let (cols, rows) = (number(&fixture["size"]["cols"]) as u16, number(&fixture["size"]["rows"]) as u16);
            let cell_width = number(&fixture["size"]["pixel_width"]) as u16 / cols;
            let cell_height = number(&fixture["size"]["pixel_height"]) as u16 / rows;
            let mut desktop = Desktop::new(Screen { cols, rows, cell_width, cell_height });
            for op in fixture["ops"].as_array().unwrap() {
                let id = || number(&op["id"]) as u32;
                let direction = || number(&op["direction"]) as i8;
                let size = desktop.size();
                let Desktop { plane, floats, .. } = &mut desktop;
                let changed = match op["op"].as_str().unwrap() {
                    "open" => {
                        desktop.insert(id());
                        continue;
                    }
                    "layout" => {
                        let mode: LayoutMode = serde_json::from_value(op["mode"].clone()).unwrap();
                        assert!(desktop.set_layout(mode), "{name}: {op} did nothing");
                        continue;
                    }
                    "float_state" => {
                        let state: FloatState = serde_json::from_value(op["state"].clone()).unwrap();
                        floats.set_float_state(plane, id(), state)
                    }
                    "focus" => floats.focus(plane, id()),
                    "stack" => plane.stack_focused(direction()),
                    "stack_focus" => plane.focus_stack_member(direction()),
                    "extract" => plane.extract_focused(direction()),
                    "create_row" => plane.create_row(direction(), op["carry"].as_bool().unwrap()),
                    "focus_row" => plane.focus_row(direction()),
                    "width" => plane.set_column_width(id(), number(&op["width"]) as u16, size),
                    other => panic!("{name}: a scene with {other}"),
                };
                assert!(changed, "{name}: {op} did nothing");
                desktop.relayout();
            }
            let floats = serde_json::to_value(&desktop.floats).unwrap();
            assert_eq!(floats["mode"], fixture["floats"]["mode"], "{name}: the layout");
            assert_eq!(floats.get("windows").cloned().unwrap_or_else(|| json!([])), fixture["floats"]["windows"], "{name}: the floating places");
            let camera = json!({ "horizontal": desktop.camera.0, "vertical": desktop.camera.1 });
            assert_eq!(camera, fixture["camera"], "{name}: the camera");
            let placed: Vec<Value> = desktop
                .placed
                .iter()
                .map(|window| {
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
                })
                .collect();
            assert_eq!(Value::from(placed), fixture["placed"], "{name}: the places");
            if let Some(fullscreen) = fixture["fullscreen"].as_object() {
                let id = number(&fullscreen["id"]) as u32;
                assert_eq!(desktop.active(), Some(id), "{name}: the fullscreen window");
                assert!(desktop.tiling(Command::Fullscreen));
                assert_eq!(rect(desktop.entry(id).unwrap().rect), fullscreen["rect"], "{name}: the fullscreen rectangle");
            }
        }
    }

    #[test]
    fn windows_get_chrome_content_and_stack_places() {
        let mut desktop = desktop();
        desktop.insert(1);
        desktop.insert(2);
        assert!(desktop.tiling(Command::StackMode));
        assert_eq!(desktop.stack_key(KeyChord::new(ChordKey::Char('h'), 0), Instant::now()), Some(true));
        let windows = desktop.windows(|_| Some(("sh", 1)));
        assert_eq!(windows.len(), 2);
        let lower = windows.iter().find(|window| window.handle == 2).unwrap();
        assert_eq!((lower.place.column, lower.place.stack), (0, 1));
        let chrome = lower.place.chrome.unwrap();
        assert!(chrome.separator);
        assert_eq!(lower.place.rect.left, chrome.tile.left + 1);
        assert_eq!(lower.place.rect.width, chrome.tile.width - 2);
    }

    /// The terminal API's split down and up: the new window joins the
    /// pane's column right below or above it, even when the column holds
    /// more windows, and keeps the focus.
    #[test]
    fn a_split_down_or_up_stacks_beside_the_pane() {
        let mut desktop = desktop();
        desktop.insert(1);
        desktop.insert(2);
        desktop.focus(1);
        desktop.insert(3);
        assert!(desktop.stack_beside(1, 3, true));
        let stack = |desktop: &Desktop| desktop.plane.rows[0].columns.iter().map(|column| column.windows.iter().map(|window| window.app_id).collect::<Vec<_>>()).collect::<Vec<_>>();
        assert_eq!(stack(&desktop), [vec![1, 3], vec![2]]);
        desktop.focus(3);
        desktop.insert(4);
        assert!(desktop.stack_beside(3, 4, false));
        assert_eq!(stack(&desktop), [vec![1, 4, 3], vec![2]]);
        assert_eq!(desktop.active(), Some(4));
        let heights: Vec<u16> = desktop.plane.rows[0].columns[0].windows.iter().map(|window| window.height_milli).collect();
        assert_eq!(heights.iter().sum::<u16>(), 1000, "{heights:?}");
    }

    /// A pixel window (a GUI app by capture) fills its tile edge to edge,
    /// as the guest's browser windows, so its picture is the size the
    /// client draws it at; under Cosmoja it lies below the title bar.
    #[test]
    fn a_pixel_window_fills_its_tile() {
        let mut desktop = desktop();
        desktop.insert(1);
        desktop.set_pixels(2);
        desktop.insert(2);
        let windows = desktop.windows(|_| Some(("app", 1)));
        let app = windows.iter().find(|window| window.handle == 2).unwrap();
        let tile = app.place.chrome.unwrap().tile;
        assert_eq!(app.place.rect, tile);
        assert_eq!(desktop.content_size(2), Some(GridSize { cols: tile.width, rows: tile.height }));
        desktop.set_layout(LayoutMode::Cosmoja);
        let frame = desktop.cosmoja_windows().into_iter().find(|window| window.handle == 2).unwrap().frame;
        let title = zydra_proto::cosmoja::metrics::TITLE_BAR_ROWS;
        assert_eq!(desktop.content_size(2), Some(GridSize { cols: frame.width, rows: frame.height - title }));
        desktop.remove(2);
        assert!(!desktop.pixels.contains(&2));
    }

    /// Stack mode is held as in the guest: Alt+H/L act while Alt is down,
    /// and without a release to end it a key without Alt a second later is
    /// no longer the mode's (the mode used to stay on and eat typing).
    #[test]
    fn stack_mode_takes_alt_keys_and_lets_go_after_a_quiet_second() {
        let mut desktop = desktop();
        for handle in 1..=3 {
            desktop.insert(handle);
        }
        assert_eq!(desktop.plane.locate(3).map(|(_, column, _)| column), Some(2));
        assert!(desktop.tiling(Command::StackMode));
        let start = desktop.stack_mode.unwrap();
        let alt_h = KeyChord::new(ChordKey::Char('h'), ALT_MODIFIER);
        // Alt still down after a long pause: no timeout.
        assert_eq!(desktop.stack_key(alt_h, start + Duration::from_secs(5)), Some(true));
        assert_eq!(desktop.plane.locate(3).map(|(_, column, stack)| (column, stack)), Some((1, 1)));
        // A plain key in the quiet second after is still the mode's.
        let x = KeyChord::new(ChordKey::Char('x'), 0);
        assert_eq!(desktop.stack_key(x, start + Duration::from_millis(5500)), Some(false));
        // One later is not, and ends the mode.
        assert_eq!(desktop.stack_key(x, start + Duration::from_secs(7)), None);
        assert_eq!(desktop.stack_mode, None);
        // Ctrl keys are never the mode's; Alt+S leaves it.
        assert!(desktop.tiling(Command::StackMode));
        let now = desktop.stack_mode.unwrap();
        assert_eq!(desktop.stack_key(KeyChord::new(ChordKey::Char('c'), zydra_term_input::chord::CTRL_MODIFIER), now), None);
        assert!(desktop.tiling(Command::StackMode));
        let now = desktop.stack_mode.unwrap();
        assert_eq!(desktop.stack_key(KeyChord::new(ChordKey::Char('s'), ALT_MODIFIER), now), Some(true));
        assert_eq!(desktop.stack_mode, None);
    }

    #[test]
    fn fullscreen_covers_the_desktop_area_and_hides_the_rest() {
        let mut desktop = desktop();
        desktop.insert(1);
        desktop.insert(2);
        assert!(desktop.tiling(Command::Fullscreen));
        // 120x39 above the status bar, less a column each side and a row on top.
        assert_eq!(desktop.content_size(2), Some(GridSize { cols: 118, rows: 38 }));
        assert!(!desktop.on_screen(1));
        assert_eq!(desktop.hit(0, 0), Some(2));
        assert_eq!(desktop.windows(|_| Some(("sh", 0))).last().map(|window| window.handle), Some(2));
        assert!(desktop.tiling(Command::LeaveFullscreen));
        assert!(desktop.on_screen(1), "the previous column peeks in");
    }

    #[test]
    fn moving_the_last_window_down_makes_a_row_and_an_empty_row_goes() {
        let mut desktop = desktop();
        desktop.insert(1);
        desktop.insert(2);
        assert!(desktop.tiling(Command::MoveDown));
        assert_eq!(desktop.plane.rows.len(), 2);
        assert_eq!(desktop.plane.active_row, 1);
        assert_eq!(desktop.workspaces().iter().map(|row| row.name.as_str()).collect::<Vec<_>>(), ["main", "Untitled"]);
        assert!(desktop.tiling(Command::MoveUp));
        assert_eq!(desktop.plane.rows.len(), 1);
        assert_eq!(desktop.plane.rows[0].columns.len(), 2);
    }

    #[test]
    fn going_back_up_a_row_returns_to_the_window_focus_came_from() {
        let mut desktop = desktop();
        for handle in 1..=3 {
            desktop.insert(handle);
        }
        assert!(desktop.tiling(Command::MoveDown));
        assert!(desktop.tiling(Command::WorkspaceUp));
        assert!(desktop.focus(1));
        assert!(desktop.tiling(Command::WorkspaceDown));
        assert_eq!(desktop.active(), Some(3));
        assert!(desktop.tiling(Command::WorkspaceUp));
        assert_eq!(desktop.active(), Some(1), "back to the window focus left from");
    }

    /// Alt+J/K in a stacked column go to the window below or above in the
    /// stack first, and past its end to the workspace below or above (a
    /// new one past the last row, as before). Going down was always the
    /// workspace below, so a stack's other windows took stack mode
    /// (owner, 2026-12-20: "going down conflicts with stacked tabs").
    #[test]
    fn going_down_walks_a_stack_before_the_workspace_below() {
        let mut desktop = desktop();
        for handle in 1..=3 {
            desktop.insert(handle);
        }
        assert!(desktop.tiling(Command::StackMode));
        let now = desktop.stack_mode.unwrap();
        assert_eq!(desktop.stack_key(KeyChord::new(ChordKey::Char('h'), ALT_MODIFIER), now), Some(true));
        desktop.stack_mode = None;
        assert_eq!(desktop.plane.locate(3).map(|(_, column, stack)| (column, stack)), Some((1, 1)));
        assert!(desktop.tiling(Command::WorkspaceUp));
        assert_eq!((desktop.active(), desktop.plane.active_row), (Some(2), 0), "the window above in the stack");
        assert!(desktop.tiling(Command::WorkspaceDown));
        assert_eq!((desktop.active(), desktop.plane.active_row), (Some(3), 0), "the window below in the stack");
        assert!(desktop.tiling(Command::WorkspaceDown));
        assert_eq!((desktop.plane.active_row, desktop.plane.rows.len()), (1, 2), "past the stack's end, a new workspace below");
        assert!(desktop.tiling(Command::WorkspaceUp));
        assert_eq!((desktop.active(), desktop.plane.active_row), (Some(3), 0), "back to the stack's lower window");
    }

    #[test]
    fn a_closed_windows_empty_row_goes() {
        let mut desktop = desktop();
        desktop.insert(1);
        desktop.insert(2);
        assert!(desktop.tiling(Command::MoveDown));
        assert!(desktop.remove(2));
        assert_eq!(desktop.plane.rows.len(), 1);
        assert_eq!(desktop.active(), Some(1));
        assert!(desktop.plane.is_valid());
    }
}
