// SPDX-License-Identifier: AGPL-3.0-only
//! The scene ops that bring a client from one scene to the next, so a
//! server sends what changed and the client moves from what it shows
//! (`scene::Motion::Animate`) instead of drawing a snapshot at once. The
//! guest's scene server diffs the same way (`scene_server/scene.rs` and
//! `rich.rs`); the local desktop sends these.

use alloc::vec::Vec;

use crate::cosmoja::{Cosmoja, CosmojaOp};
use crate::scene::{Edge, Image, Motion, Panel, PanelDetail, PanelModel, Rich, SceneOp, SceneSnapshot};

/// The ops that turn `from` into `to` when applied in order.
pub fn scene(from: &SceneSnapshot, to: &SceneSnapshot) -> Vec<SceneOp> {
    let mut ops = Vec::new();
    if from.screen != to.screen {
        ops.push(SceneOp::Screen(to.screen));
    }
    if from.theme != to.theme {
        ops.push(SceneOp::Theme(to.theme.clone()));
    }
    if from.workspaces != to.workspaces || from.active_workspace != to.active_workspace {
        ops.push(SceneOp::Workspaces { workspaces: to.workspaces.clone(), active: to.active_workspace });
    }
    // Windows: removals, then replacements and edits in place, then new
    // ones at the front, then the order when it still differs.
    let mut order: Vec<u32> = from.windows.iter().map(|window| window.handle).collect();
    for window in &from.windows {
        if !to.windows.iter().any(|next| next.handle == window.handle) {
            ops.push(SceneOp::RemoveWindow(window.handle));
            order.retain(|handle| *handle != window.handle);
        }
    }
    for window in &to.windows {
        match from.windows.iter().find(|old| old.handle == window.handle) {
            None => {
                ops.push(SceneOp::Window(window.clone()));
                order.push(window.handle);
            }
            Some(old) if old.id != window.id || old.app != window.app || old.flags != window.flags || old.content != window.content => {
                ops.push(SceneOp::Window(window.clone()));
            }
            Some(old) => {
                if old.title != window.title {
                    ops.push(SceneOp::Title { window: window.handle, title: window.title.clone() });
                }
                if old.place != window.place {
                    ops.push(SceneOp::Place { window: window.handle, place: window.place });
                }
            }
        }
    }
    let wanted: Vec<u32> = to.windows.iter().map(|window| window.handle).collect();
    if order != wanted {
        ops.push(SceneOp::ZOrder(wanted));
    }
    if from.focus != to.focus {
        ops.push(SceneOp::Focus(to.focus));
    }
    panels(&from.panels, &to.panels, &mut ops);
    if from.pointer != to.pointer {
        ops.push(SceneOp::Pointer(to.pointer));
    }
    for notification in &from.notifications {
        if !to.notifications.iter().any(|next| next.id == notification.id) {
            ops.push(SceneOp::Dismiss(notification.id));
        }
    }
    for notification in &to.notifications {
        if from.notifications.iter().find(|old| old.id == notification.id) != Some(notification) {
            ops.push(SceneOp::Notify(notification.clone()));
        }
    }
    ops
}

fn panels(from: &[Panel], to: &[Panel], ops: &mut Vec<SceneOp>) {
    let mut order: Vec<u32> = from.iter().map(|panel| panel.id).collect();
    for panel in from {
        if !to.iter().any(|next| next.id == panel.id) {
            ops.push(SceneOp::RemovePanel(panel.id));
            order.retain(|id| *id != panel.id);
        }
    }
    // A `Panel` op for a new panel puts it on top of the ones the client
    // holds, so the kept panels in their old order with the new ones after
    // them must be the order wanted; otherwise the panels go again, back
    // to front.
    let wanted: Vec<u32> = to.iter().map(|panel| panel.id).collect();
    let mut appended = order.clone();
    appended.extend(wanted.iter().copied().filter(|id| !order.contains(id)));
    if appended != wanted {
        for id in &order {
            ops.push(SceneOp::RemovePanel(*id));
        }
        ops.extend(to.iter().cloned().map(SceneOp::Panel));
        return;
    }
    for panel in to {
        let Some(old) = from.iter().find(|old| old.id == panel.id) else {
            ops.push(SceneOp::Panel(panel.clone()));
            continue;
        };
        let same_frame = old.kind == panel.kind
            && old.rect == panel.rect
            && old.targets == panel.targets
            && old.caret == panel.caret
            && old.glass == panel.glass
            && old.rows.len() == panel.rows.len();
        if !same_frame {
            ops.push(SceneOp::Panel(panel.clone()));
            continue;
        }
        let changed: Vec<usize> = (0..panel.rows.len()).filter(|&row| old.rows[row] != panel.rows[row]).collect();
        if let (Some(&first), Some(&last)) = (changed.first(), changed.last()) {
            ops.push(SceneOp::PanelRows { panel: panel.id, first: u16::try_from(first).unwrap_or(u16::MAX), rows: panel.rows[first..=last].to_vec() });
        }
        if old.selected != panel.selected {
            ops.push(SceneOp::PanelSelect { panel: panel.id, selected: panel.selected });
        }
    }
}

/// The Cosmoja ops that turn `from` into `to`.
pub fn cosmoja(from: &Cosmoja, to: &Cosmoja, ops: &mut Vec<SceneOp>) {
    if from.layout != to.layout {
        ops.push(SceneOp::Cosmoja(CosmojaOp::Layout(to.layout.clone())));
    }
    for window in &from.windows {
        if !to.windows.iter().any(|held| held.handle == window.handle) {
            ops.push(SceneOp::Cosmoja(CosmojaOp::RemoveWindow(window.handle)));
        }
    }
    for window in &to.windows {
        if from.windows.iter().find(|held| held.handle == window.handle) != Some(window) {
            ops.push(SceneOp::Cosmoja(CosmojaOp::Window(*window)));
        }
    }
    if from.top_bar != to.top_bar {
        ops.push(SceneOp::Cosmoja(CosmojaOp::TopBar(to.top_bar.clone())));
    }
    if from.dock != to.dock {
        ops.push(SceneOp::Cosmoja(CosmojaOp::Dock(to.dock.clone())));
    }
    if from.snap != to.snap {
        ops.push(SceneOp::Cosmoja(CosmojaOp::Snap(to.snap)));
    }
}

/// The model ops after a delta's panel ops: a model that changed, or whose
/// panel a `Panel` op in `ops` replaced, which dropped it at the client.
pub fn models(from: &[PanelModel], to: &[PanelModel], panels: &[Panel], ops: &mut Vec<SceneOp>) {
    for model in to {
        if !panels.iter().any(|panel| panel.id == model.panel) {
            continue;
        }
        let replaced = ops.iter().any(|op| matches!(op, SceneOp::Panel(panel) if panel.id == model.panel));
        if replaced || !from.contains(model) {
            ops.push(SceneOp::Model(model.clone()));
        }
    }
}

/// Adds to `ops`, which bring the client's scene to one with `panels`, the
/// ops that bring its rich part from `from` to `to`. A panel's detail goes
/// right after that panel's own ops when it changed or the panel was sent
/// again (which drops the detail the client held); `images`, the ones the
/// client does not hold yet, go before the first detail. `snap` (a resize,
/// a first layout) says so first when anything moved; a bounce comes last.
pub fn rich(from: &Rich, to: &Rich, panels: &[Panel], images: Vec<Image>, snap: bool, bounce: Option<Edge>, ops: &mut Vec<SceneOp>) {
    let sent_again = |ops: &[SceneOp], id: u32| ops.iter().any(|op| matches!(op, SceneOp::Panel(panel) if panel.id == id));
    for detail in &to.details {
        if !sent_again(ops, detail.panel) && from.details.iter().any(|held| held == detail) {
            continue;
        }
        let last = ops.iter().rposition(|op| match op {
            SceneOp::Panel(panel) => panel.id == detail.panel,
            SceneOp::PanelRows { panel, .. } | SceneOp::PanelSelect { panel, .. } => *panel == detail.panel,
            _ => false,
        });
        ops.insert(last.map_or(ops.len(), |last| last + 1), SceneOp::PanelDetail(detail.clone()));
    }
    // A panel that stays as it is and paints nothing but its rows any more.
    for held in &from.details {
        let stays = panels.iter().any(|panel| panel.id == held.panel) && !sent_again(ops, held.panel);
        if stays && !to.details.iter().any(|detail| detail.panel == held.panel) {
            ops.push(SceneOp::PanelDetail(PanelDetail { panel: held.panel, ..PanelDetail::default() }));
        }
    }
    if !images.is_empty() {
        let first = ops.iter().position(|op| matches!(op, SceneOp::PanelDetail(_))).unwrap_or(ops.len());
        ops.splice(first..first, images.into_iter().map(SceneOp::Image));
    }
    if from.camera != to.camera {
        ops.push(SceneOp::Camera(to.camera));
    }
    if from.strip != to.strip {
        ops.push(SceneOp::Strip(to.strip.clone()));
    }
    if from.overview != to.overview {
        ops.push(SceneOp::Overview(to.overview));
    }
    if from.reduced_motion != to.reduced_motion {
        ops.push(SceneOp::ReducedMotion(to.reduced_motion));
    }
    if from.mode != to.mode {
        ops.push(SceneOp::Mode(to.mode));
    }
    if from.phone_windows != to.phone_windows {
        ops.push(SceneOp::PhoneWindows(to.phone_windows.clone()));
    }
    let moved = |op: &SceneOp| matches!(op, SceneOp::Screen(_) | SceneOp::Window(_) | SceneOp::Place { .. } | SceneOp::Camera(_));
    if snap && ops.iter().any(moved) {
        ops.insert(0, SceneOp::Motion(Motion::Snap));
    }
    if let Some(edge) = bounce {
        ops.push(SceneOp::Bounce(edge));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Message;
    use crate::common::{Rect, Screen};
    use crate::mirror::Mirror;
    use crate::scene::{Camera, Place, RichSnapshot, Scene, SceneDelta, Window};

    fn window(handle: u32, left: i32) -> Window {
        Window { handle, title: alloc::format!("w{handle}"), place: Place { rect: Rect { left, top: 0, width: 40, height: 20 }, ..Place::default() }, ..Window::default() }
    }

    fn scene(windows: Vec<Window>, focus: u32) -> SceneSnapshot {
        SceneSnapshot { screen: Screen { cols: 100, rows: 30, cell_width: 10, cell_height: 20 }, windows, focus: Some(focus), ..SceneSnapshot::default() }
    }

    /// A focus move that pans the strip goes as places, the focus and the
    /// camera (no snapshot, so the client moves), and a mirror applying
    /// them holds exactly the new scene.
    #[test]
    fn a_pan_goes_as_places_the_focus_and_the_camera() {
        let before = scene(alloc::vec![window(1, 0), window(2, 42)], 1);
        let after = scene(alloc::vec![window(1, -42), window(2, 0)], 2);
        let (from, to) = (Rich::default(), Rich { camera: Camera { x: 42, y: 0 }, ..Rich::default() });
        let mut ops = super::scene(&before, &after);
        rich(&from, &to, &after.panels, Vec::new(), false, Some(Edge::Left), &mut ops);
        assert!(ops.iter().all(|op| matches!(op, SceneOp::Place { .. } | SceneOp::Focus(_) | SceneOp::Camera(_) | SceneOp::Bounce(Edge::Left))), "{ops:?}");
        assert!(matches!(ops.last(), Some(SceneOp::Bounce(Edge::Left))), "a bounce comes last");
        let mut mirror = Mirror::new();
        mirror.apply(&Message::Scene(Scene::RichSnapshot(RichSnapshot { scene: SceneSnapshot { revision: 1, ..before }, rich: from })));
        let outcome = mirror.apply(&Message::Scene(Scene::Delta(SceneDelta { revision: 2, ops })));
        assert!(outcome.resync.is_empty());
        let held = mirror.scene().unwrap();
        assert_eq!((held.focus, held.windows[0].place.rect.left, held.windows[1].place.rect.left), (Some(2), -42, 0));
        assert_eq!(mirror.rich().unwrap().camera, Camera { x: 42, y: 0 });
        // A resize says the moves land at once.
        let mut resized = after.clone();
        resized.screen.cols = 120;
        let mut ops = super::scene(&after, &resized);
        rich(&to, &to, &resized.panels, Vec::new(), true, None, &mut ops);
        assert_eq!(ops.first(), Some(&SceneOp::Motion(Motion::Snap)));
    }
}
