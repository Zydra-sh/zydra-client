// SPDX-License-Identifier: AGPL-3.0-only
//! Navigation drawn at once for zydra cloud (`Capability::VIEW_LAYOUT`):
//! a Tiling chord of the desktop's key map (focus left or right, a
//! workspace up or down, moving the window) runs on the client's copy of
//! the viewer's plane (`View::Layout`) with the guest's own Tiling code
//! (`zydra-layout`, the local desktop's `mux::desktop::Desktop`), and the
//! new focus, places and camera go over the scene at once
//! (`Mirror::predict`). The key still goes to the desktop, which stays the
//! authority: once it acked the key (`InputAck`), the guess goes and the
//! desktop's scene shows (`Mirror::settle`); the same places move nothing.
//!
//! Tiling's mouse gestures (a drag on the gap between two columns, Alt+drag
//! to move a window, Alt+right drag to resize) run the same way on a copy
//! of the plane taken at the press, with the local desktop's `Gestures`:
//! every move draws the new widths or places at once. Pointer input is not
//! acked, so a gesture's guess goes once the desktop's scene shows the same
//! (`Mirror::agrees`), or a second after the release.
//!
//! A guess is made only when the plane reproduces the scene shown now: the
//! client lays the plane out before the chord and compares every window's
//! place and the camera with the scene. A plane from before a change the
//! scene already holds, a desktop whose Tiling differs, a menu or the
//! overview open, Cosmoja: no guess, the key goes as before.

use std::time::{Duration, Instant};

use zydra_proto::client::Session;
use zydra_proto::input::{Key, KeyAction};
use zydra_proto::mirror::{Mirror, Prediction};
use zydra_proto::view::Layout;

/// A guess the desktop has not acked by then goes anyway.
const SETTLE_AFTER: Duration = Duration::from_secs(2);

/// The chords it runs, by the key map's command name. Not "even-pair": the
/// desktop evens the focused window with the one focused before it, which
/// the plane does not name.
const COMMANDS: [&str; 10] = [
    "focus-left",
    "focus-right",
    "workspace-up",
    "workspace-down",
    "move-left",
    "move-right",
    "move-up",
    "move-down",
    "fullscreen",
    "leave-fullscreen",
];

/// A gesture's guess lasts this long after the release when the desktop
/// never shows the same.
const SETTLE_AFTER_RELEASE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Navigator {
    /// The desktop granted `VIEW_LAYOUT`.
    granted: bool,
    /// The input that made the guess shown, and when.
    waiting: Option<(u64, Instant)>,
    /// A mouse gesture under way: the copy of the plane it runs on, and
    /// when its button went up.
    #[cfg(all(unix, feature = "local"))]
    gesture: Option<(crate::mux::Desktop, crate::mux::Gestures, Option<Instant>)>,
}

impl std::fmt::Debug for Navigator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Navigator").field("granted", &self.granted).field("waiting", &self.waiting).finish_non_exhaustive()
    }
}

impl Navigator {
    /// A new connection's Welcome.
    pub fn welcome(&mut self, granted: bool) {
        *self = Self { granted: granted && cfg!(all(unix, feature = "local")), ..Self::default() };
    }

    /// A pointer event that went to the desktop: a Tiling gesture's press
    /// starts a copy of the plane, its moves draw on it. True when the
    /// scene shown changed.
    #[cfg(all(unix, feature = "local"))]
    pub fn pointer(&mut self, session: &mut Session, pointer: &zydra_proto::input::Pointer, point: (f64, f64), now: Instant) -> bool {
        use zydra_proto::input::PointerAction;
        if !self.granted {
            return false;
        }
        if pointer.action == PointerAction::Press && self.gesture.as_ref().is_none_or(|(_, _, released)| released.is_some()) {
            // A new press: a guess still shown from the last gesture goes.
            self.gesture = None;
            let mut settled = session.settle();
            let Some(mut desktop) = session.menus().layout().and_then(|layout| desktop_for(session.mirror(), layout)) else { return settled };
            let mut gestures = crate::mux::Gestures::default();
            match gestures.pointer_at(&mut desktop, pointer, point, now) {
                Some(changed) => {
                    if changed {
                        settled |= session.predict(prediction(&desktop, session.mirror()));
                    }
                    self.gesture = Some((desktop, gestures, None));
                }
                None => crate::session::log(format_args!("navigation: a press at {},{} is no Tiling gesture", pointer.pos.col, pointer.pos.row)),
            }
            return settled;
        }
        let Some((desktop, gestures, released)) = self.gesture.as_mut().filter(|(_, _, released)| released.is_none()) else { return false };
        let changed = gestures.pointer_at(desktop, pointer, point, now) == Some(true);
        if pointer.action == PointerAction::Release {
            *released = Some(now);
        }
        changed && session.predict(prediction(desktop, session.mirror()))
    }

    #[cfg(not(all(unix, feature = "local")))]
    pub fn pointer(&mut self, _: &mut Session, _: &zydra_proto::input::Pointer, _: (f64, f64), _: Instant) -> bool {
        false
    }

    /// A batch changed the scene: a released gesture's guess goes once the
    /// desktop shows the same. True when the scene shown changed.
    pub fn scene(&mut self, session: &mut Session) -> bool {
        #[cfg(all(unix, feature = "local"))]
        if self.gesture.as_ref().is_some_and(|(_, _, released)| released.is_some()) && session.mirror().agrees() {
            self.gesture = None;
            return session.settle();
        }
        let _ = session;
        false
    }

    /// A key press went to the desktop as input number `seq`: when it is a
    /// navigation chord the plane can run, its result goes over the scene.
    /// True when the scene shown changed.
    pub fn key(&mut self, session: &mut Session, key: &Key, seq: u64, now: Instant) -> bool {
        if !self.granted || key.action == KeyAction::Release {
            return false;
        }
        let Some(command) = session.menus().command(&key.key, &key.code, key.mods).filter(|command| COMMANDS.contains(command)).map(str::to_owned) else {
            return false;
        };
        let cosmoja = session.mirror().cosmoja().is_some_and(|cosmoja| cosmoja.layout.mode == zydra_proto::cosmoja::LayoutMode::COSMOJA);
        let guessed = if cosmoja {
            cosmoja_guess(session.mirror(), &command)
        } else {
            let Some(layout) = session.menus().layout() else {
                crate::session::log(format_args!("navigation: {command}: no plane from the desktop"));
                return false;
            };
            guess(session.mirror(), layout, &command)
        };
        let Some(guess) = guessed else {
            crate::session::log(format_args!("navigation: {command}: no guess (cosmoja {cosmoja})"));
            return false;
        };
        self.waiting = Some((seq, now));
        session.predict(guess)
    }

    /// The desktop acked `inputs` of the connection's keys: a guess for one
    /// of them goes. True when the scene shown changed.
    pub fn ack(&mut self, session: &mut Session, inputs: u64) -> bool {
        match self.waiting {
            Some((seq, _)) if inputs >= seq => {
                self.waiting = None;
                session.settle()
            }
            _ => false,
        }
    }

    /// When a guess that was never acked goes.
    pub fn deadline(&self) -> Option<Instant> {
        let key = self.waiting.map(|(_, at)| at + SETTLE_AFTER);
        #[cfg(all(unix, feature = "local"))]
        let gesture = self.gesture.as_ref().and_then(|(_, _, released)| released.map(|at| at + SETTLE_AFTER_RELEASE));
        #[cfg(not(all(unix, feature = "local")))]
        let gesture = None::<Instant>;
        key.into_iter().chain(gesture).min()
    }

    /// Time passed. True when the scene shown changed.
    pub fn tick(&mut self, session: &mut Session, now: Instant) -> bool {
        if self.deadline().is_some_and(|due| now >= due) {
            self.waiting = None;
            #[cfg(all(unix, feature = "local"))]
            {
                self.gesture = None;
            }
            return session.settle();
        }
        false
    }
}

/// What `command` does to the scene in `mirror`, run on `layout`; None
/// when nothing is guessed (see the module). In fullscreen the desktop
/// takes the navigation chords and does nothing with them, so only
/// fullscreen's own two are guessed there.
#[cfg(all(unix, feature = "local"))]
pub fn guess(mirror: &Mirror, layout: &Layout, command: &str) -> Option<Prediction> {
    use zydra_term_input::keymap::Command;
    let command = Command::from_name(command)?;
    if layout.fullscreen.is_some() && !matches!(command, Command::Fullscreen | Command::LeaveFullscreen) {
        crate::session::log(format_args!("navigation: {}: fullscreen, the desktop does nothing", command.name()));
        return None;
    }
    let mut desktop = desktop_for(mirror, layout)?;
    desktop.tiling(command).then(|| prediction(&desktop, mirror))
}

/// The plane as a local desktop, when it is the scene shown now (see the
/// module): the copy a chord or a gesture runs on.
#[cfg(all(unix, feature = "local"))]
fn desktop_for(mirror: &Mirror, layout: &Layout) -> Option<crate::mux::Desktop> {
    use zydra_layout::cosmoja::{Floats, LayoutMode as Mode};
    use zydra_layout::plane::{Column, Plane, Row, StackWindow};
    use zydra_proto::cosmoja::LayoutMode;
    use zydra_proto::scene::{Content, PanelKind, Place};

    use crate::mux::{Desktop, RowMeta};

    let scene = mirror.scene()?;
    let rich = mirror.rich()?;
    if mirror.cosmoja().is_some_and(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA)
        || rich.overview.is_some()
        // A menu, a dialog or the launcher takes the keys; the status bar
        // and toasts do not.
        || !scene.panels.iter().all(|panel| matches!(panel.kind, PanelKind::STATUS_BAR | PanelKind::TOAST))
        || mirror.predicting()
        || scene.revision < layout.scene
    {
        crate::session::log(format_args!(
            "navigation: not now (scene {} plane {}, overlays {}, overview {}, guessing {})",
            scene.revision,
            layout.scene,
            scene.panels.iter().filter(|panel| !matches!(panel.kind, PanelKind::STATUS_BAR | PanelKind::TOAST)).count(),
            rich.overview.is_some(),
            mirror.predicting()
        ));
        return None;
    }
    let rows = layout
        .rows
        .iter()
        .map(|row| Row {
            meta: RowMeta::default(),
            established: row.established,
            remembered_focus: row.remembered_focus,
            anchor_x: row.anchor_x,
            columns: row
                .columns
                .iter()
                .map(|column| Column {
                    virtual_x: column.virtual_x,
                    width_milli: column.width_milli,
                    windows: column.windows.iter().map(|(app_id, height_milli)| StackWindow { app_id: *app_id, height_milli: *height_milli }).collect(),
                })
                .collect(),
        })
        .collect();
    // The plane does not carry Boxy; the scene does (tiles with drawn
    // edges), and `restore` keeps the desktop's own switch.
    let boxy = super::empty::boxy(&scene.windows);
    let plane = Plane { rows, active_row: layout.active_row as usize, focused: layout.focused, boxy };
    let mut desktop = Desktop::new(scene.screen);
    desktop.set_boxy(boxy);
    desktop.walk_stacks = false;
    for window in &scene.windows {
        if matches!(window.content, Content::Pixels) {
            desktop.set_pixels(window.handle);
        }
    }
    desktop.restore(plane, Floats { mode: Mode::Tiling, windows: Vec::new() });
    desktop.fullscreen = layout.fullscreen;
    desktop.hold_horizontal(layout.camera_x_milli as f64 / 1000.0);
    // The plane laid out as it is must be the scene shown now. A window
    // off screen, or under the fullscreen one, is the same anywhere hidden:
    // the desktop parks one past the right edge where the plane has it off
    // the left or in its column.
    let before = prediction(&desktop, mirror);
    let shown: Vec<(u32, Place)> = scene.windows.iter().map(|window| (window.handle, window.place.clone())).collect();
    let hidden = |handle: u32, place: &Place| {
        let rect = place.chrome.as_ref().map_or(place.rect, |chrome| chrome.tile);
        layout.fullscreen.is_some_and(|full| full != handle)
            || rect.left + i32::from(rect.width) <= 0
            || rect.left >= i32::from(scene.screen.cols)
            || rect.top + i32::from(rect.height) <= 0
            || rect.top >= i32::from(scene.screen.rows)
    };
    let matches = |(handle, place): &(u32, Place)| shown.iter().any(|(at, other)| at == handle && (other == place || (hidden(*at, other) && hidden(*handle, place) && other.workspace == place.workspace)));
    let same = before.places.len() == shown.len() && before.places.iter().all(matches);
    if !(same && before.camera == Some(rich.camera) && before.focus == scene.focus) {
        let differ: Vec<String> = before
            .places
            .iter()
            .filter(|placed| !matches(placed))
            .map(|(handle, place)| format!("{handle} {:?} shown {:?}", place, shown.iter().find(|(shown, _)| shown == handle).map(|(_, place)| place)))
            .collect();
        crate::session::log(format_args!(
            "navigation: the plane is not the scene (camera {:?} vs {:?}, focus {:?} vs {:?}, {} vs {} windows): {}",
            before.camera,
            rich.camera,
            before.focus,
            scene.focus,
            before.places.len(),
            shown.len(),
            differ.join("; ")
        ));
        return None;
    }
    Some(desktop)
}

/// The focus, places and camera `desktop` shows, each window's accent the
/// scene's (the guest's to choose).
#[cfg(all(unix, feature = "local"))]
fn prediction(desktop: &crate::mux::Desktop, mirror: &Mirror) -> Prediction {
    let shown = mirror.scene();
    let places = desktop
        .windows(|_| Some(("", 0)))
        .into_iter()
        .map(|window| {
            let mut place = window.place;
            // The accent and corners are the desktop's to choose (it keeps a
            // fullscreen window's round corners, the local Tiling squares
            // them).
            let chrome = shown.and_then(|scene| scene.windows.iter().find(|shown| shown.handle == window.handle)).and_then(|shown| shown.place.chrome.as_ref());
            if let (Some(guessed), Some(chrome)) = (place.chrome.as_mut(), chrome) {
                guessed.accent = chrome.accent;
                guessed.corners = chrome.corners;
            }
            (window.handle, place)
        })
        .collect();
    Prediction { focus: desktop.active(), places, camera: Some(desktop.camera()), stack: Vec::new() }
}

#[cfg(not(all(unix, feature = "local")))]
pub fn guess(_: &Mirror, _: &Layout, _: &str) -> Option<Prediction> {
    None
}

/// Under Cosmoja, what Alt+H or Alt+L does, from the scene alone (the
/// guest's `cosmoja_cycle` and `Workspace::raise`): the next window of the
/// focused one's row that is not minimised, by position (left to right,
/// then top to bottom, a maximised one at the corner, then by stacking),
/// wrapping round, takes the focus and comes to the front. None for any
/// other chord, without a focus, with a menu, dialog or launcher panel up,
/// the overview, or a guess already shown.
pub fn cosmoja_guess(mirror: &Mirror, command: &str) -> Option<Prediction> {
    use zydra_proto::cosmoja::{Geometry, LayoutMode, WindowState};
    use zydra_proto::scene::PanelKind;
    let right = match command {
        "focus-right" => true,
        "focus-left" => false,
        _ => return None,
    };
    let (scene, rich) = (mirror.scene()?, mirror.rich()?);
    let cosmoja = mirror.cosmoja().filter(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA)?;
    if rich.overview.is_some() || mirror.predicting() || !scene.panels.iter().all(|panel| matches!(panel.kind, PanelKind::STATUS_BAR | PanelKind::TOAST)) {
        return None;
    }
    let focus = scene.focus?;
    let row = |handle: u32| scene.windows.iter().find(|window| window.handle == handle).map(|window| window.place.workspace);
    let at_row = row(focus)?;
    let in_row: Vec<_> = cosmoja.windows.iter().filter(|window| row(window.handle) == Some(at_row)).collect();
    let mut order: Vec<_> = in_row.iter().filter(|window| window.state != WindowState::MINIMISED).collect();
    order.sort_by_key(|window| {
        let shown = if window.state == WindowState::MAXIMISED { Geometry::FULL } else { window.geometry };
        (shown.x, shown.y, window.z)
    });
    let count = order.len();
    let next = match (order.iter().position(|window| window.handle == focus), right) {
        (None, _) => 0,
        (Some(at), true) => (at + 1) % count.max(1),
        (Some(at), false) => (at + count - 1) % count,
    };
    let target = order.get(next)?.handle;
    if target == focus {
        return None;
    }
    // To the front, the row renumbered from 1 in stacking order.
    let top = in_row.iter().map(|window| window.z).max()?;
    let mut stack: Vec<(u32, u32)> = in_row.iter().map(|window| (window.handle, window.z)).collect();
    let alone = stack.iter().filter(|(_, z)| *z == top).count() == 1;
    if !(alone && stack.iter().any(|(handle, z)| *handle == target && *z == top)) {
        for (handle, z) in &mut stack {
            if *handle == target {
                *z = top + 1;
            }
        }
        let mut ranks: Vec<usize> = (0..stack.len()).collect();
        ranks.sort_by_key(|index| (stack[*index].1, *index));
        for (rank, index) in ranks.into_iter().enumerate() {
            stack[index].1 = rank as u32 + 1;
        }
    }
    Some(Prediction { focus: Some(target), places: Vec::new(), camera: None, stack })
}

#[cfg(all(test, unix, feature = "local"))]
mod tests {
    use zydra_proto::scene::{Place, Rich, RichSnapshot, Scene, SceneSnapshot};
    use zydra_proto::view::{LayoutColumn, LayoutRow};
    use zydra_proto::{Message, Screen};
    use zydra_term_input::keymap::Command;

    use super::*;
    use crate::mux::Desktop;

    const SCREEN: Screen = Screen { cols: 120, rows: 40, cell_width: 10, cell_height: 20 };

    /// A desktop of three windows in a row of columns, focus on the first,
    /// as the guest would send its scene and its plane.
    fn desk() -> Desktop {
        let mut desktop = Desktop::new(SCREEN);
        for handle in [1, 2, 3] {
            desktop.insert(handle);
        }
        for column in &mut desktop.plane.rows[0].columns {
            column.width_milli = 450;
        }
        desktop.plane.focus(1);
        desktop.relayout();
        desktop
    }

    fn mirror_of(desktop: &Desktop, revision: u64) -> Mirror {
        let windows = desktop.windows(|_| Some(("", 0)));
        let scene = SceneSnapshot { revision, screen: SCREEN, windows, focus: desktop.active(), ..SceneSnapshot::default() };
        let rich = Rich { camera: desktop.camera(), ..Rich::default() };
        let mut mirror = Mirror::new();
        mirror.apply(&Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich })));
        mirror
    }

    fn layout_of(desktop: &Desktop, scene: u64) -> Layout {
        Layout {
            scene,
            rows: desktop
                .plane
                .rows
                .iter()
                .map(|row| LayoutRow {
                    established: row.established,
                    remembered_focus: row.remembered_focus,
                    anchor_x: row.anchor_x,
                    columns: row.columns.iter().map(|column| LayoutColumn { virtual_x: column.virtual_x, width_milli: column.width_milli, windows: column.windows.iter().map(|window| (window.app_id, window.height_milli)).collect() }).collect(),
                })
                .collect(),
            active_row: desktop.plane.active_row as u32,
            focused: desktop.plane.focused,
            fullscreen: desktop.fullscreen,
            camera_x_milli: (desktop.horizontal() * 1000.0).round() as i64,
            camera_y_milli: 0,
        }
    }

    /// Alt+L, a move and a new row guessed from the plane are exactly what
    /// the desktop (the same Tiling) shows after the chord: focus, every
    /// window's place, the camera.
    #[test]
    fn a_chord_is_guessed_as_the_desktop_runs_it() {
        for (name, command) in [("focus-right", Command::FocusRight), ("move-right", Command::MoveRight), ("move-down", Command::MoveDown), ("workspace-down", Command::WorkspaceDown)] {
            let desktop = desk();
            let mirror = mirror_of(&desktop, 5);
            let guessed = guess(&mirror, &layout_of(&desktop, 5), name);
            let mut ran = desk();
            if !ran.tiling(command) {
                assert_eq!(guessed, None, "{name}: nothing that way, no guess");
                continue;
            }
            let guessed = guessed.unwrap_or_else(|| panic!("{name}: a guess"));
            let after = mirror_of(&ran, 6);
            let scene = after.scene().unwrap();
            assert_eq!(guessed.focus, scene.focus, "{name}");
            assert_eq!(guessed.camera, Some(after.rich().unwrap().camera), "{name}");
            for window in &scene.windows {
                assert!(guessed.places.contains(&(window.handle, window.place.clone())), "{name}: window {} at {:?}", window.handle, window.place);
            }
            assert_eq!(guessed.places.len(), scene.windows.len(), "{name}");
        }
    }

    /// The cloud desktop's Alt+J/K change the workspace only (the guest's
    /// `change_row`), where the local desktop walks the focused stack
    /// first. Guessed from a stack's top window, Alt+J is the workspace
    /// below as the cloud desktop runs it, not the window below in the
    /// stack (that guess showed for a round trip, then jumped).
    #[test]
    fn going_down_from_a_stack_is_guessed_as_the_cloud_desktop_runs_it() {
        use zydra_layout::RowStep;
        use zydra_term_input::chord::{ALT_MODIFIER, ChordKey, KeyChord};
        let stacked = || {
            let mut desktop = desk();
            desktop.plane.focus(2);
            assert!(desktop.tiling(Command::StackMode));
            assert_eq!(desktop.stack_key(KeyChord::new(ChordKey::Char('h'), ALT_MODIFIER), Instant::now()), Some(true), "2 stacked under 1");
            desktop.stack_mode = None;
            desktop.plane.focus(1);
            desktop.relayout();
            desktop
        };
        let desktop = stacked();
        assert_eq!(desktop.plane.locate(2).map(|(_, column, stack)| (column, stack)), Some((0, 1)));
        let guessed = guess(&mirror_of(&desktop, 5), &layout_of(&desktop, 5), "workspace-down").expect("a guess");
        // What the cloud desktop does: the row below, a new one here.
        let mut ran = stacked();
        assert!(matches!(ran.plane.step_row(1, false, None), RowStep::Created { .. }));
        ran.relayout();
        let after = mirror_of(&ran, 6);
        let scene = after.scene().unwrap();
        assert_eq!(guessed.focus, scene.focus, "the workspace below, not the window below in the stack");
        assert_eq!(guessed.camera, Some(after.rich().unwrap().camera));
        for window in &scene.windows {
            assert!(guessed.places.contains(&(window.handle, window.place)), "window {} at {:?}", window.handle, window.place);
        }
    }

    /// A drag on the gap between two columns, run on the plane taken at the
    /// press, guesses the widths the desktop's own gestures give.
    #[test]
    fn a_gap_drag_is_guessed_as_the_desktop_runs_it() {
        use zydra_proto::input::{Button, Pointer, PointerAction, PointerPos};
        let desktop = desk();
        let mirror = mirror_of(&desktop, 5);
        let layout = layout_of(&desktop, 5);
        let first = mirror.scene().unwrap().windows.iter().find(|window| window.handle == 1).unwrap().place.chrome.as_ref().unwrap().tile;
        let gap = (first.left + i32::from(first.width)) as u16;
        let at = |col: u16, action, button| Pointer { pos: PointerPos { col, row: 10, px: None }, button, action, mods: 0 };
        let now = Instant::now();
        let (mut ours, mut theirs) = (desktop_for(&mirror, &layout).expect("the plane is the scene"), desk());
        let (mut guessed, mut ran) = (crate::mux::Gestures::default(), crate::mux::Gestures::default());
        for pointer in [at(gap, PointerAction::Press, Button::Left), at(gap + 6, PointerAction::Move, Button::Left), at(gap + 6, PointerAction::Release, Button::Left)] {
            assert_eq!(guessed.pointer(&mut ours, &pointer, now), ran.pointer(&mut theirs, &pointer, now));
        }
        assert_ne!(theirs.plane, desk().plane, "the drag resized the pair");
        assert_eq!(prediction(&ours, &mirror), prediction(&theirs, &mirror));
    }

    /// No guess from a plane the scene does not show (one window moved
    /// since), from a plane older than the scene, with a panel open, or for
    /// a command that is not navigation.
    #[test]
    fn no_guess_where_the_plane_and_the_scene_disagree() {
        let desktop = desk();
        let layout = layout_of(&desktop, 5);
        let mut moved = mirror_of(&desktop, 5);
        let mut windows = moved.scene().unwrap().windows.clone();
        windows[1].place.rect.left += 1;
        let scene = SceneSnapshot { windows, ..moved.scene().unwrap().clone() };
        moved.apply(&Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: moved.rich().unwrap().clone() })));
        assert_eq!(guess(&moved, &layout, "focus-right"), None, "a window elsewhere");
        assert_eq!(guess(&mirror_of(&desktop, 4), &layout, "focus-right"), None, "a scene from before the plane");
        assert!(guess(&mirror_of(&desktop, 7), &layout, "focus-right").is_some(), "a later scene of the same places");
        assert_eq!(guess(&mirror_of(&desktop, 5), &layout, "close-window"), None);
    }

    /// The desktop parks a window that is off screen just past the right
    /// edge, where the plane lays it out off the left edge (the owner's
    /// Tiling with five columns, the camera at the last, 2026-12-20: no
    /// chord got a guess there). Off screen is off screen: the guess is
    /// made.
    #[test]
    fn windows_off_screen_anywhere_are_the_same() {
        let mut desktop = Desktop::new(SCREEN);
        for handle in 1..=5 {
            desktop.insert(handle);
        }
        for column in &mut desktop.plane.rows[0].columns {
            column.width_milli = 450;
        }
        desktop.plane.focus(5);
        desktop.relayout();
        let mut parked = mirror_of(&desktop, 5);
        let mut windows = parked.scene().unwrap().windows.clone();
        let mut moved = 0;
        for window in &mut windows {
            let rect = window.place.rect;
            if rect.left + i32::from(rect.width) <= 0 {
                let shift = i32::from(SCREEN.cols) + 1 - rect.left;
                window.place.rect.left += shift;
                if let Some(chrome) = window.place.chrome.as_mut() {
                    chrome.tile.left += shift;
                }
                moved += 1;
            }
        }
        assert!(moved > 0, "the first columns are off the left edge");
        let scene = SceneSnapshot { windows, ..parked.scene().unwrap().clone() };
        parked.apply(&Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: parked.rich().unwrap().clone() })));
        assert!(guess(&parked, &layout_of(&desktop, 5), "focus-left").is_some());
    }

    /// In fullscreen the other windows are under the fullscreen one: the
    /// desktop parks them past the right edge, the plane keeps them in
    /// their columns; and the desktop keeps the fullscreen window's round
    /// corners, where the local Tiling squares them (the owner's Alt+F then
    /// Alt+Esc, 2026-12-20: leaving got no guess). Hidden is hidden, and
    /// the corners are the desktop's: leaving is guessed.
    #[test]
    fn windows_under_a_fullscreen_one_are_the_same_anywhere() {
        let mut full = desk();
        assert!(full.tiling(Command::Fullscreen));
        let mut parked = mirror_of(&full, 5);
        let mut windows = parked.scene().unwrap().windows.clone();
        for window in &mut windows {
            if Some(window.handle) == full.fullscreen {
                window.place.chrome.as_mut().expect("a frame").corners = 15;
                continue;
            }
            let shift = i32::from(SCREEN.cols) + 1 - window.place.rect.left;
            window.place.rect.left += shift;
            if let Some(chrome) = window.place.chrome.as_mut() {
                chrome.tile.left += shift;
            }
        }
        let scene = SceneSnapshot { windows, ..parked.scene().unwrap().clone() };
        parked.apply(&Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: parked.rich().unwrap().clone() })));
        assert!(guess(&parked, &layout_of(&full, 5), "leave-fullscreen").is_some());
    }

    /// Fullscreen on and off (Alt+F, Alt+Esc) are guessed as the desktop
    /// runs them (a window's corners stay the scene's); in fullscreen the
    /// desktop moves neither the focus nor a window nor the workspace
    /// (`ui.rs` `move_focus`, `change_row`, `reorder_focused` return), so
    /// those chords get no guess there.
    #[test]
    fn fullscreen_is_guessed_and_navigation_in_it_is_not() {
        let desktop = desk();
        let guessed = guess(&mirror_of(&desktop, 5), &layout_of(&desktop, 5), "fullscreen").expect("a guess");
        let mut full = desk();
        assert!(full.tiling(Command::Fullscreen));
        let after = mirror_of(&full, 6);
        assert_eq!(guessed.focus, after.scene().unwrap().focus);
        assert_eq!(guessed.places.len(), after.scene().unwrap().windows.len());
        let square = |place: &Place| {
            let mut place = place.clone();
            if let Some(chrome) = place.chrome.as_mut() {
                chrome.corners = 0;
            }
            place
        };
        for window in &after.scene().unwrap().windows {
            assert!(guessed.places.iter().any(|(handle, place)| *handle == window.handle && square(place) == square(&window.place)), "window {} at {:?}", window.handle, window.place);
        }
        let (mirror, layout) = (mirror_of(&full, 6), layout_of(&full, 6));
        for name in ["focus-right", "focus-left", "move-right", "workspace-down", "move-down"] {
            assert_eq!(guess(&mirror, &layout, name), None, "{name} in fullscreen");
        }
        let left = guess(&mirror, &layout, "leave-fullscreen").expect("a guess");
        let back = mirror_of(&desk(), 7);
        assert_eq!(left.places.len(), back.scene().unwrap().windows.len());
        for window in &back.scene().unwrap().windows {
            assert!(left.places.iter().any(|(handle, place)| *handle == window.handle && square(place) == square(&window.place)), "window {} at {:?}", window.handle, window.place);
        }
        assert_eq!(guess(&mirror_of(&desktop, 5), &layout_of(&desktop, 5), "leave-fullscreen"), None, "not in fullscreen: the key is the app's");
    }

    /// Under Boxy tiles (the scene's chrome carries drawn edges) the desktop
    /// lays the plane out edge to edge, so a chord is guessed at the places
    /// the desktop gives, not refused as a plane that is not the scene. The
    /// drawn edges, like the accent, are the scene's until it lands.
    #[test]
    fn a_chord_on_boxy_tiles_is_guessed_as_the_desktop_runs_it() {
        let boxy = || {
            let mut desktop = desk();
            assert!(desktop.set_boxy(true));
            desktop
        };
        let square = |place: &Place| {
            let mut place = place.clone();
            if let Some(chrome) = place.chrome.as_mut() {
                chrome.corners = 0;
            }
            place
        };
        for (name, command) in [("focus-right", Command::FocusRight), ("move-right", Command::MoveRight), ("workspace-down", Command::WorkspaceDown)] {
            let desktop = boxy();
            assert_ne!(mirror_of(&desktop, 5).scene().unwrap().windows, mirror_of(&desk(), 5).scene().unwrap().windows, "Boxy places differ from the gapped ones");
            let guessed = guess(&mirror_of(&desktop, 5), &layout_of(&desktop, 5), name).unwrap_or_else(|| panic!("{name}: a guess under Boxy"));
            let mut ran = boxy();
            assert!(ran.tiling(command), "{name}");
            let after = mirror_of(&ran, 6);
            let scene = after.scene().unwrap();
            assert_eq!(guessed.focus, scene.focus, "{name}");
            assert_eq!(guessed.camera, Some(after.rich().unwrap().camera), "{name}");
            assert_eq!(guessed.places.len(), scene.windows.len(), "{name}");
            for window in &scene.windows {
                assert!(guessed.places.iter().any(|(handle, place)| *handle == window.handle && square(place) == square(&window.place)), "{name}: window {} at {:?}", window.handle, window.place);
            }
        }
    }

    /// Under Cosmoja, Alt+L and Alt+H go to the next window of the row by
    /// position (a maximised one at the corner, a minimised one and other
    /// rows left out) and bring it to the front, as the desktop's
    /// `cosmoja_cycle`; with a menu up, nothing is guessed.
    #[test]
    fn cosmoja_focus_goes_by_position_and_raises() {
        use zydra_proto::cosmoja::{Cosmoja, CosmojaSnapshot, CosmojaWindow, Geometry, Layout as Plane, LayoutMode, WindowState};
        use zydra_proto::scene::{Content, Panel, PanelKind, Place, Window};
        let float = |handle: u32, x: i16, y: i16, z: u32, state: WindowState| CosmojaWindow { handle, geometry: Geometry { x, y, w: 300, h: 300 }, z, state, ..CosmojaWindow::default() };
        let mirror = |panels: Vec<Panel>| {
            let windows = [(1, 0), (2, 0), (3, 0), (4, 0), (5, 1)].map(|(handle, workspace)| Window { handle, content: Content::Pixels, place: Place { workspace, ..Place::default() }, ..Window::default() }).to_vec();
            let scene = SceneSnapshot { revision: 1, screen: SCREEN, windows, focus: Some(2), panels, ..SceneSnapshot::default() };
            let floats = vec![
                float(1, 600, 0, 1, WindowState::NORMAL),
                float(2, 100, 300, 2, WindowState::NORMAL),
                float(3, 100, 0, 3, WindowState::MINIMISED),
                float(4, 700, 0, 4, WindowState::MAXIMISED),
                float(5, 50, 0, 1, WindowState::NORMAL),
            ];
            let cosmoja = Cosmoja { layout: Plane { mode: LayoutMode::COSMOJA, ..Plane::default() }, windows: floats, ..Cosmoja::default() };
            let mut mirror = Mirror::new();
            mirror.apply(&Message::Scene(Scene::CosmojaSnapshot(CosmojaSnapshot { scene, rich: Rich::default(), cosmoja, picture: None })));
            mirror
        };
        let mut shown = mirror(Vec::new());
        let right = cosmoja_guess(&shown, "focus-right").expect("a guess");
        assert_eq!(right.focus, Some(1));
        assert_eq!(right.stack, [(1, 4), (2, 1), (3, 2), (4, 3)], "1 to the front, the row renumbered");
        assert_eq!(cosmoja_guess(&shown, "focus-left").map(|guess| guess.focus), Some(Some(4)), "the maximised window sits at the corner");
        assert!(shown.predict(right));
        assert_eq!(shown.scene().unwrap().focus, Some(1));
        assert_eq!(shown.cosmoja().unwrap().windows.iter().max_by_key(|window| window.z).map(|window| window.handle), Some(1));
        assert_eq!(cosmoja_guess(&mirror(Vec::new()), "move-right"), None);
        assert_eq!(cosmoja_guess(&mirror(vec![Panel { id: 7, kind: PanelKind::MENU, ..Panel::default() }]), "focus-right"), None);
    }
}
