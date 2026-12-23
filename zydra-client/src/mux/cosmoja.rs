// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja's interaction on the local desktop, ported from the guest's
//! `ui/cosmoja.rs`: title bar buttons and clicks (`CosmojaInput::Window`),
//! title bar moves and edge resizes with snap previews
//! (`CosmojaInput::Drag`, decided by the rules shared in
//! `zydra_proto::cosmoja::{snap, drag}`), and the same gestures from plain
//! pointer reports for a client that sends those (a press on a title bar,
//! a button or the resize band, Alt+drag and Alt+right-drag anywhere in a
//! window), and Alt+Tab's cycling by recency.

use std::time::{Duration, Instant};

use zydra_layout::cosmoja::{FloatState, FloatWindow};
use zydra_proto::cosmoja::snap::{self, Armed, Reach, SharedEdge};
use zydra_proto::cosmoja::{
    self as wire, DragPhase, FrameHit, Geometry, Point, SnapPreview, SnapZone, WindowAction, edges, metrics, min_size,
};
use zydra_proto::input::{Button, Pointer, PointerAction, mods};

use super::desktop::Desktop;

/// A second press on the same title bar within this long maximises.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// The recency key pressed again within this long goes one window further
/// back; later it starts over from the front.
const RECENT_CYCLE: Duration = Duration::from_millis(1200);

/// What a Cosmoja input asks of the server beyond the layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// The layout or the snap preview changed (true), or nothing did.
    Changed(bool),
    /// The title bar's close button: the window's program gets SIGHUP.
    Close(u32),
    /// A press on the top bar's Zydra menu.
    Menu,
    /// A press on dock item `index` (its place in the dock).
    Dock(usize),
    /// The title bar's Ask button: the prompt box on this window.
    Ask(u32),
}

/// A running drag and what it would drop into.
#[derive(Debug, Default)]
pub struct Gestures {
    drag: Option<Drag>,
    /// The last press on a title bar by pointer report, for a double click.
    pressed: Option<(u32, Instant)>,
    /// What lights up while a window is dragged: the window, the zone and
    /// where it would go.
    snap: Option<(u32, SnapZone, Geometry)>,
    /// The windows by recency when the recency key was first pressed, how
    /// far back the last press went and when it came.
    recent: Option<(Vec<u32>, usize, Instant)>,
    /// The client draws the Ask button (it was granted
    /// `Capability::ASK_BUTTON`), so a pointer report there asks.
    pub ask: bool,
}

#[derive(Debug, Clone)]
struct Drag {
    app: u32,
    /// `edges` bits being resized, 0 for a move.
    edges: u8,
    /// The window's normal geometry when the drag began.
    start: Geometry,
    /// The pointer when it began, in thousandths of the work area.
    origin: Point,
    /// Dragging a shared edge: the edge and the group's windows with their
    /// geometries when the drag began.
    shared: Option<(SharedEdge, Vec<(u32, Geometry)>)>,
    /// The screen edges a title bar move may snap to by now.
    armed: Armed,
    /// A maximised window this move brought back to its size: where it
    /// came back and the pointer then.
    restored: Option<(Geometry, Point)>,
    /// The button holding a drag that pointer reports drive; None for a
    /// client's `CosmojaInput::Drag`.
    button: Option<Button>,
    /// The pointer at the last report of a drag that pointer reports
    /// drive.
    last: Point,
}

fn limits(desktop: &Desktop) -> (Reach, (u16, u16)) {
    let area = desktop.work_area();
    (Reach::for_cells(area.width, area.height), min_size(area.width, area.height))
}

/// The other visible windows of `app`'s row, as they show.
fn others(desktop: &Desktop, app: u32) -> Vec<Geometry> {
    let Some((row, _, _)) = desktop.plane.locate(app) else { return Vec::new() };
    desktop
        .floats
        .in_row(&desktop.plane, row)
        .into_iter()
        .filter(|window| window.app_id != app && window.visible())
        .map(|window| window.shown())
        .collect()
}

/// The windows of `app`'s group, with their geometries, when a drag on its
/// `drag_edges` side lands on an edge it shares with them.
fn shared(desktop: &Desktop, app: u32, drag_edges: u8, at: Point) -> Option<(SharedEdge, Vec<(u32, Geometry)>)> {
    let (row, _, _) = desktop.plane.locate(app)?;
    let groups = desktop.floats.groups_by_window(&desktop.plane);
    let group = groups.iter().find(|(id, _)| *id == app).map(|(_, group)| *group).filter(|group| *group != 0)?;
    let members: Vec<FloatWindow<u32>> = desktop
        .floats
        .in_row(&desktop.plane, row)
        .into_iter()
        .filter(|window| groups.iter().any(|(id, g)| *id == window.app_id && *g == group))
        .collect();
    let own = members.iter().find(|window| window.app_id == app)?.geometry;
    let line = SharedEdge::of_side(own, drag_edges)?;
    let geometries: Vec<Geometry> = members.iter().map(|window| window.geometry).collect();
    let indices: Vec<usize> = (0..members.len()).collect();
    // The line must be one some member starts on and another ends on.
    let probe = match line {
        SharedEdge::Vertical(x) => Point { x: x as i16, y: at.y },
        SharedEdge::Horizontal(y) => Point { x: at.x, y: y as i16 },
    };
    let found = snap::shared_edge_at(&geometries, &indices, probe, Reach { x: 0, y: 0 })?;
    (found == line).then(|| (line, members.iter().map(|window| (window.app_id, window.geometry)).collect()))
}

impl Gestures {
    /// Forgets a drag in progress (a new client, a layout switch).
    pub fn reset(&mut self) {
        *self = Self { ask: self.ask, ..Self::default() };
    }

    /// The zone that lights up while a window is dragged, for the scene.
    pub fn preview(&self, desktop: &Desktop) -> Option<SnapPreview> {
        let (window, zone, geometry) = self.snap?;
        let state = if zone == SnapZone::MAXIMISE { wire::WindowState::MAXIMISED } else { wire::WindowState::NORMAL };
        Some(SnapPreview { window, zone, geometry, frame: wire::window_frame(geometry, state, desktop.work_area()) })
    }

    /// A title bar button or a click on a window's chrome.
    pub fn window_action(&mut self, desktop: &mut Desktop, app: u32, action: WindowAction) -> Act {
        let Some(state) = desktop.floats.float_state(app) else { return Act::Changed(false) };
        let target = match action {
            WindowAction::FOCUS => return Act::Changed(desktop.focus(app)),
            WindowAction::CLOSE => return Act::Close(app),
            WindowAction::ASK => return Act::Ask(app),
            WindowAction::MINIMISE => FloatState::Minimised,
            WindowAction::MAXIMISE => FloatState::Maximised,
            WindowAction::RESTORE => FloatState::Normal,
            WindowAction::TOGGLE_MAXIMISE if state == FloatState::Maximised => FloatState::Normal,
            WindowAction::TOGGLE_MAXIMISE => FloatState::Maximised,
            // The window menu and unknown actions.
            _ => return Act::Changed(false),
        };
        let Desktop { plane, floats, .. } = &mut *desktop;
        if !floats.set_float_state(plane, app, target) {
            // Restoring a normal window still focuses it.
            return Act::Changed(target == FloatState::Normal && desktop.focus(app));
        }
        desktop.relayout();
        Act::Changed(true)
    }

    /// Starts a drag of `app`: a move by the title bar (`drag_edges` 0) or a
    /// resize of those edges. The window is focused and raised.
    fn begin(&mut self, desktop: &mut Desktop, app: u32, drag_edges: u8, origin: Point, button: Option<Button>) {
        desktop.focus(app);
        let Some(window) = desktop.floats.window(app).copied() else { return };
        let shared = if drag_edges == 0 { None } else { shared(desktop, app, drag_edges, origin) };
        let (reach, _) = limits(desktop);
        self.drag = Some(Drag {
            app,
            edges: drag_edges,
            start: window.geometry,
            origin,
            shared,
            armed: Armed::at_start(origin, reach),
            restored: None,
            button,
            last: origin,
        });
        self.snap = None;
    }

    /// One step of a drag (the guest's `cosmoja_drag`): where the window
    /// shows now (`geometry`, in thousandths) and the pointer. A move
    /// lights a zone; the end drops the window in it, or where a
    /// neighbour's edge pulled it; a cancel puts it back. True when the
    /// layout or the preview changed.
    pub fn drag(&mut self, desktop: &mut Desktop, app: u32, drag_edges: u8, geometry: Geometry, pointer: Point, phase: DragPhase) -> bool {
        if !desktop.is_cosmoja() {
            return false;
        }
        // A client's drag starts with its first step.
        let fresh = self.drag.as_ref().is_none_or(|drag| drag.app != app || drag.edges != drag_edges);
        if fresh {
            if phase == DragPhase::CANCEL {
                return false;
            }
            self.begin(desktop, app, drag_edges, pointer, None);
        }
        let Some(mut drag) = self.drag.clone() else { return false };
        let (reach, min) = limits(desktop);
        match phase {
            DragPhase::CANCEL => {
                desktop.floats.set_float_geometry(app, drag.start, min);
                if let Some((_, members)) = &drag.shared {
                    desktop.floats.set_float_geometries(members);
                }
                self.end();
                desktop.relayout();
                return true;
            }
            DragPhase::MOVING | DragPhase::DONE => {}
            _ => return false,
        }
        let done = phase == DragPhase::DONE;
        // A maximised window that has not come out of it in this drag yet.
        let maximised = drag.restored.is_none() && desktop.floats.float_state(app) == Some(FloatState::Maximised);
        // A press and release without travel (a click on a title bar to
        // focus it) moves and snaps nothing; nor do steps still on the
        // pressed point of a maximised window.
        if drag.edges == 0 && pointer == drag.origin && (maximised || done && geometry == drag.start) {
            if done {
                // The press stays the first of a double click.
                let pressed = self.pressed.take();
                self.end();
                self.pressed = pressed;
                return true;
            }
            return false;
        }
        drag.armed.step(pointer, reach);
        if let Some(held) = self.drag.as_mut() {
            held.armed = drag.armed;
        }
        if let Some((line, members)) = &drag.shared {
            let mut geometries: Vec<Geometry> = members.iter().map(|(_, geometry)| *geometry).collect();
            let indices: Vec<usize> = (0..geometries.len()).collect();
            let to = line.dragged_to(drag_edges, geometry);
            snap::move_shared_edge(&mut geometries, &indices, *line, to, min);
            let moved: Vec<(u32, Geometry)> = members.iter().map(|(id, _)| *id).zip(geometries).collect();
            desktop.floats.set_float_geometries(&moved);
        } else if drag_edges != 0 {
            let (aligned, _) = snap::align(geometry, drag_edges, &others(desktop, app), reach);
            desktop.floats.set_float_geometry(app, aligned, min);
        } else {
            // A maximised window dragged by its title bar comes back to its
            // size with the pressed point as far along it, and follows the
            // pointer from there.
            let geometry = match drag.restored {
                Some((at, from)) => wire::drag::shifted(at, from, pointer),
                None if maximised => {
                    let at = wire::drag::restored_at(drag.start, drag.origin);
                    if let Some(held) = self.drag.as_mut() {
                        held.restored = Some((at, drag.origin));
                    }
                    wire::drag::shifted(at, drag.origin, pointer)
                }
                None => geometry,
            };
            let others = others(desktop, app);
            let area = desktop.work_area();
            let (geometry, zone) = wire::drag::move_step(geometry, drag.start, pointer, drag.armed, reach, min, &others, area);
            let Desktop { plane, floats, .. } = &mut *desktop;
            if done {
                match zone {
                    Some((SnapZone::MAXIMISE, _)) => {
                        floats.set_float_geometry(app, drag.start, min);
                        floats.set_float_state(plane, app, FloatState::Maximised);
                    }
                    Some((_, to)) => {
                        floats.set_float_geometry(app, to, min);
                    }
                    None => {
                        floats.set_float_geometry(app, geometry, min);
                    }
                }
            } else {
                floats.set_float_geometry(app, geometry, min);
                self.snap = zone.map(|(zone, to)| (app, zone, to));
            }
        }
        if done {
            self.end();
        }
        desktop.relayout();
        true
    }

    /// The drag is over: no preview, no press waiting for a second one.
    fn end(&mut self) {
        self.drag = None;
        self.snap = None;
        self.pressed = None;
    }

    /// A pointer report while the desktop is Cosmoja (the guest's
    /// `consume_cosmoja_gesture`). None: not Cosmoja's, so it goes on to
    /// the click focus and the programs (a press in a window's content).
    /// `dock` is how many items the dock holds.
    pub fn pointer(&mut self, desktop: &mut Desktop, pointer: &Pointer, dock: usize, now: Instant) -> Option<Act> {
        if !desktop.is_cosmoja() || desktop.fullscreen.is_some() {
            return None;
        }
        let (col, row) = (i32::from(pointer.pos.col), i32::from(pointer.pos.row));
        let at = wire::point_at(desktop.work_area(), col, row);
        if let Some(drag) = self.drag.clone().filter(|drag| drag.button.is_some()) {
            let held = drag.button == Some(pointer.button);
            let (phase, at) = match pointer.action {
                PointerAction::Release => (DragPhase::DONE, at),
                PointerAction::Move if held => (DragPhase::MOVING, at),
                // No button held any more: the release went unreported (let
                // go outside the terminal's window), so the window drops
                // where the drag last was.
                PointerAction::Move if pointer.button == Button::None => (DragPhase::DONE, drag.last),
                _ => return Some(Act::Changed(false)),
            };
            if let Some(running) = self.drag.as_mut() {
                running.last = at;
            }
            let geometry = wire::drag::dragged(drag.start, drag.edges, drag.origin, at);
            return Some(Act::Changed(self.drag(desktop, drag.app, drag.edges, geometry, at, phase)));
        }
        if pointer.action != PointerAction::Press {
            return None;
        }
        let size = desktop.size();
        let left = pointer.button == Button::Left;
        // The top bar: the Zydra menu in its first columns.
        if left && row < i32::from(metrics::TOP_BAR_ROWS) {
            return Some(if col < i32::from(metrics::TOP_BAR_MENU_COLS) { Act::Menu } else { Act::Changed(false) });
        }
        // The dock.
        if left && row >= i32::from(size.rows.saturating_sub(metrics::DOCK_ROWS)) {
            let index = wire::dock_item_rects(size.cols, size.rows, dock).position(|rect| (rect.left..rect.left + i32::from(rect.width)).contains(&col))?;
            return Some(Act::Dock(index));
        }
        let (app, hit) = self.hit(desktop, col, row)?;
        // Alt + drag anywhere in a window moves it; Alt + right drag resizes
        // it from the bottom right.
        let alt = pointer.mods & mods::ALT != 0 && pointer.mods & (mods::CTRL | mods::SUPER) == 0;
        if alt && matches!(hit, FrameHit::Content | FrameHit::Title) && matches!(pointer.button, Button::Left | Button::Right) {
            let drag_edges = if left { 0 } else { edges::RIGHT | edges::BOTTOM };
            self.begin(desktop, app, drag_edges, at, Some(pointer.button));
            return Some(Act::Changed(true));
        }
        if !left {
            return None;
        }
        Some(match hit {
            FrameHit::Close => Act::Close(app),
            FrameHit::Ask => Act::Ask(app),
            FrameHit::Minimise => self.window_action(desktop, app, WindowAction::MINIMISE),
            FrameHit::Maximise => self.window_action(desktop, app, WindowAction::TOGGLE_MAXIMISE),
            FrameHit::Title => {
                let double = self.pressed.take().is_some_and(|(last, then)| last == app && now.saturating_duration_since(then) <= DOUBLE_CLICK);
                if double {
                    self.window_action(desktop, app, WindowAction::TOGGLE_MAXIMISE)
                } else {
                    self.begin(desktop, app, 0, at, Some(pointer.button));
                    self.pressed = Some((app, now));
                    Act::Changed(true)
                }
            }
            FrameHit::Resize(drag_edges) => {
                self.begin(desktop, app, drag_edges, at, Some(pointer.button));
                Act::Changed(true)
            }
            // The program takes the click (the server focuses first).
            FrameHit::Content => return None,
        })
    }

    /// The window under screen cell `col`, `row` in the active row, front
    /// first, and what the cell is on its frame.
    fn hit(&self, desktop: &Desktop, col: i32, row: i32) -> Option<(u32, FrameHit)> {
        let floats = desktop.floats.in_row(&desktop.plane, desktop.plane.active_row);
        floats.iter().rev().filter(|window| window.visible()).find_map(|window| {
            let entry = desktop.placed().iter().find(|entry| entry.id == window.app_id)?;
            let rect = entry.rect;
            let frame = zydra_proto::Rect {
                left: i32::try_from(rect.left).ok()?,
                top: i32::try_from(rect.top).ok()?,
                width: rect.width,
                height: rect.height,
            };
            Some((window.app_id, wire::hit_frame_with(frame, window.state.wire(), col, row, self.ask)?))
        })
    }

    /// Alt+Tab under Cosmoja (the guest's `cosmoja_cycle_recent`): the
    /// window used before the focused one; pressed again within
    /// [`RECENT_CYCLE`], the one before that, round the row's visible
    /// windows.
    pub fn cycle_recent(&mut self, desktop: &mut Desktop, now: Instant) -> bool {
        let (order, back) = match self.recent.take() {
            Some((order, back, then)) if now.saturating_duration_since(then) <= RECENT_CYCLE => (order, back + 1),
            _ => (desktop.floats.floats_by_recency(&desktop.plane), 1),
        };
        if order.len() < 2 {
            return false;
        }
        let next = order[back % order.len()];
        self.recent = Some((order, back, now));
        desktop.focus(next)
    }
}

#[cfg(test)]
mod tests {
    use zydra_layout::cosmoja::LayoutMode;
    use zydra_proto::Screen;
    use zydra_proto::input::PointerPos;

    use super::*;

    fn cosmoja(windows: u32) -> Desktop {
        let mut desktop = Desktop::new(Screen { cols: 100, rows: 30, cell_width: 10, cell_height: 20 });
        assert!(desktop.set_layout(LayoutMode::Cosmoja));
        for handle in 1..=windows {
            desktop.insert(handle);
        }
        desktop
    }

    fn geometry(desktop: &Desktop, handle: u32) -> Geometry {
        desktop.floats.window(handle).unwrap().geometry
    }

    #[test]
    fn a_title_drag_to_the_left_edge_previews_and_snaps_to_the_left_half() {
        let mut desktop = cosmoja(2);
        let mut gestures = Gestures::default();
        let start = geometry(&desktop, 2);
        let origin = Point { x: start.x + 100, y: start.y + 5 };
        // The first step begins the drag where the press was.
        gestures.drag(&mut desktop, 2, 0, start, origin, DragPhase::MOVING);
        let edge = Point { x: 0, y: 500 };
        let moved = wire::drag::shifted(start, origin, edge);
        assert!(gestures.drag(&mut desktop, 2, 0, moved, edge, DragPhase::MOVING));
        let preview = gestures.preview(&desktop).unwrap();
        assert_eq!((preview.window, preview.zone), (2, SnapZone::LEFT));
        assert!(gestures.drag(&mut desktop, 2, 0, moved, edge, DragPhase::DONE));
        assert_eq!(geometry(&desktop, 2), Geometry { x: 0, y: 0, w: 500, h: 1000 });
        assert_eq!(gestures.preview(&desktop), None);
    }

    #[test]
    fn a_cancelled_drag_puts_the_window_back() {
        let mut desktop = cosmoja(1);
        let mut gestures = Gestures::default();
        let start = geometry(&desktop, 1);
        let origin = Point { x: 500, y: 5 };
        let to = Point { x: 600, y: 300 };
        gestures.drag(&mut desktop, 1, 0, start, origin, DragPhase::MOVING);
        assert!(gestures.drag(&mut desktop, 1, 0, wire::drag::shifted(start, origin, to), to, DragPhase::MOVING));
        assert!(gestures.drag(&mut desktop, 1, 0, start, to, DragPhase::CANCEL));
        assert_eq!(geometry(&desktop, 1), start);
    }

    #[test]
    fn title_bar_buttons_minimise_and_maximise_and_a_double_click_restores() {
        let mut desktop = cosmoja(2);
        let mut gestures = Gestures::default();
        assert_eq!(gestures.window_action(&mut desktop, 2, WindowAction::MINIMISE), Act::Changed(true));
        assert_eq!(desktop.active(), Some(1), "focus goes to the window in front");
        assert!(!desktop.on_screen(2));
        assert_eq!(gestures.window_action(&mut desktop, 2, WindowAction::RESTORE), Act::Changed(true));
        assert_eq!(desktop.active(), Some(2));
        // Two presses on the title bar by pointer report.
        let frame = desktop.placed().iter().find(|entry| entry.id == 2).unwrap().rect;
        let pos = PointerPos { col: (frame.left + 6) as u16, row: frame.top as u16, px: None };
        let now = Instant::now();
        for action in [PointerAction::Press, PointerAction::Release, PointerAction::Press] {
            gestures.pointer(&mut desktop, &Pointer { pos, button: Button::Left, action, mods: 0 }, 3, now);
        }
        assert_eq!(desktop.floats.float_state(2), Some(FloatState::Maximised));
        assert_eq!(gestures.window_action(&mut desktop, 2, WindowAction::CLOSE), Act::Close(2));
    }

    /// The Ask button asks by `WindowAction::ASK` and, for a client that
    /// draws it (granted `ASK_BUTTON`), by a press on its cell; for one
    /// that doesn't, that cell is the title bar.
    #[test]
    fn the_ask_button_asks_where_the_client_draws_it() {
        let mut desktop = cosmoja(2);
        let mut gestures = Gestures::default();
        assert_eq!(gestures.window_action(&mut desktop, 2, WindowAction::ASK), Act::Ask(2));
        let frame = desktop.placed().iter().find(|entry| entry.id == 2).unwrap().rect;
        let wire_frame = zydra_proto::Rect { left: frame.left as i32, top: frame.top as i32, width: frame.width, height: frame.height };
        let pos = PointerPos { col: wire::ask_col(wire_frame) as u16, row: frame.top as u16, px: None };
        let press = Pointer { pos, button: Button::Left, action: PointerAction::Press, mods: 0 };
        assert_ne!(gestures.pointer(&mut desktop, &press, 3, Instant::now()), Some(Act::Ask(2)));
        gestures.reset();
        gestures.ask = true;
        gestures.reset();
        assert_eq!(gestures.pointer(&mut desktop, &press, 3, Instant::now()), Some(Act::Ask(2)), "a reset keeps the grant");
    }

    #[test]
    fn alt_drag_moves_a_window_by_its_content() {
        let mut desktop = cosmoja(2);
        let mut gestures = Gestures::default();
        let start = geometry(&desktop, 1);
        let frame = desktop.placed().iter().find(|entry| entry.id == 1).unwrap().rect;
        let at = |col: isize, row: isize, action| Pointer {
            pos: PointerPos { col: col as u16, row: row as u16, px: None },
            button: Button::Left,
            action,
            mods: mods::ALT,
        };
        let (col, row) = (frame.left + 3, frame.top + 5);
        let now = Instant::now();
        assert_eq!(gestures.pointer(&mut desktop, &at(col, row, PointerAction::Press), 3, now), Some(Act::Changed(true)));
        assert_eq!(desktop.active(), Some(1));
        gestures.pointer(&mut desktop, &at(col + 5, row + 3, PointerAction::Move), 3, now);
        gestures.pointer(&mut desktop, &at(col + 5, row + 3, PointerAction::Release), 3, now);
        let moved = geometry(&desktop, 1);
        assert!(moved.x > start.x && moved.y > start.y, "{start:?} -> {moved:?}");
    }

    /// A release outside the terminal can go unreported: the next report
    /// with no button held drops the window where the drag last was.
    #[test]
    fn an_alt_drag_whose_release_never_came_drops_at_the_next_report_without_a_button() {
        let mut desktop = cosmoja(2);
        let mut gestures = Gestures::default();
        let frame = desktop.placed().iter().find(|entry| entry.id == 2).unwrap().rect;
        let at = |col: isize, row: isize, button, action| Pointer {
            pos: PointerPos { col: col as u16, row: row as u16, px: None },
            button,
            action,
            mods: mods::ALT,
        };
        let (col, row) = (frame.left + 3, frame.top + 5);
        let now = Instant::now();
        gestures.pointer(&mut desktop, &at(col, row, Button::Left, PointerAction::Press), 3, now);
        gestures.pointer(&mut desktop, &at(0, 15, Button::Left, PointerAction::Move), 3, now);
        assert_eq!(gestures.preview(&desktop).map(|preview| preview.zone), Some(SnapZone::LEFT));
        let after = gestures.pointer(&mut desktop, &at(6, 15, Button::None, PointerAction::Move), 3, now);
        assert_eq!(after, Some(Act::Changed(true)));
        assert_eq!(gestures.preview(&desktop), None);
        assert_eq!(geometry(&desktop, 2), Geometry { x: 0, y: 0, w: 500, h: 1000 });
        // Nothing holds the pointer now: a hover is not Cosmoja's.
        assert_eq!(gestures.pointer(&mut desktop, &at(7, 15, Button::None, PointerAction::Move), 3, now), None);
    }

    #[test]
    fn alt_tab_goes_back_to_the_window_used_before() {
        let mut desktop = cosmoja(3);
        let mut gestures = Gestures::default();
        assert!(desktop.focus(1));
        let now = Instant::now();
        assert!(gestures.cycle_recent(&mut desktop, now));
        assert_eq!(desktop.active(), Some(3));
        assert!(gestures.cycle_recent(&mut desktop, now + Duration::from_millis(100)));
        assert_eq!(desktop.active(), Some(2));
    }
}
